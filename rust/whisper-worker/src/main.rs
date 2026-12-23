//! `mc-whisper` : Whisper (whisper.cpp) dans un processus à part, piloté par l'appli.
//!
//! Pourquoi à part : whisper.cpp et onnxruntime (Parakeet, Silero, voix) embarquent chacun
//! leur copie compilée de `std::regex` ; liés dans le même programme, l'un appelle le code
//! de l'autre et le programme plante au chargement de Parakeet. À part, l'appli peut aussi
//! arrêter net un calcul trop long ou annulé.
//!
//! Lancement : `mc-whisper --model F [--language fr] [--threads N] [--audio-ctx N] [--prompt T]
//! [--cpu | --gpu N]`. `--cpu` : pas de carte graphique, même dans la version Vulkan ;
//! `--gpu N` : la carte n° N de `--list-gpus` (par défaut la première trouvée).
//! `mc-whisper --list-gpus` : une ligne `{"gpus": [{"index", "name", "integrated",
//! "memory_mb"}]}` puis arrêt (liste vide dans la version processeur).
//! Le modèle chargé, une ligne `{"ready": true}` (ou `{"error": …}` puis arrêt).
//! Ensuite, sur l'entrée : une ligne `{"op": "text"|"timed", "samples": N}` suivie de N
//! échantillons PCM 16 bits mono 16 kHz ; en sortie, une ligne
//! `{"text": …}` ou `{"parts": [[début s, fin s, texte], …]}` ou `{"error": …}`.

use std::io::{BufRead, BufReader, Read, Write};

use serde_json::{Value, json};
use whisper_rs::{FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters};

struct Options {
    model: String,
    language: String,
    threads: i32,
    audio_ctx: i32,
    prompt: Option<String>,
    cpu: bool,
    gpu: i32,
}

fn options() -> Result<Options, String> {
    let mut o = Options {
        model: String::new(),
        language: "fr".into(),
        threads: 4,
        audio_ctx: 0,
        prompt: None,
        cpu: false,
        gpu: 0,
    };
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        let mut value = || args.next().ok_or(format!("{a} : valeur manquante"));
        match a.as_str() {
            "--model" => o.model = value()?,
            "--language" => o.language = value()?,
            "--threads" => o.threads = value()?.parse().map_err(|_| "--threads : nombre attendu")?,
            "--audio-ctx" => o.audio_ctx = value()?.parse().map_err(|_| "--audio-ctx : nombre attendu")?,
            "--prompt" => o.prompt = Some(value()?).filter(|p| !p.is_empty()),
            "--cpu" => o.cpu = true,
            "--gpu" => o.gpu = value()?.parse().map_err(|_| "--gpu : nombre attendu")?,
            other => return Err(format!("option inconnue : {other}")),
        }
    }
    if o.model.is_empty() {
        return Err("--model manquant".into());
    }
    Ok(o)
}

/// Cartes graphiques vues par whisper.cpp, numérotées comme `--gpu` (whisper.cpp compte les
/// cartes dédiées et les puces intégrées, dans l'ordre du système).
fn list_gpus() -> Value {
    use whisper_rs::whisper_rs_sys as sys;
    let text = |p: *const std::os::raw::c_char| {
        if p.is_null() { String::new() } else { unsafe { std::ffi::CStr::from_ptr(p) }.to_string_lossy().into_owned() }
    };
    let mut gpus = Vec::new();
    for i in 0..unsafe { sys::ggml_backend_dev_count() } {
        let dev = unsafe { sys::ggml_backend_dev_get(i) };
        let kind = unsafe { sys::ggml_backend_dev_type(dev) };
        let integrated = kind == sys::ggml_backend_dev_type_GGML_BACKEND_DEVICE_TYPE_IGPU;
        if kind != sys::ggml_backend_dev_type_GGML_BACKEND_DEVICE_TYPE_GPU && !integrated {
            continue;
        }
        let (mut free, mut total) = (0usize, 0usize);
        unsafe { sys::ggml_backend_dev_memory(dev, &mut free, &mut total) };
        let name = text(unsafe { sys::ggml_backend_dev_description(dev) });
        let name = if name.is_empty() { text(unsafe { sys::ggml_backend_dev_name(dev) }) } else { name };
        gpus.push(json!({"index": gpus.len(), "name": name, "integrated": integrated, "memory_mb": total / (1 << 20)}));
    }
    json!({"gpus": gpus})
}

fn reply(out: &mut impl Write, v: Value) -> std::io::Result<()> {
    writeln!(out, "{v}")?;
    out.flush()
}

fn main() {
    let mut out = std::io::stdout().lock();
    if std::env::args().nth(1).as_deref() == Some("--list-gpus") {
        whisper_rs::install_logging_hooks();
        let _ = reply(&mut out, list_gpus());
        return;
    }
    let o = match options() {
        Ok(o) => o,
        Err(e) => {
            let _ = reply(&mut out, json!({"error": e}));
            std::process::exit(2);
        }
    };
    // whisper.cpp écrit son chargement sur la sortie d'erreur : on le fait taire.
    whisper_rs::install_logging_hooks();
    let mut cp = WhisperContextParameters::default();
    cp.use_gpu(!o.cpu);
    cp.gpu_device(o.gpu);
    let ctx = match WhisperContext::new_with_params(&o.model, cp) {
        Ok(c) => c,
        Err(e) => {
            let _ = reply(&mut out, json!({"error": format!("modèle illisible ({e})")}));
            std::process::exit(1);
        }
    };
    let mut state = match ctx.create_state() {
        Ok(s) => s,
        Err(e) => {
            let _ = reply(&mut out, json!({"error": e.to_string()}));
            std::process::exit(1);
        }
    };
    // Carte graphique : le tout premier calcul prépare ses programmes (≈ 8-10 s, mesuré sur
    // une RTX 4060), puis chaque phrase prend 0,1 s. Fait ici, avant « prêt » : sinon la
    // première phrase du direct dépasserait le délai du filet, qui se couperait.
    if cfg!(feature = "vulkan") && !o.cpu {
        let mut p = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
        p.set_language(Some(&o.language));
        p.set_n_threads(o.threads);
        p.set_audio_ctx(o.audio_ctx);
        p.set_print_progress(false);
        let _ = state.full(p, &vec![0.0f32; 16000]);
    }
    if reply(&mut out, json!({"ready": true})).is_err() {
        return;
    }
    let mut input = BufReader::new(std::io::stdin().lock());
    let mut line = String::new();
    loop {
        line.clear();
        if input.read_line(&mut line).unwrap_or(0) == 0 {
            return; // l'appli a fermé : fin
        }
        let Ok(req) = serde_json::from_str::<Value>(&line) else {
            let _ = reply(&mut out, json!({"error": "requête illisible"}));
            continue;
        };
        let n = req["samples"].as_u64().unwrap_or(0) as usize;
        let mut pcm = vec![0u8; n * 2];
        if input.read_exact(&mut pcm).is_err() {
            return;
        }
        let timed = req["op"] == "timed";
        let samples: Vec<f32> =
            pcm.as_chunks::<2>().0.iter().map(|b| f32::from(i16::from_le_bytes([b[0], b[1]])) / 32768.0).collect();
        let mut p = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
        p.set_language(Some(&o.language)); // « auto » : langue détectée
        p.set_n_threads(o.threads);
        p.set_audio_ctx(o.audio_ctx);
        p.set_no_context(true);
        p.set_temperature(0.0);
        p.set_temperature_inc(0.0); // pas de nouvel essai plus « créatif »
        p.set_suppress_nst(true);
        p.set_single_segment(!timed);
        p.set_print_progress(false);
        p.set_print_realtime(false);
        p.set_print_special(false);
        p.set_print_timestamps(false);
        if let Some(prompt) = &o.prompt {
            p.set_initial_prompt(prompt);
        }
        let answer = match state.full(p, &samples) {
            Err(e) => json!({"error": format!("Whisper : {e}")}),
            Ok(()) => {
                let parts: Vec<(f64, f64, String)> = state
                    .as_iter()
                    .map(|s| {
                        let text = s.to_str_lossy().map(|t| t.into_owned()).unwrap_or_default();
                        (s.start_timestamp() as f64 / 100.0, s.end_timestamp() as f64 / 100.0, text)
                    })
                    .collect();
                if timed {
                    json!({"parts": parts})
                } else {
                    let text: Vec<&str> = parts.iter().map(|p| p.2.trim()).filter(|t| !t.is_empty()).collect();
                    json!({"text": text.join(" ")})
                }
            }
        };
        if reply(&mut out, answer).is_err() {
            return;
        }
    }
}
