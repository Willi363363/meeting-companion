//! Test du son en quelques secondes : le micro et le son des autres arrivent-ils ?
//! Rien n'est enregistré : on écoute `SECONDS` secondes de
//! chaque source et on ne garde que le niveau le plus fort (dBFS : 0 = saturation).

use serde_json::{Value, json};

use crate::audio::capture::{Capture, capture_tool};
use crate::audio::{FRAME_BYTES, devices};
use crate::config::Config;

pub const SECONDS: f64 = 3.0;
/// Au-dessus : une voix ou un son, pas seulement le souffle du micro.
const HEARD_DB: f64 = -45.0;

/// Niveau le plus fort sur des fenêtres de 0,3 s.
pub fn level_db(pcm: &[u8]) -> f64 {
    let x: Vec<f64> = pcm.as_chunks::<2>().0.iter().map(|b| f64::from(i16::from_le_bytes(*b))).collect();
    if x.is_empty() {
        return -90.0;
    }
    let win = 4800.min(x.len());
    let usable = if x.len() >= 4800 { x.len() / 4800 * 4800 } else { x.len() };
    let loudest = x[..usable]
        .chunks(win)
        .map(|w| (w.iter().map(|v| v * v).sum::<f64>() / w.len() as f64).sqrt())
        .fold(0.0, f64::max);
    ((20.0 * (loudest.max(1.0) / 32768.0).log10() * 10.0).round() / 10.0).max(-90.0)
}

fn listen(tool: &str, source: &str, seconds: f64) -> Value {
    let mut cap = match Capture::start(tool, source, None) {
        Ok(c) => c,
        Err(e) => return json!({"source": source, "error": e}),
    };
    let mut pcm = vec![];
    while (pcm.len() as f64) < seconds * 32000.0 {
        match cap.frame() {
            Some(f) => pcm.extend(f),
            None => break,
        }
    }
    cap.stop();
    if pcm.len() < FRAME_BYTES {
        return json!({"source": source, "error": "aucun son reçu"});
    }
    let db = level_db(&pcm);
    json!({"source": source, "db": db, "heard": db > HEARD_DB})
}

/// {"eux": {...}, "moi": {...}} : niveau de chaque source, écoutées en même temps.
pub fn measure(cfg: &Config, seconds: f64) -> Result<Value, String> {
    let devs = devices::detect(&cfg.audio)?;
    let tool = capture_tool(&cfg.audio.capture)?;
    let (eux, moi) = std::thread::scope(|s| {
        let a = s.spawn(|| listen(&tool, &devs.speaker_monitor, seconds));
        let b = s.spawn(|| listen(&tool, &devs.mic, seconds));
        (a.join().unwrap_or_default(), b.join().unwrap_or_default())
    });
    Ok(json!({"eux": eux, "moi": moi}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels() {
        assert_eq!(level_db(&[]), -90.0);
        assert_eq!(level_db(&vec![0u8; 9600]), -90.0);
        let loud: Vec<u8> =
            (0..4800).flat_map(|i| (if i % 2 == 0 { 16384i16 } else { -16384 }).to_le_bytes()).collect();
        assert_eq!(level_db(&loud), -6.0);
    }
}
