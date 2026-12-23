//! Le son : périphériques, capture, découpage en phrases.

pub mod capture;
pub mod devices;
pub mod vad;

/// Hz, ce qu'attendent les modèles de transcription.
pub const RATE: u32 = 16_000;
/// Échantillons par trame (30 ms).
pub const FRAME: usize = 480;
/// PCM 16 bits mono.
pub const FRAME_BYTES: usize = FRAME * 2;
pub const FRAMES_PER_S: f64 = RATE as f64 / FRAME as f64;

/// PCM 16 bits → échantillons entre -1 et 1 (octet orphelin ignoré).
pub fn samples(pcm: &[u8]) -> Vec<f32> {
    pcm.as_chunks::<2>().0.iter().map(|b| f32::from(i16::from_le_bytes([b[0], b[1]])) / 32768.0).collect()
}
