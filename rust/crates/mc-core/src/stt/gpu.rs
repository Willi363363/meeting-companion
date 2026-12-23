//! Carte graphique pour Whisper (`stt.device` : auto | gpu | cpu).
//!
//! Whisper tourne dans `mc-whisper` ; sa version carte graphique (Vulkan : NVIDIA, AMD,
//! Intel, sous Linux et Windows) est un second programme, `mc-whisper-gpu`, installé à côté
//! quand la machine a une carte. Mesuré sur une RTX 4060 : 10 min d'audio en 12 s avec
//! `large-v3-turbo`, contre 5 min sur le processeur.
//!
//! Les puces graphiques intégrées au processeur (Intel UHD, Iris…) sont plus lentes que le
//! processeur lui-même pour Whisper : le mode automatique ne prend qu'une carte dédiée, et
//! seulement sur secteur (la carte vide vite la batterie d'un portable). « gpu » force la
//! carte, sur batterie aussi ; s'il n'y a qu'une puce intégrée, il la prend.

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::Duration;

use serde_json::{Value, json};

use crate::config::Config;

pub const DEVICES: [&str; 3] = ["auto", "gpu", "cpu"];

#[derive(Debug, Clone, PartialEq)]
pub struct Gpu {
    /// Numéro pour `mc-whisper-gpu --gpu`.
    pub index: i64,
    pub name: String,
    pub integrated: bool,
    pub memory_mb: u64,
}

/// Ce que Whisper utilisera, et pourquoi (affiché dans les Réglages et le diagnostic).
#[derive(Debug, Clone, PartialEq)]
pub enum Choice {
    Gpu(Gpu),
    Cpu(String),
}

/// `mc-whisper-gpu`, à côté de `mc-whisper` (ou `MC_WHISPER_GPU_BIN`) ; absent si la machine
/// n'a pas de carte au moment de l'installation.
pub fn worker_path() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("MC_WHISPER_GPU_BIN").map(PathBuf::from).filter(|p| p.is_file()) {
        return Some(p);
    }
    let cpu = super::whisper::worker_path().ok()?;
    let gpu = cpu.with_file_name(format!("mc-whisper-gpu{}", std::env::consts::EXE_SUFFIX));
    gpu.is_file().then_some(gpu)
}

/// Cartes vues par `mc-whisper-gpu` (≈ 2 s : réveille la carte), une fois par lancement.
pub fn list() -> &'static [Gpu] {
    static GPUS: OnceLock<Vec<Gpu>> = OnceLock::new();
    GPUS.get_or_init(|| worker_path().map(|p| query(&p)).unwrap_or_default())
}

fn query(exe: &std::path::Path) -> Vec<Gpu> {
    let Ok(mut child) = Command::new(exe).arg("--list-gpus").stdout(Stdio::piped()).stderr(Stdio::null()).spawn()
    else {
        return vec![];
    };
    // Un pilote bloqué ne doit pas bloquer l'appli : 15 s au plus.
    let start = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if start.elapsed() < Duration::from_secs(15) => std::thread::sleep(Duration::from_millis(50)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return vec![];
            }
        }
    }
    let mut out = String::new();
    if let Some(mut s) = child.stdout.take() {
        let _ = std::io::Read::read_to_string(&mut s, &mut out);
    }
    parse(&out)
}

fn parse(line: &str) -> Vec<Gpu> {
    let v: Value = serde_json::from_str(line.trim()).unwrap_or_default();
    v["gpus"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|g| {
            Some(Gpu {
                index: g["index"].as_i64()?,
                name: g["name"].as_str().unwrap_or("carte graphique").trim().to_string(),
                integrated: g["integrated"].as_bool().unwrap_or(true),
                memory_mb: g["memory_mb"].as_u64().unwrap_or(0),
            })
        })
        .collect()
}

/// Branché sur secteur ? Un ordinateur sans batterie l'est toujours ; inconnu : oui.
pub fn on_mains() -> bool {
    #[cfg(target_os = "linux")]
    {
        let Ok(entries) = std::fs::read_dir("/sys/class/power_supply") else { return true };
        let (mut battery, mut plugged) = (false, false);
        for e in entries.flatten() {
            let read = |f: &str| std::fs::read_to_string(e.path().join(f)).unwrap_or_default().trim().to_string();
            match read("type").as_str() {
                "Battery" => battery = true,
                "Mains" | "USB" | "USB_C" | "USB_PD" if read("online") == "1" => plugged = true,
                _ => {}
            }
        }
        !battery || plugged
    }
    #[cfg(not(target_os = "linux"))]
    {
        true
    }
}

/// Choix pour un réglage, des cartes trouvées et de l'alimentation (sans effet de bord).
pub fn decide(device: &str, gpus: &[Gpu], mains: bool, installed: bool) -> Choice {
    let dedicated = gpus.iter().find(|g| !g.integrated);
    match device {
        "cpu" => Choice::Cpu("Processeur, comme demandé".into()),
        _ if !installed => Choice::Cpu("Processeur : la version carte graphique n'est pas installée".into()),
        "gpu" => match dedicated.or(gpus.first()) {
            Some(g) => Choice::Gpu(g.clone()),
            None => Choice::Cpu(NONE.into()),
        },
        _ => match dedicated {
            None if gpus.is_empty() => Choice::Cpu(NONE.into()),
            None => Choice::Cpu("Processeur : la puce graphique intégrée est plus lente que lui".into()),
            Some(_) if !mains => Choice::Cpu("Sur batterie : processeur, pour économiser la batterie".into()),
            Some(g) => Choice::Gpu(g.clone()),
        },
    }
}

const NONE: &str = "Processeur : aucune carte graphique compatible trouvée";

/// Choix pour la configuration, maintenant.
pub fn choose(cfg: &Config) -> Choice {
    let installed = worker_path().is_some();
    let gpus = if installed && cfg.stt.device != "cpu" { list() } else { &[] };
    decide(&cfg.stt.device, gpus, on_mains(), installed)
}

/// Pour la page (Réglages › Transcription) et le diagnostic.
pub fn status(cfg: &Config) -> Value {
    let installed = worker_path().is_some();
    let gpus = if installed { list() } else { &[] };
    let choice = decide(&cfg.stt.device, gpus, on_mains(), installed);
    json!({
        "type": "gpus",
        "installed": installed,
        "on_mains": on_mains(),
        "gpus": gpus.iter().map(|g| json!({"name": g.name, "integrated": g.integrated, "memory_mb": g.memory_mb}))
                    .collect::<Vec<_>>(),
        "using": match &choice { Choice::Gpu(g) => g.name.clone(), Choice::Cpu(_) => "processeur".into() },
        "reason": match &choice { Choice::Gpu(_) => String::new(), Choice::Cpu(why) => why.clone() },
        "battery": matches!(&choice, Choice::Cpu(w) if w.starts_with("Sur batterie")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn intel() -> Gpu {
        Gpu { index: 0, name: "Intel(R) Graphics".into(), integrated: true, memory_mb: 11698 }
    }
    fn nvidia() -> Gpu {
        Gpu { index: 1, name: "NVIDIA GeForce RTX 4060".into(), integrated: false, memory_mb: 8188 }
    }

    #[test]
    fn reads_the_worker_list() {
        let line = r#"{"gpus":[{"index":0,"integrated":true,"memory_mb":11698,"name":"Intel(R) Graphics"},
                      {"index":1,"integrated":false,"memory_mb":8188,"name":"NVIDIA GeForce RTX 4060"}]}"#;
        assert_eq!(parse(&line.replace('\n', "")), vec![intel(), nvidia()]);
        assert!(parse("").is_empty());
        assert!(parse(r#"{"gpus":[]}"#).is_empty());
    }

    #[test]
    fn auto_takes_the_dedicated_card_on_mains_only() {
        let both = [intel(), nvidia()];
        assert_eq!(decide("auto", &both, true, true), Choice::Gpu(nvidia()));
        assert!(matches!(decide("auto", &both, false, true), Choice::Cpu(w) if w.contains("batterie")));
        assert!(matches!(decide("auto", &[intel()], true, true), Choice::Cpu(w) if w.contains("intégrée")));
        assert!(matches!(decide("auto", &[], true, true), Choice::Cpu(_)));
        assert!(matches!(decide("auto", &both, true, false), Choice::Cpu(w) if w.contains("installée")));
    }

    #[test]
    fn forced_choices() {
        let both = [intel(), nvidia()];
        assert_eq!(decide("gpu", &both, false, true), Choice::Gpu(nvidia()));
        assert_eq!(decide("gpu", &[intel()], true, true), Choice::Gpu(intel()));
        assert!(matches!(decide("gpu", &[], true, true), Choice::Cpu(_)));
        assert!(matches!(decide("cpu", &both, true, true), Choice::Cpu(_)));
    }
}
