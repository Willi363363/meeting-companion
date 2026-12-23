//! IA : services interchangeables.
//!
//! - `litellm` : ton proxy local de modèles gratuits, qui change de modèle sur quota ;
//! - `free` : les mêmes services, appelés avec tes propres clés (sans proxy) ;
//! - `ollama` : 100 % local, hors-ligne ;
//! - `claude` : API Anthropic (payante), seulement si on la demande.
//!
//! Un service reçoit une [`Request`] (consignes, contexte, question) et rend la réponse
//! morceau par morceau. Le contexte (la transcription) est séparé de la question pour que
//! chaque service le mette en cache à sa façon.

pub mod claude;
pub mod free;
pub mod http;
pub mod ollama;
pub mod openai;

use std::time::Duration;

use serde_json::{Value, json};

use crate::config::Config;
use crate::paths;

pub struct Request {
    pub system: String,
    /// Transcription en paquets stables (mis en cache).
    pub context: Vec<String>,
    /// Ce qui change à chaque appel.
    pub question: String,
    pub max_tokens: u32,
    /// Claude seulement : low | medium | high | xhigh | max.
    pub effort: String,
}

/// Erreur affichable telle quelle.
pub type LlmResult<T> = Result<T, String>;

pub trait Llm: Send {
    fn name(&self) -> String;
    /// Modèle réellement utilisé par la dernière réponse (proxy, bascule…).
    fn last_model(&self) -> String {
        self.name()
    }
    /// Mots de transcription que le modèle peut recevoir (None = toute la réunion).
    fn context_words(&self) -> Option<usize>;
    fn start(&mut self) -> LlmResult<()>;
    /// La réponse, morceau par morceau, passée à `on_text`.
    fn stream(&mut self, req: &Request, on_text: &mut dyn FnMut(&str)) -> LlmResult<()>;
    fn stop(&mut self) {}
    /// IA locale qui garde en mémoire le début du dernier texte lu (Ollama) : on peut lui
    /// faire lire la transcription pendant les silences, sans rien générer.
    fn can_warm(&self) -> bool {
        false
    }
    fn warm(&mut self, _req: &Request) -> LlmResult<()> {
        Ok(())
    }
}

/// Toute la réponse d'un coup (en la passant aussi à `on_text`).
pub fn collect(llm: &mut dyn Llm, req: &Request, mut on_text: impl FnMut(&str)) -> LlmResult<String> {
    let mut out = String::new();
    llm.stream(req, &mut |t| {
        out.push_str(t);
        on_text(t);
    })?;
    Ok(out.trim().to_string())
}

/// Texte envoyé aux services « une seule question » : contexte, ligne vide, question.
pub(crate) fn user_text(req: &Request) -> String {
    if req.context.is_empty() {
        req.question.clone()
    } else {
        format!("{}\n\n{}", req.context.join("\n"), req.question)
    }
}

// --- choix du service ------------------------------------------------------------------

/// D'où viendraient les identifiants Claude, ou None (même ordre que le SDK).
pub fn claude_credentials() -> Option<String> {
    for var in ["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_PROFILE"] {
        if std::env::var(var).is_ok_and(|v| !v.is_empty()) {
            return Some(var.into());
        }
    }
    // Comme le SDK : XDG_CONFIG_HOME ou ~/.config, sous Windows aussi.
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| paths::home().join(".config"));
    let profiles = base.join("anthropic");
    let any = std::fs::read_dir(&profiles).is_ok_and(|mut d| d.next().is_some());
    any.then(|| format!("profil {}", profiles.display()))
}

pub fn litellm_alive(cfg: &Config) -> bool {
    let url = cfg.llm.litellm_url.trim_end_matches('/');
    let base = url.strip_suffix("/v1").unwrap_or(url);
    http::http_ok(&format!("{base}/health/liveliness"), Duration::from_secs(1))
}

pub fn ollama_available(cfg: &Config) -> bool {
    http::which("ollama").is_some()
        || http::http_ok(&format!("{}/api/version", cfg.llm.ollama_url), Duration::from_secs(1))
}

pub fn free_providers() -> Vec<&'static str> {
    free::configured().iter().map(|p| p.label).collect()
}

pub struct Choice {
    pub backend: String,
    pub reason: String,
    /// Ce n'est pas ce qui était demandé.
    pub warning: bool,
}

fn choice(backend: &str, reason: impl Into<String>, warning: bool) -> Choice {
    Choice { backend: backend.into(), reason: reason.into(), warning }
}

pub fn no_key_help() -> String {
    let (cmd, after) = if cfg!(windows) {
        ("setx ANTHROPIC_API_KEY sk-ant-...", "   (puis rouvre le terminal)")
    } else {
        ("export ANTHROPIC_API_KEY=sk-ant-...", "   (à mettre dans ~/.bashrc ou ~/.zshrc)")
    };
    format!(
        "Claude n'est pas configuré : aucune clé ANTHROPIC_API_KEY.\n  \
             1. crée une clé sur https://console.anthropic.com/settings/keys\n  2. {cmd}{after}"
    )
}

const NO_PROXY_HELP: &str = "Proxy LiteLLM injoignable (systemctl --user start litellm), repli sur l'IA locale.";

/// Choisit le service sans jamais échouer : `none` si rien n'est disponible. Ordre en
/// automatique : proxy LiteLLM, sinon tes clés gratuites, sinon Ollama, sinon pas d'IA.
pub fn choose(cfg: &Config) -> Choice {
    let wanted = cfg.llm.backend.as_str();
    if wanted == "none" {
        return choice("none", "IA désactivée (llm.backend = none)", false);
    }
    if wanted == "claude" {
        if let Some(key) = claude_credentials() {
            return choice("claude", format!("IA : Claude {} (identifiants : {key})", cfg.llm.claude_model), false);
        }
        return if ollama_available(cfg) {
            choice("ollama", format!("{}\nRepli : Ollama {}.", no_key_help(), cfg.llm.ollama_model), true)
        } else {
            choice("none", format!("{}\nIA désactivée pour cette séance.", no_key_help()), true)
        };
    }
    if matches!(wanted, "auto" | "litellm") && litellm_alive(cfg) {
        return choice(
            "litellm",
            format!("IA : LiteLLM, modèle {} (modèles gratuits, bascule auto sur quota)", cfg.llm.litellm_model),
            false,
        );
    }
    let mut why = if wanted == "litellm" { format!("{NO_PROXY_HELP} ") } else { String::new() };
    if matches!(wanted, "auto" | "litellm" | "free") {
        let free = free_providers();
        if !free.is_empty() {
            return choice(
                "free",
                format!("{why}IA gratuite : {} (bascule auto sur quota)", free.join(", ")),
                !why.is_empty(),
            );
        }
    }
    if wanted == "free" {
        why = "Aucune clé d'IA gratuite (⚙ Réglages). ".into();
    }
    if ollama_available(cfg) {
        return choice("ollama", format!("{why}IA : Ollama {} (local)", cfg.llm.ollama_model), !why.is_empty());
    }
    choice(
        "none",
        format!(
            "{why}Aucune IA : colle une clé Gemini gratuite dans ⚙ Réglages \
                            (https://aistudio.google.com/apikey). La transcription marche quand même."
        ),
        true,
    )
}

/// Crée le service ; `model` choisit un modèle précis (sinon celui de la config).
pub fn make(cfg: &Config, backend: &str, model: Option<&str>) -> LlmResult<Box<dyn Llm>> {
    Ok(match backend {
        "litellm" => Box::new(openai::LiteLlm::new(cfg, model)),
        "free" => Box::new(free::FreeChain::new(model.unwrap_or(&cfg.llm.free_model))),
        "claude" => Box::new(claude::Claude::new(cfg)),
        "ollama" => Box::new(ollama::Ollama::new(cfg, model)),
        other => return Err(format!("backend IA inconnu : {other}")),
    })
}

/// `"litellm:gemini"` → (`litellm`, `Some("gemini")`) ; `"ollama:qwen2.5:3b"` garde son tag.
pub fn split_llm(choice: &str) -> (String, Option<String>) {
    match choice.split_once(':') {
        Some((b, m)) if !m.is_empty() => (b.into(), Some(m.into())),
        Some((b, _)) => (b.into(), None),
        None => (choice.into(), None),
    }
}

/// Copie de la configuration avec l'IA choisie dans la page (`options.apply_options`).
pub fn with_llm(cfg: &Config, llm: Option<&str>) -> Config {
    let mut c = cfg.clone();
    if let Some(llm) = llm.filter(|l| !l.is_empty()) {
        let (backend, model) = split_llm(llm);
        if let Some(m) = model {
            match backend.as_str() {
                "litellm" => c.llm.litellm_model = m,
                "free" => c.llm.free_model = m,
                "ollama" => c.llm.ollama_model = m,
                _ => {}
            }
        }
        c.llm.backend = backend;
    }
    c
}

// --- confidentialité ------------------------------------------------------------------

/// Cette IA tourne-t-elle vraiment sur la machine ? Ollama peut servir des modèles
/// « cloud » ou être installé sur une autre machine (`privacy.is_local`).
pub fn is_local(cfg: &Config, backend: &str, model: Option<&str>) -> bool {
    if backend == "none" {
        return true;
    }
    if backend != "ollama" {
        return false;
    }
    let host = url_host(&cfg.llm.ollama_url);
    let name = model.unwrap_or(&cfg.llm.ollama_model).to_lowercase();
    matches!(host.as_str(), "127.0.0.1" | "localhost" | "::1") && !name.contains("cloud")
}

fn url_host(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let authority = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    if let Some(v6) = authority.strip_prefix('[') {
        return v6.split(']').next().unwrap_or("").to_lowercase();
    }
    authority.split(':').next().unwrap_or("").to_lowercase()
}

pub fn local_choice(cfg: &Config) -> Choice {
    if !is_local(cfg, "ollama", None) {
        return choice(
            "none",
            format!(
                "Confidentiel : Ollama n'est pas local ici ({}, {}) : aucune IA pour \
                                       cette réunion.",
                cfg.llm.ollama_url, cfg.llm.ollama_model
            ),
            true,
        );
    }
    if ollama_available(cfg) {
        return choice(
            "ollama",
            format!("Confidentiel : IA locale uniquement (Ollama {}).", cfg.llm.ollama_model),
            false,
        );
    }
    choice(
        "none",
        "Confidentiel : pas d'IA locale (Ollama) installée, donc aucune IA pour cette réunion. \
                    La transcription fonctionne.",
        true,
    )
}

// --- menu de la page -----------------------------------------------------------------

/// Modèles d'IA disponibles pour le menu : proxy LiteLLM, tes clés gratuites, Ollama, Claude.
pub fn options(cfg: &Config) -> Vec<Value> {
    let mut out = vec![];
    if litellm_alive(cfg) {
        let mut names = openai::LiteLlm::new(cfg, None).models().unwrap_or_default();
        names.sort_by_key(|n| (n != "auto", n.clone()));
        for n in names {
            let label = if n == "auto" { format!("{n} (bascule auto sur quota)") } else { n.clone() };
            out.push(json!({"id": format!("litellm:{n}"), "label": label, "group": "Gratuit (LiteLLM)"}));
        }
    }
    let free = free::configured();
    if !free.is_empty() {
        out.push(json!({"id": "free:auto", "label": "auto (bascule sur quota)", "group": "Gratuit (tes clés)"}));
        for p in free {
            out.push(json!({"id": format!("free:{}", p.id), "label": p.label, "group": "Gratuit (tes clés)"}));
        }
    }
    if ollama_available(cfg) {
        let names = ollama::Ollama::new(cfg, None).models().unwrap_or_default();
        let names = if names.is_empty() { vec![cfg.llm.ollama_model.clone()] } else { names };
        for n in names {
            out.push(json!({"id": format!("ollama:{n}"), "label": n, "group": "Local, hors-ligne (Ollama)"}));
        }
    }
    if claude_credentials().is_some() {
        out.push(json!({"id": "claude:", "label": cfg.llm.claude_model, "group": "Payant (Claude)"}));
    }
    out
}

/// IA proposée par défaut dans la page (`hub._default_llm`).
pub fn default_id(cfg: &Config) -> String {
    match choose(cfg).backend.as_str() {
        "litellm" => format!("litellm:{}", cfg.llm.litellm_model),
        "free" => format!("free:{}", cfg.llm.free_model),
        "ollama" => format!("ollama:{}", cfg.llm.ollama_model),
        "claude" => "claude:".into(),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_choices() {
        assert_eq!(split_llm("ollama:qwen2.5:3b"), ("ollama".into(), Some("qwen2.5:3b".into())));
        assert_eq!(split_llm("claude:"), ("claude".into(), None));
        assert_eq!(split_llm("free"), ("free".into(), None));
    }

    #[test]
    fn only_a_local_ollama_is_local() {
        let mut cfg = Config::default();
        assert!(is_local(&cfg, "ollama", None) && is_local(&cfg, "none", None));
        assert!(!is_local(&cfg, "free", None) && !is_local(&cfg, "ollama", Some("gpt-oss:120b-cloud")));
        cfg.llm.ollama_url = "http://192.168.1.20:11434".into();
        assert!(!is_local(&cfg, "ollama", None));
        cfg.llm.ollama_url = "http://[::1]:11434/".into();
        assert!(is_local(&cfg, "ollama", None));
    }

    #[test]
    fn page_choice_overrides_the_config() {
        let cfg = with_llm(&Config::default(), Some("ollama:mistral"));
        assert_eq!((cfg.llm.backend.as_str(), cfg.llm.ollama_model.as_str()), ("ollama", "mistral"));
    }
}
