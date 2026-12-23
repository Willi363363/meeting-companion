//! Synthèse de bout en bout avec un vrai Ollama local (ignoré par défaut : il faut Ollama
//! et le modèle de la config). `cargo test -p mc-core --test real_ollama -- --ignored --nocapture`

use std::fs;
use std::sync::atomic::AtomicBool;

use mc_core::config::Config;
use mc_core::events::Collect;
use mc_core::recap;

#[test]
#[ignore]
fn recap_with_a_local_ollama() {
    let dir = tempfile::tempdir().unwrap();
    let meeting = dir.path().join("2026-11-10_14h00");
    fs::create_dir_all(&meeting).unwrap();
    fs::write(
        meeting.join("transcription.txt"),
        "\
[14:00:02] Moi : Bonjour à tous, on fait le point sur les travaux de la salle de réunion.
[14:00:09] Eux : Oui. Le peintre est réservé, il manque encore le choix des couleurs.
[14:00:20] Moi : Je m'occupe des couleurs, je les envoie mercredi au plus tard.
[14:00:31] Eux : Très bien. Alex confirme la livraison des douze chaises demain matin.
[14:00:44] Note : penser à mesurer la porte
[14:00:52] Eux : Et pour le budget travaux, on reste sur les 1200 euros validés le mois dernier.
[14:01:05] Moi : Parfait, on part là-dessus. Il reste à décider si on change l'éclairage.
[14:01:14] Eux : On en reparle vendredi avec le propriétaire.
",
    )
    .unwrap();
    let mut cfg = Config::default();
    cfg.llm.backend = "ollama".into();
    let before = runners();
    let sink = Collect::default();
    let out = recap::generate(&cfg, &meeting, &sink, None, &AtomicBool::new(false)).unwrap();
    let end = &sink.of("recap_end")[0];
    println!("modèle : {} · {} s", sink.of("recap_start")[0]["model"], end["seconds"]);
    let text = fs::read_to_string(out.expect("pas de synthèse : voir recap_end")).unwrap();
    println!("{text}");
    assert!(text.contains("## Résumé") && text.contains("## Actions"));
    // Ollama arrêté avec son llama-server : rien ne garde le modèle en mémoire.
    assert_eq!(runners(), before, "llama-server resté en mémoire après l'arrêt d'Ollama");
}

/// Programmes llama-server d'Ollama en cours (Linux ; 0 ailleurs).
fn runners() -> usize {
    std::process::Command::new("pgrep")
        .args(["-f", "ollama/llama-server|ollama runner"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).lines().count())
        .unwrap_or(0)
}
