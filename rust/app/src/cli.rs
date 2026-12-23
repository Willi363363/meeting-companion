//! Ligne de commande (docs/adr/0002-rust-tauri.md) : tout se fait dans la fenêtre, sauf ce qui sert
//! sans elle.
//!
//! ```text
//! meeting-companion                 ouvre la fenêtre
//! meeting-companion away | back     « Je m'absente » / « Je suis de retour » (raccourcis clavier du bureau)
//! meeting-companion stop            arrête la diffusion (la caméra virtuelle reste, prête)
//! meeting-companion diagnostic      vérifie l'installation et écrit le fichier à envoyer
//! meeting-companion --version
//! ```

use mc_core::camera::{mixer, vcam};
use mc_core::config::Config;
use mc_core::{VERSION, diagnostic};

const HELP: &str = "Meeting Companion : transcription de réunions avec l'IA, et caméra.

  meeting-companion                 ouvre la fenêtre
  meeting-companion away            je m'absente : la caméra virtuelle passe sur ta boucle
  meeting-companion back            je suis de retour : la caméra virtuelle repasse sur ta webcam
  meeting-companion stop            arrête la diffusion (le voyant de la webcam s'éteint)
  meeting-companion diagnostic      vérifie l'installation et écrit le fichier à envoyer
  meeting-companion --version       version

Tout le reste se fait dans la fenêtre. « away », « back » et « stop » marchent fenêtre fermée :
associe-les à des raccourcis clavier dans les réglages du bureau.";

/// Ce que demande la ligne de commande : la fenêtre, ou une commande (code de sortie).
pub enum Run {
    Window,
    Exit(i32),
}

fn config() -> Result<Config, i32> {
    Config::load().map_err(|e| {
        eprintln!("Réglages illisibles : {e}");
        1
    })
}

pub fn run(argv: &[String]) -> Run {
    let Some(cmd) = argv.get(1).map(String::as_str) else { return Run::Window };
    // Relance avec le jeton d'activation du bureau (raise.rs) : c'est la fenêtre.
    if cmd.starts_with(crate::raise::ARG) {
        return Run::Window;
    }
    let rest = &argv[2..];
    Run::Exit(match cmd {
        // Mélangeur de la caméra virtuelle : l'appli se relance elle-même, sans fenêtre.
        mixer::SUBCOMMAND => mixer::main(rest),
        "-h" | "--help" | "help" => {
            println!("{HELP}");
            0
        }
        "-V" | "--version" | "version" => {
            println!("meeting-companion {VERSION}");
            0
        }
        "away" | "back" if rest.is_empty() => match config() {
            Ok(cfg) => away_or_back(&cfg, cmd == "away"),
            Err(code) => code,
        },
        "stop" if rest.is_empty() => match config() {
            Ok(cfg) => stop(&cfg),
            Err(code) => code,
        },
        "diagnostic" if rest.is_empty() => match config() {
            Ok(cfg) => run_diagnostic(&cfg),
            Err(code) => code,
        },
        other => {
            eprintln!("Commande inconnue : {other}\n\n{HELP}");
            2
        }
    })
}

fn away_or_back(cfg: &Config, away: bool) -> i32 {
    if !mc_core::camera::doctor::SUPPORTED {
        eprintln!("{}", mc_core::camera::doctor::UNSUPPORTED);
        return 1;
    }
    let say = |t: &str| println!("{t}");
    match vcam::set_mode(&cfg.camera, if away { "loop" } else { "live" }, &say, None) {
        Ok(st) => {
            if let Some(p) = st["pending"].as_str().filter(|p| !p.is_empty()) {
                println!(
                    "{}",
                    if p == "loop" {
                        "Bascule dès que tu prends la pose de ta boucle (8 s au plus)."
                    } else {
                        "Retour dès que ta pose rejoint celle de ta boucle (8 s au plus)."
                    }
                );
            }
            0
        }
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

/// Arrête la diffusion, lancée d'ici ou de la fenêtre ; la caméra
/// virtuelle reste (pas de mot de passe à la prochaine diffusion).
fn stop(cfg: &Config) -> i32 {
    if !vcam::stop_player(&cfg.camera, Some(&|t: &str| println!("{t}"))) {
        println!("Aucune diffusion en cours.");
    }
    0
}

fn run_diagnostic(cfg: &Config) -> i32 {
    println!("Meeting Companion {VERSION}\n\n── Réunions ──");
    let meeting = diagnostic::meeting_checks(cfg);
    for c in &meeting {
        println!("{}", c.line());
    }
    println!("\n── Caméra ──");
    let camera = diagnostic::camera_checks(cfg);
    for c in &camera {
        println!("{}", c.line());
    }
    let good = diagnostic::all_good(&meeting) && diagnostic::all_good(&camera);
    println!("\n{}", if good { "Tout est prêt." } else { "Des éléments indispensables manquent (✘)." });
    match diagnostic::write(cfg, None) {
        Ok(path) => {
            println!("\nRapport à envoyer à qui t'aide (sans transcription, synthèse ni clé) :\n  {}", path.display());
            if good { 0 } else { 1 }
        }
        Err(e) => {
            eprintln!("Rapport impossible à écrire : {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(a: &[&str]) -> Vec<String> {
        std::iter::once("meeting-companion").chain(a.iter().copied()).map(String::from).collect()
    }

    #[test]
    fn commands() {
        assert!(matches!(run(&argv(&[])), Run::Window));
        assert!(matches!(run(&argv(&["--version"])), Run::Exit(0)));
        assert!(matches!(run(&argv(&["live"])), Run::Exit(2))); // commande inconnue
        assert!(matches!(run(&argv(&["away", "boucle.mp4"])), Run::Exit(2)));
        assert!(matches!(run(&argv(&["stop", "--keep-device"])), Run::Exit(2)));
    }
}
