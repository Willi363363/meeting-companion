//! Dossiers de l'appli : réglages, données, journaux.

use std::env;
use std::path::PathBuf;

/// Windows : dossier de l'appli dans %APPDATA% et %LOCALAPPDATA%.
pub const APP_DIR: &str = "MeetingCompanion";

pub fn home() -> PathBuf {
    env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

fn base(xdg: &str, linux: &str, windows: &str, windows_default: &str) -> PathBuf {
    if let Some(v) = env::var_os(xdg).filter(|v| !v.is_empty()) {
        return PathBuf::from(v);
    }
    if cfg!(windows) {
        let root = env::var_os(windows)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home().join(windows_default));
        return root.join(APP_DIR);
    }
    home().join(linux)
}

/// Dossier des réglages (`config.toml`, clés…).
pub fn config_home() -> PathBuf {
    base("XDG_CONFIG_HOME", ".config", "APPDATA", "AppData/Roaming")
}

/// Dossier des données (modèles, journaux, boucles vidéo…).
pub fn data_home() -> PathBuf {
    base("XDG_DATA_HOME", ".local/share", "LOCALAPPDATA", "AppData/Local")
}

/// `~/…` → dossier personnel.
pub fn expand_user(s: &str) -> PathBuf {
    if s == "~" {
        return home();
    }
    match s.strip_prefix("~/").or_else(|| s.strip_prefix("~\\")) {
        Some(rest) => home().join(rest),
        None => PathBuf::from(s),
    }
}
