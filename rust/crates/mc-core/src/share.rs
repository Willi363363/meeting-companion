//! Partager une réunion avec l'équipe : vers un dossier partagé ou un dépôt git.
//!
//! - Dossier synchronisé (Nextcloud, Drive, partage réseau…) : on y copie la synthèse.
//! - Dépôt git : copie dans `<dépôt>/reunions/<date>/<réunion>/`, puis `git add`,
//!   `git commit`, `git push`. Si l'envoi échoue, le commit reste local et on dit pourquoi.
//!
//! Par défaut seule la synthèse part ; la transcription (la parole de tous) seulement si
//! on le demande. Réglage : `~/.config/meeting-companion/partage.json`.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::config;
use crate::paths::expand_user;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ShareSettings {
    /// "" (désactivé) | dossier | git
    pub mode: String,
    pub path: String,
    /// Partager aussi la transcription.
    pub transcript: bool,
}

pub fn settings_file() -> PathBuf {
    config::config_file().with_file_name("partage.json")
}

pub fn load(path: &Path) -> ShareSettings {
    fs::read_to_string(path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

pub fn save(s: &ShareSettings, path: &Path) -> Result<(), String> {
    if !matches!(s.mode.as_str(), "" | "dossier" | "git") {
        return Err(format!("mode de partage inconnu : {}", s.mode));
    }
    if !s.mode.is_empty() {
        let target = expand_user(&s.path);
        if !target.is_dir() {
            return Err(format!("dossier introuvable : {}", target.display()));
        }
        if s.mode == "git" && !target.join(".git").exists() {
            return Err(format!("{} n'est pas un dépôt git", target.display()));
        }
    }
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let text = serde_json::to_string_pretty(s).map_err(|e| e.to_string())?;
    fs::write(path, text).map_err(|e| e.to_string())
}

fn files(meeting: &Path, transcript: bool) -> Result<Vec<PathBuf>, String> {
    let mut names = vec!["synthese.md"];
    if transcript {
        names.push("transcription.txt");
    }
    let files: Vec<PathBuf> = names.iter().map(|n| meeting.join(n)).filter(|p| p.is_file()).collect();
    if files.is_empty() {
        return Err("rien à partager : cette réunion n'a pas encore de synthèse".into());
    }
    Ok(files)
}

/// Copie en gardant la date du fichier (`shutil.copy2`).
fn copy(f: &Path, dest_dir: &Path) -> Result<(), String> {
    let dest = dest_dir.join(f.file_name().unwrap_or_default());
    fs::copy(f, &dest).map_err(|e| format!("copie impossible : {e}"))?;
    if let Ok(t) = fs::metadata(f).and_then(|m| m.modified()) {
        let _ = fs::File::options().write(true).open(&dest).and_then(|d| d.set_modified(t));
    }
    Ok(())
}

struct Run {
    ok: bool,
    out: String,
}

/// `git -C dépôt …`, sans jamais attendre un mot de passe invisible, 2 min au plus.
fn git(repo: &Path, args: &[&str]) -> Run {
    let child = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let mut child = match child {
        Ok(c) => c,
        Err(e) => return Run { ok: false, out: format!("git introuvable ({e})") },
    };
    let deadline = Instant::now() + Duration::from_secs(120);
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            _ => {
                let _ = child.kill();
                break None;
            }
        }
    };
    let mut err = String::new();
    let mut out = String::new();
    if let Some(mut e) = child.stderr.take() {
        let _ = e.read_to_string(&mut err);
    }
    if let Some(mut o) = child.stdout.take() {
        let _ = o.read_to_string(&mut out);
    }
    let text = if err.trim().is_empty() { out } else { err };
    match status {
        Some(s) => Run { ok: s.success(), out: text.trim().chars().take(200).collect() },
        None => Run { ok: false, out: "délai dépassé (2 min)".into() },
    }
}

/// Partage la réunion ; rend un message pour l'utilisateur, ou une erreur affichable.
pub fn share(meeting: &Path, s: &ShareSettings) -> Result<String, String> {
    if s.mode.is_empty() {
        return Err("aucun partage configuré (⚙ Réglages → Partage)".into());
    }
    let files = files(meeting, s.transcript)?;
    let target = expand_user(&s.path);
    let name = meeting.file_name().unwrap_or_default().to_string_lossy().into_owned();
    if s.mode == "dossier" {
        let dest = target.join(&name);
        fs::create_dir_all(&dest).map_err(|e| e.to_string())?;
        for f in &files {
            copy(f, &dest)?;
        }
        return Ok(format!("Copié dans {}", dest.display()));
    }
    let day: String = name.chars().take(10).collect();
    let rel = PathBuf::from("reunions").join(&day).join(&name);
    let dest = target.join(&rel);
    fs::create_dir_all(&dest).map_err(|e| e.to_string())?;
    for f in &files {
        copy(f, &dest)?;
    }
    let rel_s = rel.to_string_lossy().into_owned();
    let added = git(&target, &["add", &rel_s]);
    if !added.ok {
        // ex. « reunions/ » ignoré par le .gitignore du dépôt
        return Err(format!("git add impossible : {}", added.out));
    }
    // Rien de changé (réunion déjà partagée) : sans dépendre de la langue des messages de git.
    if !git(&target, &["diff", "--cached", "--quiet", "--", &rel_s]).ok {
        let commit = git(&target, &["commit", "-m", &format!("docs(reunions): {name}"), "--", &rel_s]);
        if !commit.ok {
            return Err(format!("commit impossible : {}", commit.out));
        }
    }
    let push = git(&target, &["push", "--quiet"]);
    if !push.ok {
        return Ok(format!(
            "Commit fait dans {}, mais l'envoi a échoué : {} (relance « git push » dans ce dépôt)",
            target.display(),
            push.out
        ));
    }
    Ok(format!("Partagé dans {rel_s} et envoyé (git push)"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_are_checked_then_saved() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("partage.json");
        assert!(save(&ShareSettings { mode: "ftp".into(), ..Default::default() }, &file).is_err());
        assert!(
            save(
                &ShareSettings { mode: "git".into(), path: dir.path().display().to_string(), transcript: false },
                &file
            )
            .unwrap_err()
            .contains("n'est pas un dépôt git")
        );
        let s = ShareSettings { mode: "dossier".into(), path: dir.path().display().to_string(), transcript: true };
        save(&s, &file).unwrap();
        assert_eq!(load(&file), s);
        assert_eq!(load(&dir.path().join("absent.json")), ShareSettings::default());
    }

    #[test]
    fn copies_only_the_recap_by_default() {
        let dir = tempfile::tempdir().unwrap();
        let meeting = dir.path().join("2026-11-04_10h00");
        let shared = dir.path().join("Partage");
        fs::create_dir_all(&meeting).unwrap();
        fs::create_dir_all(&shared).unwrap();
        fs::write(meeting.join("transcription.txt"), "t").unwrap();
        let s = ShareSettings { mode: "dossier".into(), path: shared.display().to_string(), transcript: false };
        assert!(share(&meeting, &s).unwrap_err().contains("pas encore de synthèse"));
        fs::write(meeting.join("synthese.md"), "s").unwrap();
        share(&meeting, &s).unwrap();
        assert!(shared.join("2026-11-04_10h00/synthese.md").is_file());
        assert!(!shared.join("2026-11-04_10h00/transcription.txt").exists());
    }
}
