//! Onglet « Caméra » de la fenêtre : boucle vidéo diffusée comme
//! webcam.
//!
//! Un seul travail à la fois (enregistrer, analyser, construire), dans un fil à part ; la
//! page suit par des événements `cam_*` :
//!
//! ```text
//! {"type": "cam_job", "job": "record|detect|clean|build|verify|choose|idle", "src": …}
//! {"type": "cam_log", "text": …}
//! {"type": "cam_tiles", "src": …, "preview": …, "tiles": […]}     choisir sa vignette
//! {"type": "cam_done", "loop": {…}} / {"type": "cam_error", "text": …}
//! {"type": "cam_library", "loops": […], "captures": […]}
//! {"type": "cam_status", "device": …, "exists": …, "playing": {"mode": "live"|"loop", …} | null}
//! ```
//!
//! Diffusion : le mélangeur montre la vraie webcam en direct, ou la boucle quand on s'absente
//! (`cam_live` / `cam_away` / `cam_back`), sans couper la caméra.
//!
//! Construire une boucle prend le processeur plusieurs minutes. C'est permis pendant une
//! réunion (c'est justement en appel qu'on filme sa vignette, et qu'on veut sa boucle) :
//! l'analyse et l'encodage tournent en **priorité basse** (nice 19, ffmpeg compris), la
//! transcription en direct garde la main. L'enregistrement reste en priorité normale (il
//! perdrait des images). Diffuser ne coûte presque rien : permis à tout moment.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use super::media::{CANCELLED, file_name, sibling};
use super::{capture, doctor, pipeline, vcam};
use crate::config::Camera;
use crate::events::Sink;

/// Durées d'enregistrement proposées dans la page (s).
pub const DURATIONS: [u32; 5] = [60, 120, 300, 600, 900];
/// Fichiers du dossier des boucles que la page peut afficher (aperçus, boucles).
pub const FILES: [&str; 3] = ["png", "jpg", "mp4"];

#[derive(Default)]
struct State {
    job: String,
    src: Option<PathBuf>,
    /// Vignettes en attente d'un choix.
    tiles: Option<Value>,
}

pub struct Jobs {
    cfg: Camera,
    sink: Arc<dyn Sink>,
    state: Mutex<State>,
    running: AtomicBool,
    /// Fin d'enregistrement anticipée (on garde ce qui est enregistré).
    stop: AtomicBool,
    /// Abandon.
    cancel: AtomicBool,
    /// Diffusion lancée depuis cette fenêtre : arrêtée à la fermeture.
    started_here: AtomicBool,
    /// Une réunion est en cours d'enregistrement (au lancement du travail).
    meeting: AtomicBool,
}

impl Jobs {
    pub fn new(cfg: Camera, sink: Arc<dyn Sink>) -> Arc<Jobs> {
        // Mot de passe administrateur : fenêtre du système.
        vcam::GRAPHICAL.store(true, Ordering::SeqCst);
        Arc::new(Jobs {
            cfg,
            sink,
            state: Mutex::new(State { job: "idle".into(), ..State::default() }),
            running: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            cancel: AtomicBool::new(false),
            started_here: AtomicBool::new(false),
            meeting: AtomicBool::new(false),
        })
    }

    // --- état ---------------------------------------------------------------------------

    pub fn running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    pub fn job(&self) -> String {
        self.state.lock().unwrap().job.clone()
    }

    pub fn playing(&self) -> bool {
        vcam::playing(&self.cfg)
    }

    /// Diffusion lancée depuis cette fenêtre : la fermer l'arrête (`shutdown`).
    pub fn started_here(&self) -> bool {
        self.started_here.load(Ordering::SeqCst)
    }

    pub fn snapshot(&self) -> Value {
        let s = self.state.lock().unwrap();
        json!({"job": s.job, "src": s.src.as_deref().map(file_name), "tiles": s.tiles, "durations": DURATIONS,
               "label": self.cfg.card_label, "data_dir": self.cfg.data_dir.display().to_string()})
    }

    fn emit(&self, e: Value) {
        self.sink.emit(e);
    }

    fn say(&self, text: &str) {
        self.emit(json!({"type": "cam_log", "text": text}));
    }

    fn set_job(&self, job: &str) {
        let src = {
            let mut s = self.state.lock().unwrap();
            s.job = job.into();
            s.src.as_deref().map(file_name)
        };
        self.emit(json!({"type": "cam_job", "job": job, "src": src}));
    }

    pub fn library(&self) -> Value {
        json!({"type": "cam_library", "loops": pipeline::list_loops(&self.cfg),
               "captures": pipeline::list_captures(&self.cfg)})
    }

    pub fn status(&self) -> Value {
        let mut st = vcam::status(&self.cfg);
        st["type"] = json!("cam_status");
        st
    }

    fn backend(&self) -> Option<String> {
        capture::screen_backend(&self.cfg, &capture::current_env()).ok()
    }

    // --- commandes de la page -----------------------------------------------------------

    /// Exécute une commande `cam_*` ; renvoie éventuellement une réponse pour la page.
    /// `busy_meeting` : une réunion est en cours d'enregistrement.
    pub fn handle(self: &Arc<Self>, msg: &Value, busy_meeting: bool) -> Result<Option<Value>, String> {
        let cmd = msg["cmd"].as_str().unwrap_or_default();
        self.meeting.store(busy_meeting, Ordering::SeqCst);
        let name = msg["name"].as_str().unwrap_or_default();
        let say = |t: &str| self.say(t);
        if !doctor::SUPPORTED && !matches!(cmd, "cam_library" | "cam_status" | "cam_doctor") {
            return Err(doctor::UNSUPPORTED.into());
        }
        match cmd {
            "cam_library" => return Ok(Some(self.library())),
            "cam_status" => return Ok(Some(self.status())),
            "cam_doctor" => {
                return Ok(Some(json!({"type": "cam_doctor", "checks": doctor::checks(&self.cfg),
                                      "backend": self.backend(), "supported": doctor::SUPPORTED})));
            }
            "cam_record" => {
                let seconds = msg["seconds"].as_f64().filter(|s| *s > 0.0).unwrap_or(600.0);
                if !(10.0..=3600.0).contains(&seconds) {
                    return Err("durée entre 10 s et 1 h".into());
                }
                let cam = msg["source"] == "cam";
                let region = msg["region"].as_bool().unwrap_or(false);
                self.start(move |j| j.record_then_prepare(cam, seconds, region))?;
            }
            "cam_from" => {
                let src = pipeline::resolve(&self.cfg, name)?;
                self.start(move |j| j.prepare(&src))?;
            }
            "cam_pick" => {
                let (src, crop) = {
                    let mut s = self.state.lock().unwrap();
                    let (Some(tiles), Some(src)) = (s.tiles.clone(), s.src.clone()) else {
                        return Err("aucune vignette à choisir".into());
                    };
                    let index = msg["index"].as_u64().unwrap_or(0) as usize;
                    let crop = tiles["tiles"]
                        .get(index)
                        .and_then(|t| t["crop"].as_str())
                        .ok_or("vignette inconnue")?
                        .to_string();
                    s.tiles = None;
                    (src, crop)
                };
                self.start(move |j| j.make(&src, Some(&crop)))?;
            }
            "cam_finish" => self.stop.store(true, Ordering::SeqCst),
            "cam_cancel" => {
                self.cancel.store(true, Ordering::SeqCst);
                if !self.running() {
                    self.state.lock().unwrap().tiles = None;
                    self.set_job("idle");
                }
            }
            // Boucle à l'écran (« je m'absente ») ; avec un nom, elle devient celle des absences.
            "cam_play" | "cam_away" => {
                let clip = if name.is_empty() { None } else { Some(pipeline::resolve(&self.cfg, name)?) };
                vcam::set_mode(&self.cfg, "loop", &say, clip.as_deref())?;
                self.started_here.store(true, Ordering::SeqCst);
                return Ok(Some(self.status()));
            }
            "cam_absence" => {
                vcam::set_absence(&self.cfg, &pipeline::resolve(&self.cfg, name)?)?;
                return Ok(Some(self.status()));
            }
            "cam_live" | "cam_back" => {
                vcam::set_mode(&self.cfg, "live", &say, None)?;
                self.started_here.store(true, Ordering::SeqCst);
                return Ok(Some(self.status()));
            }
            "cam_stop_play" => {
                vcam::stop_player(&self.cfg, Some(&say));
                return Ok(Some(self.status()));
            }
            "cam_unload" => {
                vcam::unload(&self.cfg, &say)?;
                return Ok(Some(self.status()));
            }
            "cam_delete" => {
                let st = vcam::status(&self.cfg);
                if st["playing"]["name"] == name {
                    return Err("cette boucle est diffusée : arrête d'abord la diffusion".into());
                }
                let removed = pipeline::delete(&self.cfg, name, msg["source"].as_bool().unwrap_or(false))?;
                self.say(&format!("Supprimé : {}", removed.join(", ")));
                return Ok(Some(self.library()));
            }
            _ => {}
        }
        Ok(None)
    }

    // --- travail en fond ----------------------------------------------------------------

    fn start(self: &Arc<Self>, work: impl FnOnce(&Jobs) -> Result<(), String> + Send + 'static) -> Result<(), String> {
        if self.running.swap(true, Ordering::SeqCst) {
            return Err("une boucle est déjà en préparation".into());
        }
        self.stop.store(false, Ordering::SeqCst);
        self.cancel.store(false, Ordering::SeqCst);
        let jobs = self.clone();
        std::thread::Builder::new()
            .name("camera".into())
            .spawn(move || {
                if let Err(e) = work(&jobs) {
                    if e == CANCELLED {
                        jobs.say("Annulé.");
                    } else {
                        jobs.emit(json!({"type": "cam_error", "text": e}));
                    }
                    jobs.state.lock().unwrap().tiles = None;
                    jobs.set_job("idle");
                }
                jobs.running.store(false, Ordering::SeqCst);
                jobs.emit(jobs.library());
            })
            .map_err(|e| {
                self.running.store(false, Ordering::SeqCst);
                e.to_string()
            })?;
        Ok(())
    }

    fn record_then_prepare(&self, cam: bool, seconds: f64, region: bool) -> Result<(), String> {
        let out = pipeline::new_capture(&self.cfg, cam)?;
        self.state.lock().unwrap().src = Some(out.clone());
        self.set_job("record");
        let say = |t: &str| self.say(t);
        if cam {
            let device = self.cam_device()?;
            capture::record_cam(&self.cfg, &out, seconds, &say, &self.stop, &self.cancel, device.as_deref())?;
        } else {
            capture::record_screen(&self.cfg, &out, seconds, &say, region, &self.stop, &self.cancel)?;
        }
        self.say(&format!("Enregistré : {}", file_name(&out)));
        self.prepare(&out)
    }

    /// Webcam déjà tenue par la diffusion en direct : on filme la caméra virtuelle, qui montre
    /// exactement la webcam. Pendant une absence, elle montre la boucle : refusé.
    fn cam_device(&self) -> Result<Option<String>, String> {
        let st = vcam::status(&self.cfg);
        match st["playing"]["mode"].as_str() {
            None => Ok(None),
            Some("live") => Ok(Some(self.cfg.vcam().display().to_string())),
            Some(_) => Err("la caméra virtuelle diffuse ta boucle (« Je m'absente ») : reviens (« Je suis de \
                            retour ») avant d'enregistrer ta webcam"
                .into()),
        }
    }

    /// Analyse et encodage en priorité basse (pas l'enregistrement : il perdrait des images).
    fn low_priority(&self) {
        if lower_priority() && self.meeting.load(Ordering::SeqCst) {
            self.say(
                "Réunion en cours : la boucle se prépare en priorité basse (un peu plus lentement), la \
                 transcription garde la main.",
            );
        }
    }

    fn prepare(&self, src: &Path) -> Result<(), String> {
        self.low_priority();
        self.state.lock().unwrap().src = Some(src.into());
        let mut crop = None;
        if pipeline::is_screen(src) {
            self.set_job("detect");
            let tiles = pipeline::find_tiles(src, &|t| self.say(t), &self.cancel)?;
            if tiles.len() > 1 && self.cfg.tile == 0 {
                let preview = sibling(src, ".tiles.png");
                let t = json!({"src": file_name(src), "tiles": tiles,
                               "preview": preview.is_file().then(|| file_name(&preview))});
                self.state.lock().unwrap().tiles = Some(t.clone());
                self.set_job("choose");
                let mut e = json!({"type": "cam_tiles"});
                e.as_object_mut().unwrap().extend(t.as_object().cloned().unwrap_or_default());
                self.emit(e);
                return Ok(());
            }
            let i = (self.cfg.tile.max(1) as usize).min(tiles.len()) - 1;
            let c = tiles[i]["crop"].as_str().unwrap_or_default().to_string();
            self.say(&format!("Recadrage retenu : {c}"));
            crop = Some(c);
        }
        self.make(src, crop.as_deref())
    }

    fn make(&self, src: &Path, crop: Option<&str>) -> Result<(), String> {
        self.low_priority();
        self.state.lock().unwrap().src = Some(src.into());
        let info = pipeline::make_loop(&self.cfg, src, crop, &|t| self.say(t), &|s| self.set_job(s), &self.cancel)?;
        self.set_job("idle");
        self.emit(json!({"type": "cam_done", "loop": info}));
        Ok(())
    }

    /// Fermeture de l'appli : un travail en cours s'arrête ; la diffusion lancée d'ici aussi.
    pub fn shutdown(&self) {
        self.cancel.store(true, Ordering::SeqCst);
        if self.started_here.load(Ordering::SeqCst) {
            vcam::stop_player(&self.cfg, None);
        }
    }

    /// Fichier du dossier des boucles que la page peut afficher (aperçus, vidéos).
    pub fn file_path(&self, name: &str) -> Option<PathBuf> {
        let p = pipeline::resolve(&self.cfg, name).ok()?;
        let ext = p.extension()?.to_str()?.to_lowercase();
        FILES.contains(&ext.as_str()).then_some(p)
    }
}

/// Fil courant en priorité basse (Linux : la priorité est par fil, et les programmes lancés
/// depuis ce fil, ffmpeg compris, en héritent). Vrai si elle vient de baisser.
#[cfg(target_os = "linux")]
fn lower_priority() -> bool {
    // SAFETY : appels système sans pointeur ; `gettid` désigne le fil courant.
    unsafe {
        let tid = libc::syscall(libc::SYS_gettid) as libc::id_t;
        *libc::__errno_location() = 0;
        let now = libc::getpriority(libc::PRIO_PROCESS, tid);
        if *libc::__errno_location() != 0 || now >= 19 {
            return false;
        }
        libc::setpriority(libc::PRIO_PROCESS, tid, 19) == 0
    }
}

#[cfg(not(target_os = "linux"))]
fn lower_priority() -> bool {
    false
}

/// La caméra n'est prise en charge que sous Linux : ses commandes aussi.
#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::events::Collect;

    fn jobs(dir: &Path) -> (Arc<Jobs>, Arc<Collect>) {
        let sink = Arc::new(Collect::default());
        let cfg = Camera { data_dir: dir.into(), ..Camera::default() };
        (Jobs::new(cfg, sink.clone()), sink)
    }

    #[test]
    fn duration_checked_and_files_stay_in_folder() {
        let dir = tempfile::tempdir().unwrap();
        let (j, _) = jobs(dir.path());
        assert!(j.handle(&json!({"cmd": "cam_record", "seconds": 5}), false).unwrap_err().contains("durée"));
        std::fs::write(dir.path().join("a.loop.mp4"), b"x").unwrap();
        std::fs::write(dir.path().join("a.meta"), b"x").unwrap();
        assert!(j.file_path("a.loop.mp4").is_some());
        assert!(j.file_path("a.meta").is_none() && j.file_path("../a.loop.mp4").is_none());
    }

    /// En appel (réunion enregistrée), on peut préparer sa boucle : plus de refus, la
    /// préparation tourne en priorité basse et le dit.
    #[test]
    fn loop_prepared_during_meeting_at_low_priority() {
        let dir = tempfile::tempdir().unwrap();
        let (j, sink) = jobs(dir.path());
        std::fs::write(dir.path().join("cam.mp4"), b"pas une video").unwrap();
        j.handle(&json!({"cmd": "cam_from", "name": "cam.mp4"}), true).unwrap();
        for _ in 0..200 {
            if !j.running() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(!j.running());
        assert!(!sink.of("cam_log").iter().any(|e| e["text"].as_str().unwrap_or("").contains("Fais-le avant")));
        assert!(sink.of("cam_log").iter().any(|e| e["text"].as_str().unwrap_or("").contains("priorité basse")));
    }

    #[test]
    fn lower_priority_only_lowers_this_thread() {
        let lowered = std::thread::spawn(|| (lower_priority(), lower_priority())).join().unwrap();
        assert_eq!(lowered, (true, false));
        // SAFETY : lecture de la priorité du fil courant.
        let mine = unsafe { libc::getpriority(libc::PRIO_PROCESS, libc::syscall(libc::SYS_gettid) as libc::id_t) };
        assert!(mine < 19);
    }

    #[test]
    fn cancel_without_job_resets_page() {
        let dir = tempfile::tempdir().unwrap();
        let (j, sink) = jobs(dir.path());
        assert!(j.handle(&json!({"cmd": "cam_pick", "index": 0}), false).is_err());
        j.handle(&json!({"cmd": "cam_cancel"}), false).unwrap();
        assert_eq!(sink.of("cam_job").last().unwrap()["job"], "idle");
        let lib = j.handle(&json!({"cmd": "cam_library"}), false).unwrap().unwrap();
        assert_eq!(lib["type"], "cam_library");
        assert_eq!(j.snapshot()["durations"], json!(DURATIONS));
    }
}
