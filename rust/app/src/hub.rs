//! Le « hub » : reçoit les commandes de la page (`{cmd: …}`) et lui renvoie des événements
//! (`{type: …}`), par l'IPC de Tauri : réglages, réunion en direct, historique, IA,
//! documents, caméra, import et diagnostic (docs/adr/0002-rust-tauri.md).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, Weak};

use mc_core::audio::devices;
use mc_core::camera::jobs::Jobs;
use mc_core::config::Config;
use mc_core::documents::{self, Library};
use mc_core::events::Sink;
use mc_core::live::session::{LiveSession, dir_name};
use mc_core::live::{apply_options, new_meeting_dir};
use mc_core::{
    VERSION, actions, history, importer, llm, meetings, recap, retranscribe, share, soundcheck, store, stt, voices,
};
use serde_json::{Value, json};
use tauri::ipc::Channel;

const STT_MODELS: [&str; 6] = ["parakeet", "tiny", "base", "small", "medium", "large-v3-turbo"];
/// Événements rejoués à une page rechargée en cours de séance : tous, sauf ceux-ci.
const NOT_STORED: [&str; 11] = [
    "ai_chunk",
    "recap_chunk",
    "partial",
    "retranscribe_progress",
    "call_detected",
    "voice",
    "history_start",
    "history_chunk",
    "history_end",
    "meeting_deleted",
    "search",
];

pub struct Hub {
    cfg: Config,
    channels: Mutex<Vec<Channel<Value>>>,
    /// IA proposée par défaut : demande quelques appels réseau, calculée une fois en fond.
    default_llm: Mutex<String>,
    recap_running: AtomicBool,
    /// Posé à la fermeture : une synthèse en cours s'arrête entre deux parties.
    cancel: AtomicBool,
    session: Mutex<Option<Arc<LiveSession>>>,
    /// Pour une page rechargée en cours de séance.
    backlog: Mutex<Vec<Value>>,
    recap_after: AtomicBool,
    hq_after: AtomicBool,
    /// Options de la dernière séance pour la retranscription qui suit : voix séparées, retenues.
    voices_after: AtomicBool,
    /// Whisper sur la carte graphique (Réglages › Transcription) : auto | gpu | cpu.
    stt_device: Mutex<String>,
    remember_after: AtomicBool,
    retranscribe_running: AtomicBool,
    /// Posé quand une réunion démarre (le direct passe avant) ou à la fermeture.
    retranscribe_cancel: AtomicBool,
    /// Modèles de transcription vérifiés (et téléchargés s'il le faut) : une fois.
    models_checked: AtomicBool,
    /// Commandes de la page, traitées une à une dans l'ordre d'arrivée : deux « Démarrer »
    /// rapprochés ne font qu'une
    /// séance, « Pause » puis « Reprendre » ne s'inversent pas. Les travaux longs partent
    /// en fond (`background`).
    queue: Mutex<Sender<Value>>,
    /// Commandes de la caméra (`cam_*`), dans l'ordre elles aussi, mais à part : certaines
    /// attendent le mot de passe administrateur ou le mélangeur, et un « Arrêter » de
    /// réunion ne doit pas attendre derrière.
    camera_queue: Mutex<Sender<Value>>,
    /// Onglet Caméra : préparation des boucles, diffusion.
    pub camera: Arc<Jobs>,
}

/// Les événements de la caméra vont aux pages par le hub (sans le garder en vie).
struct ToHub(Weak<Hub>);

impl Sink for ToHub {
    fn emit(&self, event: Value) {
        if let Some(hub) = self.0.upgrade() {
            hub.emit(event);
        }
    }
}

/// Refus d'Ollama pendant un enregistrement.
const RECAP_REFUSED: &str = "Synthèse avec Ollama impossible pendant un enregistrement : elle prendrait \
                             le processeur au direct. Choisis une autre IA ou attends la fin.";
const ASK_REFUSED: &str = "Question à l'historique avec Ollama impossible pendant un enregistrement \
                           (processeur). Choisis une autre IA ou attends la fin.";
const DOC_REFUSED: &str = "Question sur les documents avec Ollama impossible pendant un enregistrement \
                           (processeur). Choisis une autre IA, ou pose ta question dans la réunion.";
const WEEKLY_REFUSED: &str = "Rapport avec Ollama impossible pendant un enregistrement (processeur). Attends la fin.";

/// Une file de commandes : traitées une à une, dans l'ordre (`Hub::submit`).
fn run_queue(hub: Arc<Hub>, commands: Receiver<Value>) {
    for msg in commands {
        // En développement, une commande qui panique ne doit pas arrêter la file (version
        // optimisée : panic = "abort", l'appli s'arrête de toute façon).
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| hub.handle(&msg)));
    }
}

/// Toutes les 5 s : un appel vient-il de commencer ? (pactl : ≈ 10 ms)
const CALL_POLL: std::time::Duration = std::time::Duration::from_secs(5);

/// Notification du bureau (si notify-send existe), utile quand la fenêtre est cachée.
fn notify(title: &str, body: &str) {
    let _ = std::process::Command::new("notify-send")
        .args(["-a", "Meeting Companion", "-i", "meeting-companion", title, body])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

impl Sink for Hub {
    /// Vers toutes les pages ouvertes. Une page fermée (envoi impossible) est oubliée.
    fn emit(&self, event: Value) {
        let kind = event["type"].as_str().unwrap_or_default();
        if !NOT_STORED.contains(&kind) && !kind.starts_with("cam_") {
            self.backlog.lock().unwrap().push(event.clone());
        }
        self.channels.lock().unwrap().retain(|c| c.send(event.clone()).is_ok());
    }
}

/// Question sur les réunions ou rapport arrêté avant sa réponse : la raison est déjà partie
/// dans un message ; ce `history_end` retire l'attente (squelette) de la page.
fn history_refused(reason: &str) -> Value {
    json!({"type": "history_end", "text": "", "refused": reason})
}

pub fn log(level: &str, text: impl Into<String>) -> Value {
    json!({"type": "log", "level": level, "text": text.into()})
}

/// IA choisie dans la page : (`backend`, modèle) ; None = choix automatique.
fn forced_llm(msg: &Value) -> Option<(String, Option<String>)> {
    msg.get("llm").and_then(Value::as_str).filter(|s| !s.is_empty()).map(llm::split_llm)
}

impl Hub {
    pub fn new(cfg: Config) -> Arc<Hub> {
        let (queue, commands) = channel();
        let (camera_queue, camera_commands) = channel();
        let device = cfg.stt.device.clone();
        let hub = Arc::new_cyclic(|me: &Weak<Hub>| Hub {
            camera: Jobs::new(cfg.camera.clone(), Arc::new(ToHub(me.clone()))),
            cfg,
            channels: Mutex::new(vec![]),
            default_llm: Mutex::new(String::new()),
            recap_running: AtomicBool::new(false),
            cancel: AtomicBool::new(false),
            session: Mutex::new(None),
            backlog: Mutex::new(vec![]),
            recap_after: AtomicBool::new(true),
            hq_after: AtomicBool::new(true),
            voices_after: AtomicBool::new(false),
            stt_device: Mutex::new(device),
            remember_after: AtomicBool::new(false),
            retranscribe_running: AtomicBool::new(false),
            retranscribe_cancel: AtomicBool::new(false),
            models_checked: AtomicBool::new(false),
            queue: Mutex::new(queue),
            camera_queue: Mutex::new(camera_queue),
        });
        for commands in [commands, camera_commands] {
            let h = hub.clone();
            std::thread::spawn(move || run_queue(h, commands));
        }
        let h = hub.clone();
        std::thread::spawn(move || h.watch_calls());
        let h = hub.clone();
        std::thread::spawn(move || *h.default_llm.lock().unwrap() = llm::default_id(&h.cfg));
        // Cartes graphiques : ≈ 2 s (réveille la carte), une fois, en fond.
        std::thread::spawn(stt::gpu::list);
        hub
    }

    /// Une commande de la page, mise dans sa file (caméra, ou tout le reste) : traitée après
    /// celles arrivées avant elle, par le fil de cette file.
    pub fn submit(&self, msg: Value) {
        let camera = msg.get("cmd").and_then(Value::as_str).is_some_and(|c| c.starts_with("cam_"));
        let queue = if camera { &self.camera_queue } else { &self.queue };
        let _ = queue.lock().unwrap().send(msg);
    }

    /// Ce que fermer l'appli maintenant arrêterait, ou None.
    /// La diffusion de la caméra ne compte que si elle a été lancée d'ici : c'est la seule
    /// que la fermeture arrête.
    /// Fermeture pendant un travail : la page pose la question (événement `confirm_quit`,
    /// jamais rejoué à une page rechargée). Faux si aucune page n'est là pour répondre.
    pub fn ask_quit(&self, what: &str) -> bool {
        let event = json!({"type": "confirm_quit", "what": what});
        let mut channels = self.channels.lock().unwrap();
        channels.retain(|c| c.send(event.clone()).is_ok());
        !channels.is_empty()
    }

    pub fn busy_reason(&self) -> Option<String> {
        let mut what = vec![];
        if self.recording() {
            what.push("l'enregistrement de la réunion");
        }
        if self.recap_running.load(Ordering::SeqCst) {
            what.push("la synthèse");
        }
        if self.retranscribe_running.load(Ordering::SeqCst) {
            what.push("la retranscription");
        }
        if self.camera.running() {
            what.push("la préparation de la boucle vidéo");
        }
        if self.camera.started_here() && self.camera.playing() {
            what.push("la caméra virtuelle (ta webcam ou ta boucle)");
        }
        (!what.is_empty()).then(|| what.join(", "))
    }

    /// Une page de plus (fenêtre ouverte ou rechargée) : elle reçoit l'état complet d'abord.
    pub fn connect(self: &Arc<Self>, channel: Channel<Value>) {
        let _ = channel.send(self.snapshot());
        self.channels.lock().unwrap().push(channel);
        if !self.models_checked.swap(true, Ordering::SeqCst) {
            self.prepare_models();
        }
    }

    /// Installation neuve : les modèles de transcription se téléchargent en fond, une fois la
    /// page affichée (pour qu'elle le dise).
    fn prepare_models(self: &Arc<Self>) {
        let missing = stt::missing_models(&self.cfg);
        if missing.is_empty() {
            return;
        }
        let meanwhile = if missing.contains("Parakeet") {
            " Une réunion lancée d'ici là est transcrite par Whisper."
        } else {
            ""
        };
        self.log(
            "info",
            format!("Téléchargement des modèles de transcription, une seule fois : {missing}.{meanwhile}"),
        );
        let hub = self.clone();
        std::thread::spawn(move || match stt::prepare(&hub.cfg, &|p| eprintln!("{p}")) {
            Ok(()) => hub.log("info", "Modèles de transcription prêts."),
            Err(e) => hub.log(
                "warn",
                format!(
                    "Modèles de transcription non téléchargés ({e}) : nouvel essai à la prochaine ouverture de l'appli."
                ),
            ),
        });
    }

    /// Fermeture de l'appli : une synthèse s'arrête, une séance en cours est arrêtée
    /// proprement (dernières phrases transcrites, session.json complété). Un arrêt déjà en
    /// cours (bouton Arrêter) est attendu, pas refait.
    pub fn shutdown(&self) {
        self.cancel.store(true, Ordering::SeqCst);
        self.retranscribe_cancel.store(true, Ordering::SeqCst);
        self.camera.shutdown();
        let s = self.session.lock().unwrap().clone();
        if let Some(s) = s {
            s.stop();
        }
    }

    fn session(&self) -> Option<Arc<LiveSession>> {
        self.session.lock().unwrap().clone()
    }

    /// Une séance occupe le micro et le processeur (« idle » compte : créée, pas démarrée).
    pub fn recording(&self) -> bool {
        self.session()
            .is_some_and(|s| matches!(s.state().as_str(), "idle" | "starting" | "recording" | "paused" | "stopping"))
    }

    pub fn snapshot(&self) -> Value {
        let c = &self.cfg;
        let s = self.session();
        json!({
            "type": "hello",
            "state": s.as_ref().map_or("idle".into(), |s| s.state()),
            "elapsed": s.as_ref().map_or(0.0, |s| (s.elapsed() * 10.0).round() / 10.0),
            "dir": s.as_ref().map(|s| s.out_dir.display().to_string()),
            "auto": s.as_ref().map_or(c.live.auto_answer, |s| s.auto.load(Ordering::SeqCst)),
            "recap_running": self.recap_running.load(Ordering::SeqCst),
            // La séance en cours finit-elle par une synthèse ? La page l'attend dès l'arrêt.
            "recap_after": self.recap_after.load(Ordering::SeqCst),
            "backlog": *self.backlog.lock().unwrap(),
            "defaults": {
                "name": c.live.name, "subject": c.live.subject, "vocabulary": c.stt.vocabulary,
                "stt_model": c.stt.model, "language": c.stt.language,
                "llm": *self.default_llm.lock().unwrap(),
                "auto": c.live.auto_answer, "mic_enabled": c.audio.mic_enabled,
                "save_audio": c.audio.save_audio, "meetings_dir": c.meetings_dir.display().to_string(),
                "confidential": c.live.confidential, "version": VERSION,
            },
            "camera": self.camera.snapshot(),
        })
    }

    /// La configuration avec le choix carte graphique / processeur fait dans la page.
    fn stt_cfg(&self, cfg: &Config) -> Config {
        let mut c = cfg.clone();
        c.stt.device = self.stt_device.lock().unwrap().clone();
        c
    }

    fn log(&self, level: &str, text: impl Into<String>) {
        self.emit(log(level, text));
    }

    /// Travail long (IA, réseau, git) : dans un fil à part, la page reste réactive.
    fn background(
        self: &Arc<Self>,
        what: &'static str,
        work: impl FnOnce(&Hub) -> Result<(), String> + Send + 'static,
    ) {
        let hub = self.clone();
        std::thread::spawn(move || {
            if let Err(e) = work(&hub) {
                hub.log("error", format!("{what} impossible : {e}"));
            }
        });
    }

    /// Exécute une commande ; les réponses partent vers les pages par `emit`.
    pub fn handle(self: &Arc<Self>, msg: &Value) {
        let cmd = msg.get("cmd").and_then(Value::as_str).unwrap_or_default();
        let text = |key: &str| msg.get(key).and_then(Value::as_str).unwrap_or_default().to_string();
        let cfg = &self.cfg;
        let keys_file = store::keys_file();
        match cmd {
            // --- envoyées par la page à chaque connexion ---------------------------------
            "options" => {
                let (speakers, mics): (Vec<String>, Vec<String>) = devices::list_all()
                    .map(|(sinks, sources)| {
                        (
                            sinks.into_values().collect(),
                            sources.into_values().filter(|s| !s.ends_with(".monitor")).collect(),
                        )
                    })
                    .unwrap_or_default();
                self.emit(json!({"type": "options", "llm": llm::options(cfg), "stt": STT_MODELS,
                                 "speakers": speakers, "mics": mics}));
            }
            "share_settings" => self.emit(share_settings()),
            // Aide et diagnostic : le rapport, que la page propose d'enregistrer.
            "diagnostic" => self.background("Diagnostic", |hub| {
                hub.emit(json!({"type": "diagnostic", "text": mc_core::diagnostic::report(&hub.cfg)}));
                Ok(())
            }),
            "keys" => self.emit(store::keys_status(&keys_file)),
            "meetings" => self.emit(json!({"type": "meetings", "items": meetings::list_meetings(cfg)})),
            "profiles" => self.emit(json!({"type": "profiles", "items": store::load_profiles(cfg)})),
            // --- Caméra : réponse à toutes les pages ouvertes --------------------------------
            c if c.starts_with("cam_") => match self.camera.handle(msg, self.recording()) {
                Ok(Some(reply)) => self.emit(reply),
                Ok(None) => {}
                Err(e) => {
                    self.emit(json!({"type": "cam_error", "text": e}));
                    // La page a pu afficher la progression en attendant : on lui redonne l'état réel.
                    self.emit(json!({"type": "cam_job", "job": self.camera.job()}));
                }
            },

            // --- Réunions passées -----------------------------------------------------------
            "meeting" => match meetings::read_meeting(cfg, &text("name")) {
                Ok(m) => self.emit(m),
                Err(e) => self.log("error", e),
            },
            "meeting_delete" => {
                if self.session().is_some_and(|s| self.recording() && dir_name(&s.out_dir) == text("name")) {
                    self.log("warn", "Cette réunion est en cours d'enregistrement : arrête-la d'abord.");
                    return;
                }
                if self.recap_running.load(Ordering::SeqCst) || self.retranscribe_running.load(Ordering::SeqCst) {
                    // Elles écrivent dans le dossier d'une réunion, peut-être celle-ci.
                    self.log("warn", "Une synthèse ou une retranscription est en cours : réessaie à la fin.");
                    return;
                }
                let name = text("name");
                match meetings::delete_meeting(cfg, &name) {
                    Ok(()) => {
                        self.emit(json!({"type": "meeting_deleted", "name": name}));
                        self.log("info", "Réunion supprimée.");
                    }
                    Err(e) => self.log("error", format!("Commande « meeting_delete » impossible : {e}")),
                }
            }
            "search" => {
                let q: String = text("q").chars().take(200).collect();
                let items = meetings::search(cfg, &q, meetings::MAX_HITS);
                self.emit(json!({"type": "search", "q": q, "items": items}));
            }
            "actions" => match meeting_actions(cfg, &text("name")) {
                Ok(a) => self.emit(a),
                Err(e) => self.log("error", format!("Commande « actions » impossible : {e}")),
            },

            // --- IA (en fond) ---------------------------------------------------------------
            "recap" => {
                let (name, forced) = (text("name"), forced_llm(msg));
                self.background("Synthèse", move |hub| hub.run_recap(&name, forced));
            }
            "ask_history" => {
                let question: String = text("question").chars().take(2000).collect();
                if question.trim().is_empty() {
                    return;
                }
                let forced = forced_llm(msg);
                self.background("Question", move |hub| {
                    hub.ask_history(&question, forced);
                    Ok(())
                });
            }
            "weekly" => self.background("Rapport", |hub| hub.weekly()),
            "share" => {
                let name = text("name");
                self.background("Partage", move |hub| {
                    let path = meetings::meeting_path(&hub.cfg, &name)?;
                    let message = share::share(&path, &share::load(&share::settings_file()))?;
                    hub.log("info", message);
                    Ok(())
                });
            }
            "share_save" => {
                let v = msg.get("values").cloned().unwrap_or(json!({}));
                let s = share::ShareSettings {
                    mode: v["mode"].as_str().unwrap_or_default().into(),
                    path: v["path"].as_str().unwrap_or_default().into(),
                    transcript: v["transcript"].as_bool().unwrap_or(false),
                };
                match share::save(&s, &share::settings_file()) {
                    Ok(()) => {
                        self.emit(share_settings());
                        self.log("info", "Partage enregistré.");
                    }
                    Err(e) => self.log("error", format!("Commande « share_save » impossible : {e}")),
                }
            }

            // --- Réglages -------------------------------------------------------------------
            "profile_save" => {
                let values = msg.get("values").cloned().unwrap_or(json!({}));
                match store::save_profile(cfg, &text("name"), &values) {
                    Ok(items) => self.emit(json!({"type": "profiles", "items": items, "selected": msg.get("name")})),
                    Err(e) => self.log("error", format!("Commande « profile_save » impossible : {e}")),
                }
            }
            "profile_delete" => match store::delete_profile(cfg, &text("name")) {
                Ok(items) => self.emit(json!({"type": "profiles", "items": items})),
                Err(e) => self.log("error", e),
            },
            "keys_save" => {
                let values = msg.get("values").and_then(Value::as_object).cloned().unwrap_or_default();
                match store::save_keys(&values, &keys_file) {
                    Ok(()) => {
                        self.emit(store::keys_status(&keys_file));
                        self.handle(&json!({"cmd": "options"})); // le menu IA change
                        self.log("info", "Clés enregistrées (lisibles par toi seul).");
                    }
                    Err(e) => self.log("error", format!("Commande « keys_save » impossible : {e}")),
                }
            }

            // --- carte graphique (Réglages › Transcription) ---------------------------------
            "stt_device" | "gpus" => {
                let v = text("value");
                if stt::gpu::DEVICES.contains(&v.as_str()) {
                    *self.stt_device.lock().unwrap() = v;
                }
                self.background("Carte graphique", |hub| {
                    let cfg = hub.stt_cfg(&hub.cfg);
                    hub.emit(stt::gpu::status(&cfg));
                    Ok(())
                });
            }

            // --- après la réunion : retranscription, voix ---------------------------------
            "retranscribe" => {
                let name = text("name");
                let voices = msg.get("voices").and_then(Value::as_bool);
                let remember = msg.get("remember").and_then(Value::as_bool);
                self.background("Retranscription", move |hub| hub.retranscribe(&name, voices, remember).map(|_| ()));
            }
            "rename_speakers" => {
                let name = text("name");
                if self.recording() && self.session().is_some_and(|s| dir_name(&s.out_dir) == name) {
                    // La séance écrit encore dans ce fichier : le réécrire perdrait la suite.
                    return self.log("warn", "Renomme les voix après l'arrêt de l'enregistrement.");
                }
                let mapping = msg.get("mapping").and_then(Value::as_object).cloned().unwrap_or_default();
                let remember = msg.get("remember").and_then(Value::as_bool).unwrap_or(false);
                match meetings::rename_speakers(cfg, &name, &mapping, remember)
                    .and_then(|()| meetings::read_meeting(cfg, &name))
                {
                    Ok(m) => {
                        self.emit(m);
                        self.log("info", "Voix renommées. Refais la synthèse pour qu'elle utilise les noms.");
                    }
                    Err(e) => self.log("error", format!("Commande « rename_speakers » impossible : {e}")),
                }
            }
            "import" => {
                let path = std::path::PathBuf::from(text("path"));
                let voices = msg.get("voices").and_then(Value::as_bool).unwrap_or(true);
                let confidential = msg.get("confidential").and_then(Value::as_bool).unwrap_or(false);
                self.background("Import", move |hub| hub.import(&path, voices, confidential));
            }
            "voices_forget" => {
                let n = voices::forget_all(cfg);
                self.log("info", format!("Voix oubliées ({n} fichier(s) d'empreintes effacé(s))."));
            }
            "sound_test" => {
                if self.recording() {
                    return self.log("warn", "Test du son impossible pendant un enregistrement.");
                }
                let cfg = apply_options(cfg, msg.get("options").unwrap_or(&json!({})));
                self.background("Test du son", move |hub| {
                    let result = soundcheck::measure(&cfg, soundcheck::SECONDS).unwrap_or_else(|e| json!({"error": e}));
                    let mut e = json!({"type": "sound_test"});
                    e.as_object_mut().unwrap().extend(result.as_object().cloned().unwrap_or_default());
                    hub.emit(e);
                    Ok(())
                });
            }

            // --- documents donnés à l'IA (PDF convertis en texte) ---------------------------
            "documents" => self.emit_documents(),
            "doc_import" => {
                let path = std::path::PathBuf::from(text("path"));
                self.background("Import du document", move |hub| {
                    let doc = Library::of(&hub.cfg).import(&path)?;
                    let pages = if doc.pages > 1 { format!("{} pages, ", doc.pages) } else { String::new() };
                    hub.log(
                        "info",
                        format!("{} converti en texte ({pages}{} mots) et donné à l'IA.", doc.name, doc.words),
                    );
                    hub.emit_documents();
                    Ok(())
                });
            }
            "doc_active" => {
                let on = msg.get("on").and_then(Value::as_bool).unwrap_or(true);
                if let Err(e) = Library::of(cfg).set_active(&text("name"), on) {
                    self.log("error", e);
                }
                self.emit_documents();
            }
            "doc_delete" => {
                if let Err(e) = Library::of(cfg).remove(&text("name")) {
                    self.log("error", e);
                }
                self.emit_documents();
            }
            "doc_text" => match Library::of(cfg).text(&text("name")) {
                Ok(t) => self.emit(json!({"type": "doc_text", "name": text("name"), "text": t})),
                Err(e) => self.log("error", e),
            },
            "doc_ask" => {
                let question: String = text("question").chars().take(4000).collect();
                if question.trim().is_empty() {
                    return;
                }
                let turns: Vec<documents::Turn> =
                    msg.get("turns").and_then(|t| serde_json::from_value(t.clone()).ok()).unwrap_or_default();
                let forced = forced_llm(msg);
                self.background("Question sur les documents", move |hub| {
                    let cfg = llm::with_llm(&hub.cfg, msg_llm(&forced).as_deref());
                    if hub.ollama_refused(&cfg, &forced, DOC_REFUSED) {
                        hub.emit(json!({"type": "doc_end", "text": "", "error": DOC_REFUSED}));
                        return Ok(());
                    }
                    documents::ask(&cfg, &Library::of(&hub.cfg), &question, &turns, hub, forced);
                    Ok(())
                });
            }

            // --- réunion en direct -----------------------------------------------------------
            "start" => {
                let options = msg.get("options").filter(|o| o.is_object()).cloned().unwrap_or(json!({}));
                self.start(options);
            }
            "stop" => {
                if self.session().is_none() {
                    return self.log("warn", "Aucune séance en cours.");
                }
                self.background("Arrêt", |hub| hub.stop());
            }
            "pause" | "resume" | "ask" | "note" | "point" | "auto" | "llm" | "voice_start" | "voice_stop" => {
                let Some(s) = self.session() else {
                    if !cmd.starts_with("voice") {
                        self.log("warn", "Aucune séance en cours : démarre d'abord l'enregistrement.");
                    }
                    return;
                };
                match cmd {
                    "pause" => s.pause(),
                    "resume" => s.resume(),
                    "ask" if !text("text").trim().is_empty() => s.ask(&text("text")),
                    "note" if !text("text").trim().is_empty() => s.note(&text("text")),
                    "point" => s.point(),
                    "auto" => s.set_auto(msg.get("on").and_then(Value::as_bool).unwrap_or(false)),
                    "llm" if !text("llm").is_empty() => {
                        let (backend, model) = llm::split_llm(&text("llm"));
                        s.set_llm(&backend, model.as_deref());
                    }
                    "voice_start" => s.voice_question_start(),
                    "voice_stop" => s.voice_question_stop(),
                    _ => {}
                }
            }

            // Commande inconnue : ignorée.
            _ => {}
        }
    }

    fn emit_documents(&self) {
        let lib = Library::of(&self.cfg);
        self.emit(json!({"type": "documents", "items": lib.list(), "dir": lib.dir().display().to_string()}));
    }

    /// Démarre une séance (`hub.start`). Le chargement du modèle prend quelques secondes :
    /// en fond, la page voit « starting » puis « recording ».
    fn start(self: &Arc<Self>, options: Value) {
        if self.recording() {
            return self.log("warn", "Une séance est déjà en cours.");
        }
        if self.retranscribe_running.load(Ordering::SeqCst) {
            // Le direct passe avant : la retranscription (de fond) est interrompue.
            self.log(
                "info",
                "Retranscription haute qualité interrompue pour enregistrer ; relance-la plus \
                              tard depuis l'historique.",
            );
            self.retranscribe_cancel.store(true, Ordering::SeqCst);
            for _ in 0..100 {
                if !self.retranscribe_running.load(Ordering::SeqCst) {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        }
        let cfg = apply_options(&self.cfg, &options);
        *self.stt_device.lock().unwrap() = cfg.stt.device.clone();
        let flag = |k: &str, default: bool| options.get(k).and_then(Value::as_bool).unwrap_or(default);
        self.recap_after.store(flag("recap", true), Ordering::SeqCst);
        self.hq_after.store(flag("hq", true) && cfg.audio.save_audio, Ordering::SeqCst);
        // Voix en direct : la retranscription les affine ensuite (sinon elle les effacerait).
        self.voices_after.store(flag("voices", false) || flag("voices_live", false), Ordering::SeqCst);
        self.remember_after.store(flag("voices_remember", false), Ordering::SeqCst);
        self.backlog.lock().unwrap().clear();
        let title = options["title"].as_str().unwrap_or_default();
        let notes = options["notes"].as_str().unwrap_or_default();
        let sink: Arc<dyn Sink> = self.clone();
        let session = LiveSession::new(cfg.clone(), new_meeting_dir(&cfg, title), sink, notes);
        *self.session.lock().unwrap() = Some(session.clone());
        let hub = self.clone();
        std::thread::spawn(move || {
            if let Err(e) = session.start() {
                hub.log("error", format!("Démarrage impossible : {e}"));
                session.stop();
                *hub.session.lock().unwrap() = None;
                hub.emit(json!({"type": "state", "state": "idle", "elapsed": 0, "dir": null}));
            }
        });
    }

    /// Arrête la séance, puis synthèse (si demandée au départ).
    fn stop(&self) -> Result<(), String> {
        let Some(s) = self.session() else { return Ok(()) };
        // Seul l'appel qui arrête vraiment la séance enchaîne synthèse et retranscription ;
        // un second clic (ou la fermeture pendant l'arrêt) attend la fin du premier.
        let Some(out) = s.stop() else { return Ok(()) };
        if self.recap_after.load(Ordering::SeqCst) {
            self.run_recap_at(&s.cfg, &out, None)?;
        }
        if self.hq_after.load(Ordering::SeqCst) && !self.recording() {
            // Puis, en fond : transcription haute qualité et nouvelle synthèse.
            let done = self.retranscribe(&dir_name(&out), None, None)?;
            if done && self.recap_after.load(Ordering::SeqCst) && !self.recording() {
                self.run_recap_at(&s.cfg, &out, None)?;
            }
        }
        Ok(())
    }

    /// Retranscription haute qualité (`hub.retranscribe`) ; vrai si elle est allée au bout.
    fn retranscribe(&self, name: &str, voices: Option<bool>, remember: Option<bool>) -> Result<bool, String> {
        if self.recording() {
            self.log(
                "warn",
                "Retranscription impossible pendant un enregistrement : elle prendrait le \
                              processeur à la transcription en direct.",
            );
            return Ok(false);
        }
        let path = meetings::meeting_path(&self.cfg, name)?;
        if self.retranscribe_running.swap(true, Ordering::SeqCst) {
            self.log("warn", "Une retranscription est déjà en cours.");
            return Ok(false);
        }
        self.retranscribe_cancel.store(false, Ordering::SeqCst);
        let mut cfg = self.stt_cfg(&self.cfg);
        cfg.live.voices = voices.unwrap_or(self.voices_after.load(Ordering::SeqCst));
        cfg.live.voices_remember = remember.unwrap_or(self.remember_after.load(Ordering::SeqCst));
        let done = retranscribe::run(&cfg, &path, self, retranscribe::HQ_MODEL, &self.retranscribe_cancel).is_some();
        self.retranscribe_running.store(false, Ordering::SeqCst);
        Ok(done)
    }

    /// Enregistrement fait ailleurs (`hub.import_file`) : transcription haute qualité, voix,
    /// puis synthèse. L'original n'est ni déplacé ni modifié.
    fn import(&self, path: &std::path::Path, voices: bool, confidential: bool) -> Result<(), String> {
        if !importer::looks_like_media(path) {
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            return Err(format!("{name} n'est pas un fichier audio ou vidéo"));
        }
        if self.recording() {
            self.log("warn", "Import impossible pendant un enregistrement : réessaie à la fin.");
            return Ok(());
        }
        if self.retranscribe_running.swap(true, Ordering::SeqCst) {
            self.log("warn", "Une retranscription est en cours : réessaie à la fin.");
            return Ok(());
        }
        self.retranscribe_cancel.store(false, Ordering::SeqCst);
        let cfg = self.stt_cfg(&apply_options(&self.cfg, &json!({"confidential": confidential})));
        let out = importer::run(&cfg, path, self, "", voices, &self.retranscribe_cancel);
        self.retranscribe_running.store(false, Ordering::SeqCst);
        self.emit(json!({"type": "meetings", "items": meetings::list_meetings(&self.cfg)}));
        let transcribed =
            out.as_ref().is_some_and(|d| std::fs::metadata(d.join(meetings::TRANSCRIPT)).is_ok_and(|m| m.len() > 0));
        if let Some(dir) = out.filter(|_| transcribed && !self.recording()) {
            self.run_recap_at(&cfg, &dir, None)?;
        }
        Ok(())
    }

    /// Un appel vient-il de commencer ? Proposé une fois par appel, jamais pendant un
    /// enregistrement ; rien ne démarre sans un clic.
    fn watch_calls(&self) {
        let mut announced: std::collections::BTreeSet<String> = Default::default();
        loop {
            std::thread::sleep(CALL_POLL);
            if self.recording() {
                announced.clear();
                continue;
            }
            let calls: std::collections::BTreeSet<String> =
                devices::active_calls(&self.cfg.audio.apps).into_iter().collect();
            for app in calls.difference(&announced) {
                self.emit(json!({"type": "call_detected", "app": app}));
                notify(
                    &format!("Appel détecté ({app})"),
                    "Ouvre Meeting Companion pour transcrire l'appel. Préviens les autres.",
                );
            }
            announced = calls; // un appel terminé puis repris sera de nouveau proposé
        }
    }

    /// « Refaire la synthèse » (réunion passée), une synthèse à la fois. Un refus finit, comme la
    /// synthèse elle-même, par un `recap_end` de cette réunion (`refused`) : la page retire
    /// son indicateur.
    fn run_recap(&self, name: &str, forced: Option<(String, Option<String>)>) -> Result<(), String> {
        let path = match meetings::meeting_path(&self.cfg, name) {
            Ok(p) => p,
            Err(e) => {
                self.emit(recap::refused(&self.cfg.meetings_dir.join(name), &e));
                return Err(e);
            }
        };
        let cfg = llm::with_llm(&self.cfg, msg_llm(&forced).as_deref());
        if self.ollama_refused(&cfg, &forced, RECAP_REFUSED) {
            self.emit(recap::refused(&path, RECAP_REFUSED));
            return Ok(());
        }
        self.run_recap_at(&cfg, &path, forced)
    }

    /// Question sur tout l'historique (en fond).
    fn ask_history(&self, question: &str, forced: Option<(String, Option<String>)>) {
        let cfg = llm::with_llm(&self.cfg, msg_llm(&forced).as_deref());
        if self.ollama_refused(&cfg, &forced, ASK_REFUSED) {
            self.emit(history_refused(ASK_REFUSED));
            return;
        }
        history::ask(&cfg, question, self, forced);
    }

    /// Rapport de la semaine (en fond).
    fn weekly(&self) -> Result<(), String> {
        if self.ollama_refused(&self.cfg, &None, WEEKLY_REFUSED) {
            self.emit(history_refused(WEEKLY_REFUSED));
            return Ok(());
        }
        // Échec avant la fin (IA introuvable, écriture du fichier) : le message part par
        // `background`, et la page retire son attente.
        history::weekly(&self.cfg, actions::today(), self)
            .map(|_| ())
            .inspect_err(|e| self.emit(history_refused(&format!("Rapport impossible : {e}"))))
    }

    /// Pendant un enregistrement, Ollama prendrait le processeur à la transcription en direct,
    /// et son arrêt à la fin couperait le serveur dont la séance se sert : refusé (avec
    /// `message`) si l'IA forcée par la page, ou choisie d'après les réglages, est Ollama.
    fn ollama_refused(&self, cfg: &Config, forced: &Option<(String, Option<String>)>, message: &str) -> bool {
        if !self.recording() {
            return false;
        }
        let backend = forced.as_ref().map_or_else(|| llm::choose(cfg).backend, |(b, _)| b.clone());
        if backend != "ollama" {
            return false;
        }
        self.log("warn", message);
        true
    }

    fn run_recap_at(
        &self,
        cfg: &Config,
        path: &std::path::Path,
        forced: Option<(String, Option<String>)>,
    ) -> Result<(), String> {
        if self.recap_running.swap(true, Ordering::SeqCst) {
            const BUSY: &str = "Une synthèse est déjà en cours.";
            self.log("warn", BUSY);
            self.emit(recap::refused(path, BUSY));
            return Ok(());
        }
        let result = recap::generate(cfg, path, self, forced, &self.cancel);
        self.recap_running.store(false, Ordering::SeqCst);
        result.map(|_| ())
    }
}

/// Le choix de la page tel qu'elle l'a envoyé (« ollama:qwen2.5:3b »).
fn msg_llm(forced: &Option<(String, Option<String>)>) -> Option<String> {
    forced.as_ref().map(|(b, m)| format!("{b}:{}", m.clone().unwrap_or_default()))
}

fn share_settings() -> Value {
    let s = share::load(&share::settings_file());
    json!({"type": "share_settings", "mode": s.mode, "path": s.path, "transcript": s.transcript})
}

/// Actions de la synthèse d'une réunion : liste à cocher et agenda `.ics`.
fn meeting_actions(cfg: &Config, name: &str) -> Result<Value, String> {
    let d = meetings::meeting_path(cfg, name)?;
    let text = std::fs::read_to_string(d.join(meetings::RECAP)).unwrap_or_default();
    let day = actions::meeting_date(name).unwrap_or_else(actions::today);
    let acts = actions::with_dates(actions::parse_actions(&text), day);
    let dated = acts.iter().filter(|a| a.due.is_some()).count();
    Ok(json!({"type": "actions", "name": name, "count": acts.len(), "dated": dated,
              "checklist": if acts.is_empty() { String::new() } else { actions::checklist(name, &acts) },
              "ics": if dated > 0 { actions::ics(name, &acts) } else { String::new() }}))
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::time::{Duration, Instant};

    use super::*;

    /// Un hub sur des dossiers jetables (réunions, données, boucles).
    fn hub(dir: &Path) -> Arc<Hub> {
        let mut cfg = Config { meetings_dir: dir.join("Reunions"), data_dir: dir.join("data"), ..Config::default() };
        cfg.camera.data_dir = dir.join("boucles");
        std::fs::create_dir_all(&cfg.meetings_dir).unwrap();
        Hub::new(cfg)
    }

    fn logs(hub: &Hub) -> Vec<String> {
        let backlog = hub.backlog.lock().unwrap();
        backlog.iter().filter(|e| e["type"] == "log").map(|e| e["text"].as_str().unwrap_or_default().into()).collect()
    }

    /// Une séance créée mais pas démarrée : elle compte comme un enregistrement (« idle »),
    /// sans micro ni modèle.
    fn pretend_recording(hub: &Arc<Hub>, dir: &Path) -> Arc<LiveSession> {
        let sink: Arc<dyn Sink> = hub.clone();
        let session = LiveSession::new(hub.cfg.clone(), dir.join("Reunions/en-cours"), sink, "");
        *hub.session.lock().unwrap() = Some(session.clone());
        session
    }

    /// Les commandes de la page sont traitées une à une, dans l'ordre où elle les envoie.
    #[test]
    fn commands_run_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let hub = hub(dir.path());
        for i in 0..40 {
            hub.submit(json!({"cmd": "meeting", "name": format!("r{i}")}));
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        while logs(&hub).len() < 40 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        let expected: Vec<String> = (0..40).map(|i| format!("réunion inconnue : r{i}")).collect();
        assert_eq!(logs(&hub), expected);
    }

    /// Un second « Démarrer » (traité après le premier, grâce à la file) ne crée pas une
    /// seconde séance.
    #[test]
    fn second_start_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let hub = hub(dir.path());
        let first = pretend_recording(&hub, dir.path());
        hub.handle(&json!({"cmd": "start", "options": {}}));
        assert!(Arc::ptr_eq(&hub.session().unwrap(), &first));
        assert_eq!(logs(&hub), ["Une séance est déjà en cours."]);
    }

    #[test]
    fn busy_reason_says_what_would_stop() {
        let dir = tempfile::tempdir().unwrap();
        let hub = hub(dir.path());
        assert_eq!(hub.busy_reason(), None);
        hub.recap_running.store(true, Ordering::SeqCst);
        assert_eq!(hub.busy_reason().as_deref(), Some("la synthèse"));
        hub.retranscribe_running.store(true, Ordering::SeqCst);
        pretend_recording(&hub, dir.path());
        assert_eq!(
            hub.busy_reason().as_deref(),
            Some("l'enregistrement de la réunion, la synthèse, la retranscription")
        );
        // Diffusion lancée ailleurs (terminal) : la fermeture ne l'arrête pas, rien à dire.
        assert!(!hub.camera.started_here());
    }

    /// Pendant un enregistrement, une question à l'historique avec Ollama est refusée (il
    /// prendrait le processeur au direct) ; avec une autre IA, ou hors enregistrement, non.
    #[test]
    fn ollama_refused_while_recording() {
        let dir = tempfile::tempdir().unwrap();
        let hub = hub(dir.path());
        let ollama = Some(("ollama".to_string(), None));
        assert!(!hub.ollama_refused(&hub.cfg, &ollama, ASK_REFUSED));
        pretend_recording(&hub, dir.path());
        assert!(!hub.ollama_refused(&hub.cfg, &Some(("free".to_string(), None)), ASK_REFUSED));
        assert!(logs(&hub).is_empty());
        hub.ask_history("Qu'a-t-on décidé ?", ollama.clone());
        assert_eq!(logs(&hub), [ASK_REFUSED]);
        std::fs::create_dir_all(dir.path().join("Reunions/en-cours")).unwrap();
        hub.run_recap("en-cours", ollama).unwrap();
        assert_eq!(logs(&hub).last().map(String::as_str), Some(RECAP_REFUSED));
        let end = refusals(&hub);
        assert_eq!(
            end.last().map(|e| (e["name"].clone(), e["refused"].clone())),
            Some((json!("en-cours"), json!(RECAP_REFUSED)))
        );
    }

    fn refusals(hub: &Hub) -> Vec<Value> {
        hub.backlog.lock().unwrap().iter().filter(|e| e["type"] == "recap_end").cloned().collect()
    }

    /// Synthèse demandée puis refusée (une autre en cours, réunion introuvable) : un
    /// recap_end de cette réunion, pour que la page retire son indicateur de progression.
    #[test]
    fn refused_recaps_name_their_meeting() {
        let dir = tempfile::tempdir().unwrap();
        let hub = hub(dir.path());
        std::fs::create_dir_all(dir.path().join("Reunions/2026-11-12_10h00_a")).unwrap();
        hub.recap_running.store(true, Ordering::SeqCst); // la synthèse de fin de réunion de B
        hub.run_recap("2026-11-12_10h00_a", None).unwrap();
        let end = refusals(&hub);
        assert_eq!(end[0]["name"], "2026-11-12_10h00_a");
        assert_eq!(end[0]["refused"], "Une synthèse est déjà en cours.");
        assert!(hub.run_recap("2026-11-12_11h00_disparue", None).is_err());
        assert_eq!(refusals(&hub)[1]["name"], "2026-11-12_11h00_disparue");
    }
}
