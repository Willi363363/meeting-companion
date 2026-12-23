//! Événements vers l'interface : des objets JSON `{type: …}`,
//! envoyés tels quels à la page.

use serde_json::{Value, json};

/// Ce qui reçoit les événements : la fenêtre (hub), ou une liste en mémoire (tests).
pub trait Sink: Send + Sync {
    fn emit(&self, event: Value);
}

pub fn log(sink: &dyn Sink, level: &str, text: impl Into<String>) {
    sink.emit(json!({"type": "log", "level": level, "text": text.into()}));
}

/// Garde les événements en mémoire (tests).
#[derive(Default)]
pub struct Collect(pub std::sync::Mutex<Vec<Value>>);

impl Sink for Collect {
    fn emit(&self, event: Value) {
        self.0.lock().unwrap().push(event);
    }
}

impl Collect {
    pub fn of(&self, kind: &str) -> Vec<Value> {
        self.0.lock().unwrap().iter().filter(|e| e["type"] == kind).cloned().collect()
    }
}
