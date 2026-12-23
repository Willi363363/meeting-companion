//! Choix des périphériques par `pactl` (PulseAudio, ou PipeWire avec pipewire-pulse).
//!
//! « Eux » = la source *monitor* de la sortie son : exactement ce que tu entends, quelle
//! que soit l'appli. « Moi » = le micro. Si une appli de visio joue du son ou capte le
//! micro, on suit les périphériques qu'elle utilise ; sinon ceux par défaut.
//!
//! `pactl -f json` n'existe qu'à partir de PulseAudio 16 (Ubuntu 22.04 a la 15) : on
//! retombe alors sur la sortie texte, lue avec `LC_ALL=C`.

use std::collections::BTreeMap;
use std::process::Command;

use serde_json::Value;

use crate::config::Audio;

#[derive(Debug, Clone, PartialEq)]
pub struct Devices {
    /// Ce que disent les autres.
    pub speaker_monitor: String,
    /// Ton micro.
    pub mic: String,
    /// Appli de visio détectée, s'il y en a une.
    pub app: Option<String>,
    /// Casque : le micro n'entend pas le haut-parleur, pas d'écho.
    pub headset: bool,
}

/// Nom de client de nos captures (`parec --client-name`, `ffmpeg -name`).
pub const OWN_CLIENT: &str = "meeting-companion";
/// Titre de la fenêtre, en minuscules : le nom que le moteur web donne à ses propres flux.
const OWN_WINDOW: &str = "meeting companion";
const HEADSET_HINTS: [&str; 6] = ["headphone", "headset", "casque", "bluez", "hands-free", "handsfree"];

/// Sortie au casque (jack, USB ou Bluetooth) d'après son nom, son port ou son type.
pub fn looks_like_headset(name: &str, port: &str, form_factor: &str) -> bool {
    let text = format!("{name} {port} {form_factor}").to_lowercase();
    HEADSET_HINTS.iter().any(|h| text.contains(h))
}

/// Un flux audio d'une appli (sink-input ou source-output).
#[derive(Debug, Clone, PartialEq)]
pub struct Stream {
    /// Index du périphérique utilisé.
    pub device: String,
    /// Nom de l'appli et du programme, en minuscules.
    pub app: String,
}

fn pactl(args: &[&str]) -> Result<String, String> {
    let out = Command::new("pactl")
        .args(args)
        .env("LC_ALL", "C")
        .output()
        .map_err(|_| "pactl introuvable : installe pulseaudio-utils (Ubuntu) ou libpulse (Arch)".to_string())?;
    if !out.status.success() {
        return Err("pactl ne répond pas : aucun serveur son (PipeWire/PulseAudio) n'est démarré \
                    pour cet utilisateur"
            .into());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// `pactl list sink-inputs|source-outputs` au format texte ; `key` : `Sink` ou `Source`.
pub fn parse_streams_text(text: &str, key: &str) -> Vec<Stream> {
    let mut blocks: Vec<String> = vec![];
    for line in text.trim().lines() {
        if !line.starts_with(char::is_whitespace) || blocks.is_empty() {
            blocks.push(String::new());
        }
        let b = blocks.last_mut().unwrap();
        b.push_str(line);
        b.push('\n');
    }
    let prefix = format!("{key}: ");
    blocks
        .iter()
        .filter_map(|block| {
            let dev = block.lines().find_map(|l| {
                let t = l.trim_start();
                (l.len() != t.len()).then_some(t)?.strip_prefix(&prefix)?.split_whitespace().next()
            })?;
            let names: Vec<&str> = block
                .lines()
                .filter_map(|l| {
                    let t = l.trim();
                    let rest = t
                        .strip_prefix("application.name = \"")
                        .or_else(|| t.strip_prefix("application.process.binary = \""))?;
                    rest.split('"').next()
                })
                .collect();
            Some(Stream { device: dev.into(), app: names.join(" ").to_lowercase() })
        })
        .collect()
}

/// `pactl list short sinks|sources` → {index: nom}.
pub fn parse_short(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .filter_map(|l| {
            let mut p = l.split('\t');
            Some((p.next()?.to_string(), p.next()?.to_string()))
        })
        .collect()
}

fn streams(kind: &str, key: &str) -> Result<Vec<Stream>, String> {
    let json: Option<Vec<Value>> = pactl(&["-f", "json", "list", kind])
        .ok()
        .and_then(|t| serde_json::from_str(if t.trim().is_empty() { "[]" } else { &t }).ok());
    match json {
        Some(data) => Ok(data
            .iter()
            .map(|s| {
                let v = &s[key.to_lowercase()];
                let device = v.as_str().map(String::from).unwrap_or_else(|| v.to_string());
                let props = &s["properties"];
                let app = ["application.name", "application.process.binary"]
                    .map(|k| props[k].as_str().unwrap_or("").to_string())
                    .join(" ")
                    .to_lowercase();
                Stream { device, app }
            })
            .collect()),
        None => Ok(parse_streams_text(&pactl(&["list", kind])?, key)),
    }
}

/// Nos propres flux : « meeting-companion » contient « meet », sans être un appel Google Meet.
fn is_own(app: &str) -> bool {
    app.contains(OWN_CLIENT) || app.contains(OWN_WINDOW)
}

/// Premier (périphérique, appli) trouvé, dans l'ordre de préférence de `apps`.
pub fn pick_app_device(
    streams: &[Stream],
    names: &BTreeMap<String, String>,
    apps: &[String],
) -> Option<(String, String)> {
    for app in apps {
        for s in streams {
            if is_own(&s.app) {
                continue;
            }
            if s.app.contains(app.as_str())
                && let Some(name) = names.get(&s.device)
            {
                return Some((name.clone(), app.clone()));
            }
        }
    }
    None
}

/// Applis en appel : elles jouent du son ET captent un micro (une vidéo ne fait que jouer).
pub fn calls_from(playing: &[Stream], recording: &[Stream], apps: &[String]) -> Vec<String> {
    let uses = |list: &[Stream], app: &str| list.iter().any(|s| s.app.contains(app) && !is_own(&s.app));
    apps.iter().filter(|a| uses(playing, a) && uses(recording, a)).cloned().collect()
}

pub fn active_calls(apps: &[String]) -> Vec<String> {
    match (streams("sink-inputs", "Sink"), streams("source-outputs", "Source")) {
        (Ok(p), Ok(r)) => calls_from(&p, &r, apps),
        _ => vec![],
    }
}

pub fn monitor_of(sink: &str) -> String {
    if sink.ends_with(".monitor") { sink.into() } else { format!("{sink}.monitor") }
}

fn is_headset(sink: &str) -> bool {
    let Ok(text) = pactl(&["-f", "json", "list", "sinks"]) else { return looks_like_headset(sink, "", "") };
    let Ok(Value::Array(sinks)) = serde_json::from_str::<Value>(&text) else { return looks_like_headset(sink, "", "") };
    for s in sinks {
        if s["name"] == sink {
            let port = s["active_port"].as_str().unwrap_or("");
            let form = s["properties"]["device.form_factor"].as_str().unwrap_or("");
            return looks_like_headset(sink, port, form);
        }
    }
    looks_like_headset(sink, "", "")
}

pub fn detect(cfg: &Audio) -> Result<Devices, String> {
    let mut app = None;
    let mut speaker = cfg.speaker.clone();
    if speaker.is_empty() {
        let found = pick_app_device(
            &streams("sink-inputs", "Sink")?,
            &parse_short(&pactl(&["list", "short", "sinks"])?),
            &cfg.apps,
        );
        match found {
            Some((dev, a)) => (speaker, app) = (dev, Some(a)),
            None => speaker = pactl(&["get-default-sink"])?.trim().into(),
        }
    }
    let mut mic = cfg.mic.clone();
    if mic.is_empty() {
        let found = pick_app_device(
            &streams("source-outputs", "Source")?,
            &parse_short(&pactl(&["list", "short", "sources"])?),
            &cfg.apps,
        );
        match found {
            Some((dev, a)) if !dev.ends_with(".monitor") => {
                mic = dev;
                app = app.or(Some(a));
            }
            _ => mic = pactl(&["get-default-source"])?.trim().into(),
        }
    }
    if speaker.is_empty() {
        return Err("aucune sortie son trouvée (pactl get-default-sink est vide)".into());
    }
    let sink = speaker.strip_suffix(".monitor").unwrap_or(&speaker).to_string();
    Ok(Devices { speaker_monitor: monitor_of(&speaker), mic, app, headset: is_headset(&sink) })
}

/// Périphériques par index (`pactl list short`) : {index: nom}.
pub type ByIndex = BTreeMap<String, String>;

/// (sorties, entrées) disponibles, pour les menus de la page.
pub fn list_all() -> Result<(ByIndex, ByIndex), String> {
    Ok((parse_short(&pactl(&["list", "short", "sinks"])?), parse_short(&pactl(&["list", "short", "sources"])?)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: &str = "Sink Input #42\n\tDriver: PipeWire\n\tSink: 3\n\tProperties:\n\t\t\
application.name = \"Microsoft Teams\"\n\t\tapplication.process.binary = \"teams\"\n\
Sink Input #43\n\tSink: 4\n\tProperties:\n\t\tapplication.name = \"meeting-companion\"\n";

    #[test]
    fn reads_the_text_format_and_follows_the_call_app() {
        let s = parse_streams_text(TEXT, "Sink");
        assert_eq!(
            s,
            vec![
                Stream { device: "3".into(), app: "microsoft teams teams".into() },
                Stream { device: "4".into(), app: "meeting-companion".into() }
            ]
        );
        let names = parse_short("3\talsa_output.usb-headset\tPipeWire\n4\tautre\n");
        let apps: Vec<String> = ["meet", "teams"].map(String::from).to_vec();
        // « meet » ne doit pas désigner nos propres flux (« meeting-companion »).
        assert_eq!(pick_app_device(&s, &names, &apps), Some(("alsa_output.usb-headset".into(), "teams".into())));
        assert_eq!(calls_from(&s, &s, &apps), ["teams"]);
        assert_eq!(calls_from(&s, &[], &apps), Vec::<String>::new());
        assert!(is_own("meeting companion webkitwebprocess") && !is_own("google meet"));
    }

    #[test]
    fn monitors_and_headsets() {
        assert_eq!(monitor_of("alsa_output.pci"), "alsa_output.pci.monitor");
        assert_eq!(monitor_of("x.monitor"), "x.monitor");
        assert!(looks_like_headset("bluez_output.AA", "", ""));
        assert!(looks_like_headset("alsa_output.pci", "analog-output-headphones", ""));
        assert!(!looks_like_headset("alsa_output.pci", "analog-output-speaker", "internal"));
    }
}
