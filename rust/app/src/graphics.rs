//! Linux : moins de mémoire pour le moteur web (WebKitGTK), à régler avant que GTK démarre.
//!
//! Mesuré (i7-13650HX, puce Intel + carte NVIDIA, Wayland) : page utilisable
//! en 0,47 s et 495 Mo par défaut ; **365 Mo** et 0,43 s avec les deux réglages ci-dessous.
//!
//! - Sur un PC à deux puces graphiques, WebKit charge les pilotes des deux (NVIDIA *et*
//!   Mesa, ≈ 100 Mo de plus). On lui donne seulement Mesa quand une puce Mesa existe (Intel,
//!   AMD…) : une appli de transcription n'a pas besoin de la carte de jeu. Sans puce Mesa
//!   (PC NVIDIA seul), on ne touche à rien : Mesa ferait tout calculer par le processeur.
//! - `WEBKIT_DISABLE_DMABUF_RENDERER` : le rendu partagé par DMA-BUF double la mémoire du
//!   processus de la page (≈ 120 Mo) ; sans lui, rien de visible ne change pour cette page.
//!
//! Une variable déjà posée par l'utilisateur passe toujours avant.

use std::env;
use std::fs;
use std::path::Path;

const MESA_EGL: &str = "/usr/share/glvnd/egl_vendor.d/50_mesa.json";
/// Pilotes du noyau dont le rendu passe par Mesa.
const MESA_DRIVERS: [&str; 7] = ["i915", "xe", "amdgpu", "radeon", "nouveau", "virtio_gpu", "vmwgfx"];

fn has_mesa_gpu() -> bool {
    let Ok(entries) = fs::read_dir("/sys/class/drm") else { return false };
    entries.flatten().any(|e| {
        e.file_name().to_string_lossy().starts_with("renderD")
            && fs::read_link(e.path().join("device/driver"))
                .ok()
                .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
                .is_some_and(|d| MESA_DRIVERS.contains(&d.as_str()))
    })
}

/// À appeler tout au début de `main`, avant tout fil et avant GTK.
pub fn tune() {
    if !cfg!(target_os = "linux") {
        return;
    }
    let set = |key: &str, value: &str| {
        if env::var_os(key).is_none() {
            // SAFETY : appelé au tout début de main, quand le programme n'a encore qu'un fil.
            unsafe { env::set_var(key, value) };
        }
    };
    set("WEBKIT_DISABLE_DMABUF_RENDERER", "1");
    if Path::new(MESA_EGL).is_file() && has_mesa_gpu() {
        set("__EGL_VENDOR_LIBRARY_FILENAMES", MESA_EGL);
    }
}
