//! Services au format d'OpenAI (`/chat/completions` en SSE) : le proxy LiteLLM, et la base des
//! IA gratuites (`free.rs`).
//!
//! Attention : les offres gratuites peuvent conserver ce qu'on leur envoie. Pour une
//! réunion confidentielle, seule l'IA locale (Ollama) est utilisée.

use std::fs;

use serde_json::{Value, json};

use super::http::{agent, error_detail, sse_events};
use super::{Llm, LlmResult, Request, user_text};
use crate::config::Config;
use crate::paths;

/// ≈ 100 000 jetons : tient dans tous les modèles de la chaîne de secours sauf Groq,
/// que le proxy saute quand le contexte est trop long.
pub const LITELLM_CONTEXT_WORDS: usize = 70_000;

/// Corps de la requête, identique pour tous les services de ce format.
pub fn chat_payload(model: &str, req: &Request) -> Value {
    json!({"model": model, "stream": true, "max_tokens": req.max_tokens, "temperature": 0.3,
           "messages": [{"role": "system", "content": req.system},
                        {"role": "user", "content": user_text(req)}]})
}

/// Texte des morceaux d'une réponse en flux ; `started` passe à vrai au premier morceau.
pub fn stream_chat(
    body: impl std::io::Read,
    source: &str,
    started: &mut bool,
    on_text: &mut dyn FnMut(&str),
) -> LlmResult<()> {
    sse_events(body, source, |msg| {
        if let Some(err) = msg.get("error").filter(|e| !e.is_null()) {
            let text = err["message"].as_str().map(String::from).unwrap_or_else(|| err.to_string());
            return Err(format!("{source} : {text}"));
        }
        for choice in msg["choices"].as_array().into_iter().flatten() {
            if let Some(text) = choice["delta"]["content"].as_str().filter(|t| !t.is_empty()) {
                *started = true;
                on_text(text);
            }
        }
        Ok(true)
    })
}

pub struct LiteLlm {
    url: String,
    model: String,
    key_file: String,
    key: String,
    last_model: String,
}

impl LiteLlm {
    pub fn new(cfg: &Config, model: Option<&str>) -> LiteLlm {
        let model = model.unwrap_or(&cfg.llm.litellm_model).to_string();
        LiteLlm {
            url: cfg.llm.litellm_url.trim_end_matches('/').into(),
            last_model: format!("LiteLLM {model}"),
            model,
            key_file: cfg.llm.litellm_key_file.clone(),
            key: String::new(),
        }
    }

    /// Clé locale du proxy : variable LITELLM_MASTER_KEY, sinon le fichier configuré.
    fn read_key(&self) -> String {
        if let Ok(k) = std::env::var("LITELLM_MASTER_KEY").map(|k| k.trim().to_string())
            && !k.is_empty()
        {
            return k;
        }
        fs::read_to_string(paths::expand_user(&self.key_file)).map(|s| s.trim().into()).unwrap_or_default()
    }

    fn check(&self, mut resp: ureq::http::Response<ureq::Body>) -> LlmResult<ureq::http::Response<ureq::Body>> {
        let code = resp.status().as_u16();
        match code {
            200..=299 => Ok(resp),
            401 | 403 => Err("clé LiteLLM refusée (voir ~/.config/litellm/master-key)".into()),
            429 => {
                Err("tous les modèles gratuits ont atteint leur quota, réessaie plus tard ou passe sur Ollama".into())
            }
            _ => Err(format!("LiteLLM ({code}) : {}", error_detail(resp.body_mut()))),
        }
    }

    fn unreachable(&self) -> String {
        format!("proxy LiteLLM injoignable sur {} (systemctl --user start litellm)", self.url)
    }

    /// Modèles proposés par le proxy (menu de la page).
    pub fn models(&mut self) -> LlmResult<Vec<String>> {
        if self.key.is_empty() {
            self.key = self.read_key();
        }
        let resp = agent()
            .get(&format!("{}/models", self.url))
            .header("Authorization", &format!("Bearer {}", self.key))
            .call()
            .map_err(|_| self.unreachable())?;
        let v: Value = self.check(resp)?.body_mut().read_json().map_err(|e| format!("LiteLLM : {e}"))?;
        Ok(v["data"].as_array().into_iter().flatten().filter_map(|m| m["id"].as_str().map(String::from)).collect())
    }
}

impl Llm for LiteLlm {
    fn name(&self) -> String {
        format!("LiteLLM {}", self.model)
    }

    fn last_model(&self) -> String {
        self.last_model.clone()
    }

    fn context_words(&self) -> Option<usize> {
        Some(LITELLM_CONTEXT_WORDS)
    }

    fn start(&mut self) -> LlmResult<()> {
        self.key = self.read_key();
        if self.key.is_empty() {
            return Err(format!("clé du proxy introuvable ({})", self.key_file));
        }
        self.models().map(|_| ())
    }

    fn stream(&mut self, req: &Request, on_text: &mut dyn FnMut(&str)) -> LlmResult<()> {
        if self.key.is_empty() {
            self.start()?;
        }
        let resp = agent()
            .post(&format!("{}/chat/completions", self.url))
            .header("Authorization", &format!("Bearer {}", self.key))
            .send_json(chat_payload(&self.model, req))
            .map_err(|_| self.unreachable())?;
        let resp = self.check(resp)?;
        self.last_model = resp
            .headers()
            .get("x-litellm-model-name")
            .and_then(|h| h.to_str().ok())
            .map(|s| s.split_once('/').map_or(s, |(_, m)| m).to_string())
            .unwrap_or_else(|| self.name());
        let mut started = false;
        stream_chat(resp.into_body().into_reader(), "LiteLLM", &mut started, on_text)
    }
}
