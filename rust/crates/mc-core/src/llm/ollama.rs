//! Ollama : IA 100 % locale, hors-ligne, démarrée à la demande et arrêtée à la fin.
//! Priorité basse (`nice`) : la transcription passe avant.

use std::fs::File;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::http::{agent, http_ok, json_lines, which};
use super::{Llm, LlmResult, Request, user_text};
use crate::config::Config;

/// ≈ 1,4 jeton par mot en français ; on garde ≈ 1 500 jetons pour consignes et réponse.
const TOKENS_PER_WORD: f64 = 1.4;

pub struct Ollama {
    url: String,
    model: String,
    ctx: i64,
    threads: i64,
    log: std::path::PathBuf,
    proc: Option<Child>,
}

impl Ollama {
    pub fn new(cfg: &Config, model: Option<&str>) -> Ollama {
        Ollama {
            url: cfg.llm.ollama_url.trim_end_matches('/').into(),
            model: model.unwrap_or(&cfg.llm.ollama_model).into(),
            ctx: cfg.llm.ollama_ctx,
            threads: cfg.llm.ollama_threads,
            log: cfg.data_dir.join("ollama.log"),
            proc: None,
        }
    }

    /// Modèles installés (menu de la page).
    pub fn models(&self) -> LlmResult<Vec<String>> {
        let mut r = agent().get(&format!("{}/api/tags", self.url)).call().map_err(|e| e.to_string())?;
        let v: Value = r.body_mut().read_json().map_err(|e| e.to_string())?;
        Ok(v["models"].as_array().into_iter().flatten().filter_map(|m| m["name"].as_str().map(String::from)).collect())
    }

    fn ensure_server(&mut self) -> LlmResult<()> {
        let version = format!("{}/api/version", self.url);
        if http_ok(&version, Duration::from_secs(1)) {
            return Ok(());
        }
        if which("ollama").is_none() {
            return Err("ollama introuvable (voir README § Installation)".into());
        }
        let _ = std::fs::create_dir_all(self.log.parent().unwrap_or(&self.log));
        let log = File::create(&self.log).map_err(|e| format!("journal d'Ollama : {e}"))?;
        let mut cmd = if cfg!(unix) && which("nice").is_some() {
            let mut c = Command::new("nice");
            c.args(["-n", "10", "ollama", "serve"]);
            c
        } else {
            let mut c = Command::new("ollama");
            c.arg("serve");
            c
        };
        // Groupe à part : à l'arrêt, ses sous-programmes (llama-server, qui tient le modèle en
        // mémoire et sur la carte graphique) partent avec lui.
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
        let child = cmd
            .env("OLLAMA_MAX_LOADED_MODELS", "1")
            .env("OLLAMA_NUM_PARALLEL", "1")
            .stdin(Stdio::null())
            .stdout(log.try_clone().map_err(|e| e.to_string())?)
            .stderr(log)
            .spawn()
            .map_err(|e| format!("ollama ne démarre pas : {e}"))?;
        self.proc = Some(child);
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            if http_ok(&version, Duration::from_secs(1)) {
                return Ok(());
            }
            if let Some(Ok(Some(_))) = self.proc.as_mut().map(Child::try_wait) {
                return Err(format!("ollama s'est arrêté au démarrage (voir {})", self.log.display()));
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        Err(format!("ollama ne répond pas après 30 s (voir {})", self.log.display()))
    }

    fn has_model(&self) -> LlmResult<bool> {
        let names = self.models()?;
        Ok(names.iter().any(|n| *n == self.model || *n == format!("{}:latest", self.model)))
    }

    fn messages(req: &Request) -> Value {
        json!([{"role": "system", "content": req.system}, {"role": "user", "content": user_text(req)}])
    }

    fn options(&self, max_tokens: u32) -> Value {
        json!({"num_ctx": self.ctx, "temperature": 0.3, "num_predict": max_tokens, "num_thread": self.threads})
    }
}

impl Llm for Ollama {
    fn name(&self) -> String {
        format!("Ollama {}", self.model)
    }

    fn context_words(&self) -> Option<usize> {
        Some((((self.ctx - 1500) as f64 / TOKENS_PER_WORD) as usize).max(500))
    }

    fn start(&mut self) -> LlmResult<()> {
        self.ensure_server()?;
        if !self.has_model()? {
            return Err(format!("modèle {0} absent : lance `ollama pull {0}`", self.model));
        }
        Ok(())
    }

    fn stream(&mut self, req: &Request, on_text: &mut dyn FnMut(&str)) -> LlmResult<()> {
        let payload = json!({"model": self.model, "messages": Self::messages(req), "stream": true,
                             "keep_alive": "30m", "options": self.options(req.max_tokens)});
        let resp = agent()
            .post(&format!("{}/api/chat", self.url))
            .send_json(payload)
            .map_err(|e| format!("Ollama injoignable : {e}"))?;
        json_lines(resp.into_body().into_reader(), |msg| {
            if let Some(err) = msg.get("error") {
                return Err(format!("Ollama : {}", err.as_str().map_or(err.to_string(), String::from)));
            }
            if let Some(t) = msg["message"]["content"].as_str().filter(|t| !t.is_empty()) {
                on_text(t);
            }
            Ok(!msg["done"].as_bool().unwrap_or(false))
        })
    }

    fn can_warm(&self) -> bool {
        true
    }

    /// Fait lire consignes et transcription au modèle sans rien générer : à la question
    /// suivante, il ne reste que les dernières phrases à lire.
    fn warm(&mut self, req: &Request) -> LlmResult<()> {
        let payload = json!({"model": self.model, "messages": Self::messages(req), "stream": false,
                             "keep_alive": "30m", "options": self.options(1)});
        agent().post(&format!("{}/api/chat", self.url)).send_json(payload).map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Arrêt poli puis forcé, sous-programmes compris : tuer `ollama serve` seul laissait
    /// tourner son llama-server, et chaque synthèse gardait une copie du modèle en mémoire
    /// (7 Go de la carte graphique occupés après cinq réunions, plus de place pour Whisper).
    fn stop(&mut self) {
        let Some(mut p) = self.proc.take() else { return };
        #[cfg(unix)]
        {
            let group = -(p.id() as libc::pid_t);
            unsafe { libc::kill(group, libc::SIGTERM) };
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline && matches!(p.try_wait(), Ok(None)) {
                std::thread::sleep(Duration::from_millis(100));
            }
            unsafe { libc::kill(group, libc::SIGKILL) };
        }
        #[cfg(windows)]
        {
            let _ = Command::new("taskkill")
                .args(["/T", "/F", "/PID", &p.id().to_string()])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        let _ = p.kill();
        let _ = p.wait();
    }
}

impl Drop for Ollama {
    fn drop(&mut self) {
        self.stop();
    }
}
