//! Profils de réunion (`profils.json`) et clés des IA gratuites (`cles.env`).

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::config::{self, Config};

// --- écriture d'un coup, lisible par toi seul -----------------------------------------

/// Écrit dans un fichier voisin puis le met à la place : jamais de fichier à moitié écrit.
/// Droits 600 sous Linux (documents de préparation, clés).
pub fn write_private(path: &Path, text: &str) -> Result<(), String> {
    let err = |e: std::io::Error| format!("{} : écriture impossible ({e})", path.display());
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(err)?;
    }
    let tmp = path.with_extension("tmp");
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(&tmp).map_err(err)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600)).map_err(err)?;
    }
    f.write_all(text.as_bytes()).map_err(err)?;
    f.sync_all().map_err(err)?;
    drop(f);
    fs::rename(&tmp, path).map_err(err)
}

// --- profils ------------------------------------------------------------------------------

pub const PROFILE_FIELDS: [&str; 4] = ["subject", "vocabulary", "notes", "name"];
const MAX_PROFILE_NAME: usize = 60;

fn profiles_path(cfg: &Config) -> PathBuf {
    cfg.data_dir.join("profils.json")
}

pub fn load_profiles(cfg: &Config) -> Map<String, Value> {
    match fs::read_to_string(profiles_path(cfg)).ok().and_then(|t| serde_json::from_str(&t).ok()) {
        Some(Value::Object(m)) => m,
        _ => Map::new(),
    }
}

fn write_profiles(cfg: &Config, profiles: &Map<String, Value>) -> Result<(), String> {
    // indenté de 2, accents gardés tels quels
    let text = serde_json::to_string_pretty(profiles).map_err(|e| e.to_string())?;
    write_private(&profiles_path(cfg), &text)
}

/// Texte d'une valeur JSON pour les champs d'un profil (« True », nombres, texte).
fn field_text(v: Option<&Value>) -> String {
    match v {
        None => String::new(),
        Some(Value::Null) => "None".into(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Bool(true)) => "True".into(),
        Some(Value::Bool(false)) => "False".into(),
        Some(other) => other.to_string(),
    }
}

pub fn save_profile(cfg: &Config, name: &str, values: &Value) -> Result<Map<String, Value>, String> {
    let name: String = name.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(MAX_PROFILE_NAME).collect();
    if name.is_empty() {
        return Err("donne un nom au profil".into());
    }
    let mut profiles = load_profiles(cfg);
    let mut entry = Map::new();
    for k in PROFILE_FIELDS {
        entry.insert(k.into(), json!(field_text(values.get(k)).trim()));
    }
    profiles.insert(name, Value::Object(entry));
    write_profiles(cfg, &profiles)?;
    Ok(profiles)
}

pub fn delete_profile(cfg: &Config, name: &str) -> Result<Map<String, Value>, String> {
    let mut profiles = load_profiles(cfg);
    if profiles.remove(name).is_some() {
        write_profiles(cfg, &profiles)?;
    }
    Ok(profiles)
}

// --- clés des IA gratuites ----------------------------------------------------------------

/// Variable, nom affiché, page où obtenir la clé (`llm.free.SERVICES`).
pub const KEY_SERVICES: [(&str, &str, &str); 3] = [
    ("GEMINI_API_KEY", "Gemini", "https://aistudio.google.com/apikey"),
    ("OPENROUTER_API_KEY", "OpenRouter", "https://openrouter.ai/settings/keys"),
    ("GROQ_API_KEY", "Groq", "https://console.groq.com/keys"),
];

pub fn keys_file() -> PathBuf {
    config::config_file().with_file_name("cles.env")
}

fn read_keys(path: &Path) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let Ok(text) = fs::read_to_string(path) else { return out };
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            out.insert(k.trim().into(), v.trim().trim_matches('"').trim_matches('\'').into());
        }
    }
    out
}

/// Une variable d'environnement du même nom passe avant le fichier.
pub fn get_key(name: &str, path: &Path) -> String {
    env::var(name).ok().filter(|v| !v.is_empty()).unwrap_or_else(|| read_keys(path).remove(name).unwrap_or_default())
}

/// Quelles clés sont configurées : jamais les clés elles-mêmes.
pub fn keys_status(path: &Path) -> Value {
    let items: Vec<Value> = KEY_SERVICES
        .iter()
        .map(|(env, label, url)| json!({"env": env, "label": label, "url": url, "set": !get_key(env, path).is_empty()}))
        .collect();
    json!({"type": "keys", "items": items})
}

/// Met à jour les clés données (valeur vide = retirer la clé), garde les autres.
pub fn save_keys(values: &Map<String, Value>, path: &Path) -> Result<(), String> {
    let mut current = read_keys(path);
    for (k, v) in values {
        if !KEY_SERVICES.iter().any(|(env, ..)| env == k) {
            continue;
        }
        // une clé collée avec un espace ou un retour à la ligne
        let v: String = field_text(Some(v)).split_whitespace().collect();
        if v.is_empty() {
            current.remove(k);
        } else {
            current.insert(k.clone(), v);
        }
    }
    let mut text = String::from("# Clés des IA gratuites de meeting-companion (lisible par toi seul)\n");
    for (k, v) in &current {
        text.push_str(&format!("{k}={v}\n"));
    }
    write_private(path, &text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profiles_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Config { data_dir: dir.path().to_path_buf(), ..Config::default() };
        assert!(save_profile(&cfg, "   ", &json!({})).is_err());
        let p = save_profile(&cfg, "  Point   projet ", &json!({"subject": " IA ", "notes": 3, "x": 1})).unwrap();
        assert_eq!(p["Point projet"], json!({"subject": "IA", "vocabulary": "", "notes": "3", "name": ""}));
        assert_eq!(load_profiles(&cfg).len(), 1);
        assert!(delete_profile(&cfg, "Point projet").unwrap().is_empty());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(profiles_path(&cfg)).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn keys_are_saved_but_never_shown() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cles.env");
        fs::write(&path, "# commentaire\nGROQ_API_KEY='abc'\nAUTRE=1\n").unwrap();
        let values = json!({"GEMINI_API_KEY": " gem\n123 ", "GROQ_API_KEY": "", "PIRATE": "x"});
        save_keys(values.as_object().unwrap(), &path).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("GEMINI_API_KEY=gem123\n") && text.contains("AUTRE=1\n"));
        assert!(!text.contains("GROQ") && !text.contains("PIRATE"));
        let status = keys_status(&path).to_string();
        assert!(!status.contains("gem123"));
        assert!(status.contains(r#""env":"GEMINI_API_KEY","label":"Gemini""#) || status.contains("Gemini"));
    }
}
