//! Mélangeur de la caméra virtuelle : ta vraie webcam en direct, ou
//! ta boucle quand tu t'absentes.
//!
//! Un seul processus écrit dans la caméra virtuelle du début à la fin : l'appli de visio ne
//! voit jamais la caméra disparaître ni changer de format. Des lecteurs ffmpeg décodent la
//! webcam et la boucle en images brutes YUV 4:2:0 à la taille de sortie ; à chaque image, on
//! envoie celle de la source voulue.
//!
//! Un changement qui ne se voit pas : par défaut une **coupure nette**, pas de fondu (un
//! fondu superpose deux poses : on voit un « fantôme » de la webcam qui s'efface). La boucle
//! démarre sur **son image la plus proche** de l'image en direct, et sa **luminosité et ses
//! couleurs sont ajustées** sur le direct. Dans les deux sens, la coupure attend que ta pose
//! en direct soit **vraiment** celle de la boucle (écart ≤ `--match-max`), au plus
//! `--match-wait` s, puis coupe quand même. L'attente est signalée dans l'état (`pending`).
//!
//! - La webcam n'est ouverte que pour le direct : absent, son voyant s'éteint. Au retour, la
//!   boucle reste affichée jusqu'à la première vraie image.
//! - Commande : le fichier `--control` (`{"mode": "live"|"loop", "clip": "…"}`) puis SIGUSR1.
//!   État : le fichier `--state` (pid, mode, boucle, erreur), réécrit à chaque changement.
//!   SIGTERM ou Ctrl+C arrête proprement.
//!
//! Lancé par `vcam::set_mode` (`meeting-companion camera.mixer …`), jamais à la main.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::args;
use crate::llm::http::which;

/// MJPEG d'abord : en 720p, le brut USB plafonne souvent à 10 i/s.
const WEBCAM_FORMATS: [&str; 2] = ["mjpeg", ""];
/// Taille (hauteur, largeur) des vignettes comparées pour choisir l'image de départ.
pub const THUMB: (usize, usize) = (36, 64);
/// Ajustement de la boucle sur le direct : limité, pour ne pas dénaturer l'image.
const MAX_GAIN: f32 = 1.25;
pub const MAX_SHIFT_Y: f32 = 25.0;
const MAX_SHIFT_UV: f32 = 10.0;
/// Écart de pose au-delà duquel une coupure se voit (vignettes, 0-255) : même pose
/// ≈ 0,2-0,5 ; tête tournée ≈ 4-6.
pub const MATCH_MAX: f32 = 1.2;

/// Nom de la sous-commande qui lance le mélangeur (`meeting-companion camera.mixer …`) ; c'est
/// aussi ce qui le fait reconnaître parmi les processus (`vcam::is_player`).
pub const SUBCOMMAND: &str = "camera.mixer";

type Frame = Arc<Vec<u8>>;

pub fn black(w: usize, h: usize) -> Vec<u8> {
    let mut f = vec![16u8; w * h];
    f.resize(w * h * 3 / 2, 128);
    f
}

/// Fondu de a vers b (t de 0 à 1), plan par plan : linéaire en YUV comme en RGB.
pub fn blend(a: &[u8], b: &[u8], t: f64) -> Vec<u8> {
    let k = ((t * 256.0) as i64).clamp(0, 256) as u32;
    a.iter().zip(b).map(|(&x, &y)| ((u32::from(x) * (256 - k) + u32::from(y) * k) >> 8) as u8).collect()
}

/// Vignette en niveaux de gris (moyenne par blocs) pour comparer deux images.
pub fn thumb(frame: &[u8], w: usize, h: usize) -> Option<Vec<f32>> {
    let (th, tw) = THUMB;
    if h < th || w < tw || frame.len() < w * h {
        return None;
    }
    let (bh, bw) = (h / th, w / tw);
    let mut out = vec![0f32; th * tw];
    for (ty, row) in out.chunks_mut(tw).enumerate() {
        for y in ty * bh..(ty + 1) * bh {
            let line = &frame[y * w..y * w + tw * bw];
            for (tx, cell) in row.iter_mut().enumerate() {
                *cell += line[tx * bw..(tx + 1) * bw].iter().map(|&p| f32::from(p)).sum::<f32>();
            }
        }
    }
    let area = (bh * bw) as f32;
    out.iter_mut().for_each(|v| *v /= area);
    Some(out)
}

fn mean(v: &[f32]) -> f32 {
    v.iter().sum::<f32>() / v.len().max(1) as f32
}

/// Écart de pose entre l'image en direct et chaque image de `index` (vignettes à la suite).
/// Moyennes retirées : on compare la position, pas la luminosité (ajustée à part).
pub fn pose_distances(index: &[f32], live: &[f32]) -> Vec<f32> {
    let lm = mean(live);
    index
        .chunks(live.len())
        .map(|t| {
            let m = mean(t);
            t.iter().zip(live).map(|(a, b)| ((a - m) - (b - lm)).abs()).sum::<f32>() / live.len() as f32
        })
        .collect()
}

fn argmin(v: &[f32]) -> usize {
    v.iter().enumerate().fold(0, |best, (i, &d)| if d < v[best] { i } else { best })
}

/// Image de la boucle la plus proche de l'image en direct (même pose, même cadrage).
pub fn best_start(index: &[f32], live: &[f32]) -> usize {
    argmin(&pose_distances(index, live))
}

/// Ajustement qui rapproche la boucle du direct : contraste et luminosité (Y), teinte (U, V).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Grade {
    pub mean: f32,
    pub gain: f32,
    pub shift: f32,
    pub du: f32,
    pub dv: f32,
}

fn mean_u8(v: &[u8]) -> f32 {
    v.iter().map(|&x| x as f32).sum::<f32>() / v.len().max(1) as f32
}

fn std_u8(v: &[u8]) -> f32 {
    let m = mean_u8(v);
    (v.iter().map(|&x| (x as f32 - m).powi(2)).sum::<f32>() / v.len().max(1) as f32).sqrt()
}

pub fn grade_params(live: &[u8], lp: &[u8], w: usize, h: usize) -> Grade {
    let (n, q) = (w * h, w * h / 4);
    let gain = (std_u8(&live[..n]) / std_u8(&lp[..n]).max(1.0)).clamp(1.0 / MAX_GAIN, MAX_GAIN);
    let shift = (mean_u8(&live[..n]) - mean_u8(&lp[..n])).clamp(-MAX_SHIFT_Y, MAX_SHIFT_Y);
    let du = (mean_u8(&live[n..n + q]) - mean_u8(&lp[n..n + q])).clamp(-MAX_SHIFT_UV, MAX_SHIFT_UV);
    let dv = (mean_u8(&live[n + q..]) - mean_u8(&lp[n + q..])).clamp(-MAX_SHIFT_UV, MAX_SHIFT_UV);
    Grade { mean: mean_u8(&lp[..n]), gain, shift, du, dv }
}

pub fn apply_grade(frame: &Frame, grade: Option<Grade>, w: usize, h: usize) -> Frame {
    let Some(g) = grade else { return frame.clone() };
    if (g.gain - 1.0).abs() < 0.02 && g.shift.abs() < 1.0 && g.du.abs() < 1.0 && g.dv.abs() < 1.0 {
        return frame.clone(); // déjà assorties : rien à calculer
    }
    let (n, q) = (w * h, w * h / 4);
    let mut out = Vec::with_capacity(frame.len());
    out.extend(frame[..n].iter().map(|&p| ((p as f32 - g.mean) * g.gain + g.mean + g.shift).clamp(0.0, 255.0) as u8));
    out.extend(frame[n..n + q].iter().map(|&p| (p as f32 + g.du).clamp(0.0, 255.0) as u8));
    out.extend(frame[n + q..].iter().map(|&p| (p as f32 + g.dv).clamp(0.0, 255.0) as u8));
    Arc::new(out)
}

fn ffmpeg_bin() -> String {
    which("ffmpeg").map_or("ffmpeg".into(), |p| p.display().to_string())
}

/// Remplit le cadre (recadre ce qui dépasse) : pas de bandes noires, même format partout.
fn scale(w: usize, h: usize, fps: u32) -> String {
    format!("scale={w}:{h}:force_original_aspect_ratio=increase,crop={w}:{h},fps={fps},format=yuv420p")
}

pub fn source_cmd(path: &str, w: usize, h: usize, fps: u32, input_format: &str, start: f64) -> Vec<String> {
    let mut cmd = args![ffmpeg_bin(), "-hide_banner", "-loglevel", "error", "-nostdin"];
    if path.starts_with("/dev/") {
        cmd.extend(args!["-f", "v4l2"]);
        if !input_format.is_empty() {
            cmd.extend(args!["-input_format", input_format]);
        }
        cmd.extend(args!["-framerate", fps, "-video_size", format!("{w}x{h}"), "-i", path]);
    } else {
        // Une vidéo : la boucle, ou une fausse webcam pour les tests. Lue en temps réel, sans
        // fin, à partir de `start` (image de départ choisie pour que le changement ne se voie pas).
        cmd.extend(args!["-re", "-stream_loop", "-1"]);
        if start > 0.0 {
            cmd.extend(args!["-ss", format!("{start:.3}")]);
        }
        cmd.extend(args!["-i", path]);
    }
    cmd.extend(args!["-vf", scale(w, h, fps), "-an", "-f", "rawvideo", "-pix_fmt", "yuv420p", "-"]);
    cmd
}

/// Vignettes de toutes les images de la boucle (pour choisir l'image de départ).
pub fn loop_index(path: &str, w: usize, h: usize, fps: u32) -> Option<Vec<f32>> {
    let (th, tw) = THUMB;
    let vf = format!("{},scale={tw}:{th}:flags=area,format=gray", scale(w, h, fps));
    let out = Command::new(ffmpeg_bin())
        .args(["-hide_banner", "-loglevel", "error", "-nostdin", "-i", path, "-vf", &vf])
        .args(["-an", "-f", "rawvideo", "-pix_fmt", "gray", "-"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let size = th * tw;
    if !out.status.success() || out.stdout.len() < size {
        return None;
    }
    Some(out.stdout[..out.stdout.len() / size * size].iter().map(|&b| f32::from(b)).collect())
}

pub fn writer_cmd(output: &str, w: usize, h: usize, fps: u32) -> Vec<String> {
    let mut cmd = args![ffmpeg_bin(), "-hide_banner", "-loglevel", "error", "-nostdin", "-y"];
    cmd.extend(args!["-f", "rawvideo", "-pix_fmt", "yuv420p", "-s", format!("{w}x{h}"), "-r", fps, "-i", "-"]);
    if output.starts_with("/dev/video") {
        cmd.extend(args!["-f", "v4l2", "-pix_fmt", "yuv420p", output]);
    } else {
        cmd.extend(args!["-f", "rawvideo", output]); // tests : images brutes dans un fichier
    }
    cmd
}

/// Arrêt poli (SIGTERM), puis forcé au bout de 3 s.
fn terminate(child: &mut Child) {
    if child.try_wait().ok().flatten().is_some() {
        return;
    }
    #[cfg(unix)]
    unsafe {
        libc::kill(child.id() as libc::pid_t, libc::SIGTERM);
    }
    #[cfg(not(unix))]
    let _ = child.kill();
    let until = Instant::now() + Duration::from_secs(3);
    while Instant::now() < until {
        if child.try_wait().ok().flatten().is_some() {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// Un flux ffmpeg d'images brutes ; garde seulement la dernière image reçue.
#[derive(Clone)]
struct Source {
    latest: Arc<Mutex<Option<Frame>>>,
    done: Arc<AtomicBool>,
    error: Arc<Mutex<String>>,
    child: Arc<Mutex<Option<Child>>>,
}

impl Source {
    fn start(cmd: Vec<String>, frame_bytes: usize) -> Source {
        let src = Source {
            latest: Default::default(),
            done: Default::default(),
            error: Default::default(),
            child: Default::default(),
        };
        let spawned = Command::new(&cmd[0])
            .args(&cmd[1..])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn();
        let mut child = match spawned {
            Ok(c) => c,
            Err(e) => {
                *src.error.lock().unwrap() = e.to_string();
                src.done.store(true, Ordering::SeqCst);
                return src;
            }
        };
        let (mut out, err) = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
        *src.child.lock().unwrap() = Some(child);
        let s = src.clone();
        std::thread::spawn(move || {
            let last_err = std::thread::spawn(move || BufReader::new(err).lines().map_while(Result::ok).last());
            loop {
                let mut buf = vec![0u8; frame_bytes];
                if out.read_exact(&mut buf).is_err() {
                    break;
                }
                *s.latest.lock().unwrap() = Some(Arc::new(buf));
            }
            let code = s.child.lock().unwrap().as_mut().and_then(|c| c.wait().ok()).and_then(|st| st.code());
            let line = last_err.join().ok().flatten().filter(|l| !l.trim().is_empty());
            *s.error.lock().unwrap() =
                line.unwrap_or_else(|| format!("flux terminé (code {})", code.map_or("?".into(), |c| c.to_string())));
            s.done.store(true, Ordering::SeqCst);
        });
        src
    }

    fn latest(&self) -> Option<Frame> {
        self.latest.lock().unwrap().clone()
    }

    fn done(&self) -> bool {
        self.done.load(Ordering::SeqCst)
    }

    fn error(&self) -> String {
        self.error.lock().unwrap().clone()
    }

    fn stop(&self) {
        if let Some(c) = self.child.lock().unwrap().as_mut() {
            terminate(c);
        }
    }

    /// Arrêt en fond : arrêter ffmpeg prend près d'une seconde, et la boucle d'images ne doit
    /// jamais attendre (sinon le fondu est écrasé, l'image saccade).
    fn stop_later(self) {
        std::thread::spawn(move || self.stop());
    }
}

/// Webcam ouverte et qui donne des images, ou la raison de l'échec.
fn open_webcam(device: &str, w: usize, h: usize, fps: u32) -> Result<Source, String> {
    let mut error = String::new();
    let formats: &[&str] = if device.starts_with("/dev/") { &WEBCAM_FORMATS } else { &[""] };
    for fmt in formats {
        let src = Source::start(source_cmd(device, w, h, fps, fmt, 0.0), w * h * 3 / 2);
        let deadline = Instant::now() + Duration::from_secs(6);
        while Instant::now() < deadline && src.latest().is_none() && !src.done() {
            std::thread::sleep(Duration::from_millis(50));
        }
        if src.latest().is_some() {
            return Ok(src);
        }
        src.stop();
        error = Some(src.error()).filter(|e| !e.is_empty()).unwrap_or("aucune image".into());
    }
    Err(error)
}

/// Réglages du mélangeur (ses options de ligne de commande).
#[derive(Debug, Clone)]
pub struct Args {
    pub output: String,
    pub webcam: String,
    pub clip: String,
    pub mode: String,
    pub w: usize,
    pub h: usize,
    pub fps: u32,
    pub state: PathBuf,
    pub control: PathBuf,
    pub fade: f64,
    pub match_wait: f64,
    pub match_max: f32,
    /// S'arrêter après (tests) ; 0 = jamais.
    pub seconds: f64,
}

impl Args {
    pub fn parse(argv: &[String]) -> Result<Args, String> {
        let mut a = Args {
            output: String::new(),
            webcam: String::new(),
            clip: String::new(),
            mode: "live".into(),
            w: 1280,
            h: 720,
            fps: 30,
            state: PathBuf::new(),
            control: PathBuf::new(),
            fade: 0.0,
            match_wait: 8.0,
            match_max: MATCH_MAX,
            seconds: 0.0,
        };
        let mut it = argv.iter();
        while let Some(k) = it.next() {
            let v = it.next().ok_or(format!("{k} : valeur manquante"))?.clone();
            let num = |v: &str| v.parse::<f64>().map_err(|_| format!("{k} : nombre attendu"));
            match k.as_str() {
                "--output" => a.output = v,
                "--webcam" => a.webcam = v,
                "--clip" => a.clip = v,
                "--mode" if v == "live" || v == "loop" => a.mode = v,
                "--size" => {
                    let (w, h) = v.split_once('x').ok_or("--size : 1280x720 attendu")?;
                    a.w = w.parse().map_err(|_| "--size : 1280x720 attendu")?;
                    a.h = h.parse().map_err(|_| "--size : 1280x720 attendu")?;
                }
                "--fps" => a.fps = num(&v)?.max(1.0) as u32,
                "--state" => a.state = v.into(),
                "--control" => a.control = v.into(),
                "--fade" => a.fade = num(&v)?.max(0.0),
                "--match-wait" => a.match_wait = num(&v)?.max(0.0),
                "--match-max" => a.match_max = num(&v)? as f32,
                "--seconds" => a.seconds = num(&v)?,
                _ => return Err(format!("option inconnue : {k} {v}")),
            }
        }
        if a.output.is_empty() || a.state.as_os_str().is_empty() || a.control.as_os_str().is_empty() {
            return Err("--output, --state et --control sont obligatoires".into());
        }
        Ok(a)
    }
}

fn now_s() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

pub struct Mixer {
    a: Args,
    n: usize,
    mode: String,
    clip: String,
    error: String,
    webcam: Option<Source>,
    webcam_opening: bool,
    webcam_tx: Sender<Result<Source, String>>,
    webcam_rx: Receiver<Result<Source, String>>,
    lp: Option<Source>,
    /// Source réellement à l'écran : "live", "loop" ou "" (noir du démarrage).
    shown: &'static str,
    /// Vignettes de la boucle, construites en fond.
    index: Option<Arc<Vec<f32>>>,
    index_tx: Sender<(String, Option<Vec<f32>>)>,
    index_rx: Receiver<(String, Option<Vec<f32>>)>,
    grade: Option<Grade>,
    /// Bascule demandée, en attente de ta pose.
    pending: String,
    /// Dernière relance de la boucle sur ta pose.
    seek_t: Option<Instant>,
    /// Début de l'attente du bon moment pour couper.
    return_t0: Option<Instant>,
    fade_from: Option<Frame>,
    fade_t0: Instant,
    last: Frame,
    since: f64,
    /// Posé par SIGUSR1 (ou les tests) : relire le fichier de commande.
    pub reload: Arc<AtomicBool>,
    /// Posé par SIGTERM / Ctrl+C (ou les tests) : arrêt propre.
    pub stop: Arc<AtomicBool>,
}

impl Mixer {
    pub fn new(a: Args) -> Mixer {
        let (webcam_tx, webcam_rx) = channel();
        let (index_tx, index_rx) = channel();
        Mixer {
            n: a.w * a.h * 3 / 2,
            mode: a.mode.clone(),
            clip: a.clip.clone(),
            error: String::new(),
            webcam: None,
            webcam_opening: false,
            webcam_tx,
            webcam_rx,
            lp: None,
            shown: "",
            index: None,
            index_tx,
            index_rx,
            grade: None,
            pending: String::new(),
            seek_t: None,
            return_t0: None,
            fade_from: None,
            fade_t0: Instant::now(),
            last: Arc::new(black(a.w, a.h)),
            since: now_s(),
            reload: Default::default(),
            stop: Default::default(),
            a,
        }
    }

    // --- sources ------------------------------------------------------------------------

    fn open_loop(&mut self, clip: &str, start: f64) {
        let old = self.lp.take();
        if !clip.is_empty() {
            self.lp = Some(Source::start(source_cmd(clip, self.a.w, self.a.h, self.a.fps, "", start), self.n));
        }
        if let Some(o) = old {
            o.stop_later();
        }
        let changed = clip != self.clip || self.index.is_none();
        self.clip = clip.to_string();
        if changed {
            self.index = None;
            // En fond : quelques secondes de décodage, la diffusion ne doit pas attendre.
            let (tx, c, w, h, fps) = (self.index_tx.clone(), clip.to_string(), self.a.w, self.a.h, self.a.fps);
            std::thread::spawn(move || {
                let idx = if c.is_empty() { None } else { loop_index(&c, w, h, fps) };
                let _ = tx.send((c, idx));
            });
        }
    }

    /// « Je m'absente » : la boucle repart de l'image la plus proche de l'image en direct.
    fn start_loop_near_live(&mut self) {
        let live = if self.shown == "live" { thumb(&self.last, self.a.w, self.a.h) } else { None };
        let (Some(index), Some(live)) = (self.index.clone(), live) else { return };
        if self.clip.is_empty() {
            return;
        }
        let clip = self.clip.clone();
        self.open_loop(&clip, best_start(&index, &live) as f64 / f64::from(self.a.fps));
    }

    /// Dans un fil à part : la boucle reste à l'écran pendant que la webcam s'allume.
    fn open_webcam(&mut self) {
        self.webcam = None;
        self.webcam_opening = true;
        let (tx, dev, w, h, fps) = (self.webcam_tx.clone(), self.a.webcam.clone(), self.a.w, self.a.h, self.a.fps);
        std::thread::spawn(move || {
            let _ = tx.send(open_webcam(&dev, w, h, fps));
        });
    }

    fn close_webcam(&mut self) {
        if let Some(src) = self.webcam.take() {
            src.stop_later();
        }
    }

    /// Résultats des fils de fond : webcam ouverte, vignettes de la boucle.
    fn collect(&mut self) {
        while let Ok(res) = self.webcam_rx.try_recv() {
            self.webcam_opening = false;
            if self.mode != "live" {
                // Parti entre-temps : on referme.
                if let Ok(src) = res {
                    src.stop_later();
                }
                continue;
            }
            match res {
                Ok(src) => self.webcam = Some(src),
                Err(e) => {
                    self.error = format!(
                        "webcam {} inutilisable ({e}). Dans l'appli de visio, choisis la caméra virtuelle, pas la \
                         vraie webcam.",
                        self.a.webcam
                    );
                    if self.lp.is_some() {
                        self.mode = "loop".into();
                    }
                    self.write_state();
                }
            }
        }
        while let Ok((clip, idx)) = self.index_rx.try_recv() {
            if clip == self.clip {
                self.index = idx.map(Arc::new);
            }
        }
    }

    pub fn apply_control(&mut self) {
        let Some(ctl) =
            std::fs::read_to_string(&self.a.control).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok())
        else {
            return;
        };
        let clip = ctl["clip"].as_str().filter(|c| !c.is_empty()).map_or(self.clip.clone(), String::from);
        if clip != self.clip {
            self.open_loop(&clip, 0.0);
        }
        let mut mode = match ctl["mode"].as_str() {
            Some(m @ ("live" | "loop")) => m.to_string(),
            _ => self.mode.clone(),
        };
        if mode == "loop" && self.lp.is_none() {
            self.error = "aucune boucle à diffuser : crée-en une dans l'onglet Caméra".into();
            mode = "live".into();
        }
        if mode != self.mode {
            self.error.clear();
            self.since = now_s();
            self.return_t0 = None;
            self.pending = if self.shown.is_empty() { String::new() } else { mode.clone() };
            if mode == "loop" {
                self.start_loop_near_live();
            }
        }
        self.mode = mode;
        let webcam_gone = self.webcam.as_ref().is_none_or(Source::done);
        if self.mode == "live" && !self.a.webcam.is_empty() && webcam_gone && !self.webcam_opening {
            self.open_webcam();
        }
        self.write_state();
    }

    // --- état ---------------------------------------------------------------------------

    fn write_state(&self) {
        let state = json!({"pid": std::process::id(), "mode": self.mode, "clip": self.clip, "since": self.since,
                           "webcam": self.a.webcam, "output": self.a.output, "error": self.error,
                           "pending": self.pending});
        let tmp = self.a.state.with_extension("json.tmp");
        if std::fs::write(&tmp, state.to_string()).is_ok() {
            let _ = std::fs::rename(&tmp, &self.a.state);
        }
    }

    // --- image par image ----------------------------------------------------------------

    fn frame(&mut self) -> Frame {
        self.collect();
        let webcam_alive = self.webcam.as_ref().filter(|s| !s.done());
        let live = webcam_alive.and_then(Source::latest);
        let lp = self.lp.as_ref().and_then(Source::latest);
        if self.mode == "live" && self.webcam.as_ref().is_some_and(Source::done) {
            // Webcam perdue (débranchée, prise par une autre appli) : la boucle prend le relais.
            self.error = format!("webcam perdue : {}", self.webcam.as_ref().map(Source::error).unwrap_or_default());
            self.close_webcam();
            if self.lp.is_some() {
                self.mode = "loop".into();
            }
            self.write_state();
        }
        // Au démarrage, noir jusqu'à la première image de la webcam ; au retour, la boucle
        // reste affichée jusque-là.
        let mut want: &'static str = if self.mode == "live" && live.is_some() {
            "live"
        } else if lp.is_some() && (self.mode == "loop" || self.shown == "loop") {
            "loop"
        } else {
            ""
        };
        if want.is_empty() && live.is_some() {
            want = "live";
        }
        if let (Some(l), Some(o)) = (&live, &lp) {
            if want == "live" && self.shown == "loop" && !self.good_moment(o, l, l, false) {
                want = "loop"; // retour : on attend que la boucle passe par ta pose
            } else if want == "loop" && self.shown == "live" && !self.good_moment(l, o, l, true) {
                want = "live"; // départ : on attend que tu prennes la pose de la boucle
            }
        }
        // Bascule demandée, pas encore faite : la fenêtre le dit.
        let pending = if !self.shown.is_empty() && want != self.mode { self.mode.clone() } else { String::new() };
        if pending != self.pending {
            self.pending = pending;
            self.write_state();
        }
        if want != self.shown {
            self.return_t0 = None;
            if want == "loop"
                && self.shown == "live"
                && let Some(o) = &lp
            {
                // Boucle assortie au direct qu'elle remplace (lumière, couleurs).
                self.grade = Some(grade_params(&self.last, o, self.a.w, self.a.h));
            }
            if !self.shown.is_empty() && self.a.fade > 0.0 {
                // pas de fondu depuis le noir du démarrage
                self.fade_from = Some(self.last.clone());
                self.fade_t0 = Instant::now();
            }
            self.shown = want;
            if want == "loop" && self.mode == "loop" {
                self.close_webcam(); // absent : le voyant de la webcam s'éteint
            }
        }
        let chosen = match want {
            "live" => live,
            "loop" => lp.map(|o| apply_grade(&o, self.grade, self.a.w, self.a.h)),
            _ => None,
        };
        let mut frame = chosen.unwrap_or_else(|| self.last.clone());
        if let Some(from) = &self.fade_from {
            let t = self.fade_t0.elapsed().as_secs_f64() / self.a.fade;
            if t >= 1.0 {
                self.fade_from = None;
            } else {
                frame = Arc::new(blend(from, &frame, t));
            }
        }
        frame
    }

    /// Peut-on couper de `current` à `next` sans que ça se voie ? Il faut que ta pose du
    /// moment existe dans la boucle (écart ≤ `match_max` avec sa meilleure image) et que les
    /// deux images à l'écran soient presque aussi proches que possible. Sinon on attend, au
    /// plus `match_wait` s, puis on coupe quand même. `seek` (départ) : la boucle est relancée
    /// sur l'image qui colle à ta pose, plutôt que d'attendre qu'elle y passe.
    pub fn good_moment(&mut self, current: &[u8], next: &[u8], live: &[u8], seek: bool) -> bool {
        let now = Instant::now();
        let t0 = *self.return_t0.get_or_insert(now);
        if now.duration_since(t0).as_secs_f64() >= self.a.match_wait {
            return true; // pas trouvé à temps : on coupe quand même
        }
        let (w, h) = (self.a.w, self.a.h);
        let (Some(a), Some(b), Some(lt)) = (thumb(current, w, h), thumb(next, w, h), thumb(live, w, h)) else {
            return true;
        };
        let here = pose_distances(&b, &a)[0];
        let Some(index) = self.index.clone() else {
            return here <= self.a.match_max; // index en construction (premières secondes)
        };
        let dist = pose_distances(&index, &lt);
        let best = dist.iter().copied().fold(f32::INFINITY, f32::min);
        if best > self.a.match_max {
            return false; // ta pose n'est pas dans la boucle : on attend
        }
        if here <= (best * 1.3 + 0.5).min(self.a.match_max * 1.5) {
            return true;
        }
        if seek && self.seek_t.is_none_or(|t| now.duration_since(t) >= Duration::from_secs(1)) {
            self.seek_t = Some(now); // une relance par seconde au plus
            let clip = self.clip.clone();
            self.open_loop(&clip, argmin(&dist) as f64 / f64::from(self.a.fps));
        }
        false
    }

    /// Diffuse jusqu'à l'arrêt ; code de sortie.
    pub fn run(&mut self) -> i32 {
        if !self.clip.is_empty() {
            let clip = self.clip.clone();
            self.open_loop(&clip, 0.0);
        }
        if self.mode == "live" && !self.a.webcam.is_empty() {
            self.open_webcam();
        } else if self.mode == "live" && self.lp.is_none() {
            eprintln!("ni webcam ni boucle");
            return 2;
        }
        let log = self.a.state.with_file_name("mixer-writer.log");
        let cmd = writer_cmd(&self.a.output, self.a.w, self.a.h, self.a.fps);
        let err = std::fs::File::create(&log).map(Stdio::from).unwrap_or(Stdio::null());
        let mut writer =
            match Command::new(&cmd[0]).args(&cmd[1..]).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(err).spawn()
            {
                Ok(w) => w,
                Err(e) => {
                    eprintln!("caméra virtuelle : {e}");
                    return 1;
                }
            };
        let mut stdin = writer.stdin.take().unwrap();
        self.write_state();
        let period = Duration::from_secs_f64(1.0 / f64::from(self.a.fps));
        let start = Instant::now();
        let mut next_t = start;
        let mut code = 0;
        while !self.stop.load(Ordering::SeqCst) && !signals::stop() {
            if self.reload.swap(false, Ordering::SeqCst) | signals::reload() {
                self.apply_control();
            }
            let frame = self.frame();
            if stdin.write_all(&frame).is_err() {
                let text = std::fs::read_to_string(&log).unwrap_or_default();
                eprintln!("caméra virtuelle : {}", text.trim().lines().last().unwrap_or("écriture impossible"));
                code = 1;
                break;
            }
            self.last = frame;
            if self.a.seconds > 0.0 && start.elapsed().as_secs_f64() >= self.a.seconds {
                break;
            }
            next_t += period;
            let now = Instant::now();
            if next_t > now {
                std::thread::sleep(next_t - now);
            } else if now - next_t > Duration::from_secs(1) {
                next_t = now; // machine très chargée : on ne rattrape pas
            }
        }
        for src in [self.webcam.take(), self.lp.take()].into_iter().flatten() {
            src.stop();
        }
        drop(stdin);
        let until = Instant::now() + Duration::from_secs(5);
        while writer.try_wait().ok().flatten().is_none() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = writer.kill();
        let _ = writer.wait();
        let mine = std::fs::read_to_string(&self.a.state)
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            .is_some_and(|s| s["pid"].as_u64() == Some(u64::from(std::process::id())));
        if mine {
            let _ = std::fs::remove_file(&self.a.state);
        }
        code
    }
}

/// SIGUSR1 (relire la commande), SIGTERM et SIGINT (arrêter) : de simples drapeaux.
mod signals {
    use std::sync::atomic::{AtomicBool, Ordering};

    static RELOAD: AtomicBool = AtomicBool::new(false);
    static STOP: AtomicBool = AtomicBool::new(false);

    pub fn reload() -> bool {
        RELOAD.swap(false, Ordering::SeqCst)
    }

    pub fn stop() -> bool {
        STOP.load(Ordering::SeqCst)
    }

    #[cfg(unix)]
    pub fn install() {
        extern "C" fn on_reload(_: libc::c_int) {
            RELOAD.store(true, Ordering::SeqCst);
        }
        extern "C" fn on_stop(_: libc::c_int) {
            STOP.store(true, Ordering::SeqCst);
        }
        unsafe {
            libc::signal(libc::SIGUSR1, on_reload as *const () as libc::sighandler_t);
            libc::signal(libc::SIGTERM, on_stop as *const () as libc::sighandler_t);
            libc::signal(libc::SIGINT, on_stop as *const () as libc::sighandler_t);
        }
    }

    #[cfg(not(unix))]
    pub fn install() {}
}

/// `meeting-companion camera.mixer --output … --state … --control …` ; code de sortie.
pub fn main(argv: &[String]) -> i32 {
    let args = match Args::parse(argv) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    signals::install();
    Mixer::new(args).run()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blend_goes_from_a_to_b() {
        let (a, b) = (vec![0u8; 6], vec![200u8; 6]);
        assert_eq!(blend(&a, &b, 0.0), a);
        assert_eq!(blend(&a, &b, 1.0), b);
        assert_eq!(blend(&a, &b, 0.5), vec![100u8; 6]);
    }

    /// Générateur pseudo-aléatoire minimal (tests reproductibles, sans dépendance).
    fn noise(seed: &mut u64) -> f32 {
        *seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((*seed >> 33) % 256) as f32
    }

    #[test]
    fn best_start_finds_the_same_pose() {
        let px = THUMB.0 * THUMB.1;
        let mut seed = 7;
        let index: Vec<f32> = (0..50 * px).map(|_| noise(&mut seed)).collect();
        let live: Vec<f32> = index[37 * px..38 * px].iter().map(|v| v + 30.0).collect(); // plus lumineuse
        assert_eq!(best_start(&index, &live), 37);
    }

    fn args(w: usize, h: usize) -> Args {
        Args::parse(&args![
            "--output",
            "x",
            "--state",
            "s",
            "--control",
            "c",
            "--size",
            format!("{w}x{h}"),
            "--fps",
            10
        ])
        .unwrap()
    }

    /// Pose absente de la boucle (tu regardes ailleurs) : pas de coupure, même si c'est « la
    /// moins éloignée » ; dès que tu reprends la pose de la boucle : coupure ; au bout de
    /// `match_wait` s : coupure quand même.
    #[test]
    fn cut_waits_until_your_pose_is_in_the_loop() {
        let (w, h) = (64, 36);
        let frame = |f: &dyn Fn(usize, usize) -> u8| {
            let mut v: Vec<u8> = (0..w * h).map(|i| f(i / w, i % w)).collect();
            v.resize(w * h * 3 / 2, 128);
            v
        };
        let screen = frame(&|_, x| if x < 32 { 60 } else { 190 }); // la pose de la boucle
        let away = frame(&|y, _| if y < 18 { 60 } else { 190 }); // tête tournée
        let mut m = Mixer::new(args(w, h));
        m.index = Some(Arc::new(thumb(&screen, w, h).unwrap().repeat(5)));
        assert!(!m.good_moment(&away, &screen, &away, false));
        assert!(m.good_moment(&screen, &screen, &screen, false));
        m.return_t0 = Some(Instant::now() - Duration::from_secs(9));
        assert!(m.good_moment(&away, &screen, &away, false));
    }

    #[test]
    fn grade_matches_live_within_limits() {
        let (w, h) = (64, 36);
        let n = w * h;
        let frame = |y: u8, u: u8, v: u8| {
            let mut f = vec![y; n];
            f.extend(vec![u; n / 4]);
            f.extend(vec![v; n / 4]);
            Arc::new(f)
        };
        let (live, lp) = (frame(120, 130, 125), frame(100, 126, 128));
        let g = grade_params(&live, &lp, w, h);
        let out = apply_grade(&lp, Some(g), w, h);
        assert!((mean_u8(&out[..n]) - 120.0).abs() < 1.0 && (mean_u8(&out[n..n + n / 4]) - 130.0).abs() < 1.0);
        let far = grade_params(&frame(250, 128, 128), &frame(10, 128, 128), w, h);
        assert_eq!(far.shift, MAX_SHIFT_Y); // ajustement plafonné
    }

    #[test]
    fn options() {
        assert!(Args::parse(&args!["--output", "x"]).is_err());
        assert!(Args::parse(&args!["--output", "x", "--state", "s", "--control", "c", "--mode", "autre"]).is_err());
        let a = Args::parse(&args!["--output", "x", "--state", "s", "--control", "c", "--match-max", "0.8"]).unwrap();
        assert_eq!((a.w, a.h, a.fps, a.match_max, a.mode.as_str()), (1280, 720, 30, 0.8, "live"));
    }

    /// Fausse webcam rouge, boucle bleue : direct → absent → retour, sans coupure du flux.
    /// Teinte de chaque image par la moyenne du plan U : rouge ≈ 90, bleu ≈ 240, noir 128.
    #[cfg(unix)]
    fn run_mixer(fade: f64, seconds: f64, back: bool) -> Option<Vec<i32>> {
        which("ffmpeg")?;
        let dir = tempfile::tempdir().unwrap();
        let (w, h, fps) = (64usize, 36usize, 10u32);
        let clip = |color: &str, name: &str| {
            let out = dir.path().join(name);
            let ok = Command::new("ffmpeg")
                .args(["-hide_banner", "-loglevel", "error", "-y", "-f", "lavfi", "-i"])
                .arg(format!("color=c={color}:s={w}x{h}:r={fps}:d=2"))
                .args(["-c:v", "libx264", "-pix_fmt", "yuv420p"])
                .arg(&out)
                .status()
                .is_ok_and(|s| s.success());
            ok.then(|| out.display().to_string())
        };
        let (webcam, lp) = (clip("red", "webcam.mp4")?, clip("blue", "loop.mp4")?);
        let (out, state, control) =
            (dir.path().join("out.yuv"), dir.path().join("play.json"), dir.path().join("mixer.json"));
        let a = Args::parse(&args![
            "--output",
            out.display(),
            "--webcam",
            webcam,
            "--clip",
            lp,
            "--mode",
            "live",
            "--size",
            format!("{w}x{h}"),
            "--fps",
            fps,
            "--state",
            state.display(),
            "--control",
            control.display(),
            "--seconds",
            seconds,
            "--fade",
            fade
        ])
        .unwrap();
        let mut m = Mixer::new(a);
        let (reload, st) = (m.reload.clone(), state.clone());
        let t = std::thread::spawn(move || m.run());
        let read = || std::fs::read_to_string(&st).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok());
        for _ in 0..100 {
            if read().is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(read().unwrap()["mode"], "live");
        std::thread::sleep(Duration::from_secs(2));
        std::fs::write(&control, json!({"mode": "loop", "clip": lp}).to_string()).unwrap();
        reload.store(true, Ordering::SeqCst); // je m'absente
        std::thread::sleep(Duration::from_millis(500));
        assert_eq!(read().unwrap()["mode"], "loop");
        if back {
            std::thread::sleep(Duration::from_secs(2));
            std::fs::write(&control, json!({"mode": "live"}).to_string()).unwrap();
            reload.store(true, Ordering::SeqCst); // je suis de retour
        }
        assert_eq!(t.join().unwrap(), 0);
        assert!(!state.exists()); // arrêt propre : état effacé
        let n = w * h * 3 / 2;
        let data = std::fs::read(&out).unwrap();
        Some(data.chunks_exact(n).map(|f| mean_u8(&f[w * h..w * h + w * h / 4]) as i32).collect())
    }

    #[cfg(unix)]
    #[test]
    fn mixer_switches_with_a_fade() {
        let Some(u) = run_mixer(0.6, 7.0, true) else { return };
        assert!(u.len() >= 60, "flux continu, sans trou : {}", u.len());
        let kinds: Vec<char> = u
            .iter()
            .map(|&x| {
                if x < 105 {
                    'R'
                } else if x > 215 {
                    'B'
                } else {
                    '~'
                }
            })
            .collect();
        let mut seq: String =
            kinds.iter().enumerate().filter(|(i, k)| *i == 0 || **k != kinds[i - 1]).map(|(_, k)| *k).collect();
        seq = seq.trim_start_matches('~').to_string();
        // Machine chargée : la webcam s'ouvre après la boucle, montrée en attendant.
        let seq = seq.strip_prefix("B~").unwrap_or(&seq);
        assert_eq!(seq, "R~B~R", "{u:?}"); // direct, fondu, boucle, fondu, direct
        let first_live = u.iter().position(|&x| x < 100).unwrap();
        let fades = u[first_live..].iter().filter(|&&x| (105..=215).contains(&x)).count();
        assert!(fades >= 6, "deux vrais fondus, pas des sauts : {u:?}");
    }

    /// Par défaut, coupure nette : aucune image mêlant la webcam et la boucle (pas de fantôme).
    #[cfg(unix)]
    #[test]
    fn mixer_cuts_cleanly_by_default() {
        let Some(u) = run_mixer(0.0, 5.0, false) else { return };
        let shown: Vec<i32> = u.iter().copied().filter(|&x| x != 128).collect(); // sans le noir
        let first_red = shown.iter().position(|&x| x < 105).expect("webcam jamais montrée");
        let after = &shown[first_red..];
        assert!(after.iter().any(|&x| x > 215), "{u:?}"); // on est bien passé sur la boucle
        assert!(!after.iter().any(|&x| (105..=215).contains(&x)), "{u:?}"); // sans image de fondu
    }
}
