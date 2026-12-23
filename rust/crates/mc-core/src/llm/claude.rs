//! Claude (API Anthropic), en HTTP direct : il n'y a pas de SDK officiel en Rust.
//! La requête :
//!
//! - la transcription part dans des blocs marqués `cache_control` : d'une question à
//!   l'autre, seul ce qui a été dit depuis est facturé plein tarif ;
//! - `output_config.effort` règle la profondeur de réflexion (`low` pendant l'appel,
//!   `high` pour la synthèse) ;
//! - `fallbacks: "default"` : si un filtre de sécurité refuse, l'API rejoue elle-même la
//!   requête sur le modèle de repli recommandé.
//!
//! Attention : la transcription part chez Anthropic. Une réunion confidentielle n'utilise
//! que l'IA locale.

use std::process::Command;
use std::time::Duration;

use serde_json::{Value, json};

use super::http::{agent, error_detail, sse_events, which};
use super::{Llm, LlmResult, Request, claude_credentials};
use crate::config::Config;

const API_VERSION: &str = "2026-10-21";
const FALLBACK_BETA: &str = "server-side-fallback-2026-07-01";
/// Jeton d'un profil `ant auth login` (et non une clé d'API).
const OAUTH_BETA: &str = "oauth-2025-04-20";
/// Comme le SDK : deux nouvelles tentatives sur 408, 409, 429, 5xx et coupure réseau.
const MAX_RETRIES: u32 = 2;

pub struct Claude {
    model: String,
    last_model: String,
    /// Adresse de l'API (`ANTHROPIC_BASE_URL`, sinon l'API d'Anthropic).
    base: String,
    /// Tests : clé donnée directement au lieu des variables d'environnement.
    key: Option<String>,
}

enum Auth {
    ApiKey(String),
    Bearer(String),
    /// Profil `ant auth login` : jeton à courte durée, demandé à l'outil `ant`.
    Profile(String),
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

fn auth() -> LlmResult<Auth> {
    if let Some(k) = env("ANTHROPIC_API_KEY") {
        return Ok(Auth::ApiKey(k));
    }
    if let Some(t) = env("ANTHROPIC_AUTH_TOKEN") {
        return Ok(Auth::Bearer(t));
    }
    if claude_credentials().is_none() {
        return Err("aucune clé ANTHROPIC_API_KEY (voir docs/REUNIONS.md)".into());
    }
    let ant = which("ant").ok_or(
        "profil Anthropic trouvé, mais l'outil « ant » est introuvable : \
                                   définis plutôt ANTHROPIC_API_KEY",
    )?;
    let out = Command::new(ant)
        .args(["auth", "print-credentials", "--access-token"])
        .output()
        .map_err(|e| format!("ant auth : {e}"))?;
    let token = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if !out.status.success() || token.is_empty() {
        return Err("profil Anthropic illisible (`ant auth status` pour vérifier, ou définis ANTHROPIC_API_KEY)".into());
    }
    Ok(Auth::Profile(token))
}

/// Corps de la requête : consignes et deux derniers paquets de contexte en cache.
pub fn payload(model: &str, req: &Request) -> Value {
    let n = req.context.len();
    let mut content: Vec<Value> = req
        .context
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let mut block = json!({"type": "text", "text": c});
            // Le dernier paquet complet (relu depuis le cache) et la fin du contexte
            // (servira à la question suivante).
            if i + 2 >= n {
                block["cache_control"] = json!({"type": "ephemeral"});
            }
            block
        })
        .collect();
    content.push(json!({"type": "text", "text": req.question}));
    json!({
        "model": model,
        "max_tokens": req.max_tokens,
        "stream": true,
        "system": [{"type": "text", "text": req.system, "cache_control": {"type": "ephemeral"}}],
        "messages": [{"role": "user", "content": content}],
        "output_config": {"effort": req.effort},
        "fallbacks": "default",
    })
}

fn status_error(code: u16, model: &str, detail: &str) -> String {
    match code {
        401 => "clé Anthropic refusée (ANTHROPIC_API_KEY invalide ou révoquée)".into(),
        403 => format!("accès refusé par l'API Anthropic : {detail}"),
        404 => format!("modèle {model} introuvable pour cette clé"),
        429 => "limite de requêtes Anthropic atteinte, réessaie dans un instant".into(),
        _ => format!("erreur de l'API Anthropic ({code}) : {detail}"),
    }
}

impl Claude {
    pub fn new(cfg: &Config) -> Claude {
        let model = cfg.llm.claude_model.clone();
        let base = env("ANTHROPIC_BASE_URL").unwrap_or("https://api.anthropic.com".into());
        Claude { last_model: format!("Claude {model}"), model, base, key: None }
    }

    /// Vers une autre adresse, avec une clé donnée (tests).
    pub fn with_endpoint(model: &str, base: &str, key: &str) -> Claude {
        Claude { model: model.into(), last_model: format!("Claude {model}"), base: base.into(), key: Some(key.into()) }
    }

    fn auth(&self) -> LlmResult<Auth> {
        match &self.key {
            Some(k) => Ok(Auth::ApiKey(k.clone())),
            None => auth(),
        }
    }

    fn send(&self, body: &Value) -> LlmResult<ureq::http::Response<ureq::Body>> {
        let url = format!("{}/v1/messages", self.base.trim_end_matches('/'));
        let auth = self.auth()?;
        let mut betas = vec![FALLBACK_BETA];
        if matches!(auth, Auth::Profile(_)) {
            betas.push(OAUTH_BETA);
        }
        let mut attempt = 0;
        loop {
            let mut r =
                agent().post(&url).header("anthropic-version", API_VERSION).header("anthropic-beta", &betas.join(","));
            r = match &auth {
                Auth::ApiKey(k) => r.header("x-api-key", k),
                Auth::Bearer(t) | Auth::Profile(t) => r.header("Authorization", &format!("Bearer {t}")),
            };
            let retry = match r.send_json(body) {
                Ok(resp) if resp.status().is_success() => return Ok(resp),
                Ok(mut resp) => {
                    let code = resp.status().as_u16();
                    let wait = resp.headers().get("retry-after").and_then(|v| v.to_str().ok()?.parse::<f64>().ok());
                    let detail = error_detail(resp.body_mut());
                    if !(matches!(code, 408 | 409 | 429) || code >= 500) || attempt >= MAX_RETRIES {
                        return Err(status_error(code, &self.model, &detail));
                    }
                    wait
                }
                Err(_) if attempt < MAX_RETRIES => None,
                Err(_) => return Err("API Anthropic injoignable (connexion internet ?)".into()),
            };
            attempt += 1;
            let delay = retry.unwrap_or(0.5 * 2f64.powi(attempt as i32)).min(30.0);
            std::thread::sleep(Duration::from_secs_f64(delay));
        }
    }
}

impl Llm for Claude {
    fn name(&self) -> String {
        format!("Claude {}", self.model)
    }

    fn last_model(&self) -> String {
        self.last_model.clone()
    }

    /// 1M de jetons de contexte : toute la réunion tient.
    fn context_words(&self) -> Option<usize> {
        None
    }

    fn start(&mut self) -> LlmResult<()> {
        self.auth().map(|_| ())
    }

    fn stream(&mut self, req: &Request, on_text: &mut dyn FnMut(&str)) -> LlmResult<()> {
        let resp = self.send(&payload(&self.model, req))?;
        let mut stop_reason = String::new();
        let mut served_by = None;
        sse_events(resp.into_body().into_reader(), "Claude", |msg| {
            match msg["type"].as_str().unwrap_or_default() {
                "message_start" => served_by = msg["message"]["model"].as_str().map(String::from),
                "content_block_delta" if msg["delta"]["type"] == "text_delta" => {
                    if let Some(t) = msg["delta"]["text"].as_str() {
                        on_text(t);
                    }
                }
                "message_delta" => {
                    if let Some(r) = msg["delta"]["stop_reason"].as_str() {
                        stop_reason = r.into();
                    }
                }
                "error" => {
                    let e = &msg["error"];
                    return Err(match e["type"].as_str() {
                        Some("overloaded_error") => "API Anthropic surchargée, réessaie dans un instant".into(),
                        _ => format!("erreur de l'API Anthropic : {}", e["message"].as_str().unwrap_or("inconnue")),
                    });
                }
                "message_stop" => return Ok(false),
                _ => {}
            }
            Ok(true)
        })?;
        if let Some(m) = served_by {
            self.last_model = format!("Claude {m}");
        }
        match stop_reason.as_str() {
            "refusal" => Err("Claude a refusé de répondre à cette demande".into()),
            "max_tokens" => {
                on_text("\n[réponse tronquée : limite de longueur atteinte]");
                Ok(())
            }
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_caches_the_system_and_the_last_two_chunks() {
        let req = Request {
            system: "S".into(),
            context: vec!["a".into(), "b".into(), "c".into()],
            question: "Q".into(),
            max_tokens: 100,
            effort: "high".into(),
        };
        let p = payload("claude-opus-5-5", &req);
        let content = p["messages"][0]["content"].as_array().unwrap();
        let cached: Vec<bool> = content.iter().map(|b| b.get("cache_control").is_some()).collect();
        assert_eq!(cached, [false, true, true, false]);
        assert_eq!(content[3]["text"], "Q");
        assert_eq!(p["system"][0]["cache_control"]["type"], "ephemeral");
        assert_eq!(p["output_config"]["effort"], "high");
        assert_eq!(p["fallbacks"], "default");
        assert!(p.get("temperature").is_none());
    }
}
