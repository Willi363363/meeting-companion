//! Transcription : Parakeet TDT 0.6B v3 (int8) par sherpa-onnx, dans le programme, et
//! nettoyage du texte (`cleanup.rs`).
//!
//! Le modèle (`<data_dir>/models/…`) se télécharge à l'ouverture de l'appli s'il manque, en
//! fond (`prepare`).
//! Parakeet reconnaît la langue tout seul et n'utilise pas le vocabulaire.

pub mod cleanup;
pub mod gpu;
pub mod guard;
pub mod whisper;

use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};

use sherpa_onnx::{OfflineRecognizer, OfflineRecognizerConfig, OfflineTransducerModelConfig};

use crate::audio::{RATE, samples};
use crate::config::Config;
use crate::llm::http::download_agent;

pub const PARAKEET_DIR: &str = "sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8";
const PARAKEET_FILES: [(&str, u64); 4] = [
    ("encoder.int8.onnx", 652_184_281),
    ("decoder.int8.onnx", 11_845_275),
    ("joiner.int8.onnx", 6_355_277),
    ("tokens.txt", 93_939),
];
/// Révision épinglée : les tailles ci-dessus sont celles de cette révision.
const PARAKEET_URL: &str = "https://huggingface.co/csukuangfj/sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8\
                            /resolve/2bda32ec70b097a55adaa07d9a7173915b43cc78/";
const PARAKEET_ARCHIVE: &str = "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8.tar.bz2";
/// Place libre exigée avant de télécharger Parakeet.
const PARAKEET_FREE: u64 = 1_000_000_000;
/// 0,1 s : en dessous, "" sans appeler le modèle.
const MIN_SAMPLES: usize = 1600;
pub const VOCABULARY_IGNORED: &str = "Parakeet n'utilise pas les mots à bien écrire : choisis un modèle \
    Whisper (Réglages › Transcription) pour qu'ils soient pris en compte.";

pub fn models_dir(cfg: &Config) -> PathBuf {
    cfg.data_dir.join("models")
}

/// Les quatre fichiers, à la bonne taille (un fichier tronqué peut faire quitter sherpa-onnx).
pub fn parakeet_installed(cfg: &Config) -> bool {
    let d = models_dir(cfg).join(PARAKEET_DIR);
    PARAKEET_FILES.iter().all(|(f, size)| fs::metadata(d.join(f)).is_ok_and(|m| m.len() == *size))
}

/// Interface commune des moteurs de transcription.
pub trait Transcriber: Send {
    fn name(&self) -> String;
    fn start(&mut self) -> Result<(), String>;
    /// Texte brut d'une phrase (PCM 16 bits mono 16 kHz).
    fn transcribe(&mut self, pcm: &[u8]) -> Result<String, String>;
    /// Aperçu d'une phrase en cours (même calcul par défaut).
    fn transcribe_preview(&mut self, pcm: &[u8]) -> Result<String, String> {
        self.transcribe(pcm)
    }
    /// Question posée à l'IA à la voix (même calcul par défaut).
    fn transcribe_question(&mut self, pcm: &[u8]) -> Result<String, String> {
        self.transcribe(pcm)
    }
    /// Morceaux datés (début s, fin s, texte), bout à bout = le texte. Par défaut : un seul.
    fn transcribe_timed(&mut self, pcm: &[u8]) -> Result<Vec<(f64, f64, String)>, String> {
        let text = self.transcribe(pcm)?;
        let duration = pcm.len() as f64 / 2.0 / f64::from(RATE);
        Ok(if text.is_empty() { vec![] } else { vec![(0.0, duration, text)] })
    }
    /// Filet Whisper : phrases reprises (vides, hors français) et corrigées à la relecture.
    fn net_uses(&self) -> Option<(usize, usize, usize)> {
        None
    }
    fn stop(&mut self) {}
}

pub struct Parakeet {
    dir: PathBuf,
    threads: i32,
    recognizer: Option<OfflineRecognizer>,
}

impl Parakeet {
    pub fn new(cfg: &Config) -> Parakeet {
        Parakeet { dir: models_dir(cfg).join(PARAKEET_DIR), threads: cfg.stt.threads as i32, recognizer: None }
    }
}

impl Transcriber for Parakeet {
    fn name(&self) -> String {
        "Parakeet TDT 0.6B v3 (int8)".into()
    }

    fn start(&mut self) -> Result<(), String> {
        if self.recognizer.is_some() {
            return Ok(());
        }
        let file = |f: &str| Some(self.dir.join(f).display().to_string());
        if !PARAKEET_FILES.iter().all(|(f, size)| fs::metadata(self.dir.join(f)).is_ok_and(|m| m.len() == *size)) {
            return Err(format!(
                "modèle Parakeet absent ou incomplet dans {} : il se télécharge à l'ouverture \
                 de l'appli (≈ 640 Mo, une seule fois)",
                self.dir.display()
            ));
        }
        let mut c = OfflineRecognizerConfig::default();
        c.model_config.transducer = OfflineTransducerModelConfig {
            encoder: file("encoder.int8.onnx"),
            decoder: file("decoder.int8.onnx"),
            joiner: file("joiner.int8.onnx"),
        };
        c.model_config.tokens = file("tokens.txt");
        c.model_config.model_type = Some("nemo_transducer".into());
        c.model_config.num_threads = self.threads;
        c.model_config.provider = Some("cpu".into());
        c.decoding_method = Some("greedy_search".into());
        self.recognizer = Some(OfflineRecognizer::create(&c).ok_or("Parakeet ne se charge pas (sherpa-onnx)")?);
        Ok(())
    }

    fn transcribe(&mut self, pcm: &[u8]) -> Result<String, String> {
        if pcm.len() / 2 < MIN_SAMPLES {
            return Ok(String::new());
        }
        Ok(self.decode(pcm)?.map(|res| res.text.trim().to_string()).unwrap_or_default())
    }

    /// Un morceau par jeton : fin = début du suivant, dernier = durée de l'audio. Mis bout
    /// à bout, les morceaux redonnent le texte (`parakeet.transcribe_timed`).
    fn transcribe_timed(&mut self, pcm: &[u8]) -> Result<Vec<(f64, f64, String)>, String> {
        if pcm.len() / 2 < MIN_SAMPLES {
            return Ok(vec![]);
        }
        let Some(res) = self.decode(pcm)? else { return Ok(vec![]) };
        let duration = (pcm.len() / 2) as f64 / f64::from(RATE);
        let starts = res.timestamps.unwrap_or_default();
        if res.tokens.is_empty() || starts.len() != res.tokens.len() {
            let text = res.text.trim().to_string();
            return Ok(if text.is_empty() { vec![] } else { vec![(0.0, duration, text)] });
        }
        let mut pieces: Vec<String> = res.tokens.iter().map(|t| t.replace('▁', " ")).collect();
        pieces[0] = pieces[0].trim_start().to_string();
        let (mut out, mut last) = (vec![], 0.0);
        for (i, piece) in pieces.into_iter().enumerate() {
            let t0 = f64::from(starts[i]).max(last).min(duration);
            let t1 = if i + 1 == starts.len() { duration } else { f64::from(starts[i + 1]).max(t0).min(duration) };
            out.push((t0, t1, piece));
            last = t0;
        }
        Ok(out)
    }

    /// Libère le modèle (≈ 1 Go).
    fn stop(&mut self) {
        self.recognizer = None;
    }
}

impl Parakeet {
    fn decode(&self, pcm: &[u8]) -> Result<Option<sherpa_onnx::OfflineRecognizerResult>, String> {
        let r = self.recognizer.as_ref().ok_or("Parakeet n'est pas démarré")?;
        let stream = r.create_stream();
        stream.accept_waveform(RATE as i32, &samples(&pcm[..pcm.len() / 2 * 2]));
        r.decode(&stream);
        Ok(stream.get_result())
    }
}

/// Avertissements affichés dans la page (filet coupé, modèle absent…).
pub type Warn = std::sync::Arc<dyn Fn(String) + Send + Sync>;

/// Whisper de repli quand `stt.model` vaut « parakeet ».
pub const WHISPER_DEFAULT: &str = "small";
/// Contexte audio réduit en direct (≈ 9 s au lieu de 30 s) : ≈ 3 fois plus rapide.
pub const LIVE_AUDIO_CTX: i32 = 448;
/// Relecture de chaque phrase en direct, sur la carte graphique (contexte complet).
pub const REVIEW_MODEL: &str = "large-v3-turbo";

/// Moteur de la séance (`stt.start_engine`) :
/// - « parakeet » : Parakeet, avec le filet Whisper s'il est déjà téléchargé ; si Parakeet
///   ne démarre pas (en `auto`), Whisper à sa place ;
/// - un modèle Whisper (« small »…) : Whisper seul, téléchargé si besoin.
pub fn start_engine(cfg: &Config, warn: Warn) -> Result<Box<dyn Transcriber>, String> {
    let parakeet_wanted = cfg.stt.model == "parakeet" || cfg.stt.backend == "parakeet";
    if parakeet_wanted && cfg.stt.backend != "whisper_cpp" {
        // Avec une carte graphique (et large-v3-turbo déjà là) : chaque phrase relue.
        let review =
            matches!(gpu::choose(cfg), gpu::Choice::Gpu(_)) && whisper::find_model(cfg, REVIEW_MODEL).is_some();
        let net = if review {
            whisper::make(cfg, REVIEW_MODEL, 0, None)
        } else {
            whisper::make(cfg, WHISPER_DEFAULT, LIVE_AUDIO_CTX, None)
        };
        if let Err(e) = &net {
            warn(format!("Filet Whisper indisponible ({e}) : Parakeet seul."));
        }
        let mut engine = Parakeet::new(cfg);
        match engine.start() {
            Ok(()) => {
                let w = warn.clone();
                let mut g = guard::Guarded::new(Box::new(engine), net.ok(), &cfg.stt.language, Box::new(move |m| w(m)));
                if review {
                    g = g.with_review();
                }
                g.start()?;
                // Carte indisponible au démarrage : large-v3-turbo sur le processeur serait
                // trop lent pour chaque phrase. Retour au filet habituel, sans relecture.
                if g.reviewing() && !g.net_on_gpu() {
                    warn("Relecture des phrases coupée (carte graphique indisponible) : filet habituel.".into());
                    g.replace_net(whisper::make(cfg, WHISPER_DEFAULT, LIVE_AUDIO_CTX, None).ok())?;
                }
                if !cfg.stt.vocabulary.trim().is_empty() {
                    warn(VOCABULARY_IGNORED.into());
                }
                return Ok(Box::new(g));
            }
            Err(e) if cfg.stt.backend == "parakeet" => return Err(e),
            Err(e) => warn(format!(
                "Parakeet ne démarre pas ({e}) : transcription par Whisper {WHISPER_DEFAULT} \
                                    à la place."
            )),
        }
    }
    let model = if parakeet_wanted { WHISPER_DEFAULT } else { cfg.stt.model.as_str() };
    let mut w = whisper::make(cfg, model, LIVE_AUDIO_CTX, Some(&|m: String| warn(m)))?;
    w.start()?;
    if let Some(why) = w.fallback() {
        warn(format!("Whisper : {why}."));
    }
    Ok(Box::new(w))
}

// --- Silero (détection de la voix) ------------------------------------------------------

const SILERO_URL: &str = "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/silero_vad.onnx";
const SILERO_FILE: &str = "silero_vad.onnx";

/// Modèle Silero de sherpa-onnx (≈ 2 Mo), téléchargé au premier besoin. None : pas de
/// réseau ou réglage `vad.engine = energy` → détecteur par énergie.
pub fn silero_model(cfg: &Config) -> Result<Option<PathBuf>, String> {
    if cfg.vad.engine == "energy" {
        return Ok(None);
    }
    let path = models_dir(cfg).join(SILERO_FILE);
    if fs::metadata(&path).is_ok_and(|m| m.len() > 100_000) {
        return Ok(Some(path));
    }
    fetch(SILERO_URL, &path, None, &|_| {}).map_err(|e| format!("téléchargement de Silero : {e}"))?;
    Ok(Some(path))
}

// --- téléchargement des modèles -----------------------------------------------------------

/// Un seul téléchargement par fichier à la fois : la préparation en fond et une réunion
/// lancée pendant ce temps ne doivent pas écrire le même `.part`. Le second attend, puis
/// trouve le fichier.
fn file_lock(path: &Path) -> Arc<Mutex<()>> {
    static LOCKS: LazyLock<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>> = LazyLock::new(Default::default);
    LOCKS.lock().unwrap().entry(path.to_path_buf()).or_default().clone()
}

/// Télécharge `url` dans `path` (écrit en `.part`, renommé à la fin) ; `size` : taille
/// exacte attendue. Rien à faire si le fichier est déjà là. `progress` reçoit « 120/574 Mo ».
pub(crate) fn fetch(url: &str, path: &Path, size: Option<u64>, progress: &dyn Fn(String)) -> Result<(), String> {
    let lock = file_lock(path);
    let _one = lock.lock().unwrap_or_else(|e| e.into_inner());
    if fs::metadata(path).is_ok_and(|m| m.is_file() && size.is_none_or(|n| m.len() == n)) {
        return Ok(());
    }
    fs::create_dir_all(path.parent().unwrap_or(Path::new("."))).map_err(|e| e.to_string())?;
    let mut resp = download_agent().get(url).call().map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("réponse {}", resp.status()));
    }
    let total = size.or_else(|| resp.headers().get("content-length")?.to_str().ok()?.parse().ok());
    let mut part = path.as_os_str().to_owned();
    part.push(".part");
    let part = PathBuf::from(part);
    let result = (|| {
        let mut out = fs::File::create(&part).map_err(|e| e.to_string())?;
        let mut body = resp.body_mut().with_config().limit(5_000_000_000).reader();
        let (mut buf, mut done, mut said) = (vec![0u8; 1 << 20], 0u64, 0u64);
        loop {
            let n = body.read(&mut buf).map_err(|e| format!("téléchargement interrompu : {e}"))?;
            if n == 0 {
                break;
            }
            out.write_all(&buf[..n]).map_err(|e| e.to_string())?;
            done += n as u64;
            if done - said >= 50_000_000 {
                said = done;
                progress(match total {
                    Some(t) => format!("{}/{} Mo", done / 1_000_000, t / 1_000_000),
                    None => format!("{} Mo", done / 1_000_000),
                });
            }
        }
        out.sync_all().map_err(|e| e.to_string())?;
        if total.is_some_and(|t| t != done) {
            return Err("téléchargement incomplet".to_string());
        }
        fs::rename(&part, path).map_err(|e| e.to_string())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&part);
    }
    result
}

/// Place libre sur le disque de `dir` (None : inconnue).
#[cfg(unix)]
#[allow(clippy::unnecessary_cast)] // types de statvfs différents selon les systèmes
fn free_bytes(dir: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
    // SAFETY: chemin terminé par un zéro, structure remplie par statvfs.
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    (unsafe { libc::statvfs(c.as_ptr(), &mut s) } == 0).then(|| s.f_bavail as u64 * s.f_frsize as u64)
}

#[cfg(not(unix))]
fn free_bytes(_: &Path) -> Option<u64> {
    None
}

/// Télécharge les fichiers de Parakeet manquants ou de mauvaise taille (≈ 640 Mo la
/// première fois).
pub fn download_parakeet(cfg: &Config, progress: &dyn Fn(String)) -> Result<PathBuf, String> {
    let models = models_dir(cfg);
    let d = models.join(PARAKEET_DIR);
    if parakeet_installed(cfg) {
        return Ok(d);
    }
    fs::create_dir_all(&d).map_err(|e| e.to_string())?;
    if free_bytes(&d).is_some_and(|free| free < PARAKEET_FREE) {
        return Err(format!("moins de 1 Go libre dans {} : libère de la place pour Parakeet (≈ 640 Mo)", d.display()));
    }
    for (f, size) in PARAKEET_FILES {
        fetch(&format!("{PARAKEET_URL}{f}"), &d.join(f), Some(size), progress).map_err(|e| {
            format!(
                "téléchargement de Parakeet impossible ({e}). Sans accès à Hugging Face, extrais \
                 {PARAKEET_ARCHIVE} dans {}",
                models.display()
            )
        })?;
    }
    Ok(d)
}

/// Ce que la transcription en direct demande, selon les réglages : (nom, taille affichée).
fn needed(cfg: &Config) -> Vec<(String, &'static str)> {
    let mut out = vec![];
    // Comme `start_engine` : Whisper small à la place de Parakeet, ou en filet.
    let wanted = cfg.stt.model == "parakeet" || cfg.stt.backend == "parakeet";
    if wanted && cfg.stt.backend != "whisper_cpp" && !parakeet_installed(cfg) {
        out.push(("Parakeet".to_string(), "≈ 640 Mo"));
    }
    let whisper = if wanted { WHISPER_DEFAULT } else { cfg.stt.model.as_str() };
    if whisper::find_model(cfg, whisper).is_none() {
        out.push((format!("Whisper {whisper}"), if whisper == WHISPER_DEFAULT { "≈ 190 Mo" } else { "" }));
    }
    if cfg.vad.engine != "energy" && !fs::metadata(models_dir(cfg).join(SILERO_FILE)).is_ok_and(|m| m.len() > 100_000) {
        out.push(("Silero".to_string(), "≈ 2 Mo"));
    }
    out
}

/// Modèles manquants, en clair (« Parakeet (≈ 640 Mo), Whisper small (≈ 190 Mo) ») ; vide
/// si tout est là.
pub fn missing_models(cfg: &Config) -> String {
    needed(cfg)
        .into_iter()
        .map(|(name, size)| if size.is_empty() { name } else { format!("{name} ({size})") })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Télécharge ce qui manque à la transcription en direct, le plus petit d'abord : Silero,
/// le Whisper du filet (ou le Whisper choisi), puis Parakeet. Fait à l'ouverture de
/// l'appli, en fond : une réunion ne doit pas attendre un téléchargement. Lancée
/// entre-temps, elle passe par Whisper le temps que Parakeet arrive.
pub fn prepare(cfg: &Config, progress: &dyn Fn(String)) -> Result<(), String> {
    for (name, _) in needed(cfg).into_iter().rev() {
        match name.as_str() {
            "Silero" => silero_model(cfg).map(|_| ())?,
            "Parakeet" => download_parakeet(cfg, &|p| progress(format!("Parakeet : {p}"))).map(|_| ())?,
            _ => {
                let model = name.trim_start_matches("Whisper ");
                whisper::download(cfg, model, &|p| progress(format!("{name} : {p}"))).map(|_| ())?
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_models_follow_settings() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = Config { data_dir: dir.path().join("data"), ..Config::default() };
        cfg.stt.model = "parakeet".into();
        cfg.stt.backend = "auto".into();
        assert_eq!(missing_models(&cfg), "Parakeet (≈ 640 Mo), Whisper small (≈ 190 Mo), Silero (≈ 2 Mo)");
        cfg.stt.backend = "whisper_cpp".into();
        cfg.vad.engine = "energy".into();
        assert_eq!(missing_models(&cfg), "Whisper small (≈ 190 Mo)");
        cfg.stt.backend = "auto".into();
        cfg.stt.model = "medium".into();
        assert_eq!(missing_models(&cfg), "Whisper medium");
        fs::create_dir_all(models_dir(&cfg)).unwrap();
        fs::write(models_dir(&cfg).join(whisper::ggml_file("medium")), b"x").unwrap();
        assert_eq!(missing_models(&cfg), "");
    }

    /// Réseau : l'adresse épinglée de Parakeet répond, à la taille attendue (le plus petit
    /// fichier). `cargo test -p mc-core parakeet_url -- --ignored`
    #[test]
    #[ignore]
    fn parakeet_url() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tokens.txt");
        fetch(&format!("{PARAKEET_URL}tokens.txt"), &path, Some(93_939), &|_| {}).unwrap();
        assert_eq!(fs::metadata(&path).unwrap().len(), 93_939);
        assert!(fetch(&format!("{PARAKEET_URL}tokens.txt"), &dir.path().join("x"), Some(1), &|_| {}).is_err());
        assert!(!dir.path().join("x.part").exists());
    }

    /// Réseau, ≈ 830 Mo : installation neuve, tout se télécharge et Parakeet se charge.
    /// `cargo test -p mc-core prepare_from_scratch -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn prepare_from_scratch() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Config { data_dir: dir.path().join("data"), ..Config::default() };
        assert_eq!(missing_models(&cfg), "Parakeet (≈ 640 Mo), Whisper small (≈ 190 Mo), Silero (≈ 2 Mo)");
        prepare(&cfg, &|p| eprintln!("{p}")).unwrap();
        assert_eq!(missing_models(&cfg), "");
        Parakeet::new(&cfg).start().unwrap();
    }
}
