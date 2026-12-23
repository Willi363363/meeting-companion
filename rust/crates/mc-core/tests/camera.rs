//! Caméra de bout en bout sur une fausse capture d'écran de visio :
//! deux vignettes, un nom incrusté, une notification de 20 à 24 s. Sauté sans ffmpeg (ou
//! sans drawtext / libx264). Linux seulement, comme la caméra.

#![cfg(target_os = "linux")]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::sync::{Mutex, OnceLock};

use mc_core::camera::media::{CANCELLED, meta_get, meta_write, probe, sibling};
use mc_core::camera::{analyze, build, pipeline};
use mc_core::config::Camera;

/// Une seule fausse capture pour tous les tests (une minute de vidéo à fabriquer).
fn fake_capture() -> Option<PathBuf> {
    static CAPTURE: OnceLock<Option<(tempfile::TempDir, PathBuf)>> = OnceLock::new();
    CAPTURE
        .get_or_init(|| {
            let dir = tempfile::tempdir().ok()?;
            let out = dir.path().join("capture.mp4");
            let graph = "[1]drawbox=x='200+60*sin(t/2)':y=110:w=90:h=190:color=0xe0c8a8:t=fill,noise=alls=8:allf=t,\
                drawtext=text='Prénom Nom':x=w-tw-14:y=h-th-10:fontsize=18:fontcolor=white:box=1:boxcolor=black@0.5[a];\
                [2]drawbox=x='180+40*sin(t/3)':y=90:w=110:h=210:color=0x404040:t=fill,noise=alls=8:allf=t[b];\
                [0][a]overlay=60:200[t1];[t1][b]overlay=640:200,\
                drawbox=x=80:y=210:w=300:h=50:color=0x2b2b2b:t=fill:enable='between(t,20,24)',\
                drawtext=text='Nouveau message':x=96:y=226:fontsize=18:fontcolor=white:enable='between(t,20,24)'[v]";
            let ok = Command::new("ffmpeg")
                .args(["-hide_banner", "-loglevel", "error", "-y"])
                .args(["-f", "lavfi", "-i", "color=c=0x292929:s=1280x720:r=30:d=60"])
                .args(["-f", "lavfi", "-i", "color=c=0x3a7bd5:s=520x300:r=30:d=60"])
                .args(["-f", "lavfi", "-i", "color=c=0x8a7360:s=520x300:r=30:d=60"])
                .args(["-filter_complex", graph, "-map", "[v]", "-c:v", "libx264", "-preset", "veryfast"])
                .args(["-crf", "18", "-pix_fmt", "yuv420p"])
                .arg(&out)
                .output()
                .is_ok_and(|o| o.status.success());
            if !ok {
                eprintln!("ffmpeg absent, ou sans drawtext/libx264 : test sauté");
                return None;
            }
            meta_write(&out, &[("source", "screen"), ("mirror", "1")]).ok()?;
            Some((dir, out))
        })
        .as_ref()
        .map(|(_, p)| p.clone())
}

/// Les tests écrivent à côté de la même capture : l'un après l'autre.
static SERIAL: Mutex<()> = Mutex::new(());

#[test]
fn end_to_end_loop() {
    let _guard = SERIAL.lock().unwrap();
    let Some(src) = fake_capture() else { return };
    let no = AtomicBool::new(false);
    let said = Mutex::new(Vec::<String>::new());
    let say = |s: &str| said.lock().unwrap().push(s.to_string());

    let tiles = pipeline::find_tiles(&src, &say, &no).unwrap();
    assert_eq!(tiles.len(), 2, "{tiles:?}");
    let left = tiles.iter().min_by_key(|t| t["x"].as_i64()).unwrap();
    let (x, y, h) = (left["x"].as_i64().unwrap(), left["y"].as_i64().unwrap(), left["height"].as_i64().unwrap());
    assert!((60..=80).contains(&x) && (200..=215).contains(&y), "{left}");
    assert_eq!(left["overlay_trimmed"], true, "le nom incrusté n'a pas été exclu");
    assert!(y + h < 200 + 300 - 28, "le recadrage touche encore le nom");
    assert!(sibling(&src, ".tiles.png").is_file());

    let crop = left["crop"].as_str().unwrap();
    let res = analyze::clean(&src, Some(crop), 20.0, &say, &no, true, None).unwrap();
    let problems = res["problems"].as_array().unwrap();
    assert!(
        problems.iter().any(|p| p["start"].as_f64().unwrap() <= 21.0 && p["end"].as_f64().unwrap() >= 23.0),
        "notification non détectée : {problems:?}"
    );
    let b = &res["best"];
    let (bs, be) = (b["start"].as_f64().unwrap(), b["end"].as_f64().unwrap());
    assert!(bs >= 24.0 || be <= 20.0, "le passage retenu contient la notification : {b}");

    let cfg = Camera { data_dir: src.parent().unwrap().into(), ..Camera::default() };
    let steps = Mutex::new(Vec::<String>::new());
    let info =
        pipeline::make_loop(&cfg, &src, Some(crop), &say, &|s| steps.lock().unwrap().push(s.into()), &no).unwrap();
    assert_eq!(*steps.lock().unwrap(), ["clean", "build", "verify"]);
    assert_eq!(info["verified"], true, "{}", info["failed"]);
    let lp = sibling(&src, pipeline::LOOP);
    assert_eq!(info["path"], lp.display().to_string());
    assert!(info["sheet"].is_string() && info["thumb"].is_string());
    // Aller-retour : deux fois le passage le plus stable de loop_s secondes, pris dans le
    // passage propre, à 720 px de haut, sans fichier de travail.
    let p = probe(&lp).unwrap();
    assert!(p.height == 720 && (p.duration - 2.0 * cfg.loop_s).abs() < 1.5, "{p:?}");
    let chosen: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(sibling(&src, ".clean.json")).unwrap()).unwrap();
    let (cs, ce) = (chosen["best"]["start"].as_f64().unwrap(), chosen["best"]["end"].as_f64().unwrap());
    assert!(bs <= cs && ce <= be + 0.1, "hors du passage propre : {} dans {b}", chosen["best"]);
    let leftovers = std::fs::read_dir(src.parent().unwrap())
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().starts_with(".camera."))
        .count();
    assert_eq!(leftovers, 0);
    assert_eq!(meta_get(&src, "mirror").as_deref(), Some("1"));
    let loops = pipeline::list_loops(&cfg);
    assert_eq!(loops.len(), 1);
}

#[test]
fn build_can_be_cancelled() {
    let _guard = SERIAL.lock().unwrap();
    let Some(src) = fake_capture() else { return };
    let dir = tempfile::tempdir().unwrap();
    let cancel = AtomicBool::new(true);
    let out = build::build_loop(
        &Camera::default(),
        &src,
        &dir.path().join("x.loop.mp4"),
        None,
        0.0,
        Some(30.0),
        false,
        &|_| {},
        &cancel,
    );
    assert_eq!(out.unwrap_err(), CANCELLED);
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0, "{:?}", Path::new(dir.path()));
}
