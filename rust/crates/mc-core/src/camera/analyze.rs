//! Analyse image par image des enregistrements et des boucles.
//!
//! - [`detect`] trouve les vignettes vidéo dans une capture d'écran ;
//! - [`clean`] trouve le passage sans problème (et, dedans, le plus stable) ;
//! - [`verify`] contrôle la boucle finale (sauts, raccords…).
//!
//! Principe : une capture d'écran de visio = une interface figée (pixels qui ne bougent
//! jamais) + une vignette vidéo (pixels qui bougent toujours un peu, ne serait-ce qu'à cause
//! du bruit de la caméra). La vignette se repère donc par la variance temporelle des pixels.
//! Les incrustations (nom, icône micro) sont figées elles aussi : elles apparaissent comme
//! des « trous » statiques dans la vignette, et on recadre pour les exclure.

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{Value, json};

use super::media::{CANCELLED, Probe, Say, ffmpeg, file_name, need, probe};
use crate::args;

// Seuils (niveaux de gris sur 0-255), calibrés sur des captures Teams réelles.
/// Au-dessus : pixel de vidéo.
const DYNAMIC_STD: f64 = 1.0;
/// Fond d'appli entre deux vignettes (bruit de compression compris).
const SEPARATOR_STD: f64 = 2.0;
/// Écart de luminosité toléré avec le fond d'appli.
const SEPARATOR_COLOR: f64 = 12.0;
/// Écart moyen à l'image type : la mise en page a changé.
pub const LAYOUT_CHANGE: f64 = 25.0;
/// Écart entre 2 images consécutives : coupure / saut.
pub const CUT: f64 = 3.0;
/// Part de la hauteur surveillée en haut (notifications).
const OVERLAY_BAND: f64 = 0.18;
/// Part de pixels très différents dans cette bande.
pub const OVERLAY_PIXELS: f64 = 0.03;
/// Marge retirée autour de chaque problème (s).
const PAD_S: f64 = 1.0;
/// Deux coupures à moins de 30 s : tout l'entre-deux est suspect.
const PAIRED_CUT_S: f64 = 30.0;
/// Pixels retirés sur les bords (coins arrondis).
const MARGIN: i64 = 6;
/// Contraste local d'un texte incrusté (image moyenne).
const OVERLAY_EDGE: f64 = 25.0;
/// Lignes nettes d'affilée = une ligne de texte.
const OVERLAY_ROWS: usize = 5;
/// Taille des images pour clean / verify.
const SMALL: (usize, usize) = (96, 54);
/// Vignettes comparées pour la stabilité de la pose.
const POSE: (usize, usize) = (64, 36);

/// Libellés des contrôles de [`verify`].
pub fn label(check: &str) -> &str {
    match check {
        "max_jump" => "saut max entre 2 images",
        "loop_seam" => "raccord fin → début",
        "layout_change" => "écart max à l'image type",
        "overlay_top" => "incrustation en haut",
        "frozen_frames" => "images figées d'affilée",
        other => other,
    }
}

// --- lecture vidéo ----------------------------------------------------------------------

/// Images brutes une à une (octets), après le filtre `vf`.
fn decode(
    path: &Path,
    vf: &str,
    frame_bytes: usize,
    cancel: &AtomicBool,
    mut f: impl FnMut(&[u8]),
) -> Result<(), String> {
    let mut child = Command::new(need("ffmpeg", "")?)
        .args(["-v", "error", "-nostdin", "-i"])
        .arg(path)
        .args(["-vf", vf, "-f", "rawvideo", "-"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("ffmpeg : {e}"))?;
    let mut out = child.stdout.take().unwrap();
    let mut buf = vec![0u8; frame_bytes];
    let result = loop {
        if out.read_exact(&mut buf).is_err() {
            break Ok(());
        }
        if cancel.load(Ordering::SeqCst) {
            break Err(CANCELLED.to_string());
        }
        f(&buf);
    };
    let _ = child.kill();
    let _ = child.wait();
    result
}

/// Toutes les images après le filtre `vf`, à la suite : `w × h` octets par image en niveaux
/// de gris, `w × h × 3` en couleur. 10 min à 30 i/s en 96×54 couleur ≈ 280 Mo.
fn frames(path: &Path, vf: &str, w: usize, h: usize, color: bool, cancel: &AtomicBool) -> Result<Vec<u8>, String> {
    let size = w * h * if color { 3 } else { 1 };
    let mut raw = vec![];
    decode(path, &format!("{vf},format={}", if color { "rgb24" } else { "gray" }), size, cancel, |b| {
        raw.extend_from_slice(b)
    })?;
    if raw.is_empty() {
        return Err(format!("aucune image lisible dans {}", file_name(path)));
    }
    Ok(raw)
}

/// Intervalles `[début, fin[` où `mask` est vrai.
pub fn runs(mask: &[bool]) -> Vec<(usize, usize)> {
    let mut out = vec![];
    let mut start = None;
    for (i, &m) in mask.iter().chain(std::iter::once(&false)).enumerate() {
        match (m, start) {
            (true, None) => start = Some(i),
            (false, Some(a)) => {
                out.push((a, i));
                start = None;
            }
            _ => {}
        }
    }
    out
}

/// Le plus long intervalle vrai (le premier en cas d'égalité), `(0, 0)` s'il n'y en a pas.
fn longest_run(mask: &[bool]) -> (usize, usize) {
    runs(mask).into_iter().fold((0, 0), |best, r| if r.1 - r.0 > best.1 - best.0 { r } else { best })
}

/// Médiane comme `np.median` (moyenne des deux du milieu ; NaN si vide).
fn median(v: &mut [f64]) -> f64 {
    let n = v.len();
    if n == 0 {
        return f64::NAN;
    }
    let (_, hi, _) = v.select_nth_unstable_by(n / 2, f64::total_cmp);
    let hi = *hi;
    if n % 2 == 1 {
        return hi;
    }
    let lo = v[..n / 2].iter().copied().fold(f64::NEG_INFINITY, f64::max);
    (lo + hi) / 2.0
}

/// Centile comme `np.percentile` (interpolation linéaire).
fn percentile(v: &[f64], q: f64) -> f64 {
    if v.is_empty() {
        return f64::NAN;
    }
    let mut s = v.to_vec();
    s.sort_by(f64::total_cmp);
    let pos = q / 100.0 * (s.len() - 1) as f64;
    let (i, frac) = (pos.floor() as usize, pos.fract());
    if i + 1 < s.len() { s[i] + (s[i + 1] - s[i]) * frac } else { s[i] }
}

/// Arrondi à 2 décimales (`round(x, 2)`).
fn r2(x: f64) -> f64 {
    (x * 100.0).round() / 100.0
}

// --- detect -----------------------------------------------------------------------------

/// Image `H × W` en f64, rangée ligne par ligne.
struct Plane {
    w: usize,
    h: usize,
    v: Vec<f64>,
}

impl Plane {
    fn at(&self, y: usize, x: usize) -> f64 {
        self.v[y * self.w + x]
    }
}

/// Moyenne et écart-type temporels de chaque pixel, en pleine résolution. Images lues une à
/// une (sommes cumulées) : la mémoire reste faible même pour une capture 4K.
fn pixel_stats(path: &Path, info: &Probe, cancel: &AtomicBool) -> Result<(Plane, Plane), String> {
    let (w, h) = (info.width, info.height);
    let step = (info.duration / 120.0).max(0.5);
    let (mut total, mut total2, mut n) = (vec![0f64; w * h], vec![0f64; w * h], 0usize);
    decode(path, &format!("fps=1/{step:.3},format=gray"), w * h, cancel, |buf| {
        for (i, &p) in buf.iter().enumerate() {
            let p = f64::from(p);
            total[i] += p;
            total2[i] += p * p;
        }
        n += 1;
    })?;
    if n < 10 {
        return Err("vidéo trop courte pour détecter les vignettes (10 s minimum)".into());
    }
    let n = n as f64;
    let mean: Vec<f64> = total.iter().map(|t| t / n).collect();
    let std = total2.iter().zip(&mean).map(|(t2, m)| (t2 / n - m * m).max(0.0).sqrt()).collect();
    Ok((Plane { w, h, v: mean }, Plane { w, h, v: std }))
}

/// Une vignette trouvée : recadrage ffmpeg `w:h:x:y`.
fn tile_json(w: i64, h: i64, x: i64, y: i64, trimmed: bool) -> Value {
    json!({"crop": format!("{w}:{h}:{x}:{y}"), "width": w, "height": h, "x": x, "y": y, "overlay_trimmed": trimmed})
}

/// Affine une vignette repérée entre les colonnes `x0` et `x1`.
fn tile_box(std: &Plane, edges: &Plane, x0: usize, x1: usize) -> Option<Value> {
    let h_all = std.h;
    let frac = |cells: &mut dyn Iterator<Item = f64>, limit: f64| {
        let (mut n, mut k) = (0usize, 0usize);
        for c in cells {
            n += 1;
            k += usize::from(c > limit);
        }
        if n == 0 { f64::NAN } else { k as f64 / n as f64 }
    };
    let rows: Vec<bool> = (0..h_all).map(|y| frac(&mut (x0..x1).map(|x| std.at(y, x)), DYNAMIC_STD) > 0.5).collect();
    let (y0, y1) = longest_run(&rows);
    if ((y1 - y0) as f64) < h_all as f64 * 0.1 {
        return None;
    }
    let cols: Vec<bool> = (x0..x1).map(|x| frac(&mut (y0..y1).map(|y| std.at(y, x)), DYNAMIC_STD) > 0.5).collect();
    let (xb0, xb1) = longest_run(&cols);
    let (x0, x1) = (x0 + xb0, x0 + xb1);

    // Incrustations (nom, micro, épingle) : sur l'image MOYENNE, la vidéo devient floue (ça
    // bouge) mais un texte incrusté reste parfaitement net, sur plusieurs lignes d'affilée
    // (hauteur d'une ligne de texte). Un bord de table ne fait qu'une ou deux lignes nettes.
    let sharp: Vec<bool> = (y0..y1).map(|y| frac(&mut (x0..x1).map(|x| edges.at(y, x)), OVERLAY_EDGE) > 0.08).collect();
    let h = (y1 - y0) as f64;
    let (mut bottom, mut top) = (y1 as i64, y0 as i64);
    for (a, b) in runs(&sharp) {
        if b - a < OVERLAY_ROWS {
            continue;
        }
        if a as f64 >= h * 0.75 {
            bottom = bottom.min((y0 + a) as i64 - 4); // au-dessus du bandeau
        } else if b as f64 <= h * 0.25 {
            top = top.max((y0 + b) as i64 + 4);
        }
    }
    // Marge pour les coins arrondis, tailles paires (exigé par x264).
    let even = |v: i64| v.div_euclid(2) * 2;
    let (x, y) = (even(x0 as i64 + MARGIN), even(top + MARGIN));
    let (w, hh) = (even(x1 as i64 - x0 as i64 - 2 * MARGIN), even(bottom - top - 2 * MARGIN));
    if w <= 0 || hh <= 0 {
        return None;
    }
    Some(tile_json(w, hh, x, y, bottom < y1 as i64 || top > y0 as i64))
}

/// Repère toutes les vignettes vidéo de la capture, de la plus grande à la plus petite ;
/// `preview` : image du milieu avec les vignettes encadrées et numérotées.
pub fn detect(path: &Path, preview: Option<&Path>, say: Say, cancel: &AtomicBool) -> Result<Value, String> {
    let info = probe(path)?;
    let (mean, std) = pixel_stats(path, &info, cancel)?;
    let (w, h) = (std.w, std.h);
    // Netteté de l'image moyenne : forte sur les bords des lettres incrustées.
    let mut edges = Plane { w, h, v: vec![0.0; w * h] };
    for y in 1..h {
        for x in 1..w {
            edges.v[y * w + x] = (mean.at(y, x) - mean.at(y, x - 1)).abs() + (mean.at(y, x) - mean.at(y - 1, x)).abs();
        }
    }

    // Bande horizontale qui contient les vignettes, puis découpage en colonnes : deux
    // vignettes côte à côte sont séparées par quelques colonnes de fond d'appli, qui bouge
    // bien moins que la vidéo. Il faut aussi la couleur du fond : sinon un mur uni et calme
    // dans une vignette serait pris pour un séparateur.
    let rows: Vec<bool> =
        (0..h).map(|y| (0..w).filter(|&x| std.at(y, x) > DYNAMIC_STD).count() as f64 / w as f64 > 0.15).collect();
    let (y0, y1) = longest_run(&rows);
    // Couleur du fond d'appli : la valeur la plus courante hors de la bande.
    let mut outside: Vec<f64> = mean.v[..y0 * w].iter().chain(&mean.v[y1 * w..]).copied().collect();
    let background = if outside.is_empty() { median(&mut mean.v.clone()) } else { median(&mut outside) };
    let separators: Vec<bool> = (0..w)
        .map(|x| {
            let calm = median(&mut (y0..y1).map(|y| std.at(y, x)).collect::<Vec<_>>()) < SEPARATOR_STD;
            let like_bg =
                (median(&mut (y0..y1).map(|y| mean.at(y, x)).collect::<Vec<_>>()) - background).abs() < SEPARATOR_COLOR;
            calm && like_bg
        })
        .collect();
    let not_sep: Vec<bool> = separators.iter().map(|s| !s).collect();
    let mut tiles: Vec<Value> = runs(&not_sep)
        .into_iter()
        .filter(|(a, b)| (b - a) as f64 >= w as f64 * 0.1) // miniatures, icônes
        .filter_map(|(a, b)| tile_box(&std, &edges, a, b))
        .collect();
    if tiles.is_empty() {
        return Err("aucune vignette vidéo trouvée (l'écran ne bouge presque pas ?)".into());
    }
    let area = |t: &Value| t["width"].as_i64().unwrap_or(0) * t["height"].as_i64().unwrap_or(0);
    tiles.sort_by_key(|t| -area(t));
    for (i, t) in tiles.iter().enumerate() {
        say(&format!(
            "vignette {} : {}x{} à ({},{}){}",
            i + 1,
            t["width"],
            t["height"],
            t["x"],
            t["y"],
            if t["overlay_trimmed"] == true { "  — incrustation figée exclue (nom/icônes)" } else { "" }
        ));
    }
    if let Some(p) = preview {
        draw_preview(path, &info, &tiles, p, cancel)?;
    }
    Ok(json!({"tiles": tiles, "source": {"width": info.width, "height": info.height, "fps": info.fps,
                                          "duration": info.duration}}))
}

/// Image du milieu de la vidéo avec chaque vignette encadrée et numérotée.
fn draw_preview(path: &Path, info: &Probe, tiles: &[Value], out: &Path, cancel: &AtomicBool) -> Result<(), String> {
    let boxes = |numbers: bool| {
        tiles
            .iter()
            .enumerate()
            .map(|(i, t)| {
                let (x, y) = (t["x"].as_i64().unwrap_or(0), t["y"].as_i64().unwrap_or(0));
                let mut s = format!("drawbox=x={x}:y={y}:w={}:h={}:color=red:t=6", t["width"], t["height"]);
                if numbers {
                    s += &format!(
                        ",drawtext=text='{}':x={}:y={}:fontsize=72:fontcolor=red:box=1:boxcolor=white@0.8",
                        i + 1,
                        x + 16,
                        y + 12
                    );
                }
                s
            })
            .collect::<Vec<_>>()
            .join(",")
    };
    let base = args!["-ss", format!("{:.2}", info.duration / 2.0), "-i", path.display(), "-frames:v", "1"];
    let with = |numbers: bool| {
        let mut a = base.clone();
        a.extend(args!["-vf", format!("{},scale=1280:-2", boxes(numbers)), out.display()]);
        a
    };
    // Pas de police installée (drawtext) : cadres sans numéros, dans l'ordre de la liste.
    ffmpeg(&with(true), cancel, 0).or_else(|e| if e == CANCELLED { Err(e) } else { ffmpeg(&with(false), cancel, 0) })
}

// --- clean ------------------------------------------------------------------------------

/// Par image : écart à l'image type, saut depuis la précédente, part de la bande du haut
/// qui a changé (notification).
pub struct Metrics {
    pub d_ref: Vec<f64>,
    pub d_prev: Vec<f64>,
    pub overlay: Vec<f64>,
    pub fps: f64,
    /// Raccord entre la dernière et la première image.
    pub seam: f64,
}

/// En couleur : une notification peut avoir la même luminosité que le décor mais jamais la
/// même teinte.
pub fn metrics(path: &Path, crop: Option<&str>, cancel: &AtomicBool) -> Result<Metrics, String> {
    let info = probe(path)?;
    let (w, h) = SMALL;
    let vf = crop.map(|c| format!("crop={c},")).unwrap_or_default() + &format!("scale={w}:{h}");
    let f = frames(path, &vf, w, h, true, cancel)?;
    let size = w * h * 3;
    let n = f.len() / size;
    let frame = |i: usize| &f[i * size..(i + 1) * size];
    // Image type : médiane de chaque valeur sur ~300 images réparties.
    let every = (n / 300).max(1);
    let picks: Vec<usize> = (0..n).step_by(every).collect();
    let mut column = vec![0f64; picks.len()];
    let reference: Vec<f64> = (0..size)
        .map(|k| {
            for (c, &i) in column.iter_mut().zip(&picks) {
                *c = f64::from(frame(i)[k]);
            }
            median(&mut column)
        })
        .collect();
    let band = (h as f64 * OVERLAY_BAND) as usize;
    let (mut d_ref, mut d_prev, mut overlay) = (vec![0.0; n], vec![0.0; n], vec![0.0; n]);
    for i in 0..n {
        if i % 500 == 0 && cancel.load(Ordering::SeqCst) {
            return Err(CANCELLED.into());
        }
        let cur = frame(i);
        d_ref[i] = cur.iter().zip(&reference).map(|(&a, r)| (f64::from(a) - r).abs()).sum::<f64>() / size as f64;
        let changed = (0..band * w)
            .filter(|p| {
                (0..3).map(|c| (f64::from(cur[p * 3 + c]) - reference[p * 3 + c]).abs()).fold(0.0, f64::max) > 60.0
            })
            .count();
        overlay[i] = changed as f64 / (band * w).max(1) as f64;
        if i > 0 {
            let prev = frame(i - 1);
            d_prev[i] = cur.iter().zip(prev).map(|(&a, &b)| u32::from(a.abs_diff(b))).sum::<u32>() as f64 / size as f64;
        }
    }
    let seam =
        frame(n - 1).iter().zip(frame(0)).map(|(&a, &b)| u32::from(a.abs_diff(b))).sum::<u32>() as f64 / size as f64;
    Ok(Metrics { d_ref, d_prev, overlay, fps: info.fps, seam })
}

/// Combien la pose varie dans un passage : écart (95e centile) de chaque image à l'image
/// médiane, moyennes retirées (la lumière ne compte pas, seulement la position).
fn pose_spread(thumbs: &[&[f32]]) -> f64 {
    let px = POSE.0 * POSE.1;
    let centred: Vec<Vec<f64>> = thumbs
        .iter()
        .map(|t| {
            let m = t.iter().map(|&v| f64::from(v)).sum::<f64>() / px as f64;
            t.iter().map(|&v| f64::from(v) - m).collect()
        })
        .collect();
    let mut column = vec![0f64; centred.len()];
    let med: Vec<f64> = (0..px)
        .map(|k| {
            for (c, a) in column.iter_mut().zip(&centred) {
                *c = a[k];
            }
            median(&mut column)
        })
        .collect();
    let dist: Vec<f64> =
        centred.iter().map(|a| a.iter().zip(&med).map(|(x, m)| (x - m).abs()).sum::<f64>() / px as f64).collect();
    percentile(&dist, 95.0)
}

/// Fenêtre de `length_s` secondes, dans un passage propre, où la pose varie le moins.
/// Mesuré sur une vraie webcam : 20 s choisies ainsi variaient deux fois moins que le plus
/// long passage propre (33 s), d'où des changements bien moins visibles avec la boucle.
fn stable_window(thumbs: &[f32], fps: f64, segments: &[Value], length_s: f64) -> Option<Value> {
    let px = POSE.0 * POSE.1;
    let total = thumbs.len() / px;
    let n = (length_s * fps).round() as usize;
    let step = ((fps / 2.0).floor() as usize).max(1);
    let mut best: Option<(f64, usize)> = None;
    for seg in segments {
        let a = (seg["start"].as_f64().unwrap_or(0.0) * fps) as usize;
        let b = (seg["end"].as_f64().unwrap_or(0.0) * fps) as usize;
        let mut s = a;
        while s + n <= b {
            let picks: Vec<&[f32]> =
                (s..(s + n).min(total)).step_by(3).map(|i| &thumbs[i * px..(i + 1) * px]).collect();
            if !picks.is_empty() {
                let spread = pose_spread(&picks);
                if best.is_none_or(|(b, _)| spread < b) {
                    best = Some((spread, s));
                }
            }
            s += step;
        }
    }
    let (spread, s) = best?;
    Some(json!({"start": r2(s as f64 / fps), "end": r2((s + n) as f64 / fps), "duration": r2(n as f64 / fps),
                "spread": r2(spread)}))
}

/// Problèmes et passages propres à partir des métriques (séparé pour les tests).
fn clean_from(m: &Metrics, min_s: f64, say: Say, screen: bool) -> Value {
    let fps = m.fps;
    let n = m.d_ref.len();
    // Seuil de coupure relatif au bruit normal de cette vidéo, jamais en dessous de CUT.
    let cut_limit = CUT.max(4.0 * median(&mut m.d_prev.clone()));
    let cut: Vec<bool> = m.d_prev.iter().map(|&d| d > cut_limit).collect();
    let overlay: Vec<f64> = if screen { m.overlay.clone() } else { vec![0.0; n] };
    let mut bad: Vec<bool> =
        (0..n).map(|i| m.d_ref[i] > LAYOUT_CHANGE || cut[i] || overlay[i] > OVERLAY_PIXELS).collect();
    // Capture d'écran : un vrai flux caméra n'a jamais de coupure franche, donc deux coupures
    // proches encadrent un élément apparu puis disparu (notification, menu…) : tout
    // l'intervalle est à jeter. Pas pour une webcam filmée directement : chaque mouvement de
    // tête y serait une « coupure » (mesuré : 37 s jetées sur 54).
    if screen {
        let idx: Vec<usize> = (0..n).filter(|&i| cut[i]).collect();
        for p in idx.windows(2) {
            if (p[1] - p[0]) as f64 / fps <= PAIRED_CUT_S {
                bad[p[0]..p[1]].iter_mut().for_each(|b| *b = true);
            }
        }
    }
    let pad = (PAD_S * fps) as usize;
    let bad_wide: Vec<bool> =
        (0..n).map(|i| bad[i.saturating_sub(pad)..(i + pad + 1).min(n)].contains(&true)).collect();
    let max = |v: &[f64]| v.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let problems: Vec<Value> = runs(&bad)
        .into_iter()
        .map(|(a, b)| {
            json!({"start": r2(a as f64 / fps), "end": r2(b as f64 / fps),
                   "layout": max(&m.d_ref[a..b]) > LAYOUT_CHANGE,
                   "cut": max(&m.d_prev[a.saturating_sub(1)..(b + 1).min(n)]) > cut_limit,
                   "overlay": max(&overlay[a..b]) > OVERLAY_PIXELS})
        })
        .collect();
    let calm: Vec<bool> = bad_wide.iter().map(|b| !b).collect();
    let mut segments: Vec<Value> = runs(&calm)
        .into_iter()
        .filter(|(a, b)| (b - a) as f64 / fps >= min_s)
        .map(|(a, b)| json!({"start": r2(a as f64 / fps), "end": r2(b as f64 / fps), "duration": r2((b - a) as f64 / fps)}))
        .collect();
    segments.sort_by(|a, b| b["duration"].as_f64().unwrap_or(0.0).total_cmp(&a["duration"].as_f64().unwrap_or(0.0)));
    for p in &problems {
        let kinds: Vec<&str> = [("layout", "mise en page"), ("cut", "coupure"), ("overlay", "incrustation")]
            .iter()
            .filter(|(k, _)| p[*k] == true)
            .map(|(_, l)| *l)
            .collect();
        say(&format!(
            "problème {:.1} s → {:.1} s ({})",
            p["start"].as_f64().unwrap_or(0.0),
            p["end"].as_f64().unwrap_or(0.0),
            kinds.join(", ")
        ));
    }
    json!({"frames": n, "fps": fps, "problems": problems, "best": segments.first().cloned(), "segments": segments})
}

/// Le passage propre retenu. `screen` : capture d'écran (notifications, menus possibles) ;
/// une webcam filmée directement n'en a pas. `window_s` : la boucle prend la fenêtre de
/// cette durée la plus stable (pose qui varie le moins) ; sans, le plus long passage propre.
pub fn clean(
    path: &Path,
    crop: Option<&str>,
    min_s: f64,
    say: Say,
    cancel: &AtomicBool,
    screen: bool,
    window_s: Option<f64>,
) -> Result<Value, String> {
    let m = metrics(path, crop, cancel)?;
    let mut res = clean_from(&m, min_s, say, screen);
    let best = res["best"].clone();
    match (best.is_null(), window_s) {
        (false, Some(window)) if window > 0.0 => {
            let (tw, th) = POSE;
            let vf = crop.map(|c| format!("crop={c},")).unwrap_or_default() + &format!("scale={tw}:{th}:flags=area");
            let thumbs: Vec<f32> = frames(path, &vf, tw, th, false, cancel)?.into_iter().map(f32::from).collect();
            let segments = res["segments"].as_array().cloned().unwrap_or_default();
            let chosen = stable_window(&thumbs, m.fps, &segments, window.max(min_s)).unwrap_or(best);
            say(&format!(
                "passage le plus stable : {} s → {} s (pose : écart {})",
                chosen["start"],
                chosen["end"],
                chosen.get("spread").cloned().unwrap_or(json!(0))
            ));
            res["best"] = chosen;
        }
        (false, _) => {
            say(&format!("plus long passage propre : {} s → {} s ({} s)", best["start"], best["end"], best["duration"]))
        }
        (true, _) => say(&format!("aucun passage propre d'au moins {min_s:.0} s")),
    }
    Ok(res)
}

// --- verify -----------------------------------------------------------------------------

/// Contrôle la boucle finale, image par image.
pub fn verify(path: &Path, say: Say, cancel: &AtomicBool) -> Result<Value, String> {
    let m = metrics(path, None, cancel)?;
    let n = m.d_ref.len();
    let fps = m.fps;
    let still: Vec<bool> = m.d_prev.iter().skip(1).map(|&d| d < 0.01).collect();
    let frozen = runs(&still).iter().map(|(a, b)| b - a).max().unwrap_or(0);
    let max = |v: &[f64]| v.iter().copied().fold(0.0, f64::max);
    let checks = [
        ("max_jump", max(&m.d_prev), CUT),
        ("loop_seam", m.seam, CUT),
        ("layout_change", max(&m.d_ref), LAYOUT_CHANGE),
        ("overlay_top", max(&m.overlay), OVERLAY_PIXELS),
        ("frozen_frames", frozen as f64, 3.0),
    ];
    let ok = checks.iter().all(|(_, v, lim)| v <= lim);
    say(&format!("{n} images ({:.1} s) vérifiées une par une :", n as f64 / fps));
    for (k, v, lim) in &checks {
        say(&format!("  {}  {} : {v:.3} (limite {lim})", if v <= lim { "OK " } else { "NON" }, label(k)));
    }
    let peak_i = m.d_prev.iter().enumerate().fold(0, |b, (i, &d)| if d > m.d_prev[b] { i } else { b });
    let peak = peak_i as f64 / fps;
    say(&format!("  pic de mouvement à {peak:.1} s (à regarder dans l'aperçu)"));
    let checks: serde_json::Map<String, Value> =
        checks.iter().map(|(k, v, lim)| (k.to_string(), json!({"value": v, "limit": lim}))).collect();
    Ok(json!({"ok": ok, "frames": n, "fps": fps, "duration": r2(n as f64 / fps), "checks": checks,
              "peak_motion_s": peak}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_and_stats() {
        assert_eq!(runs(&[true, true, false, true]), vec![(0, 2), (3, 4)]);
        assert_eq!(longest_run(&[false, true, false, true, true]), (3, 5));
        assert_eq!(longest_run(&[false]), (0, 0));
        assert_eq!(median(&mut [3.0, 1.0, 2.0, 10.0]), 2.5);
        assert_eq!(median(&mut [3.0, 1.0, 2.0]), 2.0);
        assert!(median(&mut []).is_nan());
        assert_eq!(percentile(&[0.0, 10.0], 95.0), 9.5);
    }

    /// Webcam : un mouvement n'est pas une notification. Mesuré sur une vraie webcam : les
    /// « coupures » appariées jetaient 37 s sur 54 et aucune boucle n'était créée.
    #[test]
    fn clean_webcam_ignores_screen_only_rules() {
        let (fps, n) = (10.0, 600);
        let mut d_prev = vec![1.0; n];
        for i in [55, 125, 421] {
            d_prev[i] = 7.0; // trois mouvements brusques
        }
        let mut overlay = vec![0.0; n];
        overlay[300] = 0.05; // la tête passe dans le haut de l'image
        let m = Metrics { d_ref: vec![5.0; n], d_prev, overlay, fps, seam: 0.0 };
        let screen = clean_from(&m, 20.0, &|_| {}, true);
        let cam = clean_from(&m, 20.0, &|_| {}, false);
        assert!(screen["best"].is_null()); // comme sur la vraie webcam : pas de boucle
        assert!(cam["best"]["duration"].as_f64().unwrap() >= 25.0); // entre deux mouvements
        assert!(cam["problems"].as_array().unwrap().iter().all(|p| p["overlay"] == false));
    }
}
