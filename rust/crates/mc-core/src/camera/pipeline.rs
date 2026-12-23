//! Les étapes enchaînées et la bibliothèque des boucles.
//!
//! ```text
//! enregistrement brut ──► capture.mp4 (+ capture.meta : source, miroir)
//!       ▼
//! find_tiles ─────────► capture.tiles.json / capture.tiles.png   (choix de la vignette)
//!       ▼
//! make_loop : clean ──► capture.clean.json   (problèmes, passages propres)
//!             build ──► capture.loop.mp4     (recadrage, miroir, aller-retour)
//!             verify ─► capture.loop.verify.json
//!             sheet ──► capture.loop.sheet.jpg
//! ```
//!
//! L'enregistrement est toujours gardé brut : recadrage et miroir peuvent être refaits
//! sans réenregistrer.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::UNIX_EPOCH;

use serde_json::{Value, json};

use super::media::{Say, check, file_name, meta_get, sibling};
use super::{analyze, build};
use crate::config::Camera;

pub const LOOP: &str = ".loop.mp4";

fn stamp() -> String {
    jiff::Zoned::now().strftime("%Y-%m-%d_%Hh%M").to_string()
}

/// Nouveau fichier d'enregistrement, sans jamais écraser.
pub fn new_capture(cfg: &Camera, cam: bool) -> Result<PathBuf, String> {
    std::fs::create_dir_all(&cfg.data_dir).map_err(|e| format!("{} : {e}", cfg.data_dir.display()))?;
    let base = format!("{}_{}", if cam { "webcam" } else { "capture" }, stamp());
    let mut out = cfg.data_dir.join(format!("{base}.mp4"));
    let mut i = 2;
    while out.exists() {
        out = cfg.data_dir.join(format!("{base}-{i}.mp4"));
        i += 1;
    }
    Ok(out)
}

pub fn is_screen(src: &Path) -> bool {
    meta_get(src, "source").as_deref() != Some("cam")
}

/// Vignettes de la capture d'écran, de la plus grande à la plus petite ; aperçu numéroté
/// dans `*.tiles.png`.
pub fn find_tiles(src: &Path, say: Say, cancel: &AtomicBool) -> Result<Vec<Value>, String> {
    say("Recherche des vignettes vidéo…");
    let res = analyze::detect(src, Some(&sibling(src, ".tiles.png")), say, cancel)?;
    write_json(&sibling(src, ".tiles.json"), &res)?;
    Ok(res["tiles"].as_array().cloned().unwrap_or_default())
}

fn write_json(path: &Path, v: &Value) -> Result<(), String> {
    std::fs::write(path, serde_json::to_string_pretty(v).unwrap_or_default()).map_err(|e| e.to_string())
}

/// Passage propre → boucle → vérification → planche. Renvoie la fiche de la boucle.
/// `step` reçoit le nom de l'étape en cours : clean, build, verify.
pub fn make_loop(
    cfg: &Camera,
    src: &Path,
    crop: Option<&str>,
    say: Say,
    step: &dyn Fn(&str),
    cancel: &AtomicBool,
) -> Result<Value, String> {
    step("clean");
    say("Analyse image par image (mise en page, notifications, coupures)…");
    let screen = is_screen(src);
    let res = analyze::clean(src, crop, cfg.min_clean_s, say, cancel, screen, Some(cfg.loop_s))?;
    write_json(&sibling(src, ".clean.json"), &res)?;
    let best = &res["best"];
    if best.is_null() {
        let hint =
            if screen { "sans toucher à la fenêtre de visio" } else { "en bougeant moins (ou plus longtemps)" };
        return Err(format!(
            "aucun passage calme d'au moins {:.0} s : refais un enregistrement {hint}",
            cfg.min_clean_s
        ));
    }
    check(cancel)?;

    step("build");
    let lp = sibling(src, LOOP);
    let mirror = meta_get(src, "mirror").as_deref() == Some("1");
    let start = best["start"].as_f64().unwrap_or(0.0);
    build::build_loop(cfg, src, &lp, crop, start, best["end"].as_f64(), mirror, say, cancel)?;

    step("verify");
    say("Vérification de la boucle…");
    let verdict = analyze::verify(&lp, say, cancel)?;
    write_json(&sibling(&lp, ".verify.json"), &verdict)?;
    say(if verdict["ok"] == true {
        "Boucle vérifiée."
    } else {
        "Certains contrôles ont échoué : regarde l'aperçu avant de l'utiliser."
    });
    build::sheet(&lp, &sibling(&lp, ".sheet.jpg"), cancel)?;
    build::thumbnail(&lp, &sibling(&lp, ".thumb.jpg"), cancel)?;
    Ok(loop_info(&lp))
}

// --- bibliothèque -----------------------------------------------------------------------

fn modified(p: &Path) -> f64 {
    std::fs::metadata(p)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0.0, |d| d.as_secs_f64())
}

fn size(p: &Path) -> u64 {
    std::fs::metadata(p).map_or(0, |m| m.len())
}

/// Enregistrement brut d'où vient une boucle : `x.loop.mp4` → `x.mp4`.
fn source_of(lp: &Path) -> PathBuf {
    let name = file_name(lp);
    lp.with_file_name(format!("{}.mp4", name.strip_suffix(LOOP).unwrap_or(&name)))
}

pub fn loop_info(lp: &Path) -> Value {
    let verdict: Value = std::fs::read_to_string(sibling(lp, ".verify.json"))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or(json!({}));
    let thumb = sibling(lp, ".thumb.jpg");
    if !thumb.is_file() {
        // Boucle sans vignette (fichier ajouté à la main, vignette effacée) : créée une fois.
        let _ = build::thumbnail(lp, &thumb, &AtomicBool::new(false));
    }
    let src = source_of(lp);
    let failed: Vec<&str> = verdict["checks"]
        .as_object()
        .map(|c| {
            c.iter()
                .filter(|(_, v)| v["value"].as_f64().unwrap_or(0.0) > v["limit"].as_f64().unwrap_or(f64::MAX))
                .map(|(k, _)| analyze::label(k))
                .collect()
        })
        .unwrap_or_default();
    let duration = verdict["duration"].as_f64().filter(|d| *d > 0.0).or_else(|| {
        let fps = verdict["fps"].as_f64().filter(|f| *f > 0.0)?;
        Some(verdict["frames"].as_f64()? / fps)
    });
    let sheet = sibling(lp, ".sheet.jpg");
    json!({
        "name": file_name(lp), "path": lp.display().to_string(), "size": size(lp), "modified": modified(lp),
        "duration": duration, "verified": verdict.get("ok"), "failed": failed,
        "sheet": sheet.is_file().then(|| file_name(&sheet)),
        "thumb": thumb.is_file().then(|| file_name(&thumb)),
        "source": if src.is_file() && !is_screen(&src) { "cam" } else { "screen" },
    })
}

fn files(cfg: &Camera, keep: impl Fn(&str) -> bool) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = std::fs::read_dir(&cfg.data_dir)
        .map(|d| d.filter_map(Result::ok).map(|e| e.path()).filter(|p| p.is_file() && keep(&file_name(p))).collect())
        .unwrap_or_default();
    out.sort_by(|a, b| modified(b).total_cmp(&modified(a)));
    out
}

/// Les boucles, la plus récente d'abord.
pub fn list_loops(cfg: &Camera) -> Vec<Value> {
    files(cfg, |n| n.ends_with(LOOP)).iter().map(|p| loop_info(p)).collect()
}

/// Enregistrements bruts, à réutiliser pour refaire une boucle.
pub fn list_captures(cfg: &Camera) -> Vec<Value> {
    files(cfg, |n| n.ends_with(".mp4") && !n.ends_with(LOOP) && !n.ends_with(".part.mp4"))
        .iter()
        .map(|p| {
            json!({"name": file_name(p), "size": size(p), "modified": modified(p),
                   "source": if is_screen(p) { "screen" } else { "cam" },
                   "has_loop": sibling(p, LOOP).is_file()})
        })
        .collect()
}

pub fn latest_loop(cfg: &Camera) -> Result<PathBuf, String> {
    files(cfg, |n| n.ends_with(LOOP))
        .into_iter()
        .next()
        .ok_or_else(|| format!("aucune boucle dans {} (crée-en une dans l'onglet Caméra)", cfg.data_dir.display()))
}

/// Fichier du dossier des boucles désigné par son nom (jamais en dehors).
pub fn resolve(cfg: &Camera, name: &str) -> Result<PathBuf, String> {
    let p = cfg.data_dir.join(name);
    let plain =
        !name.is_empty() && Path::new(name).file_name().is_some_and(|n| n == name) && !name.contains(['/', '\\']);
    if !plain || !p.is_file() {
        return Err(format!("fichier inconnu : {name}"));
    }
    Ok(p)
}

/// Supprime une boucle et ses fichiers (vérification, planche) ; l'enregistrement brut
/// aussi si `with_source`.
pub fn delete(cfg: &Camera, name: &str, with_source: bool) -> Result<Vec<String>, String> {
    let lp = resolve(cfg, name)?;
    if !name.ends_with(LOOP) {
        return Err(format!("pas une boucle : {name}"));
    }
    let mut victims = vec![lp.clone()];
    victims.extend([".verify.json", ".sheet.jpg", ".thumb.jpg"].iter().map(|s| sibling(&lp, s)));
    if with_source {
        let src = source_of(&lp);
        victims.extend([".meta", ".tiles.json", ".tiles.png", ".clean.json"].iter().map(|s| sibling(&src, s)));
        victims.push(src);
    }
    let mut removed = vec![];
    for p in victims {
        if p.is_file() && std::fs::remove_file(&p).is_ok() {
            removed.push(file_name(&p));
        }
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;

    pub fn fake_loop(dir: &Path, stem: &str) -> PathBuf {
        let lp = dir.join(format!("{stem}{LOOP}"));
        std::fs::write(&lp, b"x").unwrap();
        std::fs::write(sibling(&lp, ".thumb.jpg"), b"x").unwrap();
        std::fs::write(
            sibling(&lp, ".verify.json"),
            r#"{"ok": false, "frames": 600, "fps": 30, "checks": {"loop_seam": {"value": 5, "limit": 3}}}"#,
        )
        .unwrap();
        lp
    }

    #[test]
    fn library_lists_loops_and_captures() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Camera { data_dir: dir.path().into(), ..Camera::default() };
        let src = dir.path().join("webcam_2026-10-25_14h03.mp4");
        std::fs::write(&src, b"x").unwrap();
        super::super::media::meta_write(&src, &[("source", "cam")]).unwrap();
        fake_loop(dir.path(), "webcam_2026-10-25_14h03");
        let loops = list_loops(&cfg);
        assert_eq!(loops.len(), 1);
        let l = &loops[0];
        assert_eq!(l["name"], "webcam_2026-10-25_14h03.loop.mp4");
        assert_eq!((l["source"].as_str(), l["verified"].as_bool()), (Some("cam"), Some(false)));
        assert_eq!(l["duration"].as_f64(), Some(20.0));
        assert_eq!(l["failed"], json!(["raccord fin → début"]));
        let caps = list_captures(&cfg);
        assert_eq!(caps.len(), 1);
        assert_eq!((caps[0]["source"].as_str(), caps[0]["has_loop"].as_bool()), (Some("cam"), Some(true)));
    }

    #[test]
    fn delete_and_resolve_stay_in_folder() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Camera { data_dir: dir.path().join("boucles"), ..Camera::default() };
        std::fs::create_dir_all(&cfg.data_dir).unwrap();
        std::fs::write(dir.path().join("secret.loop.mp4"), b"x").unwrap();
        for bad in ["../secret.loop.mp4", "", "/etc/passwd", "boucles/../x"] {
            assert!(resolve(&cfg, bad).is_err(), "{bad}");
        }
        let lp = fake_loop(&cfg.data_dir, "capture_1");
        std::fs::write(cfg.data_dir.join("capture_1.mp4"), b"x").unwrap();
        assert!(delete(&cfg, "capture_1.mp4", false).is_err()); // pas une boucle
        let removed = delete(&cfg, &file_name(&lp), true).unwrap();
        assert!(removed.contains(&"capture_1.mp4".to_string()) && removed.len() == 4, "{removed:?}");
        assert!(std::fs::read_dir(&cfg.data_dir).unwrap().next().is_none());
    }

    #[test]
    fn new_capture_never_overwrites() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Camera { data_dir: dir.path().into(), ..Camera::default() };
        let a = new_capture(&cfg, true).unwrap();
        std::fs::write(&a, b"x").unwrap();
        let b = new_capture(&cfg, true).unwrap();
        assert_ne!(a, b);
        assert!(file_name(&b).starts_with("webcam_"));
    }
}
