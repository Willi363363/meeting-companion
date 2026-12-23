//! Cœur de Meeting Companion, sans interface : réglages, historique des réunions,
//! profils, clés, son, transcription, IA, caméra.

pub mod actions;
pub mod audio;
pub mod camera;
pub mod config;
pub mod diagnostic;
pub mod documents;
pub mod events;
pub mod history;
pub mod importer;
pub mod live;
pub mod llm;
pub mod meetings;
pub mod paths;
pub mod recap;
pub mod retranscribe;
pub mod share;
pub mod soundcheck;
pub mod store;
pub mod stt;
pub mod transcript;
pub mod voices;

/// Version de l'appli (celle de l'espace de travail Rust).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
