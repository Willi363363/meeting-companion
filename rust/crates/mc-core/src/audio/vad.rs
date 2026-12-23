//! Découpage du flux audio en phrases.
//!
//! - L'audio arrive en trames de 30 ms (480 échantillons à 16 kHz).
//! - Une trame est « de la voix » selon Silero (réseau de neurones : ignore musique,
//!   clavier, ventilation), ou à défaut si son énergie dépasse `ratio` fois le bruit de fond.
//! - Une phrase commence après ≈ 90 ms de voix continue (on garde 300 ms d'avant pour ne
//!   pas couper la première syllabe), et se termine après 0,5 s de silence ou au bout de
//!   8,5 s : le texte d'un monologue s'affiche ainsi au fil de l'eau.

use std::collections::VecDeque;
use std::path::Path;

use sherpa_onnx::{SileroVadModelConfig, VadModelConfig, VoiceActivityDetector};

use super::{FRAMES_PER_S, RATE, samples};
use crate::config::Vad;

/// Énergie moyenne d'une trame PCM 16 bits (0 pour une trame vide).
pub fn rms(frame: &[u8]) -> f64 {
    let n = frame.len() / 2;
    if n == 0 {
        return 0.0;
    }
    let sum: f64 = frame.as_chunks::<2>().0.iter().map(|b| f64::from(i16::from_le_bytes([b[0], b[1]])).powi(2)).sum();
    (sum / n as f64).sqrt()
}

pub fn seconds(pcm: &[u8]) -> f64 {
    pcm.len() as f64 / (2.0 * f64::from(RATE))
}

/// Silero par sherpa-onnx : dit si l'on est dans de la voix (hystérésis comprise).
pub struct Silero(VoiceActivityDetector);

// SAFETY : un détecteur n'est utilisé que par le fil de capture qui l'a créé.
unsafe impl Send for Silero {}

impl Silero {
    pub fn new(model: &Path) -> Option<Silero> {
        let config = VadModelConfig {
            silero_vad: SileroVadModelConfig {
                model: Some(model.display().to_string()),
                threshold: 0.5,
                // Décision trame à trame : le découpage en phrases est fait plus bas.
                min_silence_duration: 0.1,
                min_speech_duration: 0.03,
                window_size: 512,
                max_speech_duration: 3600.0,
            },
            sample_rate: RATE as i32,
            // Minuscule : un cœur suffit, la transcription garde les autres.
            num_threads: 1,
            provider: Some("cpu".into()),
            ..Default::default()
        };
        VoiceActivityDetector::create(&config, 30.0).map(Silero)
    }

    pub fn is_speech(&mut self, frame: &[u8]) -> bool {
        self.0.accept_waveform(&samples(frame));
        // Les phrases qu'il découpe lui-même ne servent pas : on les jette au fur et à mesure.
        while !self.0.is_empty() {
            self.0.pop();
        }
        self.0.detected()
    }
}

/// Reçoit des trames de 30 ms, rend une phrase (PCM) quand elle est finie.
pub struct Segmenter {
    cfg: Vad,
    voice: Option<Silero>,
    end: usize,
    max: usize,
    min: usize,
    start: usize,
    pre: VecDeque<Vec<u8>>,
    pre_len: usize,
    pub floor: Option<f64>,
    seg: Vec<Vec<u8>>,
    voiced: usize,
    silent: usize,
    /// Silence qui a fermé la dernière phrase : sert à dater la fin de la parole.
    pub trailing_silence_s: f64,
}

fn frames(s: f64) -> usize {
    ((s * FRAMES_PER_S).round() as usize).max(1)
}

impl Segmenter {
    /// `silero` : modèle Silero à utiliser (None : détecteur par énergie).
    pub fn new(cfg: &Vad, silero: Option<&Path>) -> Segmenter {
        Segmenter {
            voice: silero.and_then(Silero::new),
            end: frames(cfg.silence_end_s),
            max: frames(cfg.max_segment_s),
            min: frames(cfg.min_segment_s),
            start: frames(cfg.min_speech_s),
            pre: VecDeque::new(),
            pre_len: frames(cfg.pre_roll_s),
            floor: None,
            seg: vec![],
            voiced: 0,
            silent: 0,
            trailing_silence_s: 0.0,
            cfg: cfg.clone(),
        }
    }

    pub fn uses_silero(&self) -> bool {
        self.voice.is_some()
    }

    /// Durée de la phrase en cours (0 hors parole).
    pub fn segment_s(&self) -> f64 {
        self.seg.len() as f64 / FRAMES_PER_S
    }

    /// Silence depuis la dernière trame de voix de la phrase en cours.
    pub fn silent_s(&self) -> f64 {
        self.silent as f64 / FRAMES_PER_S
    }

    /// Audio de la phrase en cours, pour un aperçu avant sa fin.
    pub fn current(&self) -> Vec<u8> {
        self.seg.concat()
    }

    /// Phrase en cours abandonnée (pause, question à la voix).
    pub fn drop_phrase(&mut self) {
        self.seg.clear();
        self.pre.clear();
        self.voiced = 0;
        self.silent = 0;
    }

    pub fn is_speech(&mut self, frame: &[u8]) -> bool {
        match &mut self.voice {
            Some(v) => v.is_speech(frame),
            None => self.loud(frame),
        }
    }

    /// Détecteur par énergie : met à jour le bruit de fond, compare le niveau.
    pub fn loud(&mut self, frame: &[u8]) -> bool {
        let level = rms(frame);
        let floor = match self.floor {
            // Plafonné : si quelqu'un parle déjà au lancement, la 1re trame est de la voix.
            None => level.min(3.0 * self.cfg.min_level),
            Some(f) if level < f => 0.9 * f + 0.1 * level, // redescend vite
            Some(f) => 0.999 * f + 0.001 * level,          // remonte lentement
        };
        self.floor = Some(floor);
        level > (floor * self.cfg.threshold_ratio).max(self.cfg.min_level)
    }

    /// Ajoute une trame ; `speech` est la décision (anti-écho compris).
    pub fn feed(&mut self, frame: Vec<u8>, speech: bool) -> Option<Vec<u8>> {
        if self.seg.is_empty() {
            self.pre.push_back(frame);
            if self.pre.len() > self.pre_len {
                self.pre.pop_front();
            }
            self.voiced = if speech { self.voiced + 1 } else { 0 };
            if self.voiced >= self.start {
                self.seg = self.pre.iter().cloned().collect();
                self.silent = 0;
            }
            return None;
        }
        self.seg.push(frame);
        self.silent = if speech { 0 } else { self.silent + 1 };
        if self.silent >= self.end || self.seg.len() >= self.max {
            return self.cut();
        }
        None
    }

    /// Rend la phrase en cours (fin de l'enregistrement).
    pub fn flush(&mut self) -> Option<Vec<u8>> {
        if self.seg.is_empty() { None } else { self.cut() }
    }

    fn cut(&mut self) -> Option<Vec<u8>> {
        let seg = std::mem::take(&mut self.seg);
        let silent = self.silent;
        self.voiced = 0;
        self.silent = 0;
        self.trailing_silence_s = silent as f64 / FRAMES_PER_S;
        self.pre.clear();
        if seg.len() - silent.min(seg.len()) < self.min {
            return None;
        }
        // Le silence final n'apporte rien à la transcription : on n'en garde que 150 ms.
        let keep = seg.len() - silent.saturating_sub(5);
        Some(seg[..keep].concat())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::FRAME;
    use crate::config::Config;

    fn tone(level: i16) -> Vec<u8> {
        (0..FRAME).flat_map(|i| (if i % 2 == 0 { level } else { -level }).to_le_bytes()).collect()
    }

    #[test]
    fn energy_segmenter_cuts_after_silence() {
        let cfg = Config::default().vad;
        let mut seg = Segmenter::new(&cfg, None);
        let (quiet, loud) = (tone(20), tone(5000));
        for _ in 0..20 {
            let s = seg.loud(&quiet);
            assert!(seg.feed(quiet.clone(), s).is_none());
        }
        for _ in 0..40 {
            // 1,2 s de voix
            let s = seg.loud(&loud);
            assert!(seg.feed(loud.clone(), s).is_none());
        }
        assert!(seg.segment_s() > 1.0);
        let mut out = None;
        for _ in 0..20 {
            // 0,6 s de silence : la phrase se termine
            let s = seg.loud(&quiet);
            out = out.or(seg.feed(quiet.clone(), s));
        }
        let pcm = out.expect("phrase");
        // 3 trames de voix pour démarrer + les 10 d'avant gardées, la voix, 150 ms de silence.
        assert!((seconds(&pcm) - (0.3 + 1.2 + 0.15)).abs() < 0.1, "{}", seconds(&pcm));
        assert!(seg.trailing_silence_s >= 0.5);
    }

    #[test]
    fn too_short_sounds_are_dropped() {
        let cfg = Config::default().vad;
        let mut seg = Segmenter::new(&cfg, None);
        for _ in 0..5 {
            seg.feed(tone(5000), true);
        }
        let mut out = None;
        for _ in 0..20 {
            out = out.or(seg.feed(tone(10), false));
        }
        assert!(out.is_none()); // toux, clic : moins de 0,6 s
    }
}
