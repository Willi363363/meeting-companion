//! Retranscription « haute qualité » après la réunion, à partir de l'audio sauvegardé.
//!
//! 1. chaque piste (`audio-eux.ogg`, `audio-moi.ogg`) est découpée en phrases par le même
//!    détecteur que le direct ; les silences sont écartés ;
//! 2. les phrases sont regroupées en blocs de ≈ 25 s : Whisper analyse toujours 30 s d'un
//!    coup, un bloc plein ne coûte pas plus cher qu'une phrase courte ;
//! 3. le texte du bloc est découpé en phrases, chacune replacée à son heure réelle (début
//!    du fichier audio + position dans le fichier) ;
//! 4. les pistes et les notes tapées pendant la réunion sont fusionnées par heure.
//!
//! L'ancienne transcription est gardée dans `transcription-direct.txt` ; elle n'est
//! remplacée qu'à la toute fin : une retranscription annulée ne perd rien.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use jiff::civil::DateTime;
use jiff::{SignedDuration, Zoned};
use regex::Regex;
use serde_json::{Value, json};

use crate::audio::capture::decode;
use crate::audio::vad::{Segmenter, seconds};
use crate::audio::{FRAME_BYTES, RATE};
use crate::config::Config;
use crate::events::{Sink, log};
use crate::meetings::{BACKUP, TRANSCRIPT};
use crate::stt::cleanup::clean;
use crate::stt::{self, Transcriber, whisper};
use crate::transcript::{Line, parse_line};
use crate::voices;

pub const HQ_MODEL: &str = "large-v3-turbo";
/// Sous les 30 s que Whisper analyse d'un coup.
const BLOCK_S: f64 = 25.0;
/// 0,3 s de silence entre deux phrases d'un même bloc.
const GAP_S: f64 = 0.3;
/// « Voix » : enregistrement importé, toutes les voix sur une seule piste.
pub const TRACKS: [(&str, &str); 3] = [("Eux", "audio-eux.ogg"), ("Moi", "audio-moi.ogg"), ("Voix", "audio.ogg")];
/// Secondes de calcul par seconde de parole (large-v3-turbo, processeur ou carte graphique
/// dédiée), et facteur quand Whisper date les phrases (voix séparées).
const EST_CPU: f64 = 0.85;
const EST_GPU: f64 = 0.04;
const EST_TIMED: f64 = 1.8;

/// Phrase transcrite : (voix, n° de ligne, début et fin dans le fichier audio).
type Span = (String, usize, f64, f64);
/// Lignes datées et phrases de chaque voix.
type Transcribed = (Vec<(DateTime, Line)>, Vec<Span>);

/// Un bloc : l'audio, et (position dans le bloc, position dans le fichier, durée) de chaque phrase.
#[derive(Default)]
pub struct Block {
    pub pcm: Vec<u8>,
    pub parts: Vec<(f64, f64, f64)>,
}

impl Block {
    /// Position dans le bloc → position dans le fichier audio d'origine. Dans le silence
    /// ajouté après une partie : sa fin (sinon on dépasserait le début de la partie
    /// suivante quand elle la prolonge, phrase coupée à `max_segment_s`).
    pub fn to_file_time(&self, t: f64) -> f64 {
        for &(start, orig, dur) in &self.parts {
            if t < start + dur + GAP_S {
                return orig + (t - start).clamp(0.0, dur);
            }
        }
        let &(start, orig, dur) = self.parts.last().expect("bloc vide");
        orig + (t - start).min(dur)
    }
}

/// (début en secondes, audio) de chaque phrase d'une piste complète.
pub fn speech_segments(pcm: &[u8], cfg: &Config, silero: Option<&Path>) -> Vec<(f64, Vec<u8>)> {
    let mut seg = Segmenter::new(&cfg.vad, silero);
    let mut out = vec![];
    let n = pcm.len() / FRAME_BYTES;
    for i in 0..n {
        let frame = pcm[i * FRAME_BYTES..(i + 1) * FRAME_BYTES].to_vec();
        let speech = seg.is_speech(&frame);
        if let Some(p) = seg.feed(frame, speech) {
            let end = ((i + 1) * FRAME_BYTES) as f64 / (2.0 * f64::from(RATE)) - seg.trailing_silence_s
                + seg.trailing_silence_s.min(0.15);
            out.push(((end - seconds(&p)).max(0.0), p));
        }
    }
    if let Some(p) = seg.flush() {
        let end = (n * FRAME_BYTES) as f64 / (2.0 * f64::from(RATE));
        out.push(((end - seconds(&p)).max(0.0), p));
    }
    out
}

pub fn make_blocks(segments: Vec<(f64, Vec<u8>)>, max_s: f64) -> Vec<Block> {
    let gap = vec![0u8; (GAP_S * f64::from(RATE)) as usize * 2];
    let (mut blocks, mut cur) = (vec![], Block::default());
    for (start, pcm) in segments {
        if !cur.parts.is_empty() && seconds(&cur.pcm) + seconds(&pcm) > max_s {
            blocks.push(std::mem::take(&mut cur));
        }
        if !cur.parts.is_empty() {
            cur.pcm.extend_from_slice(&gap);
        }
        cur.parts.push((seconds(&cur.pcm), start, seconds(&pcm)));
        cur.pcm.extend_from_slice(&pcm);
    }
    if !cur.parts.is_empty() {
        blocks.push(cur);
    }
    blocks
}

static SENTENCE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)\S.*?(?:[.!?…]+(?:\s|$)|$)").unwrap());

/// Fin d'une phrase trouvée, sans l'espace qui suit le point.
fn sentence_spans(text: &str) -> Vec<(usize, usize)> {
    SENTENCE
        .find_iter(text)
        .map(|m| (m.start(), m.start() + m.as_str().trim_end().len()))
        .filter(|(a, b)| b > a)
        .collect()
}

fn squash(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Phrases d'un bloc, avec la position (0 à 1) de leur début et de leur fin dans le texte :
/// une heure à quelques secondes près, suffisante pour un compte rendu.
pub fn sentences(text: &str) -> Vec<(f64, f64, String)> {
    let total = text.chars().count().max(1) as f64;
    let pos = |b: usize| text[..b].chars().count() as f64 / total;
    sentence_spans(text).into_iter().map(|(a, b)| (pos(a), pos(b), squash(&text[a..b]))).collect()
}

/// Comme `sentences`, mais datées par le moteur : chaque phrase prend l'heure des morceaux
/// qui la contiennent (condition pour reconnaître qui a dit une phrase courte).
pub fn timed_sentences(parts: &[(f64, f64, String)], duration: f64) -> Vec<(f64, f64, String)> {
    let mut text = String::new();
    let mut marks = vec![];
    for (t0, t1, piece) in parts {
        let start = text.chars().count();
        text.push_str(piece);
        marks.push((start, text.chars().count(), *t0, *t1));
    }
    if marks.is_empty() {
        return vec![];
    }
    let at = |c: usize| {
        for &(s, e, t0, t1) in &marks {
            if c <= e {
                return t0 + (t1 - t0) * (c - s) as f64 / (e - s).max(1) as f64;
            }
        }
        marks.last().unwrap().3
    };
    let chars = |b: usize| text[..b].chars().count();
    let total = duration.max(1e-6);
    sentence_spans(&text)
        .into_iter()
        .map(|(a, b)| (at(chars(a)) / total, at(chars(b)) / total, squash(&text[a..b])))
        .collect()
}

/// Date complète d'une note « HH:MM:SS » : le jour du début, ou le lendemain si l'heure est
/// antérieure au début (réunion qui passe minuit).
pub fn note_time(start: DateTime, stamp: &str) -> Option<DateTime> {
    let t: jiff::civil::Time = stamp.parse().ok()?;
    let at = start.date().to_datetime(t);
    Some(if at < start - SignedDuration::from_mins(5) { at + SignedDuration::from_hours(24) } else { at })
}

fn parse_time(v: &Value) -> Option<DateTime> {
    v.as_str()?.parse().ok()
}

/// Nom de la voix de chaque phrase : « Eux 1 », « Eux 2 »…, ou le prénom d'une voix connue.
/// None s'il n'y a qu'une voix inconnue.
fn speakers(cfg: &Config, segs: &[(f64, Vec<u8>)], sink: &dyn Sink, dir: &Path, who: &str) -> Option<Vec<String>> {
    let (labels, centroids) = match voices::label_segments(cfg, segs) {
        Ok(r) => r,
        Err(e) => {
            log(sink, "warn", format!("Séparation des voix impossible : {e}"));
            return None;
        }
    };
    let n = labels.iter().max().map_or(1, |m| m + 1);
    let generic: Vec<String> = (1..=n).map(|k| format!("{who} {k}")).collect();
    let mut names = generic.clone();
    if cfg.live.voices_remember && !centroids.is_empty() {
        let library = voices::known(cfg);
        let mut found = vec![];
        for (k, c) in centroids.iter().enumerate() {
            if let Some(name) = voices::best_match(c, &library) {
                names[k] = name.clone();
                found.push(name);
            }
        }
        if !found.is_empty() {
            log(sink, "info", format!("{} voix reconnue(s) : {}.", found.len(), found.join(", ")));
        }
        voices::save_meeting_prints(dir, names.iter().cloned().zip(centroids.iter().cloned()).collect());
    }
    let distinct: std::collections::BTreeSet<&String> = names.iter().collect();
    if distinct.len() <= 1 && generic.contains(&names[0]) {
        return None;
    }
    log(
        sink,
        "info",
        format!(
            "{} voix distinguées parmi « {who} ». Donne-leur un nom dans l'historique \
                               (onglet Transcription).",
            distinct.len()
        ),
    );
    Some(labels.into_iter().map(|k| names[k].clone()).collect())
}

/// Retranscrit une réunion ; None (avec explication) si impossible ou annulée. `cancel`
/// arrête Whisper sur-le-champ (nouvel enregistrement, fermeture de l'appli).
pub fn run(cfg: &Config, dir: &Path, sink: &dyn Sink, model: &str, cancel: &AtomicBool) -> Option<PathBuf> {
    let t0 = Instant::now();
    let d = dir.display().to_string();
    let end = |extra: Value| {
        let mut e = json!({"type": "retranscribe_end", "dir": d});
        e.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        sink.emit(e);
    };
    let cancelled =
        || end(json!({"cancelled": true, "error": "retranscription annulée (transcription d'origine intacte)"}));
    let tracks: Vec<(&str, PathBuf)> =
        TRACKS.iter().map(|(w, f)| (*w, dir.join(f))).filter(|(_, p)| p.is_file()).collect();
    if tracks.is_empty() {
        log(sink, "warn", "Pas d'audio sauvegardé pour cette réunion : retranscription impossible.");
        return None;
    }
    let meta: Value = fs::read_to_string(dir.join("session.json"))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    let session_start = parse_time(&meta["debut"]);
    let silero = stt::silero_model(cfg).ok().flatten();
    let timed = cfg.live.voices && tracks.iter().any(|(w, _)| matches!(*w, "Eux" | "Voix"));

    let mut work = vec![];
    let mut origins = vec![];
    let mut pcms = std::collections::HashMap::new();
    for (who, path) in &tracks {
        if cancel.load(Ordering::SeqCst) {
            cancelled();
            return None;
        }
        let pcm = match decode(path) {
            Ok(p) => p,
            Err(e) => {
                end(json!({"error": e}));
                return None;
            }
        };
        let origin = parse_time(&meta["audio_debut"][who.to_lowercase()]).or(session_start).unwrap_or_else(|| {
            // Pas de session.json (réunion interrompue) : le fichier a été écrit jusqu'à sa
            // date de modification, il a donc commencé « durée de l'audio » plus tôt.
            let modified = fs::metadata(path)
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| jiff::Timestamp::try_from(t).ok())
                .unwrap_or_else(jiff::Timestamp::now);
            (modified.to_zoned(jiff::tz::TimeZone::system()) - SignedDuration::from_secs_f64(seconds(&pcm))).datetime()
        });
        origins.push(origin);
        if let Some(recorded) = meta["duree_enregistree_s"].as_f64().filter(|r| *r > 0.0)
            && seconds(&pcm) < 0.9 * recorded
        {
            // Remplacer la transcription du direct par celle d'un bout d'audio ferait perdre
            // le reste de la réunion.
            let msg = format!(
                "audio « {who} » incomplet ({:.0} min sur {:.0} enregistrées) : la transcription \
                               du direct est gardée",
                seconds(&pcm) / 60.0,
                recorded / 60.0
            );
            log(sink, "warn", format!("Retranscription abandonnée : {msg}."));
            end(json!({"error": msg}));
            return None;
        }
        let segs = speech_segments(&pcm, cfg, silero.as_deref());
        work.extend(make_blocks(segs, BLOCK_S).into_iter().map(|b| (who.to_string(), origin, b)));
        pcms.insert(who.to_string(), pcm);
    }

    let progress = |m: String| log(sink, "info", m);
    let mut engine = match whisper::make(cfg, model, 0, Some(&progress)) {
        Ok(e) => e,
        Err(e) => {
            end(json!({"error": e}));
            return None;
        }
    };
    let total_s: f64 = work.iter().map(|w| seconds(&w.2.pcm)).sum();
    sink.emit(json!({"type": "retranscribe_start", "dir": d, "model": engine.name(), "blocks": work.len(),
                     "speech_s": total_s.round()}));
    let per_s = if engine.on_gpu() { EST_GPU } else { EST_CPU };
    let estimate = ((total_s * per_s * if timed { EST_TIMED } else { 1.0 } / 60.0).round() as i64).max(1);
    log(
        sink,
        "info",
        format!(
            "Retranscription : {:.0} min de parole, {} (environ {estimate} min de calcul{})",
            total_s / 60.0,
            engine.name(),
            if timed { ", voix séparées comprises" } else { "" }
        ),
    );

    // Annulation immédiate : Whisper est arrêté au milieu d'un bloc.
    let killer = engine.killer();
    let finished = AtomicBool::new(false);
    let result: Result<Transcribed, String> = std::thread::scope(|s| {
        s.spawn(|| {
            while !finished.load(Ordering::SeqCst) {
                if cancel.load(Ordering::SeqCst) {
                    killer.kill();
                    return;
                }
                std::thread::sleep(Duration::from_millis(300));
            }
        });
        let r = (|| {
            engine.start()?;
            if let Some(why) = engine.fallback() {
                log(sink, "warn", format!("Retranscription : {why}."));
            }
            let mut lines = vec![];
            let mut spans = vec![]; // (voix, n° de ligne, début, fin)
            for (i, (who, origin, block)) in work.iter().enumerate() {
                if cancel.load(Ordering::SeqCst) {
                    return Err("annulée".to_string());
                }
                let duration = seconds(&block.pcm);
                let found = if timed {
                    timed_sentences(&engine.transcribe_timed(&block.pcm)?, duration)
                } else {
                    sentences(&engine.transcribe(&block.pcm)?)
                };
                for (start, stop, text) in found {
                    let text = clean(&text, None);
                    if text.is_empty() {
                        continue;
                    }
                    let begin = block.to_file_time(start * duration);
                    let at = *origin + SignedDuration::from_secs_f64(begin);
                    spans.push((who.clone(), lines.len(), begin, block.to_file_time(stop * duration)));
                    lines.push((at, Line { stamp: at.strftime("%H:%M:%S").to_string(), who: who.clone(), text }));
                }
                sink.emit(json!({"type": "retranscribe_progress", "dir": d, "done": i + 1, "total": work.len()}));
            }
            Ok((lines, spans))
        })();
        finished.store(true, Ordering::SeqCst);
        r
    });
    engine.stop();
    let (mut lines, spans) = match result {
        Ok(r) => r,
        Err(_) if cancel.load(Ordering::SeqCst) => {
            cancelled();
            return None;
        }
        Err(e) => {
            end(json!({"cancelled": false, "error": e}));
            return None;
        }
    };

    if cfg.live.voices {
        for who in ["Eux", "Voix"] {
            let mine: Vec<&Span> = spans.iter().filter(|s| s.0 == who).collect();
            let Some(pcm) = pcms.get(who).filter(|_| !mine.is_empty()) else { continue };
            let cut = |t: f64| ((t * f64::from(RATE)) as usize * 2).min(pcm.len());
            // Fin avant le début (arrondis) : morceau vide plutôt qu'un arrêt de l'appli.
            let segs: Vec<(f64, Vec<u8>)> = mine
                .iter()
                .map(|s| {
                    let (a, b) = (cut(s.2), cut(s.3));
                    (s.2, pcm[a..b.max(a)].to_vec())
                })
                .collect();
            if let Some(names) = speakers(cfg, &segs, sink, dir, who) {
                for (s, name) in mine.iter().zip(names) {
                    lines[s.1].1.who = name;
                }
            }
        }
    }

    let current = dir.join(TRANSCRIPT);
    let backup = dir.join(BACKUP);
    if current.is_file() && !backup.exists() && fs::rename(&current, &backup).is_err() {
        end(json!({"error": "impossible de garder la transcription du direct"}));
        return None;
    }
    // Les notes tapées pendant la réunion n'existent que dans la transcription du direct.
    let start = session_start.or_else(|| origins.iter().min().copied()).unwrap_or_else(|| Zoned::now().datetime());
    for raw in fs::read_to_string(&backup).unwrap_or_default().lines() {
        if let Some(line) = parse_line(raw).filter(|l| l.who == "Note")
            && let Some(at) = note_time(start, &line.stamp)
        {
            lines.push((at, line));
        }
    }
    lines.sort_by_key(|(at, _)| *at);
    let text: String = lines.iter().map(|(_, l)| format!("{l}\n")).collect();
    if let Err(e) = fs::write(&current, text) {
        end(json!({"error": e.to_string()}));
        return None;
    }
    end(json!({"path": current.display().to_string(), "lines": lines.len(), "seconds": t0.elapsed().as_secs()}));
    Some(current)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sentences_and_positions() {
        let s = sentences("Bonjour à tous. On commence ? Oui");
        assert_eq!(s.iter().map(|x| x.2.as_str()).collect::<Vec<_>>(), ["Bonjour à tous.", "On commence ?", "Oui"]);
        assert_eq!(s[0].0, 0.0);
        assert!((s[1].0 - 16.0 / 33.0).abs() < 1e-9);
        let parts = vec![(0.0, 2.0, "Bonjour.".to_string()), (2.0, 4.0, " Ça va ?".to_string())];
        let t = timed_sentences(&parts, 4.0);
        assert_eq!(t[1].2, "Ça va ?");
        assert!((t[1].0 - 0.5).abs() < 0.15);
    }

    #[test]
    fn blocks_keep_file_times() {
        let sec = |s: f64| vec![0u8; (s * f64::from(RATE)) as usize * 2];
        let blocks = make_blocks(vec![(1.0, sec(10.0)), (20.0, sec(10.0)), (40.0, sec(10.0))], 25.0);
        assert_eq!(blocks.len(), 2);
        let b = &blocks[0];
        assert!((b.to_file_time(5.0) - 6.0).abs() < 1e-9);
        assert!((b.to_file_time(10.3 + 2.0) - 22.0).abs() < 1e-9);
    }

    /// Phrase coupée à 8,5 s : la partie suivante prolonge la précédente. Une phrase dans le
    /// silence ajouté entre les deux ne doit pas finir avant de commencer (plantage de
    /// l'import avec les voix).
    #[test]
    fn file_times_never_go_backwards() {
        let sec = |s: f64| vec![0u8; (s * f64::from(RATE)) as usize * 2];
        let blocks = make_blocks(vec![(100.0, sec(8.5)), (108.5, sec(3.0))], 25.0);
        let b = &blocks[0];
        let (begin, end) = (b.to_file_time(8.5 + 0.03), b.to_file_time(8.5 + 0.31));
        assert!(begin <= end, "{begin} > {end}");
        let mut last = 0.0;
        for i in 0..1200 {
            let t = b.to_file_time(f64::from(i) * 0.01);
            assert!(t >= last, "recul à {i} : {t} < {last}");
            last = t;
        }
    }

    #[test]
    fn notes_after_midnight() {
        let start: DateTime = "2026-11-10T23:50:00".parse().unwrap();
        assert_eq!(note_time(start, "23:55:00").unwrap().to_string(), "2026-11-10T23:55:00");
        assert_eq!(note_time(start, "00:10:00").unwrap().to_string(), "2026-11-11T00:10:00");
    }
}
