//! Historique des réunions vu par la page : liste, lecture, suppression, recherche.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde_json::{Value, json};
use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::canonical_combining_class;

use crate::config::Config;

pub const TRANSCRIPT: &str = "transcription.txt";
pub const RECAP: &str = "synthese.md";
/// Pistes audio gardées (`retranscribe.TRACKS`).
pub const TRACKS: [&str; 3] = ["audio-eux.ogg", "audio-moi.ogg", "audio.ogg"];
/// Transcription du direct gardée après une retranscription haute qualité (`retranscribe.BACKUP`).
pub const BACKUP: &str = "transcription-direct.txt";
pub const MAX_HITS: usize = 60;

/// Texte d'un fichier, octets invalides remplacés (comme `errors="replace"`).
fn read_lossy(path: &Path) -> Option<String> {
    fs::read(path).ok().map(|b| String::from_utf8_lossy(&b).into_owned())
}

/// Réunions (dossiers avec une transcription), de la plus récente à la plus ancienne.
pub fn meeting_dirs(cfg: &Config) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(&cfg.meetings_dir) else { return vec![] };
    let mut dirs: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|d| d.is_dir() && d.join(TRANSCRIPT).is_file())
        .collect();
    dirs.sort_by(|a, b| b.file_name().cmp(&a.file_name()));
    dirs
}

/// Réunion confidentielle ? `session.json` illisible : oui, dans le doute (`privacy.is_confidential`).
pub fn is_confidential(meeting: &Path) -> bool {
    let path = meeting.join("session.json");
    if !path.exists() {
        return false;
    }
    match fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) {
        Some(Value::Object(m)) => m.get("confidentiel").is_some_and(truthy),
        _ => true,
    }
}

/// Valeur « vraie » : ni nulle, ni zéro, ni vide.
fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

fn mtime(path: &Path) -> i64 {
    fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn list_meetings(cfg: &Config) -> Vec<Value> {
    meeting_dirs(cfg)
        .into_iter()
        .map(|d| {
            let t = d.join(TRANSCRIPT);
            let words = read_lossy(&t).map(|s| s.split_whitespace().count()).unwrap_or(0);
            let session =
                fs::read_to_string(d.join("session.json")).ok().and_then(|s| serde_json::from_str::<Value>(&s).ok());
            let mut item = json!({
                "name": d.file_name().unwrap_or_default().to_string_lossy(),
                "synthese": d.join(RECAP).is_file(),
                "audio": TRACKS.iter().any(|f| d.join(f).is_file()),
                "hq": d.join(BACKUP).is_file(),
                "confidential": is_confidential(&d),
                "words": words,
                "modified": mtime(&t),
            });
            if d.join("session.json").exists() {
                let s = session.as_ref();
                item["duration_s"] = s.and_then(|s| s.get("duree_enregistree_s")).cloned().unwrap_or(Value::Null);
                item["subject"] =
                    s.and_then(|s| s.get("sujet")).filter(|v| truthy(v)).cloned().unwrap_or_else(|| json!(""));
            }
            item
        })
        .collect()
}

/// Dossier d'une réunion ; refuse tout nom qui sortirait du dossier des réunions (`../`).
pub fn meeting_path(cfg: &Config, name: &str) -> Result<PathBuf, String> {
    let unknown = || format!("réunion inconnue : {name}");
    let root = fs::canonicalize(&cfg.meetings_dir).map_err(|_| unknown())?;
    let path = fs::canonicalize(root.join(name)).map_err(|_| unknown())?;
    if path.parent() != Some(root.as_path()) || !path.is_dir() {
        return Err(unknown());
    }
    Ok(path)
}

pub fn read_meeting(cfg: &Config, name: &str) -> Result<Value, String> {
    let d = meeting_path(cfg, name)?;
    let read = |f: &str| read_lossy(&d.join(f)).unwrap_or_default();
    let session = read("session.json");
    let session = if session.is_empty() {
        Value::Null
    } else {
        serde_json::from_str(&session).map_err(|e| format!("session.json illisible : {e}"))?
    };
    Ok(json!({"type": "meeting", "name": name, "transcript": read(TRANSCRIPT),
              "synthese": read(RECAP), "qa": read("qa.md"), "session": session}))
}

/// Efface une réunion et tout son dossier (transcription, synthèse, audio, empreintes).
pub fn delete_meeting(cfg: &Config, name: &str) -> Result<(), String> {
    let d = meeting_path(cfg, name)?;
    if !d.join(TRANSCRIPT).is_file() {
        // ~/Reunions/rapports n'est pas une réunion
        return Err(format!("réunion inconnue : {name}"));
    }
    fs::remove_dir_all(&d).map_err(|e| format!("suppression impossible : {e}"))
}

const RESERVED_SPEAKERS: [&str; 2] = ["Moi", "Note"];

/// Renomme des voix dans transcription.txt (« Eux 2 » → « Alex ») ; deux voix qui reçoivent
/// le même nom sont fusionnées. `remember` : la voix est reconnue aux réunions suivantes
/// (option voices_remember, empreintes de cette réunion).
pub fn rename_speakers(
    cfg: &Config,
    name: &str,
    mapping: &serde_json::Map<String, Value>,
    remember: bool,
) -> Result<(), String> {
    use crate::transcript::{Line, parse_line};
    let d = meeting_path(cfg, name)?;
    let mut clean_map = std::collections::BTreeMap::new();
    for (old, new) in mapping {
        let new: String =
            new.as_str().unwrap_or("").split_whitespace().collect::<Vec<_>>().join(" ").chars().take(40).collect();
        if new.is_empty()
            || RESERVED_SPEAKERS.contains(&old.as_str())
            || RESERVED_SPEAKERS.contains(&new.as_str())
            || new.contains([':', '[', ']'])
        {
            return Err(format!("nom invalide pour « {old} » : « {new} »"));
        }
        clean_map.insert(old.clone(), new);
    }
    let path = d.join(TRANSCRIPT);
    let text = fs::read_to_string(&path).map_err(|e| e.to_string())?;
    let out: Vec<String> = text
        .lines()
        .map(|raw| match parse_line(raw) {
            Some(l) => Line { who: clean_map.get(&l.who).cloned().unwrap_or(l.who), ..l }.to_string(),
            None => raw.to_string(),
        })
        .collect();
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, out.join("\n") + "\n").and_then(|()| fs::rename(&tmp, &path)).map_err(|e| e.to_string())?;
    let meta = d.join("session.json");
    let mut data: Value =
        fs::read_to_string(&meta).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(json!({}));
    if !data["voix"].is_object() {
        data["voix"] = json!({});
    }
    for (k, v) in &clean_map {
        data["voix"][k] = json!(v);
    }
    let tmp = meta.with_extension("json.tmp");
    fs::write(&tmp, serde_json::to_string_pretty(&data).unwrap_or_default())
        .and_then(|()| fs::rename(&tmp, &meta))
        .map_err(|e| e.to_string())?;
    let prints = crate::voices::meeting_prints(&d);
    if !prints.is_empty() {
        // empreintes de cette réunion (option voices_remember)
        let renamed = prints.iter().map(|(k, v)| (clean_map.get(k).cloned().unwrap_or(k.clone()), v.clone())).collect();
        crate::voices::save_meeting_prints(&d, renamed);
        if remember {
            for (old, new) in &clean_map {
                if let Some(e) = prints.get(old) {
                    crate::voices::remember(cfg, new, e)?;
                }
            }
        }
    }
    Ok(())
}

/// Minuscules sans accents : « Réunion » → « reunion » (`history.fold`).
pub fn fold(text: &str) -> String {
    text.to_lowercase().nfkd().filter(|c| canonical_combining_class(*c) == 0).collect()
}

/// Tous les mots de la requête, sans accents ni majuscules, dans les transcriptions et
/// les synthèses (`history.search`).
pub fn search(cfg: &Config, query: &str, limit: usize) -> Vec<Value> {
    let folded = fold(query);
    let terms: Vec<&str> = folded.split_whitespace().collect();
    if terms.is_empty() {
        return vec![];
    }
    let mut hits = vec![];
    for d in meeting_dirs(cfg) {
        for (fname, kind) in [(TRANSCRIPT, "transcription"), (RECAP, "synthèse")] {
            let Some(text) = read_lossy(&d.join(fname)) else { continue };
            for (i, line) in text.lines().enumerate() {
                let l = fold(line);
                if !line.trim().is_empty() && terms.iter().all(|t| l.contains(t)) {
                    let shown: String = line.trim().chars().take(300).collect();
                    hits.push(json!({"meeting": d.file_name().unwrap_or_default().to_string_lossy(),
                                     "file": kind, "line": i + 1, "text": shown}));
                    if hits.len() >= limit {
                        return hits;
                    }
                }
            }
        }
    }
    hits
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> (tempfile::TempDir, Config) {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Config { meetings_dir: dir.path().join("Reunions"), ..Config::default() };
        let a = cfg.meetings_dir.join("2026-11-03_10h00");
        let b = cfg.meetings_dir.join("2026-11-04_14h30");
        for d in [&a, &b] {
            fs::create_dir_all(d).unwrap();
        }
        fs::create_dir_all(cfg.meetings_dir.join("rapports")).unwrap(); // pas une réunion
        fs::write(a.join(TRANSCRIPT), "[10:00:01] Moi : Bonjour à tous\n[10:00:05] Eux : On parle du Budget ?\n")
            .unwrap();
        fs::write(b.join(TRANSCRIPT), "[14:30:00] Eux : Réunion budgétaire\n").unwrap();
        fs::write(b.join(RECAP), "## Résumé\nLa réunion parle du budget.\n").unwrap();
        fs::write(
            b.join("session.json"),
            r#"{"sujet": "Point projet", "duree_enregistree_s": 62.5, "confidentiel": true}"#,
        )
        .unwrap();
        fs::write(b.join("audio-eux.ogg"), b"x").unwrap();
        (dir, cfg)
    }

    #[test]
    fn lists_newest_first_with_details() {
        let (_d, cfg) = setup();
        let items = list_meetings(&cfg);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["name"], "2026-11-04_14h30");
        assert_eq!(items[0]["synthese"], true);
        assert_eq!(items[0]["audio"], true);
        assert_eq!(items[0]["confidential"], true);
        assert_eq!(items[0]["subject"], "Point projet");
        assert_eq!(items[0]["duration_s"], 62.5);
        assert_eq!(items[0]["words"], 5);
        assert_eq!(items[1]["confidential"], false);
        assert!(items[1].get("subject").is_none()); // pas de session.json : pas de clé
    }

    #[test]
    fn refuses_paths_outside_the_meetings() {
        let (_d, cfg) = setup();
        assert!(meeting_path(&cfg, "2026-11-03_10h00").is_ok());
        for bad in ["..", "../Reunions", "", "nope", "2026-11-03_10h00/../.."] {
            assert!(meeting_path(&cfg, bad).is_err(), "{bad}");
        }
        assert!(delete_meeting(&cfg, "rapports").is_err());
    }

    #[test]
    fn search_ignores_accents_and_case() {
        let (_d, cfg) = setup();
        let hits = search(&cfg, "reunion BUDGET", MAX_HITS);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0]["file"], "transcription");
        assert_eq!(hits[1]["file"], "synthèse");
        assert_eq!(hits[1]["line"], 2);
        assert!(search(&cfg, "   ", MAX_HITS).is_empty());
        assert_eq!(fold("Réunion ÉTÉ"), "reunion ete");
    }

    #[test]
    fn renames_voices() {
        let (_d, cfg) = setup();
        fs::write(
            cfg.meetings_dir.join("2026-11-03_10h00").join(TRANSCRIPT),
            "[10:00:01] Eux 1 : Bonjour\n[10:00:05] Eux 2 : Salut\n[10:00:09] Note : à voir\n",
        )
        .unwrap();
        let map = json!({"Eux 1": " Alex ", "Eux 2": "Alex"});
        rename_speakers(&cfg, "2026-11-03_10h00", map.as_object().unwrap(), false).unwrap();
        let t = fs::read_to_string(cfg.meetings_dir.join("2026-11-03_10h00").join(TRANSCRIPT)).unwrap();
        assert_eq!(t, "[10:00:01] Alex : Bonjour\n[10:00:05] Alex : Salut\n[10:00:09] Note : à voir\n");
        let bad = json!({"Eux 1": "Moi"});
        assert!(rename_speakers(&cfg, "2026-11-03_10h00", bad.as_object().unwrap(), false).is_err());
    }

    #[test]
    fn reads_and_deletes() {
        let (_d, cfg) = setup();
        let m = read_meeting(&cfg, "2026-11-04_14h30").unwrap();
        assert_eq!(m["session"]["sujet"], "Point projet");
        assert_eq!(m["qa"], "");
        delete_meeting(&cfg, "2026-11-04_14h30").unwrap();
        assert_eq!(list_meetings(&cfg).len(), 1);
    }
}
