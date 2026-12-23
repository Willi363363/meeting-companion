//! Vérification de l'installation pour la caméra : ce qui manque et
//! comment le corriger.

use std::path::Path;

use serde_json::{Value, json};

use super::{capture, vcam};
use crate::config::Camera;
use crate::llm::http::which;

/// La caméra repose sur v4l2loopback et les signaux Unix : pas encore portée sous
/// Windows.
pub const SUPPORTED: bool = cfg!(target_os = "linux");
pub const UNSUPPORTED: &str = "La caméra n'est pas encore disponible sous Windows : elle arrive dans une prochaine \
                               version. La partie Réunion marche sans elle.";

fn check(ok: bool, label: impl Into<String>, fix: &str, required: bool) -> Value {
    json!({"ok": ok, "label": label.into(), "fix": fix, "required": required})
}

/// Décodeur H.264 de GStreamer (gst-libav) : la fenêtre (WebKitGTK) en a besoin pour lire les
/// boucles. Sans lui, il ne reste en général qu'openh264, qui ne lit pas le profil High des
/// boucles, ou les décodeurs de la carte NVIDIA, que la fenêtre n'utilise pas (graphics.rs).
fn h264_decoder() -> bool {
    let dirs = ["/usr/lib", "/usr/lib64", "/usr/lib/x86_64-linux-gnu", "/usr/lib/aarch64-linux-gnu"];
    dirs.iter().any(|d| Path::new(d).join("gstreamer-1.0/libgstlibav.so").is_file())
}

pub fn checks(cfg: &Camera) -> Vec<Value> {
    if !SUPPORTED {
        return vec![check(false, "caméra sous Windows", UNSUPPORTED, true)];
    }
    let mut out = vec![];
    for c in ["ffmpeg", "ffprobe"] {
        out.push(check(which(c).is_some(), c, "Ubuntu : sudo apt install ffmpeg · Arch : sudo pacman -S ffmpeg", true));
    }
    out.push(check(
        vcam::module_available(),
        "module v4l2loopback (caméra virtuelle)",
        "Ubuntu : sudo apt install v4l2loopback-dkms linux-headers-$(uname -r) · Arch : sudo pacman -S \
         v4l2loopback-dkms linux-headers",
        true,
    ));
    let env = capture::current_env();
    match capture::screen_backend(cfg, &env) {
        Ok(backend) => {
            let get = |k: &str| env.get(k).cloned().unwrap_or("?".into());
            out.push(check(
                true,
                format!(
                    "capture d'écran : {backend} (session {} / {})",
                    get("XDG_SESSION_TYPE"),
                    get("XDG_CURRENT_DESKTOP")
                ),
                "",
                true,
            ));
            for (tool, required) in capture::backend_tools(&backend) {
                let hint = match *tool {
                    "slop" => "pour choisir une zone (Ubuntu/Arch : slop)",
                    "xdpyinfo" => "Ubuntu : x11-utils · Arch : xorg-xdpyinfo",
                    "wf-recorder" => "sudo apt/pacman install wf-recorder",
                    "slurp" => "sudo apt/pacman install slurp",
                    "gpu-screen-recorder" => {
                        "relance scripts/install.sh (AUR sur Arch, Flathub ailleurs ; voir docs/CAMERA.md). Sans lui, \
                         la webcam marche quand même"
                    }
                    _ => "",
                };
                if *tool != "ffmpeg" {
                    out.push(check(which(tool).is_some(), *tool, hint, *required));
                }
            }
        }
        Err(e) => out.push(check(false, "capture d'écran", &e, true)),
    }
    out.push(check(
        which("pkexec").is_some() || which("sudo").is_some(),
        "pkexec ou sudo (créer la caméra virtuelle)",
        "installe polkit",
        false,
    ));
    out.push(check(
        h264_decoder(),
        "lecture des boucles dans la fenêtre (gst-libav)",
        "sans lui, l'aperçu des boucles reste noir : Ubuntu : sudo apt install gstreamer1.0-libav · \
         Arch : sudo pacman -S gst-libav",
        false,
    ));
    out.push(check(
        Path::new(&cfg.webcam).exists(),
        format!("webcam {} (caméra en direct)", cfg.webcam),
        "branche une webcam, ou règle camera.webcam (liste : v4l2-ctl --list-devices)",
        false,
    ));
    out.push(check(
        cfg.vcam().exists(),
        format!("caméra virtuelle « {} » ({})", cfg.card_label, cfg.vcam().display()),
        "créée à la première diffusion",
        false,
    ));
    for p in cfg.problems() {
        out.push(check(false, p, "corrige la section [camera] de config.toml", false));
    }
    out
}
