//! HTTP pour les IA : client unique, lecture des flux (SSE et JSON par ligne).

use std::io::{BufRead, BufReader, Read};
use std::sync::OnceLock;
use std::time::Duration;

use serde_json::Value;
use ureq::Agent;
use ureq::tls::{RootCerts, TlsConfig};

/// Client partagé : certificats du système (proxy d'entreprise), erreurs HTTP rendues
/// comme réponses (on lit le message d'erreur), délai long (synthèse avec Ollama : 15 min).
pub fn agent() -> &'static Agent {
    static AGENT: OnceLock<Agent> = OnceLock::new();
    AGENT.get_or_init(|| make_agent(Duration::from_secs(900)))
}

/// Même client, pour les modèles (jusqu'à 650 Mo par fichier) : 15 min ne suffisent pas
/// sur une connexion lente.
pub fn download_agent() -> &'static Agent {
    static AGENT: OnceLock<Agent> = OnceLock::new();
    AGENT.get_or_init(|| make_agent(Duration::from_secs(4 * 3600)))
}

fn make_agent(timeout: Duration) -> Agent {
    Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(timeout))
        .timeout_connect(Some(Duration::from_secs(10)))
        .tls_config(TlsConfig::builder().root_certs(RootCerts::PlatformVerifier).build())
        .user_agent(concat!("meeting-companion/", env!("CARGO_PKG_VERSION")))
        .build()
        .into()
}

/// Le service répond-il (en moins de `timeout`) ? Comme `procs.http_ok` : toute réponse
/// sans erreur HTTP compte.
pub fn http_ok(url: &str, timeout: Duration) -> bool {
    let agent: Agent = Agent::config_builder().http_status_as_error(false).timeout_global(Some(timeout)).build().into();
    agent.get(url).call().is_ok_and(|r| r.status().as_u16() < 400)
}

/// Programme présent dans le PATH.
pub fn which(cmd: &str) -> Option<std::path::PathBuf> {
    let exts: Vec<String> = if cfg!(windows) {
        std::env::var("PATHEXT").unwrap_or(".EXE;.CMD;.BAT".into()).split(';').map(str::to_lowercase).collect()
    } else {
        vec![String::new()]
    };
    std::env::split_paths(&std::env::var_os("PATH")?)
        .find_map(|dir| exts.iter().map(|e| dir.join(format!("{cmd}{e}"))).find(|p| p.is_file()))
}

/// Lignes `data:` d'un flux SSE, jusqu'à `[DONE]` ou la fin. `f` reçoit le JSON de chaque
/// ligne et peut arrêter la lecture (`Ok(false)`).
pub fn sse_events(
    body: impl Read,
    source: &str,
    mut f: impl FnMut(&Value) -> Result<bool, String>,
) -> Result<(), String> {
    for line in BufReader::new(body).lines() {
        let line = line.map_err(|e| format!("{source} : réponse interrompue ({e})"))?;
        let Some(data) = line.trim().strip_prefix("data:") else { continue };
        let data = data.trim();
        if data == "[DONE]" {
            return Ok(());
        }
        let msg: Value = serde_json::from_str(data)
            .map_err(|_| format!("{source} : réponse illisible {:?}", data.chars().take(120).collect::<String>()))?;
        if !f(&msg)? {
            return Ok(());
        }
    }
    Ok(())
}

/// Lignes JSON successives (Ollama).
pub fn json_lines(body: impl Read, mut f: impl FnMut(&Value) -> Result<bool, String>) -> Result<(), String> {
    for line in BufReader::new(body).lines() {
        let line = line.map_err(|e| format!("réponse interrompue ({e})"))?;
        if line.trim().is_empty() {
            continue;
        }
        let msg: Value = serde_json::from_str(&line).map_err(|e| format!("réponse illisible ({e})"))?;
        if !f(&msg)? {
            return Ok(());
        }
    }
    Ok(())
}

/// Texte d'erreur d'une réponse (début du corps), pour les messages.
pub fn error_detail(body: &mut ureq::Body) -> String {
    let text = body.read_to_string().unwrap_or_default();
    match serde_json::from_str::<Value>(&text) {
        Ok(v) => v["error"]["message"].as_str().or(v["error"].as_str()).map(String::from).unwrap_or(text),
        Err(_) => text,
    }
    .chars()
    .take(300)
    .collect()
}
