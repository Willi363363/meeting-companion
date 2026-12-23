//! Whisper par whisper.cpp, dans un processus à part (`mc-whisper`, voir
//! `rust/whisper-worker`), modèles ggml de whisper.cpp.
//!
//! - En direct (filet de Parakeet, ou moteur principal) : contexte audio réduit (448 ≈ 9 s
//!   au lieu de 30 s), ≈ 3 fois plus rapide.
//! - Retranscription haute qualité : `large-v3-turbo`, contexte complet (blocs de 25 s).

use std::io::Write;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

use super::Transcriber;
use crate::config::Config;
use crate::llm::http::which;

const URL: &str = "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-{}.bin";

/// Nom simple → fichier quantifié (moins de mémoire, plus rapide, qualité quasi égale).
pub fn ggml_name(name: &str) -> &str {
    match name {
        "tiny" => "tiny-q5_1",
        "base" => "base-q5_1",
        "small" => "small-q5_1",
        "medium" => "medium-q5_0",
        "large-v3" => "large-v3-q5_0",
        "large-v3-turbo" | "turbo" => "large-v3-turbo-q5_0",
        other => other,
    }
}

pub fn ggml_file(name: &str) -> String {
    format!("ggml-{}.bin", ggml_name(name))
}

/// Modèle déjà sur le disque.
pub fn find_model(cfg: &Config, name: &str) -> Option<PathBuf> {
    Some(super::models_dir(cfg).join(ggml_file(name))).filter(|p| p.is_file())
}

/// Télécharge un modèle (`.part` puis renommé) ; `progress` reçoit « 120/574 Mo ».
pub fn download(cfg: &Config, name: &str, progress: &dyn Fn(String)) -> Result<PathBuf, String> {
    let path = super::models_dir(cfg).join(ggml_file(name));
    let url = URL.replace("{}", ggml_name(name));
    super::fetch(&url, &path, None, progress).map_err(|e| format!("téléchargement de Whisper {name} : {e}"))?;
    Ok(path)
}

/// Mots donnés à Whisper comme « texte précédent » : il les écrit alors correctement.
pub fn vocabulary_prompt(vocabulary: &str) -> Option<String> {
    let words: Vec<&str> = vocabulary.split(',').map(str::trim).filter(|w| !w.is_empty()).collect();
    (!words.is_empty()).then(|| format!("Vocabulaire : {}.", words.join(", ")))
}

/// Programme `mc-whisper` : variable `MC_WHISPER_BIN`, à côté de l'appli (installée, ou
/// `target/<profil>/` en développement et pour les tests), sinon dans le PATH.
pub fn worker_path() -> Result<PathBuf, String> {
    if let Some(p) = std::env::var_os("MC_WHISPER_BIN").map(PathBuf::from).filter(|p| p.is_file()) {
        return Ok(p);
    }
    let name = format!("mc-whisper{}", std::env::consts::EXE_SUFFIX);
    if let Ok(exe) = std::env::current_exe() {
        for dir in exe.ancestors().skip(1).take(2) {
            if dir.join(&name).is_file() {
                return Ok(dir.join(&name));
            }
        }
    }
    which("mc-whisper").ok_or_else(|| "programme mc-whisper introuvable (il est livré avec l'appli)".into())
}

/// Délai maximal d'une phrase hors filet (le filet a le sien, bien plus court).
const DEFAULT_LIMIT: Duration = Duration::from_secs(120);

/// Processus `mc-whisper` en cours ; un autre fil peut l'arrêter net (annulation).
#[derive(Clone, Default)]
pub struct Killer(Arc<Mutex<Option<Child>>>);

impl Killer {
    pub fn kill(&self) {
        if let Some(mut c) = self.0.lock().unwrap().take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

struct Worker {
    stdin: ChildStdin,
    lines: Receiver<String>,
}

pub struct Whisper {
    model: String,
    path: PathBuf,
    language: String,
    threads: i32,
    /// 0 : contexte complet.
    audio_ctx: i32,
    prompt: Option<String>,
    /// Carte graphique ou processeur, choisi à la création ; repasse au processeur si la
    /// carte ne démarre pas (`fallback` dit pourquoi).
    device: super::gpu::Choice,
    fallback: Option<String>,
    worker: Option<Worker>,
    killer: Killer,
}

impl Whisper {
    /// `audio_ctx` : 448 en direct, 0 pour des blocs de 25 s.
    pub fn new(cfg: &Config, model: &str, path: &Path, audio_ctx: i32) -> Whisper {
        Whisper {
            model: model.into(),
            path: path.into(),
            language: cfg.stt.language.clone(),
            threads: cfg.stt.threads as i32,
            audio_ctx,
            prompt: vocabulary_prompt(&cfg.stt.vocabulary),
            device: super::gpu::choose(cfg),
            fallback: None,
            worker: None,
            killer: Killer::default(),
        }
    }

    /// Sur la carte graphique ?
    pub fn on_gpu(&self) -> bool {
        matches!(self.device, super::gpu::Choice::Gpu(_))
    }

    /// Pourquoi la carte graphique choisie n'a pas servi (elle n'a pas démarré).
    pub fn fallback(&self) -> Option<&str> {
        self.fallback.as_deref()
    }

    pub fn killer(&self) -> Killer {
        self.killer.clone()
    }

    /// Envoie une phrase, attend la réponse au plus `limit` ; au-delà, le processus est
    /// arrêté (il faudra le redémarrer).
    fn request(&mut self, op: &str, pcm: &[u8], limit: Duration) -> Result<Value, String> {
        let w = self.worker.as_mut().ok_or("Whisper n'est pas démarré")?;
        let pcm = &pcm[..pcm.len() / 2 * 2];
        let header = json!({"op": op, "samples": pcm.len() / 2}).to_string() + "\n";
        let sent =
            w.stdin.write_all(header.as_bytes()).and_then(|()| w.stdin.write_all(pcm)).and_then(|()| w.stdin.flush());
        if sent.is_err() {
            self.worker = None;
            return Err("Whisper s'est arrêté".into());
        }
        match w.lines.recv_timeout(limit) {
            Ok(line) => {
                let v: Value = serde_json::from_str(&line).map_err(|_| "réponse illisible de Whisper".to_string())?;
                match v["error"].as_str() {
                    Some(e) => Err(e.to_string()),
                    None => Ok(v),
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                self.stop();
                Err(format!("pas de réponse en {:.0} s", limit.as_secs_f64()))
            }
            Err(RecvTimeoutError::Disconnected) => {
                self.stop();
                Err("Whisper s'est arrêté".into())
            }
        }
    }

    /// Texte d'une phrase, en `limit` au plus.
    pub fn text_within(&mut self, pcm: &[u8], limit: Duration) -> Result<String, String> {
        if pcm.len() < 1600 * 2 {
            return Ok(String::new());
        }
        Ok(self.request("text", pcm, limit)?["text"].as_str().unwrap_or("").trim().to_string())
    }

    /// Morceaux datés d'une phrase, en `limit` au plus.
    pub fn timed_within(&mut self, pcm: &[u8], limit: Duration) -> Result<Vec<(f64, f64, String)>, String> {
        if pcm.len() < 1600 * 2 {
            return Ok(vec![]);
        }
        let v = self.request("timed", pcm, limit)?;
        Ok(v["parts"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|p| Some((p[0].as_f64()?, p[1].as_f64()?, p[2].as_str()?.to_string())))
            .collect())
    }
}

impl Transcriber for Whisper {
    fn name(&self) -> String {
        match &self.device {
            super::gpu::Choice::Gpu(g) => format!("Whisper {} (carte graphique {})", self.model, g.name),
            super::gpu::Choice::Cpu(_) => format!("Whisper {} (processeur)", self.model),
        }
    }

    /// Démarre sur la carte graphique choisie ; si elle échoue (pilote, mémoire), repasse
    /// au processeur : une réunion ne doit jamais échouer à cause de la carte.
    fn start(&mut self) -> Result<(), String> {
        if self.worker.is_some() {
            return Ok(());
        }
        if let super::gpu::Choice::Gpu(g) = self.device.clone() {
            let Some(exe) = super::gpu::worker_path() else {
                self.device =
                    super::gpu::Choice::Cpu("Processeur : la version carte graphique n'est pas installée".into());
                return self.start();
            };
            match self.launch(&exe, &["--gpu".into(), g.index.to_string()]) {
                Ok(()) => return Ok(()),
                Err(e) => {
                    let why = format!("la carte graphique {} n'a pas démarré ({e}) : processeur à la place", g.name);
                    self.fallback = Some(why.clone());
                    self.device = super::gpu::Choice::Cpu(why);
                }
            }
        }
        self.launch(&worker_path()?, &[])
    }

    fn transcribe(&mut self, pcm: &[u8]) -> Result<String, String> {
        self.text_within(pcm, DEFAULT_LIMIT)
    }

    fn transcribe_timed(&mut self, pcm: &[u8]) -> Result<Vec<(f64, f64, String)>, String> {
        self.timed_within(pcm, DEFAULT_LIMIT)
    }

    fn stop(&mut self) {
        self.worker = None; // entrée fermée : le processus finit
        self.killer.kill();
    }
}

impl Whisper {
    /// Lance `exe` (mc-whisper ou mc-whisper-gpu) et attend que le modèle soit chargé.
    fn launch(&mut self, exe: &Path, extra: &[String]) -> Result<(), String> {
        let mut cmd = Command::new(exe);
        cmd.args(extra);
        cmd.arg("--model").arg(&self.path);
        cmd.args([
            "--language",
            &self.language,
            "--threads",
            &self.threads.to_string(),
            "--audio-ctx",
            &self.audio_ctx.to_string(),
        ]);
        if let Some(p) = &self.prompt {
            cmd.args(["--prompt", p]);
        }
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("Whisper ne démarre pas : {e}"))?;
        // Messages de whisper.cpp, lus en continu (sinon il se bloque) : seule une mémoire
        // pleine au chargement sert, pour dire pourquoi la carte n'a pas démarré.
        let full = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        if let Some(err) = child.stderr.take() {
            let full = full.clone();
            std::thread::spawn(move || {
                for line in BufReader::new(err).lines().map_while(Result::ok) {
                    if line.contains("OutOfDeviceMemory") || line.contains("out of memory") {
                        full.store(true, std::sync::atomic::Ordering::Relaxed);
                    }
                }
            });
        }
        let stdin = child.stdin.take().expect("entrée de mc-whisper");
        let stdout = child.stdout.take().expect("sortie de mc-whisper");
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    return;
                }
            }
        });
        *self.killer.0.lock().unwrap() = Some(child);
        // Chargement du modèle : ≈ 0,2 s pour small, quelques secondes pour turbo.
        let ready = rx.recv_timeout(Duration::from_secs(120));
        let ok = ready.as_ref().ok().and_then(|l| serde_json::from_str::<Value>(l).ok());
        match ok {
            Some(v) if v["ready"] == true => {
                self.worker = Some(Worker { stdin, lines: rx });
                Ok(())
            }
            other => {
                self.killer.kill();
                std::thread::sleep(Duration::from_millis(100)); // derniers messages
                let why = match other.and_then(|v| v["error"].as_str().map(String::from)) {
                    _ if full.load(std::sync::atomic::Ordering::Relaxed) => {
                        "mémoire pleine, une autre application l'occupe".to_string()
                    }
                    Some(e) => e,
                    None => "pas de réponse".into(),
                };
                Err(format!("Whisper {} ne se charge pas : {why}", self.model))
            }
        }
    }
}

impl Drop for Whisper {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Moteur Whisper d'un modèle donné : déjà sur le disque, ou téléchargé si `download`.
pub fn make(
    cfg: &Config,
    model: &str,
    audio_ctx: i32,
    download_if_missing: Option<&dyn Fn(String)>,
) -> Result<Whisper, String> {
    let path = match (find_model(cfg, model), download_if_missing) {
        (Some(p), _) => p,
        (None, Some(progress)) => {
            progress(format!("Téléchargement de Whisper {model} (une seule fois)…"));
            download(cfg, model, progress)?
        }
        (None, None) => return Err(format!("modèle Whisper {model} pas téléchargé")),
    };
    Ok(Whisper::new(cfg, model, &path, audio_ctx))
}
