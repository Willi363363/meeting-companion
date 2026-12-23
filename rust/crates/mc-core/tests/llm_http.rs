//! Les clients d'IA contre de faux serveurs locaux qui répondent comme les vrais (mêmes
//! flux, mêmes en-têtes) : requête envoyée et lecture de la réponse, sans réseau ni clé.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::mpsc;
use std::thread;

use mc_core::config::Config;
use mc_core::llm::claude::Claude;
use mc_core::llm::ollama::Ollama;
use mc_core::llm::openai::LiteLlm;
use mc_core::llm::{Llm, Request, collect};
use serde_json::{Value, json};

struct Seen {
    path: String,
    headers: Vec<(String, String)>,
    body: Value,
}

impl Seen {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
}

/// Réponse du faux serveur : code HTTP, en-têtes, corps.
type Reply = (u16, Vec<(&'static str, &'static str)>, String);

/// Serveur d'une requête par réponse donnée ; renvoie son adresse et ce qu'il a reçu.
fn server(responses: Vec<Reply>) -> (String, mpsc::Receiver<Seen>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = format!("http://{}", listener.local_addr().unwrap());
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        for (status, headers, reply) in responses {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let path = line.split_whitespace().nth(1).unwrap_or("").to_string();
            let mut seen_headers = vec![];
            let mut length = 0;
            loop {
                let mut h = String::new();
                reader.read_line(&mut h).unwrap();
                let h = h.trim_end();
                if h.is_empty() {
                    break;
                }
                let (k, v) = h.split_once(':').unwrap();
                if k.eq_ignore_ascii_case("content-length") {
                    length = v.trim().parse().unwrap();
                }
                seen_headers.push((k.to_string(), v.trim().to_string()));
            }
            let mut buf = vec![0; length];
            reader.read_exact(&mut buf).unwrap();
            let body = serde_json::from_slice(&buf).unwrap_or(Value::Null);
            tx.send(Seen { path, headers: seen_headers, body }).unwrap();
            let mut head = format!("HTTP/1.1 {status} OK\r\ncontent-length: {}\r\nconnection: close\r\n", reply.len());
            for (k, v) in headers {
                head += &format!("{k}: {v}\r\n");
            }
            stream.write_all(format!("{head}\r\n{reply}").as_bytes()).unwrap();
        }
    });
    (addr, rx)
}

fn request() -> Request {
    Request {
        system: "Consignes".into(),
        context: vec!["TRANSCRIPTION :\n[10:00:00] Eux : bonjour".into()],
        question: "Résume.".into(),
        max_tokens: 500,
        effort: "high".into(),
    }
}

#[test]
fn litellm_streams_and_names_the_model_used() {
    let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"Bon\"}}]}\n\n\
               data: {\"choices\":[{\"delta\":{\"role\":\"assistant\"}}]}\n\n\
               data: {\"choices\":[{\"delta\":{\"content\":\"jour\"}}]}\n\ndata: [DONE]\n\n";
    let (url, seen) = server(vec![
        (
            200,
            vec![("content-type", "application/json")],
            json!({"data": [{"id": "auto"}, {"id": "gemini"}]}).to_string(),
        ),
        (
            200,
            vec![("content-type", "text/event-stream"), ("x-litellm-model-name", "gemini/gemini-flash-lite")],
            sse.into(),
        ),
    ]);
    let mut cfg = Config::default();
    cfg.llm.litellm_url = format!("{url}/v1");
    unsafe { std::env::set_var("LITELLM_MASTER_KEY", "cle-locale") }; // seul test qui la lit
    let mut ai = LiteLlm::new(&cfg, None);
    ai.start().unwrap();
    assert_eq!(seen.recv().unwrap().path, "/v1/models");
    assert_eq!(collect(&mut ai, &request(), |_| {}).unwrap(), "Bonjour");
    let chat = seen.recv().unwrap();
    assert_eq!(chat.path, "/v1/chat/completions");
    assert_eq!(chat.header("authorization"), Some("Bearer cle-locale"));
    assert_eq!(chat.body["messages"][1]["content"], "TRANSCRIPTION :\n[10:00:00] Eux : bonjour\n\nRésume.");
    assert_eq!(chat.body["stream"], true);
    assert_eq!(ai.last_model(), "gemini-flash-lite");
}

#[test]
fn claude_request_headers_and_stream() {
    let events = [
        json!({"type": "message_start", "message": {"model": "claude-opus-5-5"}}),
        json!({"type": "content_block_start", "index": 0, "content_block": {"type": "thinking", "thinking": ""}}),
        json!({"type": "content_block_delta", "index": 0, "delta": {"type": "thinking_delta", "thinking": ""}}),
        json!({"type": "content_block_delta", "index": 1, "delta": {"type": "text_delta", "text": "## Résumé"}}),
        json!({"type": "message_delta", "delta": {"stop_reason": "max_tokens"}}),
        json!({"type": "message_stop"}),
    ];
    let sse: String = events.iter().map(|e| format!("event: {}\ndata: {e}\n\n", e["type"].as_str().unwrap())).collect();
    let refusal = format!(
        "event: message_delta\ndata: {}\n\n",
        json!({"type": "message_delta", "delta": {"stop_reason": "refusal"}})
    );
    let error = format!(
        "event: error\ndata: {}\n\n",
        json!({"type": "error", "error": {"type": "overloaded_error", "message": "x"}})
    );
    let (url, seen) = server(vec![
        (200, vec![("content-type", "text/event-stream")], sse),
        (
            401,
            vec![("content-type", "application/json")],
            json!({"type": "error", "error": {"type": "authentication_error", "message": "invalid x-api-key"}})
                .to_string(),
        ),
        (200, vec![("content-type", "text/event-stream")], refusal),
        (200, vec![("content-type", "text/event-stream")], error),
    ]);
    let mut ai = Claude::with_endpoint("claude-opus-5-5", &url, "sk-test");
    let text = collect(&mut ai, &request(), |_| {}).unwrap();
    assert_eq!(text, "## Résumé\n[réponse tronquée : limite de longueur atteinte]");
    let r = seen.recv().unwrap();
    assert_eq!(r.path, "/v1/messages");
    assert_eq!(r.header("x-api-key"), Some("sk-test"));
    assert_eq!(r.header("anthropic-version"), Some("2026-10-21"));
    assert_eq!(r.header("anthropic-beta"), Some("server-side-fallback-2026-07-01"));
    assert_eq!(r.body["fallbacks"], "default");
    assert_eq!(r.body["output_config"]["effort"], "high");
    assert_eq!(r.body["messages"][0]["content"][0]["cache_control"]["type"], "ephemeral");
    assert_eq!(ai.last_model(), "Claude claude-opus-5-5");
    assert!(collect(&mut ai, &request(), |_| {}).unwrap_err().contains("clé Anthropic refusée")); // 401 : pas de nouvel essai
    assert!(collect(&mut ai, &request(), |_| {}).unwrap_err().contains("refusé de répondre"));
    assert!(collect(&mut ai, &request(), |_| {}).unwrap_err().contains("surchargée"));
}

#[test]
fn ollama_reads_json_lines() {
    let lines = [
        json!({"message": {"content": "Un "}, "done": false}),
        json!({"message": {"content": "résumé"}, "done": false}),
        json!({"message": {"content": ""}, "done": true}),
    ]
    .iter()
    .map(|l| l.to_string() + "\n")
    .collect::<String>();
    let (url, seen) = server(vec![
        (200, vec![("content-type", "application/x-ndjson")], lines),
        (200, vec![], json!({"error": "model not found"}).to_string() + "\n"),
    ]);
    let mut cfg = Config::default();
    cfg.llm.ollama_url = url;
    let mut ai = Ollama::new(&cfg, Some("qwen2.5:3b"));
    assert_eq!(collect(&mut ai, &request(), |_| {}).unwrap(), "Un résumé");
    let r = seen.recv().unwrap();
    assert_eq!(r.path, "/api/chat");
    assert_eq!(r.body["options"]["num_ctx"], 8192);
    assert_eq!(r.body["keep_alive"], "30m");
    assert!(collect(&mut ai, &request(), |_| {}).unwrap_err().contains("model not found"));
}
