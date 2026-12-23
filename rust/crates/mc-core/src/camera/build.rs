//! Construction de la boucle : extrait le passage propre, recadre,
//! retourne si besoin, puis l'enchaîne avec sa version inversée (« aller-retour »). La fin
//! de chaque passage est exactement l'image où le suivant commence : la boucle n'a aucun
//! saut. Aussi : la planche d'aperçu et la vignette.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use super::media::{CANCELLED, Say, duration, ffmpeg, file_name};
use crate::args;
use crate::config::Camera;

/// Priorité basse : la machine (et la visio) reste fluide.
const NICE: i32 = 10;

/// Dossier de travail effacé à la fin, quoi qu'il arrive.
struct WorkDir(PathBuf);

impl Drop for WorkDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[allow(clippy::too_many_arguments)]
pub fn build_loop(
    cfg: &Camera,
    src: &Path,
    out: &Path,
    crop: Option<&str>,
    start: f64,
    end: Option<f64>,
    mirror: bool,
    say: Say,
    cancel: &AtomicBool,
) -> Result<PathBuf, String> {
    let mut vf = crop.map(|c| format!("crop={c},")).unwrap_or_default();
    if mirror {
        vf += "hflip,";
    }
    vf += &format!("scale=-2:{}:flags=lanczos,setsar=1,fps={}", cfg.height, cfg.fps);
    let x264 = args!["-c:v", "libx264", "-preset", "veryfast", "-crf", cfg.crf, "-pix_fmt", "yuv420p"];

    let parent = out.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let parent = std::fs::canonicalize(parent).map_err(|e| format!("{} : {e}", parent.display()))?;
    let out = parent.join(file_name(out));
    // Dossier de travail à côté de la sortie (pas dans /tmp, souvent en RAM), en chemin
    // absolu : la liste de concaténation de ffmpeg l'exige.
    let work = WorkDir(parent.join(format!(".camera.{}", std::process::id())));
    let _ = std::fs::remove_dir_all(&work.0);
    std::fs::create_dir_all(&work.0).map_err(|e| e.to_string())?;
    let tmp = out.with_file_name(format!("{}.part.mp4", file_name(&out)));
    let result = (|| {
        let mut rng = args!["-ss", start];
        if let Some(e) = end {
            rng.extend(args!["-to", e]);
        }
        say(&format!(
            "Extraction et recadrage du passage {start:.0} s → {}…",
            end.map_or("fin".into(), |e| format!("{e:.0} s"))
        ));
        let forward = work.0.join("forward.mp4");
        let mut a = rng;
        a.extend(args!["-i", src.display(), "-an", "-vf", vf]);
        a.extend(x264.clone());
        a.push(forward.display().to_string());
        ffmpeg(&a, cancel, NICE)?;

        // Inverser une vidéo entière demande de tout garder en mémoire : on inverse par
        // morceaux de `chunk` secondes, puis on les enchaîne du dernier au premier.
        let total = duration(&forward)?;
        let chunk = cfg.chunk as f64;
        let n = ((total / chunk - 1e-6).ceil() as usize).max(1);
        say(&format!("Création du retour ({total:.0} s, {n} morceaux)…"));
        let mut parts = vec![forward.clone()];
        for i in (0..n).rev() {
            let part = work.0.join(format!("r{i}.mp4"));
            let mut a = args!["-ss", i as f64 * chunk, "-t", chunk, "-i", forward.display(), "-vf", "reverse", "-an"];
            a.extend(x264.clone());
            a.push(part.display().to_string());
            ffmpeg(&a, cancel, NICE)?;
            if std::fs::metadata(&part).is_ok_and(|m| m.len() > 0) {
                parts.push(part);
            }
        }
        let listing = work.0.join("list.txt");
        let text: String = parts.iter().map(|p| format!("file '{}'\n", p.display())).collect();
        std::fs::write(&listing, text).map_err(|e| e.to_string())?;

        say("Assemblage…");
        // Une image clé par seconde : « je m'absente » saute vite à l'image voulue de la boucle.
        let mut a = args!["-f", "concat", "-safe", "0", "-i", listing.display()];
        a.extend(x264.clone());
        a.extend(args!["-r", cfg.fps, "-g", cfg.fps, "-movflags", "+faststart", tmp.display()]);
        ffmpeg(&a, cancel, NICE)?;
        std::fs::rename(&tmp, &out).map_err(|e| e.to_string())
    })();
    let _ = std::fs::remove_file(&tmp);
    result?;
    say(&format!("Boucle créée : {} ({:.0} s)", file_name(&out), duration(&out)?));
    Ok(out)
}

/// Vignette de la boucle pour la liste : une image au quart, en miroir comme dans la visio.
pub fn thumbnail(lp: &Path, out: &Path, cancel: &AtomicBool) -> Result<(), String> {
    let at = format!("{:.2}", duration(lp)? / 4.0);
    ffmpeg(
        &args!["-ss", at, "-i", lp.display(), "-frames:v", "1", "-vf", "hflip,scale=320:-2", out.display()],
        cancel,
        0,
    )
}

/// Planche d'aperçu : une image toutes les 20 s, en orientation « appli de visio » (miroir)
/// pour juger comme dans Teams.
pub fn sheet(lp: &Path, out: &Path, cancel: &AtomicBool) -> Result<(), String> {
    let stamp =
        r"drawtext=text='%{pts\:gmtime\:0\:%M\\\:%S}':x=6:y=6:fontsize=16:fontcolor=white:box=1:boxcolor=black@0.6,";
    let tile = "tile=6x6:padding=4:color=white";
    let run = |vf: String| ffmpeg(&args!["-i", lp.display(), "-vf", vf, "-frames:v", "1", out.display()], cancel, 0);
    // Pas de police installée (drawtext) : la planche, sans les minutes.
    run(format!("hflip,fps=1/20,scale=320:-2,{stamp}{tile}"))
        .or_else(|e| if e == CANCELLED { Err(e) } else { run(format!("hflip,fps=1/20,scale=320:-2,{tile}")) })
}
