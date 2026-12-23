//! Séance de bout en bout sur une sortie son virtuelle (ignoré par défaut) : capture par
//! parec, détection de la voix, Parakeet, fichiers de la réunion. Ni ton micro ni le son
//! de ton PC ne sont écoutés.
//!
//! ```sh
//! pactl load-module module-null-sink sink_name=mc_test
//! MC_TEST_WAV=fr.wav cargo test -p mc-core --test real_session -- --ignored --nocapture
//! pactl unload-module module-null-sink
//! ```

// Réglages de test lisibles un par un.
#![allow(clippy::field_reassign_with_default)]

use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use mc_core::config::Config;
use mc_core::events::{Collect, Sink};
use mc_core::live::session::LiveSession;

#[test]
#[ignore]
fn live_session_on_a_virtual_sink() {
    let wav = std::env::var("MC_TEST_WAV").expect("MC_TEST_WAV : fichier audio de test");
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = Config::default();
    cfg.meetings_dir = dir.path().join("Reunions");
    cfg.audio.speaker = "mc_test".into();
    cfg.audio.mic = "mc_test.monitor".into();
    cfg.audio.mic_enabled = false;
    cfg.llm.backend = "none".into();
    let sink = Arc::new(Collect::default());
    let out = cfg.meetings_dir.join("2026-11-10_15h00_test");
    let session = LiveSession::new(cfg, out.clone(), sink.clone() as Arc<dyn Sink>, "");
    session.start().expect("démarrage");
    std::thread::sleep(Duration::from_secs(1));
    for _ in 0..2 {
        let ok = Command::new("paplay").args(["--device=mc_test", &wav]).status().unwrap().success();
        assert!(ok, "paplay");
        std::thread::sleep(Duration::from_millis(800));
    }
    session.note("penser au budget");
    std::thread::sleep(Duration::from_secs(1));
    assert!(session.stop().is_some());
    assert!(session.stop().is_none()); // second arrêt : rien à refaire
    for e in sink.0.lock().unwrap().iter().filter(|e| e["type"] != "partial") {
        println!("{e}");
    }
    let lines = sink.of("line");
    assert!(lines.iter().any(|l| l["who"] == "Eux" && l["text"].as_str().unwrap().contains("pays")), "{lines:?}");
    let transcript = std::fs::read_to_string(out.join("transcription.txt")).unwrap();
    println!("--- transcription.txt\n{transcript}");
    assert!(transcript.contains("Note : penser au budget"));
    let meta: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(out.join("session.json")).unwrap()).unwrap();
    println!("--- session.json\n{meta:#}");
    assert!(meta["latence"]["phrases"].as_u64().unwrap() >= 1);
    assert!(out.join("audio-eux.ogg").metadata().unwrap().len() > 1000);

    // Retranscription avec Whisper small (déjà téléchargé), voix séparées.
    let mut cfg = Config::default();
    cfg.meetings_dir = dir.path().join("Reunions");
    cfg.live.voices = true;
    let sink = Collect::default();
    let t = std::time::Instant::now();
    let done = mc_core::retranscribe::run(&cfg, &out, &sink, "small", &std::sync::atomic::AtomicBool::new(false));
    for e in sink.0.lock().unwrap().iter().filter(|e| e["type"] != "retranscribe_progress") {
        println!("{e}");
    }
    println!("retranscription en {:?}", t.elapsed());
    assert!(done.is_some());
    let after = std::fs::read_to_string(out.join("transcription.txt")).unwrap();
    println!("--- après\n{after}");
    assert!(after.contains("pays") && after.contains("Note : penser au budget"));
    assert!(out.join("transcription-direct.txt").is_file());
}

/// Arrêt pendant le chargement de la transcription : la séance ne repart pas en
/// « recording » une fois le modèle chargé (même sortie virtuelle que ci-dessus).
#[test]
#[ignore]
fn stop_while_starting() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = Config::default();
    cfg.meetings_dir = dir.path().join("Reunions");
    cfg.audio.speaker = "mc_test".into();
    cfg.audio.mic = "mc_test.monitor".into();
    cfg.audio.mic_enabled = false;
    cfg.llm.backend = "none".into();
    let sink = Arc::new(Collect::default());
    let session = LiveSession::new(cfg.clone(), cfg.meetings_dir.join("arret"), sink.clone() as Arc<dyn Sink>, "");
    let starter = {
        let s = session.clone();
        std::thread::spawn(move || s.start())
    };
    std::thread::sleep(Duration::from_millis(300)); // Parakeet se charge (≈ 1,5 s)
    let out = session.stop();
    starter.join().unwrap().expect("démarrage");
    std::thread::sleep(Duration::from_millis(500));
    let states: Vec<String> = sink.of("state").iter().map(|e| e["state"].as_str().unwrap().to_string()).collect();
    println!("{states:?}");
    assert!(out.is_some());
    assert_eq!(session.state(), "stopped");
    assert!(!states.contains(&"recording".to_string()), "{states:?}");
}

#[test]
#[ignore]
fn silero_loads_and_hears_speech() {
    use mc_core::audio::vad::Segmenter;
    let cfg = Config::default();
    let model = mc_core::stt::silero_model(&cfg).unwrap().expect("modèle Silero");
    let mut seg = Segmenter::new(&cfg.vad, Some(&model));
    assert!(seg.uses_silero(), "Silero ne se charge pas");
    let wav = std::env::var("MC_TEST_WAV").expect("MC_TEST_WAV");
    let pcm = mc_core::audio::capture::decode(std::path::Path::new(&wav)).unwrap();
    let frames: Vec<&[u8]> = pcm.chunks(mc_core::audio::FRAME_BYTES).collect();
    let voiced = frames.iter().filter(|f| seg.is_speech(f)).count();
    let silent = (0..60).filter(|_| seg.is_speech(&[0u8; mc_core::audio::FRAME_BYTES])).count();
    println!("voix : {voiced}/{} trames de parole, {silent}/60 trames de silence", frames.len());
    assert!(voiced > frames.len() / 2 && silent < 15);
}

#[test]
#[ignore]
fn engines_with_real_models() {
    use mc_core::stt::{self, Transcriber};
    let wav = std::env::var("MC_TEST_WAV").expect("MC_TEST_WAV");
    let pcm = mc_core::audio::capture::decode(std::path::Path::new(&wav)).unwrap();
    let cfg = Config::default();
    let warned = Arc::new(std::sync::Mutex::new(vec![]));
    let w = warned.clone();
    let mut engine = stt::start_engine(&cfg, Arc::new(move |m| w.lock().unwrap().push(m))).unwrap();
    println!("moteur : {} · avertissements : {:?}", engine.name(), warned.lock().unwrap());
    assert!(engine.name().contains("filet Whisper"));
    let t = std::time::Instant::now();
    println!("Parakeet : {} ({:?})", engine.transcribe(&pcm).unwrap(), t.elapsed());
    let timed = engine.transcribe_timed(&pcm).unwrap();
    let joined: String = timed.iter().map(|p| p.2.as_str()).collect();
    println!("Parakeet daté : {} morceaux, « {joined} », dernier {:?}", timed.len(), timed.last());
    assert!(joined.contains("pays") && timed.windows(2).all(|w| w[0].0 <= w[1].0));
    // Silence d'une seconde : Parakeet ne rend rien, le filet ne doit rien inventer.
    println!("silence : « {} »", engine.transcribe(&vec![0u8; 32000]).unwrap());
    let mut whisper = stt::whisper::make(&cfg, "small", 0, None).unwrap();
    whisper.start().unwrap();
    let t = std::time::Instant::now();
    let parts = whisper.transcribe_timed(&pcm).unwrap();
    println!("Whisper small daté ({:?}) : {parts:?}", t.elapsed());
    assert!(!parts.is_empty() && parts.iter().any(|p| p.2.contains("pays")));
}

/// Import d'un vrai enregistrement : copie compressée, transcription haute qualité
/// (Whisper large-v3-turbo, téléchargé au premier usage), session.json daté du fichier.
#[test]
#[ignore]
fn import_a_real_recording() {
    let wav = std::env::var("MC_TEST_WAV").expect("MC_TEST_WAV : fichier audio de test");
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = Config::default();
    cfg.meetings_dir = dir.path().join("Reunions");
    let sink = mc_core::events::Collect::default();
    let cancel = std::sync::atomic::AtomicBool::new(false);
    // MC_TEST_VOICES=1 : voix séparées, comme le bouton Importer de la fenêtre.
    let voices = std::env::var_os("MC_TEST_VOICES").is_some();
    let out = mc_core::importer::run(&cfg, std::path::Path::new(&wav), &sink, "", voices, &cancel).unwrap();
    for e in sink.0.lock().unwrap().iter() {
        println!("{e}");
    }
    let text = std::fs::read_to_string(out.join("transcription.txt")).unwrap();
    println!("{text}");
    assert!(!text.trim().is_empty(), "transcription vide");
    assert!(out.join("audio.ogg").is_file());
    let meta: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(out.join("session.json")).unwrap()).unwrap();
    assert!(meta["importe"].as_str().unwrap().ends_with(".wav"));
    assert!(out.starts_with(&cfg.meetings_dir));
}

/// Le rapport de diagnostic de cette machine, à relire avant de l'envoyer.
#[test]
#[ignore]
fn diagnostic_report() {
    print!("{}", mc_core::diagnostic::report(&Config::load().unwrap()));
}
