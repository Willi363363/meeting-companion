//! IA gratuite intégrée : tes propres clés Gemini, OpenRouter, Groq, sans proxy.
//! On essaie le premier fournisseur qui a une clé ; s'il refuse
//! avant d'avoir répondu (quota, texte trop long, panne, clé invalide), on passe au suivant.

use super::http::agent;
use super::openai::{chat_payload, stream_chat};
use super::{Llm, LlmResult, Request};
use crate::store;

pub struct Provider {
    /// Identifiant court, utilisé dans les menus (« free:gemini-lite »).
    pub id: &'static str,
    pub label: &'static str,
    pub url: &'static str,
    pub key_env: &'static str,
    pub model: &'static str,
    /// Transcription envoyée au plus (mots).
    pub context_words: usize,
}

const GEMINI: &str = "https://generativelanguage.googleapis.com/v1beta/openai";

pub const PROVIDERS: [Provider; 4] = [
    Provider {
        id: "gemini-lite",
        label: "Gemini Flash-Lite",
        url: GEMINI,
        key_env: "GEMINI_API_KEY",
        model: "gemini-flash-lite-latest",
        context_words: 70_000,
    },
    Provider {
        id: "gemini",
        label: "Gemini Flash",
        url: GEMINI,
        key_env: "GEMINI_API_KEY",
        model: "gemini-flash-latest",
        context_words: 70_000,
    },
    Provider {
        id: "openrouter",
        label: "OpenRouter (gratuit)",
        url: "https://openrouter.ai/api/v1",
        key_env: "OPENROUTER_API_KEY",
        model: "nvidia/nemotron-3-ultra-550b-a55b:free",
        context_words: 70_000,
    },
    Provider {
        id: "groq",
        label: "Groq",
        url: "https://api.groq.com/openai/v1",
        key_env: "GROQ_API_KEY",
        model: "openai/gpt-oss-120b",
        context_words: 3_000,
    },
];

fn key(p: &Provider) -> String {
    store::get_key(p.key_env, &store::keys_file())
}

pub fn configured() -> Vec<&'static Provider> {
    PROVIDERS.iter().filter(|p| !key(p).is_empty()).collect()
}

fn label_of(id: &str) -> String {
    PROVIDERS.iter().find(|p| p.id == id).map_or(id.into(), |p| p.label.into())
}

pub struct FreeChain {
    only: Option<String>,
    chain: Vec<&'static Provider>,
    last_model: String,
}

impl FreeChain {
    /// `only` force un seul fournisseur (« auto » ou vide : la chaîne).
    pub fn new(only: &str) -> FreeChain {
        let only = (!only.is_empty() && only != "auto").then(|| only.to_string());
        let mut c = FreeChain { only, chain: vec![], last_model: String::new() };
        c.last_model = c.name();
        c
    }

    fn make_chain(&self) -> Vec<&'static Provider> {
        configured().into_iter().filter(|p| self.only.as_deref().is_none_or(|o| o == p.id)).collect()
    }
}

impl Llm for FreeChain {
    fn name(&self) -> String {
        match &self.only {
            Some(o) => format!("IA gratuite ({})", label_of(o)),
            None => "IA gratuite (bascule auto)".into(),
        }
    }

    fn last_model(&self) -> String {
        self.last_model.clone()
    }

    /// Le premier fournisseur décide : s'il refuse un texte trop long, le suivant essaie.
    fn context_words(&self) -> Option<usize> {
        let chain = if self.chain.is_empty() { self.make_chain() } else { self.chain.clone() };
        chain.first().map(|p| p.context_words)
    }

    fn start(&mut self) -> LlmResult<()> {
        self.chain = self.make_chain();
        if self.chain.is_empty() {
            return Err(format!(
                "aucune clé d'IA gratuite : colle une clé Gemini (gratuite) dans ⚙ Réglages, \
                                ou dans {}",
                store::keys_file().display()
            ));
        }
        Ok(())
    }

    fn stream(&mut self, req: &Request, on_text: &mut dyn FnMut(&str)) -> LlmResult<()> {
        if self.chain.is_empty() {
            self.start()?;
        }
        let mut errors = vec![];
        let words: usize = req.context.iter().map(|c| c.split_whitespace().count()).sum();
        for p in self.chain.clone() {
            if words as f64 > p.context_words as f64 * 1.2 {
                // trop long pour lui : inutile d'essayer
                errors.push(format!("{} : texte trop long", p.label));
                continue;
            }
            let sent = agent()
                .post(&format!("{}/chat/completions", p.url))
                .header("Authorization", &format!("Bearer {}", key(p)))
                .send_json(chat_payload(p.model, req));
            let resp = match sent {
                Err(e) => {
                    errors.push(format!("{} : injoignable ({e})", p.label));
                    continue;
                }
                Ok(r) if !r.status().is_success() => {
                    let reason = match r.status().as_u16() {
                        401 | 403 => "clé refusée".to_string(),
                        413 => "texte trop long".into(),
                        429 => "quota atteint".into(),
                        c => format!("erreur {c}"),
                    };
                    errors.push(format!("{} : {reason}", p.label));
                    continue;
                }
                Ok(r) => r,
            };
            self.last_model = format!("{} ({})", p.label, p.model);
            let mut started = false;
            match stream_chat(resp.into_body().into_reader(), p.label, &mut started, on_text) {
                Ok(()) => return Ok(()),
                // Réponse déjà en partie affichée : pas de relais, on le dit.
                Err(e) if started => return Err(format!("{} : réponse interrompue ({e})", p.label)),
                Err(e) => errors.push(e),
            }
        }
        Err(format!("aucune IA gratuite n'a pu répondre : {}", errors.join(" ; ")))
    }
}
