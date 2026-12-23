//! Enregistrement : webcam (V4L2) ou écran, avec le bon outil selon
//! la session graphique. La vidéo est gardée brute (pleine zone, ni recadrage ni miroir) :
//! tout se décide ensuite à l'analyse et à la construction.
//!
//! | session                  | outil                                              |
//! |--------------------------|----------------------------------------------------|
//! | X11                      | ffmpeg x11grab (+ slop pour choisir une zone)      |
//! | Wayland wlroots          | wf-recorder (+ slurp) : Sway, Hyprland, River…     |
//! | Wayland GNOME / KDE…     | gpu-screen-recorder via le portail du bureau       |

use std::collections::HashMap;
use std::io::{Read, Seek};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use regex::Regex;

use super::media::{CANCELLED, Say, file_name, meta_write, need};
use crate::args;
use crate::config::Camera;

const PORTAL_DESKTOPS: [&str; 6] = ["GNOME", "KDE", "Unity", "Pantheon", "Budgie", "COSMIC"];

/// x11 | wlroots | portal, selon la session graphique (ou le réglage).
pub fn screen_backend(cfg: &Camera, env: &HashMap<String, String>) -> Result<String, String> {
    if !cfg.screen_backend.is_empty() {
        return Ok(cfg.screen_backend.clone());
    }
    let get = |k: &str| env.get(k).cloned().unwrap_or_default();
    let mut session = get("XDG_SESSION_TYPE");
    if session.is_empty() && !get("WAYLAND_DISPLAY").is_empty() {
        session = "wayland".into();
    }
    if session.is_empty() && !get("DISPLAY").is_empty() {
        session = "x11".into();
    }
    match session.as_str() {
        "x11" => Ok("x11".into()),
        // GNOME (Mutter) et KDE (KWin) n'exposent pas wlr-screencopy.
        "wayland" => {
            let desktop = get("XDG_CURRENT_DESKTOP");
            Ok(if PORTAL_DESKTOPS.iter().any(|d| desktop.contains(d)) { "portal" } else { "wlroots" }.into())
        }
        _ => Err("session graphique inconnue (XDG_SESSION_TYPE vide) : règle camera.screen_backend = x11, \
                  wlroots ou portal"
            .into()),
    }
}

pub fn current_env() -> HashMap<String, String> {
    std::env::vars().collect()
}

/// Programmes nécessaires à un outil de capture : (nom, indispensable).
pub fn backend_tools(backend: &str) -> &'static [(&'static str, bool)] {
    match backend {
        "x11" => &[("ffmpeg", true), ("xdpyinfo", true), ("slop", false)],
        "wlroots" => &[("wf-recorder", true), ("slurp", true)],
        "portal" => &[("gpu-screen-recorder", true)],
        _ => &[],
    }
}

/// Envoie SIGINT (le fichier est alors finalisé proprement).
fn interrupt(child: &mut std::process::Child) {
    #[cfg(unix)]
    unsafe {
        libc::kill(child.id() as libc::pid_t, libc::SIGINT);
    }
    #[cfg(not(unix))]
    let _ = child.kill();
}

/// Lance un enregistreur pendant `seconds` puis l'arrête par SIGINT. `stop` arrête plus tôt
/// en gardant ce qui est enregistré, `cancel` arrête et rend [`CANCELLED`].
pub fn run_for(cmd: &[String], seconds: f64, stop: &AtomicBool, cancel: &AtomicBool) -> Result<(), String> {
    // Sortie d'erreur dans un fichier : wf-recorder y écrit sa progression, un tube plein
    // le bloquerait.
    let mut log = tempfile_in_tmp()?;
    let mut child = Command::new(&cmd[0])
        .args(&cmd[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log.try_clone().map_err(|e| e.to_string())?)
        .spawn()
        .map_err(|e| format!("{} : {e}", cmd[0]))?;
    let deadline = Instant::now() + Duration::from_secs_f64(seconds);
    while child.try_wait().ok().flatten().is_none() && Instant::now() < deadline {
        if stop.load(Ordering::SeqCst) || cancel.load(Ordering::SeqCst) {
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    let status = match child.try_wait().ok().flatten() {
        Some(s) => s,
        None => {
            interrupt(&mut child);
            let until = Instant::now() + Duration::from_secs(15);
            loop {
                if let Some(s) = child.try_wait().ok().flatten() {
                    break s;
                }
                if Instant::now() > until {
                    let _ = child.kill();
                    break child.wait().map_err(|e| e.to_string())?;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    };
    let mut err = String::new();
    let _ = log.rewind();
    let _ = log.read_to_string(&mut err);
    if cancel.load(Ordering::SeqCst) {
        return Err(CANCELLED.into());
    }
    // 255 / 130 / signal : arrêt par SIGINT, attendu.
    #[cfg(unix)]
    let by_signal = std::os::unix::process::ExitStatusExt::signal(&status) == Some(libc::SIGINT);
    #[cfg(not(unix))]
    let by_signal = false;
    let expected = status.success() || by_signal || matches!(status.code(), Some(255 | 130));
    if !expected && let Some(last) = err.trim().lines().last() {
        let name = Path::new(&cmd[0]).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        return Err(format!("{name} : {last}"));
    }
    Ok(())
}

/// Fichier temporaire anonyme (effacé à la fermeture).
fn tempfile_in_tmp() -> Result<std::fs::File, String> {
    let path = std::env::temp_dir().join(format!("mc-capture-{}-{:?}.log", std::process::id(), Instant::now()));
    let f =
        std::fs::OpenOptions::new().read(true).write(true).create_new(true).open(&path).map_err(|e| e.to_string())?;
    let _ = std::fs::remove_file(&path);
    Ok(f)
}

/// `device` : autre source que `cfg.webcam` (la caméra virtuelle quand le mélangeur diffuse
/// la webcam en direct et la tient déjà).
#[allow(clippy::too_many_arguments)]
pub fn record_cam(
    cfg: &Camera,
    out: &Path,
    seconds: f64,
    say: Say,
    stop: &AtomicBool,
    cancel: &AtomicBool,
    device: Option<&str>,
) -> Result<(), String> {
    let ffmpeg = need("ffmpeg", "")?.display().to_string();
    let device = device.unwrap_or(&cfg.webcam);
    if !Path::new(device).exists() {
        return Err(format!("webcam {device} introuvable (liste : v4l2-ctl --list-devices)"));
    }
    say(&format!(
        "Enregistrement de {seconds:.0} s depuis {device}. Termine dans la même position qu'au début : la \
         boucle sera plus naturelle."
    ));
    // MJPEG d'abord : en 720p, le format brut des webcams USB plafonne souvent à 10 images/s
    // (mesuré : 30 i/s en MJPEG, 10 en YUYV). Webcam sans MJPEG : format par défaut.
    for fmt in [Some("mjpeg"), None] {
        let mut cmd = args![ffmpeg, "-hide_banner", "-loglevel", "error", "-nostdin", "-y", "-f", "v4l2"];
        if let Some(f) = fmt {
            cmd.extend(args!["-input_format", f]);
        }
        cmd.extend(args!["-framerate", cfg.fps, "-video_size", cfg.webcam_size, "-i", device, "-t", seconds]);
        cmd.extend(args!["-an", "-c:v", "libx264", "-preset", "veryfast", "-crf", cfg.crf, "-pix_fmt", "yuv420p"]);
        cmd.push(out.display().to_string());
        match run_for(&cmd, seconds + 5.0, stop, cancel) {
            Err(e) if e != CANCELLED && fmt.is_some() => {
                let _ = std::fs::remove_file(out);
                continue;
            }
            Err(e) => return Err(e),
            Ok(()) => {}
        }
        if std::fs::metadata(out).is_ok_and(|m| m.len() > 0) {
            break;
        }
    }
    check_output(out, "la webcam est peut-être déjà utilisée par une autre appli")?;
    meta_write(out, &[("source", "cam"), ("mirror", "0")])
}

pub fn record_screen(
    cfg: &Camera,
    out: &Path,
    seconds: f64,
    say: Say,
    region: bool,
    stop: &AtomicBool,
    cancel: &AtomicBool,
) -> Result<(), String> {
    let backend = screen_backend(cfg, &current_env())?;
    say(&format!("Capture d'écran via : {backend}"));
    let out_s = out.display().to_string();
    match backend.as_str() {
        "wlroots" => {
            need("wf-recorder", "Installe wf-recorder.")?;
            need("slurp", "Installe slurp.")?;
            say(if region {
                "Trace un rectangle autour de la zone à filmer."
            } else {
                "Clique sur l'écran à filmer."
            });
            let geom = ask(if region { &["slurp"] } else { &["slurp", "-o"] })?;
            say(&format!("Enregistrement de {seconds:.0} s ({geom}). Ne bouge pas la fenêtre de visio."));
            // -D : une image par période même si rien ne bouge (durée exacte).
            run_for(&args!["wf-recorder", "-y", "-D", "-r", cfg.fps, "-g", geom, "-f", out_s], seconds, stop, cancel)?;
        }
        "x11" => {
            let ffmpeg = need("ffmpeg", "")?.display().to_string();
            let (w, h, x, y) = if region {
                need("slop", "Installe slop.")?;
                say("Trace un rectangle autour de la zone à filmer.");
                let v: Vec<i64> =
                    ask(&["slop", "-f", "%w %h %x %y"])?.split_whitespace().filter_map(|s| s.parse().ok()).collect();
                let [w, h, x, y] = v[..] else { return Err("sélection illisible (slop)".into()) };
                (w, h, x, y)
            } else {
                need("xdpyinfo", "Installe x11-utils (Ubuntu) ou xorg-xdpyinfo (Arch).")?;
                let info = ask(&["xdpyinfo"])?;
                let m = Regex::new(r"dimensions:\s+(\d+)x(\d+)")
                    .unwrap()
                    .captures(&info)
                    .ok_or("taille de l'écran inconnue (xdpyinfo)")?;
                (m[1].parse().unwrap_or(0), m[2].parse().unwrap_or(0), 0, 0)
            };
            let (w, h) = (w / 2 * 2, h / 2 * 2); // x264 exige des dimensions paires
            say(&format!("Enregistrement de {seconds:.0} s ({w}x{h}+{x}+{y}). Ne bouge pas la fenêtre de visio."));
            let display = std::env::var("DISPLAY").unwrap_or(":0".into());
            let cmd = args![
                ffmpeg,
                "-hide_banner",
                "-loglevel",
                "error",
                "-nostdin",
                "-y",
                "-f",
                "x11grab",
                "-framerate",
                cfg.fps,
                "-video_size",
                format!("{w}x{h}"),
                "-i",
                format!("{display}+{x},{y}"),
                "-c:v",
                "libx264",
                "-preset",
                "veryfast",
                "-crf",
                cfg.crf,
                "-pix_fmt",
                "yuv420p",
                out_s
            ];
            run_for(&cmd, seconds, stop, cancel)?;
        }
        "portal" => {
            need("gpu-screen-recorder", "Installe gpu-screen-recorder (voir docs/CAMERA.md).")?;
            say("Choisis l'écran à partager dans la fenêtre du système.");
            say(&format!("Enregistrement de {seconds:.0} s. Ne bouge pas la fenêtre de visio."));
            let cmd = args!["gpu-screen-recorder", "-w", "portal", "-f", cfg.fps, "-k", "h264", "-o", out_s];
            run_for(&cmd, seconds, stop, cancel)?;
        }
        other => return Err(format!("outil de capture inconnu : {other}")),
    }
    check_output(out, "rien n'a été enregistré")?;
    // Les applis de visio affichent ton propre retour en miroir : la boucle devra être
    // retournée pour correspondre à l'image réelle de la caméra.
    meta_write(out, &[("source", "screen"), ("mirror", "1")])
}

/// Sélection interactive (slurp, slop) ou petite requête (xdpyinfo).
fn ask(cmd: &[&str]) -> Result<String, String> {
    let r = Command::new(cmd[0]).args(&cmd[1..]).output().map_err(|e| format!("{} : {e}", cmd[0]))?;
    let out = String::from_utf8_lossy(&r.stdout).trim().to_string();
    if !r.status.success() || out.is_empty() {
        return Err(if matches!(cmd[0], "slurp" | "slop") {
            "sélection annulée".into()
        } else {
            format!("{} : {}", cmd[0], String::from_utf8_lossy(&r.stderr).trim())
        });
    }
    Ok(out)
}

fn check_output(out: &Path, hint: &str) -> Result<(), String> {
    if !std::fs::metadata(out).is_ok_and(|m| m.is_file() && m.len() > 0) {
        let _ = std::fs::remove_file(out);
        return Err(format!("enregistrement vide : {hint} ({})", file_name(out)));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backend_follows_session() {
        let cfg = Camera::default();
        let env = |pairs: &[(&str, &str)]| pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        for (pairs, want) in [
            (&[("XDG_SESSION_TYPE", "x11")][..], "x11"),
            (&[("XDG_SESSION_TYPE", "wayland"), ("XDG_CURRENT_DESKTOP", "GNOME")][..], "portal"),
            (&[("XDG_SESSION_TYPE", "wayland"), ("XDG_CURRENT_DESKTOP", "sway")][..], "wlroots"),
            (&[("WAYLAND_DISPLAY", "wayland-0"), ("XDG_CURRENT_DESKTOP", "KDE")][..], "portal"),
            (&[("DISPLAY", ":0")][..], "x11"),
        ] {
            assert_eq!(screen_backend(&cfg, &env(pairs)).unwrap(), want, "{pairs:?}");
        }
        assert!(screen_backend(&cfg, &HashMap::new()).is_err());
        let forced = Camera { screen_backend: "portal".into(), ..Camera::default() };
        assert_eq!(screen_backend(&forced, &HashMap::new()).unwrap(), "portal");
    }

    #[cfg(unix)]
    #[test]
    fn run_for_stops_early_and_cancels() {
        let (stop, cancel) = (AtomicBool::new(true), AtomicBool::new(false));
        let t = Instant::now();
        run_for(&args!["sleep", "30"], 30.0, &stop, &cancel).unwrap();
        assert!(t.elapsed() < Duration::from_secs(5));
        let (stop, cancel) = (AtomicBool::new(false), AtomicBool::new(true));
        assert_eq!(run_for(&args!["sleep", "30"], 30.0, &stop, &cancel), Err(CANCELLED.into()));
    }
}
