//! Retranscription haute qualité sur la carte graphique puis sur le processeur, avec un vrai
//! enregistrement (ignoré par défaut : il faut le modèle large-v3-turbo, mc-whisper et, pour
//! la carte, mc-whisper-gpu à côté). Mesure du temps de chaque côté.
//!
//! `MC_AUDIO=~/extrait.ogg cargo test -p mc-core --test real_gpu -- --ignored --nocapture`

// Réglages de test lisibles un par un.
#![allow(clippy::field_reassign_with_default)]

use std::fs;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use mc_core::config::Config;
use mc_core::events::Collect;
use mc_core::{retranscribe, stt};

#[test]
#[ignore]
fn retranscription_on_gpu_then_cpu() {
    let Some(audio) = std::env::var_os("MC_AUDIO") else {
        eprintln!("MC_AUDIO : chemin d'un enregistrement (ogg, wav, mp3…) à retranscrire");
        return;
    };
    let mut words = vec![];
    for device in ["gpu", "cpu"] {
        let dir = tempfile::tempdir().unwrap();
        let meeting = dir.path().join("2026-11-26_10h00_mesure");
        fs::create_dir_all(&meeting).unwrap();
        fs::copy(&audio, meeting.join("audio.ogg")).unwrap();
        let mut cfg = Config::default();
        cfg.stt.device = device.into();
        let choice = stt::gpu::choose(&cfg);
        let sink = Collect::default();
        let t0 = Instant::now();
        retranscribe::run(&cfg, &meeting, &sink, retranscribe::HQ_MODEL, &AtomicBool::new(false));
        let seconds = t0.elapsed().as_secs_f64();
        let end = &sink.of("retranscribe_end")[0];
        assert!(end["error"].is_null(), "{device} : {end}");
        let text = fs::read_to_string(meeting.join("transcription.txt")).unwrap();
        let n = text.split_whitespace().count();
        println!("{device} ({choice:?}) : {seconds:.1} s, {n} mots");
        for e in sink.of("log") {
            println!("  {}", e["text"]);
        }
        words.push(n);
    }
    // Même modèle : à peu près le même texte, carte ou processeur.
    let (a, b) = (words[0] as f64, words[1] as f64);
    assert!((a - b).abs() / b < 0.05, "écart de mots trop grand : {words:?}");
}

/// Séance en direct, filet Whisper sur la carte puis sur le processeur : même audio joué
/// dans une sortie son virtuelle (ni ton micro ni le son du PC ne sont écoutés). Affiche
/// les deux transcriptions, les phrases qui n'ont pas l'air françaises, les reprises du
/// filet et la latence.
///
/// ```sh
/// pactl load-module module-null-sink sink_name=mc_test
/// MC_TEST_WAV=extrait.wav cargo test -p mc-core --release --test real_gpu live -- --ignored --nocapture
/// pactl unload-module module-null-sink
/// ```
#[test]
#[ignore]
fn live_session_net_on_gpu_then_cpu() {
    use mc_core::events::Sink;
    use mc_core::live::session::LiveSession;
    use mc_core::stt::guard::not_french;
    use std::process::Command;
    use std::sync::Arc;
    use std::time::Duration;

    let Ok(wav) = std::env::var("MC_TEST_WAV") else {
        eprintln!("MC_TEST_WAV : fichier audio de test");
        return;
    };
    let mut results = vec![];
    for device in ["gpu", "cpu"] {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = Config::default();
        cfg.meetings_dir = dir.path().join("Reunions");
        cfg.audio.speaker = "mc_test".into();
        cfg.audio.mic = "mc_test.monitor".into();
        cfg.audio.mic_enabled = false;
        cfg.llm.backend = "none".into();
        cfg.stt.device = device.into();
        let sink = Arc::new(Collect::default());
        let out = cfg.meetings_dir.join("2026-12-09_10h00_direct");
        let session = LiveSession::new(cfg, out.clone(), sink.clone() as Arc<dyn Sink>, "");
        let t0 = Instant::now();
        session.start().expect("démarrage");
        println!("\n===== {device} : démarrage en {:.1} s", t0.elapsed().as_secs_f64());
        std::thread::sleep(Duration::from_secs(1));
        assert!(Command::new("paplay").args(["--device=mc_test", &wav]).status().unwrap().success());
        std::thread::sleep(Duration::from_secs(3));
        assert!(session.stop().is_some());
        for e in sink.of("log") {
            println!("  journal [{}] {}", e["level"].as_str().unwrap_or(""), e["text"].as_str().unwrap_or(""));
        }
        let meta: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(out.join("session.json")).unwrap()).unwrap();
        println!("  moteur : {}", meta["transcription"]);
        println!("  latence : {}", meta["latence"]);
        let lines: Vec<String> = sink.of("line").iter().filter_map(|l| l["text"].as_str().map(String::from)).collect();
        let odd: Vec<&String> = lines.iter().filter(|t| not_french(t)).collect();
        println!(
            "  {} phrases, {} mots, {} sans air français",
            lines.len(),
            lines.iter().map(|t| t.split_whitespace().count()).sum::<usize>(),
            odd.len()
        );
        for t in &odd {
            println!("    ? {t}");
        }
        println!("--- transcription.txt\n{}", fs::read_to_string(out.join("transcription.txt")).unwrap());
        results.push((meta["transcription"].as_str().unwrap_or("").to_string(), odd.len()));
    }
    assert!(results[0].0.contains("carte graphique"), "filet pas sur la carte : {}", results[0].0);
    assert!(results[1].0.contains("processeur"), "{}", results[1].0);
}
