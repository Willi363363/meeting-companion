//! Caméra virtuelle v4l2loopback : n'importe quelle appli de visio la
//! voit comme une webcam normale, quel que soit le bureau (X11 ou Wayland).
//!
//! La diffusion est le mélangeur ([`super::mixer`]) : ta vraie webcam en direct, ou ta boucle
//! quand tu t'absentes, sans jamais couper la caméra virtuelle. Son état est dans `play.json` :
//! la fenêtre et le terminal se voient l'un l'autre.

use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::media::{Say, file_name};
use super::{mixer, pipeline};
use crate::config::Camera;
use crate::llm::http::which;

fn state_file(cfg: &Camera) -> PathBuf {
    cfg.data_dir.join("play.json")
}

fn control_file(cfg: &Camera) -> PathBuf {
    cfg.data_dir.join("mixer.json")
}

fn absence_file(cfg: &Camera) -> PathBuf {
    cfg.data_dir.join("boucle-absence.txt")
}

pub fn module_available() -> bool {
    Command::new("modinfo")
        .arg("v4l2loopback")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

pub fn module_loaded() -> bool {
    std::fs::read_to_string("/proc/modules").is_ok_and(|t| t.lines().any(|l| l.starts_with("v4l2loopback ")))
}

/// Posé par la fenêtre de l'appli : on y clique, le mot de passe doit donc être demandé par
/// une fenêtre, même si l'appli a été lancée depuis un terminal (sinon sudo l'attendrait dans
/// ce terminal, invisible, et le bouton semblerait ne rien faire).
pub static GRAPHICAL: AtomicBool = AtomicBool::new(false);

/// Programme qui lance le mélangeur (`<exe> camera.mixer …`) : l'appli elle-même par défaut.
pub static MIXER_EXE: OnceLock<PathBuf> = OnceLock::new();

/// Commande à lancer en root : sudo dans un terminal ; depuis la fenêtre, sudo sans mot de
/// passe s'il est permis, sinon pkexec, qui ouvre la fenêtre de mot de passe du bureau.
fn as_root(cmd: &[String]) -> Result<Vec<String>, String> {
    let mut out = vec![];
    if !GRAPHICAL.load(Ordering::SeqCst) && std::io::stdin().is_terminal() {
        out.push("sudo".into());
    } else if Command::new("sudo").args(["-n", "true"]).output().is_ok_and(|o| o.status.success()) {
        out.extend(["sudo".into(), "-n".into()]);
    } else if let Some(p) = which("pkexec") {
        out.push(p.display().to_string());
    } else {
        return Err("droits administrateur nécessaires : lance « meeting-companion back » dans un terminal, ou \
                    installe pkexec (polkit)"
            .into());
    }
    out.extend(cmd.iter().cloned());
    Ok(out)
}

fn modprobe(args: &[&str]) -> Vec<String> {
    let bin = if Path::new("/usr/sbin/modprobe").exists() { "/usr/sbin/modprobe" } else { "modprobe" };
    std::iter::once(bin).chain(args.iter().copied()).map(String::from).collect()
}

fn run_root(cmd: &[String]) -> Result<(), String> {
    let full = as_root(cmd)?;
    let out = Command::new(&full[0]).args(&full[1..]).output().map_err(|e| format!("{} : {e}", full[0]))?;
    if out.status.success() { Ok(()) } else { Err(String::from_utf8_lossy(&out.stderr).trim().to_string()) }
}

/// Crée la caméra virtuelle si elle n'existe pas (mot de passe administrateur).
pub fn load(cfg: &Camera, say: Say) -> Result<(), String> {
    let dev = cfg.vcam();
    if dev.exists() {
        return Ok(());
    }
    if !module_available() {
        return Err("module v4l2loopback absent (lance scripts/install.sh, voir docs/CAMERA.md)".into());
    }
    say(&format!(
        "Création de la caméra virtuelle « {} » ({}) : mot de passe administrateur demandé.",
        cfg.card_label,
        dev.display()
    ));
    // exclusive_caps=1 : indispensable pour que Chrome/Chromium (donc Teams, Meet…) la
    // reconnaisse comme une caméra.
    let nr = format!("video_nr={}", cfg.video_nr);
    let label = format!("card_label={}", cfg.card_label);
    run_root(&modprobe(&["v4l2loopback", "devices=1", &nr, &label, "exclusive_caps=1"])).map_err(|e| {
        format!(
            "modprobe a échoué{} (Secure Boot ? voir docs/CAMERA.md)",
            if e.is_empty() { e } else { format!(" : {e}") }
        )
    })?;
    for _ in 0..20 {
        // udev crée le fichier juste après
        if dev.exists() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err(format!("{} n'a pas été créé", dev.display()))
}

/// Boucle des absences : la dernière choisie, sinon la plus récente.
pub fn absence_clip(cfg: &Camera) -> Option<PathBuf> {
    let chosen = std::fs::read_to_string(absence_file(cfg)).ok().map(|t| PathBuf::from(t.trim()));
    chosen.filter(|p| p.is_file()).or_else(|| pipeline::latest_loop(cfg).ok())
}

/// Choisit la boucle des absences (pour le prochain « je m'absente »).
pub fn set_absence(cfg: &Camera, clip: &Path) -> Result<(), String> {
    if !clip.is_file() {
        return Err(format!("vidéo introuvable : {}", clip.display()));
    }
    std::fs::create_dir_all(&cfg.data_dir).map_err(|e| e.to_string())?;
    std::fs::write(absence_file(cfg), format!("{}\n", clip.display())).map_err(|e| e.to_string())
}

pub fn mixer_cmd(cfg: &Camera, mode: &str, clip: Option<&Path>, webcam: &str) -> Vec<String> {
    let exe = MIXER_EXE
        .get()
        .cloned()
        .or_else(|| std::env::current_exe().ok())
        .unwrap_or_else(|| PathBuf::from("meeting-companion"));
    crate::args![
        exe.display(),
        mixer::SUBCOMMAND,
        "--output",
        cfg.vcam().display(),
        "--webcam",
        webcam,
        "--clip",
        clip.map(|c| c.display().to_string()).unwrap_or_default(),
        "--mode",
        mode,
        "--size",
        cfg.webcam_size,
        "--fps",
        cfg.fps,
        "--fade",
        cfg.fade_s,
        "--state",
        state_file(cfg).display(),
        "--control",
        control_file(cfg).display()
    ]
}

/// Notre mélangeur, qui écrit dans cette caméra.
fn is_player(pid: u32, cfg: &Camera) -> bool {
    let Ok(raw) = std::fs::read(format!("/proc/{pid}/cmdline")) else { return false };
    let args: Vec<&[u8]> = raw.split(|&b| b == 0).collect();
    let dev = cfg.vcam().display().to_string();
    args.contains(&dev.as_bytes()) && args.contains(&mixer::SUBCOMMAND.as_bytes())
}

/// État du mélangeur s'il tourne vraiment (le fichier peut survivre à un plantage).
fn read_state(cfg: &Camera) -> Option<Value> {
    let st: Value = serde_json::from_str(&std::fs::read_to_string(state_file(cfg)).ok()?).ok()?;
    let pid = st["pid"].as_u64()? as u32;
    is_player(pid, cfg).then_some(st)
}

fn wait_state(cfg: &Camera, ok: impl Fn(&Value) -> bool, seconds: f64) -> Option<Value> {
    let until = Instant::now() + Duration::from_secs_f64(seconds);
    while Instant::now() < until {
        if let Some(st) = read_state(cfg).filter(&ok) {
            return Some(st);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    read_state(cfg)
}

fn signal(pid: u32, sig: i32) -> bool {
    #[cfg(unix)]
    unsafe {
        libc::kill(pid as libc::pid_t, sig) == 0
    }
    #[cfg(not(unix))]
    {
        let _ = (pid, sig);
        false
    }
}

#[cfg(unix)]
const SIGUSR1: i32 = libc::SIGUSR1;
#[cfg(not(unix))]
const SIGUSR1: i32 = 10;
#[cfg(unix)]
const SIGTERM: i32 = libc::SIGTERM;
#[cfg(not(unix))]
const SIGTERM: i32 = 15;
#[cfg(unix)]
const SIGKILL: i32 = libc::SIGKILL;
#[cfg(not(unix))]
const SIGKILL: i32 = 9;

/// Webcam en direct (« live ») ou boucle (« loop »), sans jamais couper la caméra virtuelle :
/// le mélangeur en place change de source ; sinon on le démarre.
pub fn set_mode(cfg: &Camera, mode: &str, say: Say, clip: Option<&Path>) -> Result<Value, String> {
    if let Some(c) = clip {
        set_absence(cfg, c)?;
    }
    let clip = clip.map(Path::to_path_buf).or_else(|| absence_clip(cfg));
    if mode == "loop" && clip.is_none() {
        return Err("aucune boucle pour tes absences : crée-en une dans l'onglet Caméra".into());
    }
    let webcam = if Path::new(&cfg.webcam).exists() { cfg.webcam.clone() } else { String::new() };
    if mode == "live" && webcam.is_empty() {
        return Err(format!(
            "webcam {} introuvable (réglage camera.webcam ; liste : v4l2-ctl --list-devices)",
            cfg.webcam
        ));
    }
    let clip_s = clip.as_ref().map(|c| c.display().to_string()).unwrap_or_default();
    let st = match read_state(cfg) {
        Some(st) => {
            std::fs::write(control_file(cfg), json!({"mode": mode, "clip": clip_s}).to_string())
                .map_err(|e| e.to_string())?;
            signal(st["pid"].as_u64().unwrap_or(0) as u32, SIGUSR1);
            wait_state(cfg, |s| s["mode"] == mode || s["error"].as_str().is_some_and(|e| !e.is_empty()), 3.0)
                .unwrap_or(json!({}))
        }
        None => {
            stop_player(cfg, None); // mélangeur sans état lisible, s'il en reste un
            load(cfg, say)?;
            std::fs::create_dir_all(&cfg.data_dir).map_err(|e| e.to_string())?;
            let log = cfg.data_dir.join("mixer.log");
            let err = std::fs::File::create(&log).map_err(|e| e.to_string())?;
            let cmd = mixer_cmd(cfg, mode, clip.as_deref(), &webcam);
            let mut c = Command::new(&cmd[0]);
            c.args(&cmd[1..]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(err);
            // Session à part : Ctrl+C dans le terminal de l'appli ne la coupe pas, et elle
            // survit à la fenêtre si on le veut.
            #[cfg(unix)]
            std::os::unix::process::CommandExt::process_group(&mut c, 0);
            let mut child = c.spawn().map_err(|e| format!("caméra virtuelle impossible : {e}"))?;
            // Le processus est suivi par son fichier d'état : on récupère seulement sa fin.
            std::thread::spawn(move || child.wait());
            match wait_state(cfg, |_| true, 8.0) {
                Some(st) => st,
                None => {
                    std::thread::sleep(Duration::from_millis(300));
                    let text = std::fs::read_to_string(&log).unwrap_or_default();
                    let last = text.trim().lines().last().unwrap_or("le mélangeur ne démarre pas").to_string();
                    return Err(format!("caméra virtuelle impossible : {last}"));
                }
            }
        }
    };
    if let Some(e) = st["error"].as_str().filter(|e| !e.is_empty()) {
        return Err(e.to_string());
    }
    say(&if mode == "live" {
        format!("Caméra en direct sur « {} ».", cfg.card_label)
    } else {
        format!("Boucle diffusée ({}) sur « {} ».", clip.as_deref().map(file_name).unwrap_or_default(), cfg.card_label)
    });
    Ok(st)
}

/// État de la diffusion : caméra créée ? en direct ou boucle ? avec quelle boucle ?
pub fn status(cfg: &Camera) -> Value {
    let playing = read_state(cfg).map(|st| {
        let clip = st["clip"].as_str().unwrap_or_default().to_string();
        json!({"mode": st["mode"].as_str().unwrap_or("loop"), "name": file_name(Path::new(&clip)), "clip": clip,
               "since": st["since"], "error": st["error"].as_str().unwrap_or_default(),
               "pending": st["pending"].as_str().unwrap_or_default()})
    });
    json!({"device": cfg.vcam().display().to_string(), "label": cfg.card_label, "exists": cfg.vcam().exists(),
           "module": module_loaded(), "playing": playing, "webcam": cfg.webcam,
           "webcam_found": Path::new(&cfg.webcam).exists(),
           "absence": absence_clip(cfg).map(|p| file_name(&p))})
}

pub fn playing(cfg: &Camera) -> bool {
    read_state(cfg).is_some()
}

/// Arrête la diffusion ; vrai si elle tournait.
pub fn stop_player(cfg: &Camera, say: Option<Say>) -> bool {
    let path = state_file(cfg);
    let mut stopped = false;
    let pid = std::fs::read_to_string(&path)
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| v["pid"].as_u64())
        .map(|p| p as u32);
    if let Some(pid) = pid.filter(|&p| is_player(p, cfg)) {
        signal(pid, SIGTERM);
        let mut gone = false;
        for _ in 0..50 {
            if !is_player(pid, cfg) {
                gone = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        if !gone {
            signal(pid, SIGKILL);
        }
        stopped = true;
        if let Some(say) = say {
            say("Diffusion arrêtée.");
        }
    }
    let _ = std::fs::remove_file(&path);
    stopped
}

/// Arrête la diffusion et supprime la caméra virtuelle.
pub fn unload(cfg: &Camera, say: Say) -> Result<(), String> {
    stop_player(cfg, Some(say));
    if module_loaded() {
        run_root(&modprobe(&["-r", "v4l2loopback"]))
            .map_err(|e| format!("suppression impossible (caméra encore ouverte par une appli de visio ?) : {e}"))?;
        say("Caméra virtuelle supprimée.");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(dir: &Path) -> Camera {
        Camera { data_dir: dir.into(), webcam: dir.join("pas-de-webcam").display().to_string(), ..Camera::default() }
    }

    #[test]
    fn set_mode_requires_a_loop_and_a_webcam() {
        let dir = tempfile::tempdir().unwrap();
        let c = cfg(dir.path());
        assert!(set_mode(&c, "loop", &|_| {}, None).unwrap_err().contains("aucune boucle"));
        assert!(set_mode(&c, "live", &|_| {}, None).unwrap_err().contains("webcam"));
    }

    #[test]
    fn absence_clip_defaults_to_latest_then_choice() {
        let dir = tempfile::tempdir().unwrap();
        let c = cfg(dir.path());
        assert_eq!(absence_clip(&c), None);
        let old = dir.path().join("capture_2026-10-20_10h00.loop.mp4");
        std::fs::write(&old, b"x").unwrap();
        std::fs::OpenOptions::new()
            .write(true)
            .open(&old)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1))
            .unwrap();
        let new = dir.path().join("capture_2026-10-25_14h03.loop.mp4");
        std::fs::write(&new, b"x").unwrap();
        assert_eq!(absence_clip(&c), Some(new)); // par défaut : la plus récente
        set_absence(&c, &old).unwrap();
        assert_eq!(absence_clip(&c), Some(old.clone()));
        assert_eq!(status(&c)["absence"], file_name(&old));
    }

    #[test]
    fn status_ignores_stale_or_foreign_pid() {
        let dir = tempfile::tempdir().unwrap();
        let c = cfg(dir.path());
        // Ce processus de test n'écrit pas dans la caméra virtuelle : pas une diffusion.
        std::fs::write(state_file(&c), json!({"pid": std::process::id(), "mode": "live"}).to_string()).unwrap();
        assert!(status(&c)["playing"].is_null());
        std::fs::write(state_file(&c), json!({"pid": 999_999_999u64, "mode": "live"}).to_string()).unwrap();
        assert!(!playing(&c));
    }

    #[test]
    fn mixer_command() {
        let c = Camera { video_nr: 9, ..Camera::default() };
        let cmd = mixer_cmd(&c, "live", Some(Path::new("/b/x.loop.mp4")), "/dev/video0");
        assert_eq!(cmd[1], mixer::SUBCOMMAND);
        let at = |k: &str| cmd[cmd.iter().position(|a| a == k).unwrap() + 1].clone();
        assert_eq!(
            (at("--output"), at("--clip"), at("--mode")),
            ("/dev/video9".into(), "/b/x.loop.mp4".into(), "live".into())
        );
        assert_eq!(at("--size"), "1280x720");
    }
}
