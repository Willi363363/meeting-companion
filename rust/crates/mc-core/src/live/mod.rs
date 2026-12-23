//! Réunion en direct (`meeting-companion/live/`) : séance, consignes de l'IA, questions des
//! autres, latence.

pub mod prompts;
pub mod questions;
pub mod session;
pub mod stats;

use std::path::PathBuf;

use serde_json::Value;

use crate::config::Config;
use crate::llm;

/// `~/Reunions/2026-11-02_10h00[_titre]` ; le titre est réduit à des caractères sûrs.
pub fn new_meeting_dir(cfg: &Config, title: &str) -> PathBuf {
    new_meeting_dir_at(cfg, title, &jiff::Zoned::now())
}

/// Même chose, datée de `when` (enregistrement importé : début de la réunion).
pub fn new_meeting_dir_at(cfg: &Config, title: &str, when: &jiff::Zoned) -> PathBuf {
    let stamp = when.strftime("%Y-%m-%d_%Hh%M").to_string();
    let safe: String = title
        .trim()
        .chars()
        .map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '-' })
        .take(40)
        .collect();
    let safe = safe.trim_matches('-');
    let mut path = cfg.meetings_dir.join(if safe.is_empty() { stamp.clone() } else { format!("{stamp}_{safe}") });
    let base = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let mut n = 2;
    while std::fs::read_dir(&path).is_ok_and(|mut d| d.next().is_some()) {
        path.set_file_name(format!("{base}~{n}"));
        n += 1;
    }
    path
}

/// Copie de la configuration avec les réglages choisis dans la page (`options.apply_options`).
pub fn apply_options(cfg: &Config, o: &Value) -> Config {
    let mut c = llm::with_llm(cfg, o.get("llm").and_then(Value::as_str));
    let text = |k: &str| {
        o.get(k).filter(|v| !v.is_null()).map(|v| match v {
            Value::String(s) => s.trim().to_string(),
            other => other.to_string(),
        })
    };
    if let Some(v) = text("stt_model") {
        c.stt.model = v;
    }
    if let Some(v) = text("vocabulary") {
        c.stt.vocabulary = v;
    }
    if let Some(v) = text("language") {
        c.stt.language = v;
    }
    if let Some(v) = text("stt_device").filter(|v| crate::stt::gpu::DEVICES.contains(&v.as_str())) {
        c.stt.device = v;
    }
    if let Some(v) = text("name") {
        c.live.name = v;
    }
    if let Some(v) = text("subject") {
        c.live.subject = v;
    }
    if let Some(v) = text("speaker") {
        c.audio.speaker = v;
    }
    if let Some(v) = text("mic") {
        c.audio.mic = v;
    }
    let flag = |k: &str| {
        o.get(k).map(|v| match v {
            Value::Bool(b) => *b,
            Value::Null => false,
            Value::Number(n) => n.as_f64() != Some(0.0),
            Value::String(s) => !s.is_empty(),
            _ => true,
        })
    };
    if let Some(v) = flag("mic_enabled") {
        c.audio.mic_enabled = v;
    }
    if let Some(v) = flag("save_audio") {
        c.audio.save_audio = v;
    }
    if let Some(v) = flag("auto") {
        c.live.auto_answer = v;
    }
    if let Some(v) = flag("voices_live") {
        c.live.voices_live = v;
    }
    // Une page ne peut pas lever « confidentiel » posé dans config.toml : seulement l'ajouter.
    c.live.confidential = c.live.confidential || flag("confidential").unwrap_or(false);
    if let Some(v) = flag("rolling") {
        c.live.rolling_summary_min = if v { 5.0 } else { 0.0 };
    }
    c
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn meeting_folder_names() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Config { meetings_dir: dir.path().into(), ..Config::default() };
        let a = new_meeting_dir(&cfg, " Point projet / budget ! ");
        let name = a.file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.ends_with("_Point-projet---budget"), "{name}");
        std::fs::create_dir_all(&a).unwrap();
        std::fs::write(a.join("x"), "").unwrap();
        let b = new_meeting_dir(&cfg, " Point projet / budget ! ");
        assert!(b.file_name().unwrap().to_string_lossy().ends_with("budget~2"));
    }

    #[test]
    fn page_options() {
        let mut cfg = Config::default();
        cfg.live.confidential = true;
        let c = apply_options(
            &cfg,
            &json!({"name": " Alex ", "mic_enabled": false, "confidential": false,
                                            "rolling": false, "llm": "free:groq", "speaker": null}),
        );
        assert_eq!(c.live.name, "Alex");
        assert!(!c.audio.mic_enabled && c.live.confidential);
        assert_eq!(c.live.rolling_summary_min, 0.0);
        assert_eq!((c.llm.backend.as_str(), c.llm.free_model.as_str()), ("free", "groq"));
        assert_eq!(c.audio.speaker, "");
    }
}
