//! Outils partagés : ffmpeg / ffprobe, annulation, métadonnées d'un
//! enregistrement.
//!
//! Chaque commande longue peut être annulée (bouton « Annuler » de la fenêtre) : on passe
//! un drapeau qui, une fois posé, arrête le processus en cours et rend l'erreur [`CANCELLED`].

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::Value;

use crate::llm::http::which;

/// Message d'avancement pour la page (`cam_log`) ou le terminal.
pub type Say<'a> = &'a dyn Fn(&str);

/// Erreur rendue quand l'utilisateur a annulé l'opération en cours.
pub const CANCELLED: &str = "Annulé.";

/// Arguments de commande (`Vec<String>`) à partir de valeurs affichables.
#[macro_export]
macro_rules! args {
    ($($a:expr),* $(,)?) => { Vec::<String>::from([$($a.to_string()),*]) };
}

pub fn need(cmd: &str, hint: &str) -> Result<PathBuf, String> {
    which(cmd).ok_or_else(|| {
        format!("« {cmd} » introuvable. {}", if hint.is_empty() { "Lance scripts/install.sh." } else { hint })
            .trim()
            .to_string()
    })
}

pub fn check(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::SeqCst) { Err(CANCELLED.into()) } else { Ok(()) }
}

/// Lance `cmd` jusqu'au bout ; erreur avec la fin de sa sortie d'erreur s'il échoue.
/// `nice` : priorité basse (la machine, et la visio, restent fluides).
pub fn run(cmd: &[String], cancel: &AtomicBool, nice: i32) -> Result<(), String> {
    check(cancel)?;
    let mut full: Vec<String> = vec![];
    if nice != 0 && which("nice").is_some() {
        full.extend(args!["nice", "-n", nice]);
    }
    full.extend(cmd.iter().cloned());
    let mut child = Command::new(&full[0])
        .args(&full[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{} : {e}", full[0]))?;
    let mut stderr = child.stderr.take().unwrap();
    let reader = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = stderr.read_to_string(&mut s);
        s
    });
    let status = loop {
        if let Some(st) = child.try_wait().map_err(|e| e.to_string())? {
            break st;
        }
        if cancel.load(Ordering::SeqCst) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(CANCELLED.into());
        }
        std::thread::sleep(Duration::from_millis(200));
    };
    let err = reader.join().unwrap_or_default();
    if !status.success() {
        let lines: Vec<&str> = err.trim().lines().collect();
        let tail = lines[lines.len().saturating_sub(3)..].join(" / ");
        let name = Path::new(&cmd[0]).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let why = if tail.is_empty() { format!("code {}", status.code().unwrap_or(-1)) } else { tail };
        return Err(format!("{name} a échoué : {why}"));
    }
    Ok(())
}

pub fn ffmpeg(args: &[String], cancel: &AtomicBool, nice: i32) -> Result<(), String> {
    let mut cmd = vec![need("ffmpeg", "")?.display().to_string()];
    cmd.extend(args!["-hide_banner", "-loglevel", "error", "-nostdin", "-y"]);
    cmd.extend(args.iter().cloned());
    run(&cmd, cancel, nice)
}

/// Largeur, hauteur, images/s et durée de la première piste vidéo.
#[derive(Debug, Clone, Copy)]
pub struct Probe {
    pub width: usize,
    pub height: usize,
    pub fps: f64,
    pub duration: f64,
}

pub fn probe(path: &Path) -> Result<Probe, String> {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let out = Command::new(need("ffprobe", "")?)
        .args(["-v", "error", "-select_streams", "v:0", "-show_entries"])
        .args(["stream=width,height,r_frame_rate:format=duration", "-of", "json"])
        .arg(path)
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let err = err.trim();
        return Err(format!("vidéo illisible : {name} ({})", &err[err.len().saturating_sub(200)..]));
    }
    let d: Value = serde_json::from_slice(&out.stdout).map_err(|e| e.to_string())?;
    let Some(s) = d["streams"].get(0) else { return Err(format!("aucune image dans {name}")) };
    let (num, den) = s["r_frame_rate"].as_str().unwrap_or("0/1").split_once('/').unwrap_or(("0", "1"));
    let den: f64 = den.parse().unwrap_or(1.0);
    Ok(Probe {
        width: s["width"].as_u64().unwrap_or(0) as usize,
        height: s["height"].as_u64().unwrap_or(0) as usize,
        fps: num.parse::<f64>().unwrap_or(0.0) / if den == 0.0 { 1.0 } else { den },
        duration: d["format"]["duration"].as_str().and_then(|v| v.parse().ok()).unwrap_or(0.0),
    })
}

pub fn duration(path: &Path) -> Result<f64, String> {
    Ok(probe(path)?.duration)
}

// --- métadonnées à côté d'un enregistrement brut ------------------------------------

pub fn meta_file(video: &Path) -> PathBuf {
    video.with_extension("meta")
}

pub fn meta_read(video: &Path) -> Vec<(String, String)> {
    std::fs::read_to_string(meta_file(video))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.split_once('=').map(|(k, v)| (k.trim().to_string(), v.trim().to_string())))
        .collect()
}

pub fn meta_get(video: &Path, key: &str) -> Option<String> {
    meta_read(video).into_iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

pub fn meta_write(video: &Path, values: &[(&str, &str)]) -> Result<(), String> {
    let text: String = values.iter().map(|(k, v)| format!("{k}={v}\n")).collect();
    std::fs::write(meta_file(video), text).map_err(|e| e.to_string())
}

/// Nom sans la dernière extension : `capture.loop.mp4` → `capture.loop`.
pub fn stem(video: &Path) -> String {
    video.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
}

/// Fichier voisin : `sibling(capture.mp4, ".tiles.json")` → `capture.tiles.json`.
pub fn sibling(video: &Path, suffix: &str) -> PathBuf {
    video.with_file_name(format!("{}{suffix}", stem(video)))
}

/// Nom de fichier affichable.
pub fn file_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_meta() {
        let dir = tempfile::tempdir().unwrap();
        let v = dir.path().join("capture.mp4");
        assert_eq!(sibling(&v, ".tiles.json"), dir.path().join("capture.tiles.json"));
        assert_eq!(sibling(&dir.path().join("c.loop.mp4"), ".sheet.jpg"), dir.path().join("c.loop.sheet.jpg"));
        meta_write(&v, &[("source", "screen"), ("mirror", "1")]).unwrap();
        assert_eq!(meta_get(&v, "mirror").as_deref(), Some("1"));
        assert_eq!(meta_get(&v, "rien"), None);
        let cancel = AtomicBool::new(true);
        assert_eq!(run(&args!["true"], &cancel, 0), Err(CANCELLED.into()));
    }
}
