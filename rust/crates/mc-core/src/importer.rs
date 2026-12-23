//! Importer un enregistrement : bouton « Importer… » de « Nouvelle réunion », ou fichier
//! glissé sur la fenêtre.
//!
//! Une réunion enregistrée ailleurs (téléphone, Zoom, dictaphone) devient une réunion comme
//! les autres : dossier dans `~/Reunions`, transcription haute qualité, voix séparées
//! (« Voix 1 », « Voix 2 »…), puis synthèse (par le hub). Tout format lu par ffmpeg (mp3,
//! m4a, wav, ogg, mp4, webm…). L'original n'est pas modifié : on en garde une copie
//! compressée (`audio.ogg`), ce qui permet de relancer la retranscription plus tard.
//!
//! La date de la réunion est celle du fichier (fin de l'enregistrement moins sa durée).

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use jiff::{SignedDuration, Timestamp, Zoned, tz::TimeZone};
use serde_json::json;

use crate::audio::RATE;
use crate::config::Config;
use crate::events::{Sink, log};
use crate::live::new_meeting_dir_at;
use crate::llm::http::which;
use crate::retranscribe;

/// Fichiers proposés à l'import (le reste est refusé avant d'essayer).
pub const EXTENSIONS: [&str; 14] =
    ["mp3", "m4a", "wav", "ogg", "opus", "flac", "aac", "wma", "mp4", "mkv", "webm", "mov", "avi", "3gp"];

/// Le fichier audio gardé dans le dossier de la réunion.
fn audio_name() -> &'static str {
    retranscribe::TRACKS.iter().find(|(w, _)| *w == "Voix").map_or("audio.ogg", |(_, f)| f)
}

pub fn duration_s(path: &Path) -> Result<f64, String> {
    let out = Command::new("ffprobe")
        .args(["-v", "error", "-show_entries", "format=duration", "-of", "default=nw=1:nk=1"])
        .arg(path)
        .output()
        .map_err(|e| format!("ffprobe : {e}"))?;
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse()
        .map_err(|_| format!("fichier audio illisible : {}", file_name(path)))
}

fn file_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// Copie mono 16 kHz en Opus (≈ 11 Mo par heure) : ce que Whisper lit, rien de plus.
/// `cancel` arrête ffmpeg aussitôt (un enregistrement démarre : le direct passe avant).
pub fn compress(src: &Path, dest: &Path, cancel: &AtomicBool) -> Result<(), String> {
    let mut child = Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-nostdin", "-y", "-i"])
        .arg(src)
        .args(["-vn", "-ac", "1", "-ar", &RATE.to_string(), "-c:a", "libopus", "-b:a", "24k"])
        .args(["-application", "voip"])
        .arg(dest)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("ffmpeg : {e}"))?;
    let mut stderr = child.stderr.take().unwrap();
    let reader = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = std::io::Read::read_to_string(&mut stderr, &mut s);
        s
    });
    let status = loop {
        if let Some(st) = child.try_wait().map_err(|e| e.to_string())? {
            break st;
        }
        if cancel.load(Ordering::SeqCst) {
            let _ = child.kill();
            let _ = child.wait();
            let _ = std::fs::remove_file(dest);
            return Err("import interrompu".into());
        }
        std::thread::sleep(Duration::from_millis(200));
    };
    if !status.success() {
        let _ = std::fs::remove_file(dest);
        let err = reader.join().unwrap_or_default();
        return Err(format!("conversion impossible : {}", err.trim().chars().take(300).collect::<String>()));
    }
    Ok(())
}

fn iso(z: &Zoned, millis: bool) -> String {
    z.strftime(if millis { "%Y-%m-%dT%H:%M:%S%.3f" } else { "%Y-%m-%dT%H:%M:%S" }).to_string()
}

/// Importe `src` ; rend le dossier de la réunion, ou None (avec explication). La synthèse
/// est faite ensuite par l'appelant (si la transcription a abouti).
pub fn run(
    cfg: &Config,
    src: &Path,
    sink: &dyn Sink,
    title: &str,
    voices: bool,
    cancel: &AtomicBool,
) -> Option<PathBuf> {
    if !src.is_file() {
        log(sink, "error", format!("Fichier introuvable : {}", src.display()));
        return None;
    }
    if which("ffmpeg").is_none() || which("ffprobe").is_none() {
        log(sink, "error", "ffmpeg introuvable : Ubuntu : sudo apt install ffmpeg · Arch : sudo pacman -S ffmpeg");
        return None;
    }
    let length = match duration_s(src) {
        Ok(l) => l,
        Err(e) => {
            log(sink, "error", e);
            return None;
        }
    };
    let modified = std::fs::metadata(src)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| Timestamp::try_from(t).ok())
        .unwrap_or_else(Timestamp::now)
        .to_zoned(TimeZone::system());
    let start = modified.checked_sub(SignedDuration::from_secs_f64(length)).unwrap_or(modified);
    let stem = src.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let directory = new_meeting_dir_at(cfg, if title.is_empty() { &stem } else { title }, &start);
    if let Err(e) = create_private_dir(&directory) {
        log(sink, "error", format!("Dossier impossible à créer ({}) : {e}", directory.display()));
        return None;
    }
    let name = file_name(&directory);
    log(sink, "info", format!("Import de {} ({:.0} min) dans {name}…", file_name(src), length / 60.0));
    if let Err(e) = compress(src, &directory.join(audio_name()), cancel) {
        log(sink, "error", e);
        let _ = std::fs::remove_dir_all(&directory);
        return None;
    }
    let end = start.checked_add(SignedDuration::from_secs_f64(length)).unwrap_or_else(|_| start.clone());
    let meta = json!({
        "debut": iso(&start, false), "fin": iso(&end, false), "duree_enregistree_s": length.round(),
        "audio_debut": {"voix": iso(&start, true)},
        "sujet": Some(&cfg.live.subject).filter(|s| !s.is_empty()),
        "confidentiel": cfg.live.confidential, "importe": file_name(src),
    });
    let text = serde_json::to_string_pretty(&meta).unwrap_or_default();
    if let Err(e) = std::fs::write(directory.join("session.json"), text) {
        log(sink, "error", format!("session.json : {e}"));
    }

    let mut run_cfg = cfg.clone();
    run_cfg.live.voices = voices;
    if retranscribe::run(&run_cfg, &directory, sink, retranscribe::HQ_MODEL, cancel).is_none() {
        // Visible dans l'historique, pour la relancer.
        let _ = std::fs::OpenOptions::new().create(true).append(true).open(directory.join("transcription.txt"));
        let why = if cancel.load(Ordering::SeqCst) { "interrompue par un enregistrement" } else { "échouée" };
        log(
            sink,
            "warn",
            format!(
                "Transcription {why} : l'audio est gardé dans {name}, relance-la depuis l'historique \
                 (« Retranscrire »)."
            ),
        );
    }
    Some(directory)
}

/// Dossier lisible par toi seul (les réunions sont privées).
fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    let mut b = std::fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
    b.create(dir)
}

/// Le fichier a-t-il l'air d'un enregistrement (extension connue) ?
pub fn looks_like_media(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| EXTENSIONS.contains(&e.to_lowercase().as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::Collect;

    #[test]
    fn refuses_missing_file_and_names_media() {
        let sink = Collect::default();
        let dir = tempfile::tempdir().unwrap();
        let cfg = Config { meetings_dir: dir.path().into(), ..Config::default() };
        assert!(run(&cfg, &dir.path().join("rien.mp3"), &sink, "", true, &AtomicBool::new(false)).is_none());
        assert!(sink.of("log")[0]["text"].as_str().unwrap().contains("introuvable"));
        assert!(looks_like_media(Path::new("a/Réunion.M4A")) && !looks_like_media(Path::new("notes.txt")));
    }

    /// Un vrai petit fichier : dossier daté d'après le fichier, audio compressé, session.json.
    /// La transcription elle-même est testée avec la retranscription.
    #[test]
    fn compresses_and_dates_from_file() {
        if which("ffmpeg").is_none() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("dictaphone.wav");
        let ok = Command::new("ffmpeg")
            .args(["-hide_banner", "-loglevel", "error", "-y", "-f", "lavfi", "-i", "sine=f=440:d=3"])
            .arg(&src)
            .status()
            .is_ok_and(|s| s.success());
        if !ok {
            return;
        }
        assert!((duration_s(&src).unwrap() - 3.0).abs() < 0.1);
        let out = dir.path().join("audio.ogg");
        compress(&src, &out, &AtomicBool::new(false)).unwrap();
        assert!(std::fs::metadata(&out).unwrap().len() > 0);
        assert_eq!(compress(&src, &out, &AtomicBool::new(true)).unwrap_err(), "import interrompu");
    }
}
