//! Diagnostic : ce qui manque à
//! l'installation, et un fichier texte à envoyer quand quelque chose ne marche pas.
//!
//! Le rapport contient version, système, son, contrôles, réglages et lignes d'erreur des
//! journaux. **Jamais** : transcriptions, synthèses, questions, clés, ni contenu des
//! réunions (seulement leur nombre) ; prénom, sujet et vocabulaire : seulement « rempli »
//! ou « vide ». Le dossier personnel est remplacé par `~` partout.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Value, json};

use crate::audio::devices;
use crate::camera;
use crate::config::Config;
use crate::llm::http::which;
use crate::{VERSION, llm, paths, store, stt};

/// Lignes d'erreur gardées par journal (les dernières).
const LOG_LINES: usize = 30;
static ERROR_WORDS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)error|erreur|warn|fail|échec|impossible|denied|refus|panic|exception").unwrap());

/// Un contrôle : réussi ou non, et quoi faire. `required` : sans lui, rien ne marche.
#[derive(Debug, Clone)]
pub struct Check {
    pub ok: bool,
    pub label: String,
    pub fix: String,
    pub required: bool,
}

fn check(ok: bool, label: impl Into<String>, fix: impl Into<String>, required: bool) -> Check {
    Check { ok, label: label.into(), fix: fix.into(), required }
}

impl Check {
    /// `✔ libellé`, `✘ libellé → correction`, `– libellé → correction` (facultatif).
    pub fn line(&self) -> String {
        let mark = if self.ok {
            "✔"
        } else if self.required {
            "✘"
        } else {
            "–"
        };
        let fix = if self.ok || self.fix.is_empty() { String::new() } else { format!("\n     → {}", self.fix) };
        format!(" {mark} {}{fix}", self.label)
    }
}

fn has_opus() -> bool {
    Command::new("ffmpeg")
        .args(["-hide_banner", "-encoders"])
        .output()
        .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("libopus"))
}

/// Modèles de transcription reconnus par leur nom (`stt.model`) ; un autre nom doit être un
/// fichier ggml déjà présent dans le dossier des modèles.
const STT_MODELS: [&str; 8] = ["parakeet", "tiny", "base", "small", "medium", "large-v3", "large-v3-turbo", "turbo"];

/// Réglages faux ou inconnus, en clair : dans le diagnostic, et en
/// avertissement à chaque démarrage de réunion (`LiveSession::start`).
pub fn problems(cfg: &Config) -> Vec<String> {
    let mut out = vec![];
    let known = |v: &str, ok: &[&str]| ok.contains(&v);
    if !known(&cfg.stt.backend, &["auto", "parakeet", "whisper_cpp"]) {
        out.push(format!("stt.backend inconnu : {} (auto, parakeet ou whisper_cpp)", cfg.stt.backend));
    }
    if !known(&cfg.stt.model, &STT_MODELS) && stt::whisper::find_model(cfg, &cfg.stt.model).is_none() {
        out.push(format!("stt.model inconnu : {} ({})", cfg.stt.model, STT_MODELS[..7].join(", ")));
    }
    if !crate::stt::gpu::DEVICES.contains(&cfg.stt.device.as_str()) {
        out.push(format!("stt.device : auto, gpu ou cpu attendu, pas « {} »", cfg.stt.device));
    }
    if cfg.stt.threads < 1 {
        out.push(format!("stt.threads doit valoir au moins 1 : {}", cfg.stt.threads));
    }
    if !known(&cfg.vad.engine, &["auto", "silero", "energy"]) {
        out.push(format!("vad.engine inconnu : {} (auto, silero ou energy)", cfg.vad.engine));
    }
    let v = &cfg.vad;
    if v.silence_end_s <= 0.0 || v.min_segment_s < 0.0 || v.max_segment_s <= v.min_segment_s {
        out.push(format!(
            "vad : silence_end_s doit être positif et max_segment_s plus grand que min_segment_s \
             (silence_end_s = {}, min_segment_s = {}, max_segment_s = {})",
            v.silence_end_s, v.min_segment_s, v.max_segment_s
        ));
    }
    if !known(&cfg.llm.backend, &["auto", "litellm", "free", "claude", "ollama", "none"]) {
        out.push(format!("llm.backend inconnu : {} (auto, litellm, free, claude, ollama ou none)", cfg.llm.backend));
    }
    let free = &cfg.llm.free_model;
    if !free.is_empty() && free != "auto" && !llm::free::PROVIDERS.iter().any(|p| p.id == free) {
        let ids: Vec<&str> = llm::free::PROVIDERS.iter().map(|p| p.id).collect();
        out.push(format!("llm.free_model inconnu : {free} (auto, {})", ids.join(", ")));
    }
    if cfg.llm.ollama_threads < 1 {
        out.push(format!("llm.ollama_threads doit valoir au moins 1 : {}", cfg.llm.ollama_threads));
    }
    if !known(&cfg.audio.capture, &["auto", "parec", "ffmpeg", "wasapi"]) {
        out.push(format!("audio.capture inconnu : {}", cfg.audio.capture));
    }
    let l = &cfg.live;
    if !(l.voices_threshold > 0.0 && l.voices_threshold < 2.0) {
        out.push(format!("live.voices_threshold doit être entre 0 et 2 : {}", l.voices_threshold));
    }
    if l.max_answer_tokens < 1 {
        out.push(format!("live.max_answer_tokens doit valoir au moins 1 : {}", l.max_answer_tokens));
    }
    if l.rolling_summary_min < 0.0 {
        out.push(format!("live.rolling_summary_min ne peut pas être négatif : {}", l.rolling_summary_min));
    }
    out.extend(cfg.camera.problems());
    out
}

/// Réunions : son, transcription, IA, réglages.
pub fn meeting_checks(cfg: &Config) -> Vec<Check> {
    let mut out = vec![];
    if cfg!(windows) {
        out.push(check(
            false,
            "capture du son sous Windows",
            "pas encore : la capture du son sous Windows est en cours de développement",
            true,
        ));
    } else {
        match devices::detect(&cfg.audio) {
            Ok(d) => out.push(check(true, format!("serveur son joignable (Eux : {})", d.speaker_monitor), "", true)),
            Err(e) => out.push(check(false, "serveur son", e, true)),
        }
        out.push(check(
            which("parec").is_some() || which("ffmpeg").is_some(),
            "capture : parec ou ffmpeg",
            "Ubuntu : sudo apt install pulseaudio-utils ffmpeg · Arch : sudo pacman -S libpulse ffmpeg",
            true,
        ));
    }
    out.push(check(
        which("ffmpeg").is_some() && has_opus(),
        "ffmpeg avec Opus (audio sauvegardé, import, retranscription)",
        if cfg!(windows) { "winget install Gyan.FFmpeg" } else { "installe ffmpeg depuis ta distribution" },
        true,
    ));
    out.push(check(
        which("pdftotext").is_some(),
        "pdftotext (PDF donnés à l'IA, onglet Documents)",
        if cfg!(windows) {
            "installe poppler (winget install oschwartz10612.Poppler)"
        } else {
            "Arch : sudo pacman -S poppler · Ubuntu : sudo apt install poppler-utils"
        },
        false,
    ));
    let model = cfg.stt.model.as_str();
    if model == "parakeet" {
        out.push(check(
            stt::parakeet_installed(cfg),
            "modèle Parakeet téléchargé",
            "se télécharge à l'ouverture de l'appli (≈ 640 Mo)",
            false,
        ));
    } else {
        out.push(check(
            stt::whisper::find_model(cfg, model).is_some(),
            format!("modèle Whisper {model} téléchargé"),
            "se télécharge à l'ouverture de l'appli",
            false,
        ));
    }
    let silero = stt::models_dir(cfg).join("silero_vad.onnx");
    out.push(check(
        silero.is_file() || cfg.vad.engine == "energy",
        "détection de la voix (Silero)",
        "se télécharge à l'ouverture de l'appli (≈ 2 Mo)",
        false,
    ));
    match stt::whisper::worker_path() {
        Ok(p) => out.push(check(true, format!("mc-whisper (filet, retranscription) : {}", p.display()), "", true)),
        Err(e) => out.push(check(false, "mc-whisper (filet, retranscription)", e, true)),
    }
    // Carte graphique : facultative (le processeur suffit), dite pour savoir ce qui sert.
    let cards: Vec<String> = stt::gpu::list()
        .iter()
        .map(|g| format!("{}{}", g.name, if g.integrated { " (intégrée)" } else { "" }))
        .collect();
    let label = match stt::gpu::choose(cfg) {
        stt::gpu::Choice::Gpu(g) => {
            format!("Whisper sur la carte graphique : {} (stt.device = {})", g.name, cfg.stt.device)
        }
        stt::gpu::Choice::Cpu(why) => format!("Whisper : {why} (stt.device = {})", cfg.stt.device),
    };
    let label = if cards.is_empty() { label } else { format!("{label} ; cartes vues : {}", cards.join(", ")) };
    out.push(check(true, label, "", false));
    let hq = crate::retranscribe::HQ_MODEL;
    out.push(check(
        stt::whisper::find_model(cfg, hq).is_some(),
        format!("modèle Whisper {hq} (retranscription haute qualité)"),
        "se télécharge à la première retranscription (≈ 570 Mo)",
        false,
    ));
    out.push(check(
        llm::litellm_alive(cfg),
        format!("LiteLLM sur {}", cfg.llm.litellm_url),
        "facultatif : pas de proxy LiteLLM sur cette machine",
        false,
    ));
    let free = llm::free_providers();
    out.push(check(
        !free.is_empty(),
        format!("IA gratuite avec tes clés : {}", if free.is_empty() { "aucune clé".into() } else { free.join(", ") }),
        "colle une clé Gemini gratuite (https://aistudio.google.com/apikey) dans Réglages › IA",
        false,
    ));
    let claude = llm::claude_credentials();
    out.push(check(
        claude.is_some(),
        format!("Claude, payant, facultatif : {}", claude.unwrap_or("pas de clé".into())),
        "clé sur https://console.anthropic.com/settings/keys",
        false,
    ));
    out.push(check(
        llm::ollama_available(cfg),
        "Ollama (IA locale, réunions confidentielles)",
        if cfg!(windows) {
            "winget install Ollama.Ollama"
        } else {
            "Arch : sudo pacman -S ollama · Ubuntu : curl -fsSL https://ollama.com/install.sh | sh"
        },
        false,
    ));
    for p in problems(cfg) {
        out.push(check(false, format!("réglage : {p}"), "corrige config.toml", true));
    }
    out
}

/// Caméra (`camera::doctor`).
pub fn camera_checks(cfg: &Config) -> Vec<Check> {
    camera::doctor::checks(&cfg.camera)
        .iter()
        .map(|c| {
            check(
                c["ok"] == true,
                c["label"].as_str().unwrap_or_default(),
                c["fix"].as_str().unwrap_or_default(),
                c["required"] != false,
            )
        })
        .collect()
}

/// Tout va bien : aucun contrôle indispensable n'a échoué.
pub fn all_good(checks: &[Check]) -> bool {
    checks.iter().all(|c| c.ok || !c.required)
}

fn os_name() -> String {
    std::fs::read_to_string("/etc/os-release")
        .ok()
        .and_then(|t| t.lines().find_map(|l| l.strip_prefix("PRETTY_NAME=").map(|v| v.trim_matches('"').to_string())))
        .unwrap_or_else(|| format!("{} {}", std::env::consts::OS, std::env::consts::ARCH))
}

fn kernel() -> String {
    std::fs::read_to_string("/proc/sys/kernel/osrelease").map(|s| s.trim().to_string()).unwrap_or("?".into())
}

fn ram() -> String {
    std::fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|t| {
            let kb: f64 = t.lines().find(|l| l.starts_with("MemTotal"))?.split_whitespace().nth(1)?.parse().ok()?;
            Some(format!("{:.1} Go", kb / 1024.0 / 1024.0))
        })
        .unwrap_or("?".into())
}

fn dir_size(p: &Path) -> u64 {
    std::fs::read_dir(p)
        .map(|d| {
            d.filter_map(Result::ok)
                .map(|e| match e.file_type() {
                    Ok(t) if t.is_dir() => dir_size(&e.path()),
                    Ok(t) if t.is_file() => e.metadata().map_or(0, |m| m.len()),
                    _ => 0,
                })
                .sum()
        })
        .unwrap_or(0)
}

/// Fichiers et dossiers de modèles (Parakeet est un dossier), avec la taille.
fn models(cfg: &Config) -> Vec<String> {
    let mut items: Vec<PathBuf> = std::fs::read_dir(stt::models_dir(cfg))
        .map(|d| d.filter_map(Result::ok).map(|e| e.path()).collect())
        .unwrap_or_default();
    items.sort();
    items
        .iter()
        .filter_map(|p| {
            let name = p.file_name()?.to_string_lossy().into_owned();
            if name.starts_with('.') {
                return None;
            }
            let size = if p.is_dir() { dir_size(p) } else { std::fs::metadata(p).map_or(0, |m| m.len()) };
            Some(format!("{name}{} ({:.0} Mo)", if p.is_dir() { "/" } else { "" }, size as f64 / 1e6))
        })
        .collect()
}

static PRIVATE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?m)^(\s*(?:name|subject|vocabulary): )"(.*)",$"#).unwrap());

/// Réglages, sauf le texte libre qui peut être personnel (prénom, sujet, vocabulaire) :
/// seulement « rempli » ou « vide ».
fn settings(cfg: &Config) -> String {
    let text = format!("{cfg:#?}");
    PRIVATE
        .replace_all(&text, |c: &regex::Captures| {
            format!("{}{},", &c[1], if c[2].is_empty() { "(vide)" } else { "(rempli)" })
        })
        .into_owned()
}

/// Lignes d'erreur des journaux de l'appli et de la caméra.
fn logs(cfg: &Config) -> String {
    let mut files: Vec<PathBuf> = [&cfg.data_dir, &cfg.camera.data_dir]
        .iter()
        .flat_map(|d| std::fs::read_dir(d).map(|r| r.filter_map(Result::ok).map(|e| e.path()).collect::<Vec<_>>()))
        .flatten()
        .filter(|p| p.extension().is_some_and(|e| e == "log"))
        .collect();
    files.sort();
    let mut parts = vec![];
    for f in files {
        let text = std::fs::read(&f).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
        let lines: Vec<&str> = text.lines().filter(|l| ERROR_WORDS.is_match(l)).collect();
        if lines.is_empty() {
            continue;
        }
        let name = f.file_name().unwrap_or_default().to_string_lossy();
        parts.push(format!("--- {name} ({} ligne(s) d'erreur, les {LOG_LINES} dernières)", lines.len()));
        parts.extend(lines[lines.len().saturating_sub(LOG_LINES)..].iter().map(|l| l.chars().take(300).collect()));
    }
    if parts.is_empty() { "(aucune ligne d'erreur)".into() } else { parts.join("\n") }
}

fn sound() -> String {
    match devices::list_all() {
        Ok((sinks, sources)) => sinks
            .values()
            .map(|s| format!("sortie : {s}"))
            .chain(sources.values().map(|s| format!("entrée : {s}")))
            .collect::<Vec<_>>()
            .join("\n"),
        Err(e) => format!("impossible : {e}"),
    }
}

fn camera_section(cfg: &Config) -> String {
    let mut lines: Vec<String> = camera_checks(cfg)
        .iter()
        .map(|c| {
            format!(
                "{} : {}",
                if c.ok {
                    "ok"
                } else if c.required {
                    "MANQUE"
                } else {
                    "absent"
                },
                c.label
            )
        })
        .collect();
    lines.push(format!(
        "diffusion : {} · {} boucle(s), aucune n'est incluse",
        if camera::vcam::playing(&cfg.camera) { "oui" } else { "non" },
        camera::pipeline::list_loops(&cfg.camera).len()
    ));
    lines.join("\n")
}

/// Le rapport complet, dossier personnel masqué.
pub fn report(cfg: &Config) -> String {
    let checks: Vec<String> = meeting_checks(cfg).iter().map(Check::line).collect();
    let keys = store::keys_status(&store::keys_file());
    let keys: Vec<String> = keys["items"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .map(|k| {
                    format!("{} : {}", k["label"].as_str().unwrap_or("?"), if k["set"] == true { "oui" } else { "non" })
                })
                .collect()
        })
        .unwrap_or_default();
    let meetings = std::fs::read_dir(&cfg.meetings_dir)
        .map(|d| d.filter_map(Result::ok).filter(|e| e.path().join(crate::meetings::TRANSCRIPT).is_file()).count())
        .unwrap_or(0);
    let cores = std::thread::available_parallelism().map_or(0, |n| n.get());
    let now = jiff::Zoned::now().strftime("%d/%m/%Y %H:%M");
    let sections: Vec<(&str, String)> = vec![
        ("Meeting Companion", format!("version {VERSION} (Rust) · rapport du {now}")),
        (
            "Système",
            format!(
                "{} · noyau {} · {cores} fils · mémoire {}\nmodèles : {}",
                os_name(),
                kernel(),
                ram(),
                Some(models(cfg).join(", ")).filter(|m| !m.is_empty()).unwrap_or("aucun".into())
            ),
        ),
        ("Son", sound()),
        ("Contrôles", format!("{}\nIA utilisée : {}", checks.join("\n"), llm::choose(cfg).backend)),
        ("Clés (configurées ou non, jamais leur valeur)", keys.join("\n")),
        ("Caméra", camera_section(cfg)),
        ("Réunions", format!("{meetings} réunion(s), aucune n'est incluse")),
        ("Réglages", settings(cfg)),
        ("Journaux (lignes d'erreur seulement)", logs(cfg)),
    ];
    let text: String = sections.iter().map(|(t, b)| format!("## {t}\n{b}\n\n")).collect();
    mask(&text)
}

/// Dossier personnel → `~`, y compris dans les réglages, où Windows double les `\\`
/// (`C:\\Users\\…`).
fn mask(text: &str) -> String {
    mask_with(text, &paths::home().display().to_string())
}

fn mask_with(text: &str, home: &str) -> String {
    if home.len() <= 1 {
        return text.to_string();
    }
    text.replace(&home.replace('\\', "\\\\"), "~").replace(home, "~")
}

/// Écrit le rapport dans `folder` (dossier personnel par défaut) ; rend le chemin.
pub fn write(cfg: &Config, folder: Option<&Path>) -> Result<PathBuf, String> {
    let folder = folder.map(Path::to_path_buf).unwrap_or_else(paths::home);
    let out = folder.join(format!("meeting-companion-diagnostic-{}.txt", jiff::Zoned::now().strftime("%Y%m%d-%H%M")));
    std::fs::write(&out, report(cfg)).map_err(|e| format!("{} : {e}", out.display()))?;
    Ok(out)
}

/// Pour la page : les contrôles en JSON.
pub fn checks_json(checks: &[Check]) -> Value {
    Value::Array(
        checks.iter().map(|c| json!({"ok": c.ok, "label": c.label, "fix": c.fix, "required": c.required})).collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_hides_private_text_and_home() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = Config {
            data_dir: dir.path().join("data"),
            meetings_dir: dir.path().join("Reunions"),
            ..Config::default()
        };
        cfg.live.name = "Alex".into();
        cfg.live.subject = "Budget confidentiel".into();
        cfg.stt.vocabulary = "ProjetSecret".into();
        cfg.camera.data_dir = paths::home().join(".local/share/camera-test-inexistant");
        std::fs::create_dir_all(&cfg.data_dir).unwrap();
        std::fs::write(cfg.data_dir.join("app.log"), "ok\nErreur : micro introuvable\nfin\n").unwrap();
        let text = settings(&cfg);
        assert!(!text.contains("Alex") && !text.contains("Budget") && !text.contains("ProjetSecret"), "{text}");
        assert!(text.contains("name: (rempli),") && text.contains("subject: (rempli),"));
        assert_eq!(mask(&format!("{}/x", paths::home().display())), "~/x");
        let windows = r#"data_dir: "C:\\Users\\alex\\AppData", vu dans C:\Users\alex\x"#;
        assert_eq!(mask_with(windows, r"C:\Users\alex"), r#"data_dir: "~\\AppData", vu dans ~\x"#);
        let l = logs(&cfg);
        assert!(l.contains("micro introuvable") && !l.contains("\nok"), "{l}");
        assert!(problems(&Config::default()).is_empty());
    }

    #[test]
    fn wrong_settings_are_named() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = Config { data_dir: dir.path().join("data"), ..Config::default() };
        cfg.llm.backend = "gemini".into();
        cfg.llm.free_model = "mistral".into();
        cfg.stt.model = "enorme".into();
        cfg.vad.engine = "webrtc".into();
        cfg.vad.max_segment_s = 0.2;
        cfg.live.voices_threshold = 0.0;
        let p = problems(&cfg);
        for want in [
            "llm.backend inconnu : gemini",
            "llm.free_model inconnu : mistral",
            "stt.model inconnu : enorme",
            "vad.engine inconnu : webrtc",
            "max_segment_s plus grand",
            "live.voices_threshold",
        ] {
            assert!(p.iter().any(|x| x.contains(want)), "{want} manque : {p:?}");
        }
        // Un modèle ggml téléchargé à la main sous son propre nom reste accepté.
        cfg.stt.model = "small.en".into();
        std::fs::create_dir_all(stt::models_dir(&cfg)).unwrap();
        std::fs::write(stt::models_dir(&cfg).join(stt::whisper::ggml_file("small.en")), b"x").unwrap();
        assert!(!problems(&cfg).iter().any(|x| x.contains("stt.model")));
    }

    #[test]
    fn check_lines() {
        assert_eq!(check(true, "son", "x", true).line(), " ✔ son");
        assert_eq!(check(false, "son", "installe", true).line(), " ✘ son\n     → installe");
        assert_eq!(check(false, "Ollama", "", false).line(), " – Ollama");
        assert!(!all_good(&[check(false, "a", "", true)]) && all_good(&[check(false, "a", "", false)]));
    }
}
