//! Capture du son (PCM 16 bits mono 16 kHz) et sauvegarde en Opus, par des outils
//! éprouvés (parec, ffmpeg) en processus externes.
//!
//! - `parec` (pulseaudio-utils / libpulse) : minuscule, le serveur son fait le
//!   rééchantillonnage ; choisi par défaut ;
//! - `ffmpeg -f pulse` : repli si parec est absent.
//!
//! Tampon réglé à 60 ms : sans ça, parec peut accumuler jusqu'à 2 s avant de livrer.

use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{Arc, Mutex};

use super::{FRAME_BYTES, RATE};
use crate::llm::http::which;

const LATENCY_MS: u32 = 60;

/// Résout « auto » vers l'outil disponible ; erreur claire si aucun.
pub fn capture_tool(choice: &str) -> Result<String, String> {
    if choice != "auto" {
        return which(choice).map(|_| choice.to_string()).ok_or_else(|| format!("{choice} introuvable"));
    }
    ["parec", "ffmpeg"].into_iter().find(|t| which(t).is_some()).map(String::from).ok_or_else(|| {
        "ni parec ni ffmpeg : installe pulseaudio-utils + ffmpeg (Ubuntu) ou libpulse + ffmpeg (Arch)".into()
    })
}

pub fn capture_cmd(tool: &str, source: &str) -> Vec<String> {
    if tool == "parec" {
        return vec![
            "parec".into(),
            "--client-name=meeting-companion".into(),
            format!("--device={source}"),
            "--format=s16le".into(),
            format!("--rate={RATE}"),
            "--channels=1".into(),
            format!("--latency-msec={LATENCY_MS}"),
            "--raw".into(),
        ];
    }
    let fragment = RATE * 2 * LATENCY_MS / 1000;
    [
        "ffmpeg",
        "-hide_banner",
        "-loglevel",
        "error",
        "-nostdin",
        "-f",
        "pulse",
        "-sample_rate",
        &RATE.to_string(),
        "-channels",
        "1",
        "-fragment_size",
        &fragment.to_string(),
        "-name",
        "meeting-companion",
        "-i",
        source,
        "-ac",
        "1",
        "-ar",
        &RATE.to_string(),
        "-f",
        "s16le",
        "-",
    ]
    .map(String::from)
    .to_vec()
}

fn log_file(log: Option<&Path>) -> Stdio {
    log.and_then(|p| File::create(p).ok()).map(Stdio::from).unwrap_or_else(Stdio::null)
}

/// Programme lancé ; un autre fil peut l'arrêter (la lecture en cours se termine alors).
#[derive(Clone)]
pub struct Stopper(Arc<Mutex<Option<Child>>>);

impl Stopper {
    pub fn stop(&self) {
        if let Some(mut c) = self.0.lock().unwrap().take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }

    /// Le programme est terminé (ou arrêté par `stop`).
    fn finished(&self) -> bool {
        self.0.lock().unwrap().as_mut().is_none_or(|c| matches!(c.try_wait(), Ok(Some(_))))
    }
}

/// Flux de trames de 30 ms depuis une source PulseAudio/PipeWire.
pub struct Capture {
    out: ChildStdout,
    pub stopper: Stopper,
}

impl Capture {
    pub fn start(tool: &str, source: &str, log: Option<&Path>) -> Result<Capture, String> {
        let cmd = capture_cmd(tool, source);
        let mut child = Command::new(&cmd[0])
            .args(&cmd[1..])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(log_file(log))
            .spawn()
            .map_err(|e| format!("{tool} ne démarre pas : {e}"))?;
        let out = child.stdout.take().expect("sortie du programme de capture");
        Ok(Capture { out, stopper: Stopper(Arc::new(Mutex::new(Some(child)))) })
    }

    /// Prochaine trame (None : capture terminée ou arrêtée).
    pub fn frame(&mut self) -> Option<Vec<u8>> {
        let mut buf = vec![0; FRAME_BYTES];
        self.out.read_exact(&mut buf).ok()?;
        Some(buf)
    }

    pub fn stop(&self) {
        self.stopper.stop();
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Écrit le PCM reçu dans un fichier Ogg/Opus mono 24 kb/s (≈ 11 Mo/heure).
///
/// Ogg est découpé en pages indépendantes : si le programme plante, tout ce qui a été
/// écrit reste lisible. Si ffmpeg meurt, on arrête simplement de sauvegarder.
pub struct OpusWriter {
    pub path: PathBuf,
    /// ffmpeg (arrêtable depuis un autre fil : écriture bloquée sur un ffmpeg figé) et son entrée.
    proc: Option<(Stopper, ChildStdin)>,
    on_error: Box<dyn Fn(String) + Send>,
}

impl OpusWriter {
    pub fn start(path: &Path, log: Option<&Path>, on_error: Box<dyn Fn(String) + Send>) -> OpusWriter {
        let child = Command::new("ffmpeg")
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-nostdin",
                "-y",
                "-f",
                "s16le",
                "-ar",
                &RATE.to_string(),
                "-ac",
                "1",
                "-i",
                "-",
                "-c:a",
                "libopus",
                "-b:a",
                "24k",
                "-application",
                "voip",
                "-page_duration",
                "1000000",
            ])
            .arg(path)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(log_file(log))
            .spawn();
        let proc = child.ok().map(|mut c| {
            let stdin = c.stdin.take().expect("entrée de ffmpeg");
            (Stopper(Arc::new(Mutex::new(Some(c)))), stdin)
        });
        if proc.is_none() {
            on_error(format!("la sauvegarde de {} n'a pas démarré (ffmpeg)", path.display()));
        }
        OpusWriter { path: path.to_path_buf(), proc, on_error }
    }

    pub fn write(&mut self, pcm: &[u8]) {
        if let Some((_, stdin)) = &mut self.proc
            && stdin.write_all(pcm).is_err()
        {
            self.proc = None;
            let name = self.path.file_name().unwrap_or_default().to_string_lossy();
            (self.on_error)(format!("la sauvegarde de {name} s'est arrêtée (ffmpeg)"));
        }
    }

    /// Pour arrêter ffmpeg depuis un autre fil : une écriture bloquée (ffmpeg figé, tube
    /// plein) échoue alors, et le fil qui écrit reprend la main.
    pub fn stopper(&self) -> Option<Stopper> {
        self.proc.as_ref().map(|(s, _)| s.clone())
    }

    /// Fin de flux : ffmpeg finalise le fichier.
    pub fn close(&mut self) {
        if let Some((child, stdin)) = self.proc.take() {
            drop(stdin);
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while std::time::Instant::now() < deadline {
                if child.finished() {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            child.stop();
        }
    }
}

impl Drop for OpusWriter {
    fn drop(&mut self) {
        self.close();
    }
}

/// N'importe quel fichier audio → PCM 16 bits mono 16 kHz (via ffmpeg).
pub fn decode(path: &Path) -> Result<Vec<u8>, String> {
    let out = Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-nostdin", "-i"])
        .arg(path)
        .args(["-ac", "1", "-ar", &RATE.to_string(), "-f", "s16le", "-"])
        .output()
        .map_err(|e| format!("ffmpeg : {e}"))?;
    if !out.status.success() {
        return Err(format!("{} illisible : {}", path.display(), String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(out.stdout)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands() {
        let c = capture_cmd("parec", "alsa_output.x.monitor");
        assert!(c.contains(&"--device=alsa_output.x.monitor".to_string()) && c.contains(&"--rate=16000".to_string()));
        let f = capture_cmd("ffmpeg", "mic");
        assert_eq!(f[f.iter().position(|a| a == "-fragment_size").unwrap() + 1], "1920");
    }

    /// ffmpeg arrêté depuis un autre fil : l'écriture échoue (au lieu de rester bloquée),
    /// le fil qui écrit le signale et la fermeture rend la main aussitôt.
    #[test]
    fn writer_stopped_from_another_thread() {
        if which("ffmpeg").is_none() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let errors = Arc::new(Mutex::new(vec![]));
        let e = errors.clone();
        let mut w = OpusWriter::start(&dir.path().join("a.ogg"), None, Box::new(move |m| e.lock().unwrap().push(m)));
        w.write(&[0u8; FRAME_BYTES]);
        w.stopper().unwrap().stop();
        for _ in 0..200 {
            w.write(&[0u8; FRAME_BYTES]); // tube fermé : erreur à la première écriture qui le voit
        }
        let t = std::time::Instant::now();
        w.close();
        assert!(t.elapsed() < std::time::Duration::from_secs(1));
        assert_eq!(errors.lock().unwrap().len(), 1, "{:?}", errors.lock().unwrap());
    }
}
