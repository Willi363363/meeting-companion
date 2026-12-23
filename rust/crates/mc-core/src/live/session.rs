//! Séance en direct : écoute → phrases → transcription, et IA à la demande.
//! Tout passe par des événements, que la page affiche.
//!
//! ```text
//! capture « Eux » ─┐                      ┌─► événement « line » + transcription.txt
//!                  ├─► file des phrases ─► transcription ─┤
//! capture « Moi » ─┘                      └─► (question des autres ?) ─┐
//!                                                                      ├─► IA ─► « ai_* » + qa.md
//! questions, notes, point d'étape (page) ──────────────────────────────┘
//! ```
//!
//! Un seul fil transcrit : deux calculs en parallèle se partageraient les mêmes cœurs et
//! iraient chacun deux fois moins vite.

use std::cmp::Ordering as Cmp;
use std::collections::{BinaryHeap, HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use jiff::{SignedDuration, Zoned};
use serde_json::{Value, json};

use super::prompts;
use super::questions::is_question;
use super::stats::LatencyStats;
use crate::audio::FRAME_BYTES;
use crate::audio::capture::{Capture, OpusWriter, Stopper, capture_tool};
use crate::audio::devices::{self, Devices};
use crate::audio::vad::{Segmenter, seconds};
use crate::config::Config;
use crate::documents::Library;
use crate::events::{Sink, log};
use crate::llm::http::which;
use crate::llm::{self, Choice, Llm, Request};
use crate::stt::cleanup::clean;
use crate::stt::{self, Transcriber};
use crate::transcript::{Line, Transcript};

/// Phrases en attente avant d'avertir que la transcription prend du retard.
const BACKLOG_WARN: usize = 4;
/// Phrases mises en avant pour une réponse suggérée.
const RECENT_LINES: usize = 8;
/// Réponse au plus (jetons) quand des documents sont donnés à l'IA : un exercice entier.
const DOC_ANSWER_TOKENS: i64 = 4000;
/// Question à la voix : arrêt automatique au-delà.
const VOICE_MAX_S: f64 = 30.0;
/// À l'arrêt, un bout de phrase plus court est jeté (le modèle l'inventerait).
const MIN_LAST_PHRASE_S: f64 = 1.5;
/// Vérification des périphériques (pactl : ≈ 10 ms).
const DEVICE_POLL: Duration = Duration::from_secs(3);
/// Attente des fils de capture à l'arrêt. Au-delà, on tue
/// capture et sauvegarde, puis on n'attend plus.
const CAPTURE_JOIN: Duration = if cfg!(test) { Duration::from_millis(300) } else { Duration::from_secs(5) };

fn now_stamp() -> String {
    Zoned::now().strftime("%H:%M:%S").to_string()
}

fn iso(z: &Zoned, millis: bool) -> String {
    z.strftime(if millis { "%Y-%m-%dT%H:%M:%S%.3f" } else { "%Y-%m-%dT%H:%M:%S" }).to_string()
}

// --- file de la transcription : priorité, puis ordre d'arrivée -----------------------------

enum Item {
    /// Phrase terminée.
    Phrase {
        who: String,
        pcm: Vec<u8>,
        stamp: String,
        speech_end: Instant,
    },
    /// Aperçu d'une phrase en cours (`seg_no` : numéro de la phrase au moment de la demande).
    Preview {
        who: String,
        seg_no: u64,
        pcm: Vec<u8>,
    },
    /// Question posée à l'IA à la voix.
    Voice(Vec<u8>),
    End,
}

/// 0 = phrase finie (et question à la voix), 1 = aperçu, 2 = fin : un aperçu ne passe
/// jamais devant une phrase terminée.
struct Queued(u8, u64, Item);

impl PartialEq for Queued {
    fn eq(&self, o: &Self) -> bool {
        (self.0, self.1) == (o.0, o.1)
    }
}
impl Eq for Queued {}
impl PartialOrd for Queued {
    fn partial_cmp(&self, o: &Self) -> Option<Cmp> {
        Some(self.cmp(o))
    }
}
impl Ord for Queued {
    fn cmp(&self, o: &Self) -> Cmp {
        (o.0, o.1).cmp(&(self.0, self.1)) // le plus petit sort en premier
    }
}

#[derive(Default)]
struct Queue {
    heap: Mutex<BinaryHeap<Queued>>,
    ready: Condvar,
    seq: AtomicU64,
}

impl Queue {
    fn put(&self, prio: u8, item: Item) -> usize {
        let mut h = self.heap.lock().unwrap();
        h.push(Queued(prio, self.seq.fetch_add(1, Ordering::SeqCst), item));
        self.ready.notify_one();
        h.len()
    }

    fn get(&self) -> Item {
        let mut h = self.heap.lock().unwrap();
        loop {
            if let Some(q) = h.pop() {
                return q.2;
            }
            h = self.ready.wait(h).unwrap();
        }
    }

    fn len(&self) -> usize {
        self.heap.lock().unwrap().len()
    }
}

/// Ce que l'on transcrit : phrase finale (filet compté), aperçu (sans filet), question à la voix.
#[derive(Clone, Copy)]
enum Kind {
    Phrase,
    Preview,
    Question,
}

// --- travail de l'IA ----------------------------------------------------------------------

#[derive(Clone)]
struct AiJob {
    /// ask | point | suggest | rolling
    kind: &'static str,
    text: String,
    stamp: String,
    line: Option<Line>,
}

impl AiJob {
    fn new(kind: &'static str, text: &str) -> AiJob {
        AiJob { kind, text: text.trim().into(), stamp: now_stamp(), line: None }
    }
}

// --- la séance ------------------------------------------------------------------------------

struct Clock {
    /// Durée enregistrée, pauses exclues, jusqu'à `resumed_at`.
    active_s: f64,
    resumed_at: Instant,
}

pub struct LiveSession {
    pub cfg: Config,
    pub out_dir: PathBuf,
    sink: Arc<dyn Sink>,
    notes: String,
    state: Mutex<String>,
    clock: Mutex<Clock>,
    stopping: AtomicBool,
    /// Pris par le premier `stop()` : un seul arrêt fait le travail.
    stop_claimed: AtomicBool,
    /// Tenu par `start()` : `stop()` attend la fin d'un démarrage en cours.
    start_lock: Mutex<()>,
    paused: AtomicBool,
    closing: AtomicBool,
    queue: Queue,
    busy: AtomicBool,
    backlog_warned: AtomicBool,
    engine_failed: AtomicBool,
    write_failed: AtomicBool,
    restarts: Mutex<Vec<Instant>>,
    seg_no: Mutex<HashMap<String, u64>>,
    sources: Mutex<HashMap<String, String>>,
    caps: Mutex<HashMap<String, Stopper>>,
    /// ffmpeg de la sauvegarde Opus de chaque source (arrêté si un fil reste bloqué).
    writers: Mutex<HashMap<String, Stopper>>,
    audio_start: Mutex<HashMap<String, Zoned>>,
    /// Trames de la question posée à la voix (None : le micro sert à la réunion).
    voice: Mutex<Option<Vec<u8>>>,
    eux_until: Mutex<Instant>,
    echo_guard: Mutex<f64>,
    devices: Mutex<Option<Devices>>,
    silero: Mutex<Option<PathBuf>>,
    engine: Mutex<Option<Box<dyn Transcriber>>>,
    engine_name: Mutex<String>,
    /// Voix des autres distinguées en direct (option voices_live).
    voices_live: Mutex<Option<crate::voices::OnlineVoices>>,
    transcript: Mutex<Option<Arc<Transcript>>>,
    stats: Mutex<LatencyStats>,
    pub auto: AtomicBool,
    /// L'IA de la séance. Verrouillée pendant toute une réponse : les autres fils regardent
    /// `has_llm` au lieu d'attendre ce verrou.
    llm: Mutex<Option<Box<dyn Llm>>>,
    has_llm: AtomicBool,
    llm_choice: Mutex<Option<Choice>>,
    jobs: Mutex<VecDeque<AiJob>>,
    jobs_ready: Condvar,
    /// Seule la dernière question des autres compte.
    pending_suggest: Mutex<Option<AiJob>>,
    ai_ids: AtomicU64,
    rolling: Mutex<(Instant, usize)>,
    started: Mutex<Option<Zoned>>,
    threads: Mutex<Vec<JoinHandle<()>>>,
    capture_threads: Mutex<Vec<JoinHandle<()>>>,
}

impl LiveSession {
    pub fn new(cfg: Config, out_dir: PathBuf, sink: Arc<dyn Sink>, notes: &str) -> Arc<LiveSession> {
        Arc::new(LiveSession {
            auto: AtomicBool::new(cfg.live.auto_answer),
            echo_guard: Mutex::new(cfg.audio.echo_guard_s),
            out_dir,
            sink,
            notes: notes.into(),
            state: Mutex::new("idle".into()),
            clock: Mutex::new(Clock { active_s: 0.0, resumed_at: Instant::now() }),
            stopping: AtomicBool::new(false),
            stop_claimed: AtomicBool::new(false),
            start_lock: Mutex::new(()),
            paused: AtomicBool::new(false),
            closing: AtomicBool::new(false),
            queue: Queue::default(),
            busy: AtomicBool::new(false),
            backlog_warned: AtomicBool::new(false),
            engine_failed: AtomicBool::new(false),
            write_failed: AtomicBool::new(false),
            restarts: Mutex::new(vec![]),
            seg_no: Mutex::new(HashMap::from([("Eux".into(), 0), ("Moi".into(), 0)])),
            sources: Mutex::new(HashMap::new()),
            caps: Mutex::new(HashMap::new()),
            writers: Mutex::new(HashMap::new()),
            audio_start: Mutex::new(HashMap::new()),
            voice: Mutex::new(None),
            eux_until: Mutex::new(Instant::now()),
            devices: Mutex::new(None),
            silero: Mutex::new(None),
            engine: Mutex::new(None),
            engine_name: Mutex::new(String::new()),
            voices_live: Mutex::new(None),
            transcript: Mutex::new(None),
            stats: Mutex::new(LatencyStats::default()),
            llm: Mutex::new(None),
            has_llm: AtomicBool::new(false),
            llm_choice: Mutex::new(None),
            jobs: Mutex::new(VecDeque::new()),
            jobs_ready: Condvar::new(),
            pending_suggest: Mutex::new(None),
            ai_ids: AtomicU64::new(1),
            rolling: Mutex::new((Instant::now(), 0)),
            started: Mutex::new(None),
            threads: Mutex::new(vec![]),
            capture_threads: Mutex::new(vec![]),
            cfg,
        })
    }

    // --- état -----------------------------------------------------------------------

    pub fn state(&self) -> String {
        self.state.lock().unwrap().clone()
    }

    /// Secondes enregistrées (pauses exclues).
    pub fn elapsed(&self) -> f64 {
        let c = self.clock.lock().unwrap();
        if self.state() == "recording" { c.active_s + c.resumed_at.elapsed().as_secs_f64() } else { c.active_s }
    }

    fn set_state(&self, state: &str, first: bool) {
        *self.state.lock().unwrap() = state.into();
        let mut e = json!({"type": "state", "state": state, "elapsed": (self.elapsed() * 10.0).round() / 10.0,
                           "dir": self.out_dir.display().to_string(), "confidential": self.cfg.live.confidential});
        if first {
            e["first"] = json!(true);
        }
        self.sink.emit(e);
    }

    fn log(&self, level: &str, text: impl Into<String>) {
        log(self.sink.as_ref(), level, text);
    }

    fn spawn(self: &Arc<Self>, capture: bool, f: impl FnOnce(Arc<LiveSession>) + Send + 'static) {
        let me = self.clone();
        let h = std::thread::spawn(move || f(me));
        if capture { self.capture_threads.lock().unwrap() } else { self.threads.lock().unwrap() }.push(h);
    }

    // --- capture --------------------------------------------------------------------

    /// Capture d'une source ; relancée si elle s'arrête ou si le périphérique change.
    ///
    /// L'audio est écrit en continu, silence compris pendant les pauses et les
    /// changements de périphérique : une seconde du fichier = une seconde de réunion.
    fn capture(self: &Arc<Self>, who: &str, tool: &str) {
        let low = who.to_lowercase();
        let log_file = self.cfg.data_dir.join(format!("capture-{low}.log"));
        let mut writer = (self.cfg.audio.save_audio && which("ffmpeg").is_some()).then(|| {
            let sink = self.sink.clone();
            OpusWriter::start(
                &self.out_dir.join(format!("audio-{low}.ogg")),
                Some(&self.cfg.data_dir.join(format!("opus-{low}.log"))),
                Box::new(move |msg| log(sink.as_ref(), "error", format!("Audio : {msg}. La transcription continue."))),
            )
        });
        if let Some(s) = writer.as_ref().and_then(OpusWriter::stopper) {
            self.writers.lock().unwrap().insert(who.into(), s);
        }
        let silero = self.silero.lock().unwrap().clone();
        let mut seg = Segmenter::new(&self.cfg.vad, silero.as_deref());
        if silero.is_some() && !seg.uses_silero() {
            self.log(
                "warn",
                format!("« {who} » : Silero ne se charge pas, détection de la voix par le niveau sonore."),
            );
        }
        let silence = vec![0u8; FRAME_BYTES];
        let mut gap_since: Option<Instant> = None; // capture relancée : trou à combler
        let mut last_preview: Option<Instant> = None;
        let mut quick_failures = 0;
        while !self.stopping.load(Ordering::SeqCst) {
            let source = self.sources.lock().unwrap()[who].clone();
            let opened = Instant::now();
            match Capture::start(tool, &source, Some(&log_file)) {
                Ok(mut cap) => {
                    self.caps.lock().unwrap().insert(who.into(), cap.stopper.clone());
                    while let Some(frame) = cap.frame() {
                        if self.stopping.load(Ordering::SeqCst) {
                            break;
                        }
                        self.on_frame(who, frame, &mut seg, &mut writer, &silence, &mut gap_since, &mut last_preview);
                    }
                    cap.stop();
                }
                Err(e) => self.log("warn", e),
            }
            gap_since = Some(Instant::now());
            if self.stopping.load(Ordering::SeqCst) {
                break;
            }
            if self.sources.lock().unwrap()[who] != source {
                continue; // changement voulu : on relance sur la nouvelle source
            }
            quick_failures = if opened.elapsed() < Duration::from_secs(5) { quick_failures + 1 } else { 1 };
            if quick_failures > 3 {
                self.log(
                    "error",
                    format!("La capture « {who} » ne tient pas ({source}). Détails : {}", log_file.display()),
                );
                break;
            }
            self.log("warn", format!("Capture « {who} » interrompue, reprise…"));
            std::thread::sleep(Duration::from_secs(1));
            self.refresh_devices();
        }
        if let Some(pcm) = seg.flush().filter(|p| seconds(p) >= MIN_LAST_PHRASE_S) {
            self.push(who, pcm, Instant::now());
        }
        if let Some(w) = &mut writer {
            w.close();
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn on_frame(
        &self,
        who: &str,
        frame: Vec<u8>,
        seg: &mut Segmenter,
        writer: &mut Option<OpusWriter>,
        silence: &[u8],
        gap_since: &mut Option<Instant>,
        last_preview: &mut Option<Instant>,
    ) {
        let now = Instant::now();
        let asking = who == "Moi" && {
            let mut v = self.voice.lock().unwrap();
            match v.as_mut() {
                Some(buf) => {
                    buf.extend_from_slice(&frame);
                    if seconds(buf) >= VOICE_MAX_S {
                        drop(v);
                        self.voice_question_stop();
                    }
                    true
                }
                None => false,
            }
        };
        let paused = self.paused.load(Ordering::SeqCst);
        if let Some(w) = writer {
            let mut starts = self.audio_start.lock().unwrap();
            if !starts.contains_key(who) {
                starts.insert(who.into(), Zoned::now());
            } else if let Some(t) = gap_since.take() {
                // Seul un vrai trou (capture relancée) se comble : un simple retard de lecture
                // est rattrapé par les trames gardées par parec.
                let n = (t.elapsed().as_secs_f64() / 0.03).round() as usize;
                w.write(&silence.repeat(n));
            }
            drop(starts);
            // Pause, ou question posée à l'IA : ni enregistrée, ni transcrite.
            w.write(if paused || asking { silence } else { &frame });
        }
        if paused || asking {
            if seg.segment_s() > 0.0 {
                seg.drop_phrase(); // phrase coupée par la pause : abandonnée
            }
            return;
        }
        let mut speech = seg.is_speech(&frame);
        if who == "Eux" && speech {
            *self.eux_until.lock().unwrap() = now + Duration::from_secs_f64(*self.echo_guard.lock().unwrap());
        } else if who == "Moi" && now < *self.eux_until.lock().unwrap() {
            speech = false; // le micro capte le haut-parleur : écho des autres
        }
        if let Some(pcm) = seg.feed(frame, speech) {
            *self.seg_no.lock().unwrap().get_mut(who).unwrap() += 1;
            let trailing = Duration::from_secs_f64(seg.trailing_silence_s);
            self.push(who, pcm, now.checked_sub(trailing).unwrap_or(now));
        } else if self.cfg.live.previews
            && seg.segment_s() >= self.cfg.live.preview_after_s
            && seg.silent_s() < 0.15           // la personne parle encore : pas en fin de phrase
            && last_preview.is_none_or(|t| t.elapsed().as_secs_f64() >= self.cfg.live.preview_every_s)
            && self.idle()
        {
            *last_preview = Some(now);
            let seg_no = self.seg_no.lock().unwrap()[who];
            self.queue.put(1, Item::Preview { who: who.into(), seg_no, pcm: seg.current() });
        }
    }

    fn refresh_devices(&self) {
        if !self.cfg.audio.speaker.is_empty() && !self.cfg.audio.mic.is_empty() {
            return;
        }
        let Ok(d) = devices::detect(&self.cfg.audio) else { return };
        for (who, source, label) in [("Eux", &d.speaker_monitor, "Son des autres"), ("Moi", &d.mic, "Micro")] {
            let mut sources = self.sources.lock().unwrap();
            if sources.get(who).is_some_and(|s| s != source) {
                sources.insert(who.into(), source.clone());
                drop(sources);
                self.log("info", format!("{label} : {source}"));
                if let Some(cap) = self.caps.lock().unwrap().get(who) {
                    cap.stop(); // la boucle de capture repart sur la nouvelle source
                }
            }
        }
        *self.echo_guard.lock().unwrap() = if d.headset { 0.0 } else { self.cfg.audio.echo_guard_s };
    }

    fn push(&self, who: &str, pcm: Vec<u8>, speech_end: Instant) {
        let back = Duration::from_secs_f64(seconds(&pcm)) + speech_end.elapsed();
        let started = Zoned::now()
            .checked_sub(SignedDuration::try_from(back).unwrap_or_default())
            .unwrap_or_else(|_| Zoned::now());
        let stamp = started.strftime("%H:%M:%S").to_string();
        let waiting = self.queue.put(0, Item::Phrase { who: who.into(), pcm, stamp, speech_end });
        if waiting >= BACKLOG_WARN && !self.backlog_warned.swap(true, Ordering::SeqCst) {
            self.log("warn", "La transcription prend du retard : ferme des applis gourmandes.");
        }
    }

    fn idle(&self) -> bool {
        !self.busy.load(Ordering::SeqCst) && self.queue.len() == 0
    }

    // --- transcription ----------------------------------------------------------------

    /// Relance la transcription si elle ne répond plus (au plus 3 fois en 5 minutes).
    fn restart_engine(&self, error: &str) -> bool {
        if self.closing.load(Ordering::SeqCst) {
            return false;
        }
        let mut r = self.restarts.lock().unwrap();
        r.retain(|t| t.elapsed() < Duration::from_secs(300));
        if r.len() >= 3 {
            return false;
        }
        r.push(Instant::now());
        drop(r);
        self.log("warn", format!("La transcription ne répond plus ({error}) : redémarrage…"));
        let mut engine = self.engine.lock().unwrap();
        let Some(e) = engine.as_mut() else { return false };
        e.stop();
        if let Err(err) = e.start() {
            self.log("error", format!("Redémarrage de la transcription impossible : {err}"));
            return false;
        }
        true
    }

    /// Texte brut, ou None si la transcription a échoué même après un redémarrage.
    fn transcribe(&self, pcm: &[u8], kind: Kind) -> Option<String> {
        for attempt in 0..2 {
            let result = {
                let mut engine = self.engine.lock().unwrap();
                let e = engine.as_mut()?;
                match kind {
                    Kind::Phrase => e.transcribe(pcm),
                    Kind::Preview => e.transcribe_preview(pcm),
                    Kind::Question => e.transcribe_question(pcm),
                }
            };
            match result {
                Ok(t) => return Some(t),
                Err(e) => {
                    if attempt == 1 || !self.restart_engine(&e) {
                        if !self.engine_failed.swap(true, Ordering::SeqCst) {
                            self.log("error", format!("Transcription impossible : {e}"));
                        }
                        return None;
                    }
                }
            }
        }
        None
    }

    fn transcribe_loop(self: &Arc<Self>) {
        loop {
            match self.queue.get() {
                Item::End => return,
                item => self.handle_item(item),
            }
        }
    }

    fn handle_item(self: &Arc<Self>, item: Item) {
        match item {
            Item::Voice(pcm) => {
                self.busy.store(true, Ordering::SeqCst);
                let text = clean(&self.transcribe(&pcm, Kind::Question).unwrap_or_default(), Some(seconds(&pcm)));
                self.busy.store(false, Ordering::SeqCst);
                self.sink.emit(json!({"type": "voice", "state": "done", "text": text}));
                if text.is_empty() {
                    self.log("warn", "Question à la voix : rien compris, réessaie.");
                } else {
                    self.ask(&text);
                }
            }
            Item::Preview { who, seg_no, pcm } => {
                // Aperçu périmé (phrase terminée entre-temps) ou réunion qui s'arrête : on saute.
                let current = || self.seg_no.lock().unwrap()[&who];
                if seg_no != current() || self.stopping.load(Ordering::SeqCst) {
                    return;
                }
                self.busy.store(true, Ordering::SeqCst);
                let text = clean(&self.transcribe(&pcm, Kind::Preview).unwrap_or_default(), None);
                self.busy.store(false, Ordering::SeqCst);
                if !text.is_empty() && seg_no == current() {
                    self.sink.emit(json!({"type": "partial", "who": who, "text": text}));
                }
            }
            Item::Phrase { who, pcm, stamp, speech_end } => self.handle_phrase(who, pcm, stamp, speech_end),
            Item::End => {}
        }
    }

    fn handle_phrase(&self, who: String, pcm: Vec<u8>, stamp: String, speech_end: Instant) {
        let t0 = Instant::now();
        self.busy.store(true, Ordering::SeqCst);
        let raw = self.transcribe(&pcm, Kind::Phrase);
        self.busy.store(false, Ordering::SeqCst);
        let Some(raw) = raw else { return };
        self.engine_failed.store(false, Ordering::SeqCst);
        let compute = t0.elapsed().as_secs_f64();
        let text = clean(&raw, Some(seconds(&pcm)));
        if text.is_empty() {
            self.sink.emit(json!({"type": "partial_end", "who": who}));
            return;
        }
        let mut speaker = who.clone();
        if who == "Eux" {
            let mut voices = self.voices_live.lock().unwrap();
            if let Some(v) = voices.as_mut() {
                match v.name(&pcm) {
                    Ok(name) => speaker = name,
                    Err(e) => {
                        *voices = None;
                        self.log("warn", format!("Voix en direct arrêtées : {e}"));
                    }
                }
            }
        }
        let line = Line { stamp, who: speaker, text };
        if let Some(t) = self.transcript.lock().unwrap().as_ref()
            && let Err(e) = t.add(line.clone())
        {
            // Disque plein… : on continue d'afficher.
            if !self.write_failed.swap(true, Ordering::SeqCst) {
                self.log(
                    "error",
                    format!(
                        "Écriture de la transcription impossible : {e}. \
                                               Le texte reste affiché ; libère de la place."
                    ),
                );
            }
        }
        let latency = speech_end.elapsed().as_secs_f64();
        self.stats.lock().unwrap().add(latency, compute, seconds(&pcm));
        self.sink.emit(json!({"type": "line", "stamp": line.stamp, "who": line.who, "source": who,
                              "text": line.text, "latency": (latency * 100.0).round() / 100.0}));
        if who == "Eux"
            && self.auto.load(Ordering::SeqCst)
            && self.has_llm.load(Ordering::SeqCst)
            && is_question(&line.text)
        {
            *self.pending_suggest.lock().unwrap() =
                Some(AiJob { kind: "suggest", text: String::new(), stamp: line.stamp.clone(), line: Some(line) });
            self.jobs_ready.notify_one();
        }
    }

    // --- IA ---------------------------------------------------------------------------

    fn request(&self, job: &AiJob, llm: &dyn Llm) -> Request {
        let live = &self.cfg.live;
        let transcript = self.transcript.lock().unwrap().clone();
        // Documents de l'onglet Documents (relus à chaque question : un PDF ajouté pendant
        // l'appel compte tout de suite). Une IA au petit contexte leur laisse la moitié.
        let docs = Library::of(&self.cfg).context(llm.context_words().map(|w| w / 2));
        let doc_words = docs.as_ref().map_or(0, |d| d.split_whitespace().count());
        let budget = llm.context_words().map(|w| w.saturating_sub(doc_words).max(w / 4));
        let chunks = transcript.as_ref().map(|t| t.chunks(budget)).unwrap_or_default();
        let mut context = prompts::transcript_header(chunks);
        if let Some(d) = docs.clone() {
            context.insert(0, d);
        }
        let effort = self.cfg.llm.claude_live_effort.clone();
        if job.kind == "suggest" {
            let line = job.line.as_ref().expect("question à suggérer");
            let recent = transcript.map(|t| t.recent(RECENT_LINES)).unwrap_or_default();
            return Request {
                system: prompts::suggest_system(&live.name, &live.subject, &self.notes),
                context,
                question: prompts::suggest_question(line, &recent),
                max_tokens: 200,
                effort,
            };
        }
        let question = match job.kind {
            "point" => prompts::RECAP_SO_FAR.to_string(),
            "rolling" => prompts::ROLLING.to_string(),
            _ => job.text.clone(),
        };
        Request {
            system: prompts::ask_system(&live.name, &live.subject, &self.notes),
            context,
            question: prompts::ask_question(&question, &job.stamp),
            // Un exercice tiré des documents demande une réponse plus longue.
            max_tokens: if docs.is_some() {
                live.max_answer_tokens.max(DOC_ANSWER_TOKENS) as u32
            } else {
                live.max_answer_tokens.max(1) as u32
            },
            effort,
        }
    }

    fn start_llm(&self, mut llm: Box<dyn Llm>) -> bool {
        match llm.start() {
            Ok(()) => {
                *self.llm.lock().unwrap() = Some(llm);
                self.has_llm.store(true, Ordering::SeqCst);
                true
            }
            Err(e) => {
                self.log("warn", format!("IA indisponible : {e}"));
                false
            }
        }
    }

    fn ai_loop(self: &Arc<Self>, llm: Option<Box<dyn Llm>>) {
        // Tourne même sans IA au départ : on peut en choisir une en cours de séance.
        if let Some(l) = llm {
            self.start_llm(l);
        }
        let mut warmed_at = usize::MAX;
        while !self.stopping.load(Ordering::SeqCst) {
            let job = {
                let mut jobs = self.jobs.lock().unwrap();
                if jobs.is_empty() {
                    jobs = self.jobs_ready.wait_timeout(jobs, Duration::from_secs(1)).unwrap().0;
                }
                jobs.pop_front()
            };
            let job = job.or_else(|| self.pending_suggest.lock().unwrap().take());
            if !self.has_llm.load(Ordering::SeqCst) {
                continue;
            }
            let job = job.or_else(|| self.rolling_due().then(|| AiJob::new("rolling", "")));
            let Some(job) = job else {
                // Ollama : pendant les silences, on lui fait lire la transcription pour que la
                // prochaine réponse démarre tout de suite.
                let n = self.transcript.lock().unwrap().as_ref().map_or(0, |t| t.len());
                let mut guard = self.llm.lock().unwrap();
                if let Some(l) = guard.as_mut()
                    && l.can_warm()
                    && n != warmed_at
                    && self.idle()
                    && !self.paused.load(Ordering::SeqCst)
                {
                    warmed_at = n;
                    let req = self.request(&AiJob::new("ask", ""), l.as_ref());
                    let _ = l.warm(&req);
                }
                continue;
            };
            self.answer(&job);
        }
    }

    /// Résumé glissant à refaire : assez de temps et de nouvelles phrases depuis le dernier.
    fn rolling_due(&self) -> bool {
        let every = self.cfg.live.rolling_summary_min;
        let local = self.llm.lock().unwrap().as_ref().is_some_and(|l| l.can_warm());
        if every <= 0.0 || self.paused.load(Ordering::SeqCst) || local {
            return false; // désactivé, en pause, ou Ollama (processeur)
        }
        let n = self.transcript.lock().unwrap().as_ref().map_or(0, |t| t.len());
        let mut r = self.rolling.lock().unwrap();
        if r.0.elapsed().as_secs_f64() < every * 60.0 || n.saturating_sub(r.1) < prompts::ROLLING_MIN_LINES {
            return false;
        }
        *r = (Instant::now(), n);
        true
    }

    fn answer(&self, job: &AiJob) {
        let id = self.ai_ids.fetch_add(1, Ordering::SeqCst);
        let (title, question) = match job.kind {
            "suggest" => ("Suggestion de réponse", job.line.as_ref().map(|l| l.text.clone()).unwrap_or_default()),
            "point" => ("Point d'étape", prompts::RECAP_SO_FAR.to_string()),
            "rolling" => ("Résumé en cours", prompts::ROLLING.to_string()),
            _ => ("Réponse", job.text.clone()),
        };
        self.sink.emit(json!({"type": "ai_start", "id": id, "kind": job.kind, "title": title,
                              "question": question, "stamp": job.stamp}));
        let t0 = Instant::now();
        let mut guard = self.llm.lock().unwrap();
        let Some(llm) = guard.as_mut() else { return };
        let req = self.request(job, llm.as_ref());
        let mut text = String::new();
        let result = llm.stream(&req, &mut |c| {
            text.push_str(c);
            self.sink.emit(json!({"type": "ai_chunk", "id": id, "text": c}));
        });
        let model = llm.last_model();
        drop(guard);
        let error = result.err();
        let text = text.trim().to_string();
        self.sink.emit(json!({"type": "ai_end", "id": id, "text": text, "model": model,
                              "seconds": (t0.elapsed().as_secs_f64() * 10.0).round() / 10.0, "error": error}));
        if job.kind == "rolling" {
            return; // affiché seulement : la synthèse finale le remplace
        }
        let entry = format!(
            "### [{}] {title} ({model})\n\n> {question}\n\n{}{}\n\n",
            job.stamp,
            if text.is_empty() { "(pas de réponse)" } else { &text },
            error.map(|e| format!(" [erreur : {e}]")).unwrap_or_default()
        );
        let written = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.out_dir.join("qa.md"))
            .and_then(|mut f| std::io::Write::write_all(&mut f, entry.as_bytes()));
        if let Err(e) = written {
            self.log("error", format!("Impossible d'écrire qa.md : {e}"));
        }
    }

    // --- commandes de la page -----------------------------------------------------------

    fn live(&self, what: &str) -> bool {
        if matches!(self.state().as_str(), "recording" | "paused") {
            return true;
        }
        self.log("warn", format!("{what} impossible : la séance est terminée."));
        false
    }

    fn queue_ai(&self, job: AiJob) {
        if !self.live("Question à l'IA") {
            return;
        }
        let none = !self.has_llm.load(Ordering::SeqCst);
        let choice = self.llm_choice.lock().unwrap();
        if none && choice.as_ref().is_none_or(|c| c.backend == "none") {
            self.log(
                "warn",
                format!(
                    "IA indisponible pour cette séance. {}",
                    choice.as_ref().map(|c| c.reason.as_str()).unwrap_or("")
                ),
            );
            return;
        }
        drop(choice);
        self.jobs.lock().unwrap().push_back(job);
        self.jobs_ready.notify_one();
    }

    pub fn ask(&self, text: &str) {
        self.queue_ai(AiJob::new("ask", text));
    }

    pub fn point(&self) {
        self.queue_ai(AiJob::new("point", ""));
    }

    pub fn note(&self, text: &str) {
        if !self.live("Note") {
            return;
        }
        let line = Line {
            stamp: now_stamp(),
            who: "Note".into(),
            text: text.split_whitespace().collect::<Vec<_>>().join(" "),
        };
        if let Some(t) = self.transcript.lock().unwrap().as_ref()
            && let Err(e) = t.add(line.clone())
        {
            self.log("error", format!("Écriture de la transcription impossible : {e}"));
        }
        self.sink.emit(json!({"type": "line", "stamp": line.stamp, "who": line.who, "text": line.text}));
    }

    /// Le micro sert à poser une question à l'IA (pas à la réunion) jusqu'à l'arrêt.
    pub fn voice_question_start(&self) {
        if !self.live("Question à la voix") {
            self.sink.emit(json!({"type": "voice", "state": "done", "text": ""}));
            return;
        }
        if !self.sources.lock().unwrap().contains_key("Moi") {
            self.log("warn", "Question à la voix impossible : la transcription du micro est désactivée.");
            return;
        }
        let mut v = self.voice.lock().unwrap();
        if v.is_none() {
            *v = Some(vec![]);
            self.sink.emit(json!({"type": "voice", "state": "listening"}));
        }
    }

    pub fn voice_question_stop(&self) {
        let Some(pcm) = self.voice.lock().unwrap().take() else { return };
        if seconds(&pcm) < 0.5 {
            self.sink.emit(json!({"type": "voice", "state": "done", "text": ""}));
            self.log("warn", "Question trop courte.");
            return;
        }
        self.sink.emit(json!({"type": "voice", "state": "transcribing"}));
        self.queue.put(0, Item::Voice(pcm)); // avant les aperçus
    }

    pub fn set_auto(&self, on: bool) {
        self.auto.store(on, Ordering::SeqCst);
        self.log("info", format!("Réponses suggérées aux questions des autres : {}", if on { "oui" } else { "non" }));
    }

    /// Change d'IA en cours de séance (prise en compte à la question suivante).
    pub fn set_llm(&self, backend: &str, model: Option<&str>) {
        if !self.live("Changer d'IA") {
            return;
        }
        if self.cfg.live.confidential && !llm::is_local(&self.cfg, backend, model) {
            self.log(
                "warn",
                "Réunion confidentielle : seule une IA locale (Ollama sur cette machine, \
                              modèle non « cloud ») est permise.",
            );
            return;
        }
        let new = match llm::make(&self.cfg, backend, model) {
            Ok(n) => n,
            Err(e) => return self.log("warn", e),
        };
        let name = new.name();
        let old = self.llm.lock().unwrap().take();
        self.has_llm.store(false, Ordering::SeqCst);
        if self.start_llm(new) {
            *self.llm_choice.lock().unwrap() =
                Some(Choice { backend: backend.into(), reason: format!("IA : {name}"), warning: false });
            self.log("info", format!("IA : {name}"));
            if let Some(mut o) = old {
                o.stop();
            }
        } else {
            self.has_llm.store(old.is_some(), Ordering::SeqCst);
            *self.llm.lock().unwrap() = old; // échec : l'ancienne IA reste
        }
    }

    pub fn pause(&self) {
        if self.state() == "recording" {
            let mut c = self.clock.lock().unwrap();
            c.active_s += c.resumed_at.elapsed().as_secs_f64();
            drop(c);
            self.paused.store(true, Ordering::SeqCst);
            self.set_state("paused", false);
        }
    }

    pub fn resume(&self) {
        if self.state() == "paused" {
            self.clock.lock().unwrap().resumed_at = Instant::now();
            self.paused.store(false, Ordering::SeqCst);
            self.set_state("recording", false);
        }
    }

    // --- lancement et arrêt -------------------------------------------------------------

    /// Démarre l'écoute (rend la main dès que tout tourne).
    ///
    /// Un arrêt demandé avant ou pendant le démarrage l'interrompt après l'étape en cours
    /// (rend Ok, sans passer en « recording ») ; `stop()`, qui attend la fin de `start()`,
    /// libère ensuite ce qui a été chargé.
    pub fn start(self: &Arc<Self>) -> Result<(), String> {
        let _starting = self.start_lock.lock().unwrap_or_else(|e| e.into_inner());
        if self.stop_requested() {
            return Ok(());
        }
        let cfg = &self.cfg;
        self.set_state("starting", false);
        // Réglages faux ou inconnus : dits à chaque démarrage, sinon ils seraient ignorés en
        // silence (un llm.backend mal écrit retomberait sur le choix automatique).
        for problem in crate::diagnostic::problems(cfg) {
            self.log("warn", format!("Réglage : {problem}"));
        }
        let devs = devices::detect(&cfg.audio)?;
        let tool = capture_tool(&cfg.audio.capture)?;
        // Transcriptions et audio de réunion : lisibles par toi seul (mode 700).
        for d in [&cfg.meetings_dir, &self.out_dir] {
            fs::create_dir_all(d).map_err(|e| format!("{} : {e}", d.display()))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(d, fs::Permissions::from_mode(0o700));
            }
        }
        fs::create_dir_all(&cfg.data_dir).map_err(|e| e.to_string())?;
        let transcript = Transcript::open(Some(&self.out_dir.join("transcription.txt"))).map_err(|e| e.to_string())?;
        *self.transcript.lock().unwrap() = Some(Arc::new(transcript));

        self.log("info", format!("Dossier      : {}", self.out_dir.display()));
        self.log(
            "info",
            format!(
                "Eux (son)    : {}{}",
                devs.speaker_monitor,
                devs.app.as_ref().map(|a| format!("  (suit {a})")).unwrap_or_default()
            ),
        );
        self.log(
            "info",
            format!("Moi (micro)  : {}", if cfg.audio.mic_enabled { devs.mic.as_str() } else { "(désactivé)" }),
        );
        if devs.headset && *self.echo_guard.lock().unwrap() > 0.0 {
            *self.echo_guard.lock().unwrap() = 0.0;
            self.log("info", "Casque détecté : anti-écho désactivé, tu peux parler en même temps.");
        }

        let choice = if cfg.live.confidential { llm::local_choice(cfg) } else { llm::choose(cfg) };
        self.log(if choice.warning { "warn" } else { "info" }, choice.reason.clone());
        let backend = choice.backend.clone();
        *self.llm_choice.lock().unwrap() = Some(choice);

        if self.stop_requested() {
            return Ok(());
        }
        match stt::silero_model(cfg) {
            Ok(m) => *self.silero.lock().unwrap() = m,
            Err(e) => self.log(
                "warn",
                format!(
                    "Détection de la voix Silero indisponible ({e}) : \
                                                détection par le niveau sonore."
                ),
            ),
        }
        self.log("info", format!("Chargement de la transcription, {} threads…", cfg.stt.threads));
        let sink = self.sink.clone();
        let engine = stt::start_engine(cfg, Arc::new(move |m| log(sink.as_ref(), "warn", m)))?;
        let name = engine.name();
        self.log("info", format!("Transcription : {name}"));
        *self.engine_name.lock().unwrap() = name;
        *self.engine.lock().unwrap() = Some(engine);
        if self.stop_requested() {
            return Ok(()); // stop() arrête le moteur
        }
        if cfg.live.voices_live {
            let known = if cfg.live.voices_remember { crate::voices::known(cfg) } else { Default::default() };
            match crate::voices::OnlineVoices::new(cfg, "Eux", known) {
                Ok(v) => {
                    *self.voices_live.lock().unwrap() = Some(v);
                    self.log(
                        "info",
                        "Voix des autres distinguées en direct (expérimental) : « Eux 1 », « Eux 2 »…, \
                                      affinées à la retranscription.",
                    );
                }
                Err(e) => self.log("warn", format!("Voix en direct impossibles : {e}")),
            }
        }
        if self.stop_requested() {
            return Ok(());
        }
        *self.devices.lock().unwrap() = Some(devs.clone());
        *self.started.lock().unwrap() = Some(Zoned::now());
        self.write_meta(false); // dès le début : utile si le programme est interrompu

        self.spawn(false, |s| s.transcribe_loop());
        let llm = if backend == "none" { None } else { llm::make(cfg, &backend, None).ok() };
        self.spawn(false, move |s| s.ai_loop(llm));
        {
            let mut sources = self.sources.lock().unwrap();
            sources.insert("Eux".into(), devs.speaker_monitor.clone());
            if cfg.audio.mic_enabled {
                sources.insert("Moi".into(), devs.mic.clone());
            }
        }
        let whos: Vec<String> = self.sources.lock().unwrap().keys().cloned().collect();
        for who in whos {
            let tool = tool.clone();
            self.spawn(true, move |s| s.capture(&who, &tool));
        }
        if cfg.audio.follow_devices && !(!cfg.audio.speaker.is_empty() && !cfg.audio.mic.is_empty()) {
            self.spawn(false, |s| {
                while !s.stopping.load(Ordering::SeqCst) {
                    std::thread::sleep(DEVICE_POLL);
                    if !s.stopping.load(Ordering::SeqCst) {
                        s.refresh_devices();
                    }
                }
            });
        }
        self.clock.lock().unwrap().resumed_at = Instant::now();
        self.set_state("recording", true);
        Ok(())
    }

    /// session.json : écrit au démarrage (réunion interrompue) puis complété à l'arrêt.
    fn write_meta(&self, last: bool) {
        let devs = self.devices.lock().unwrap().clone();
        let started = self.started.lock().unwrap().clone();
        let starts: serde_json::Map<String, Value> =
            self.audio_start.lock().unwrap().iter().map(|(who, t)| (who.to_lowercase(), json!(iso(t, true)))).collect();
        let llm_name = self.llm.try_lock().ok().and_then(|g| g.as_ref().map(|l| l.name()));
        let engine = self.engine_name.lock().unwrap().clone();
        let meta = json!({
            "debut": started.map(|t| iso(&t, false)),
            "fin": last.then(|| iso(&Zoned::now(), false)),
            "duree_enregistree_s": last.then(|| self.clock.lock().unwrap().active_s.round() as i64),
            // Heure du premier échantillon de chaque fichier audio (retranscription).
            "audio_debut": starts,
            "sujet": (!self.cfg.live.subject.is_empty()).then(|| self.cfg.live.subject.clone()),
            "confidentiel": self.cfg.live.confidential,
            "eux": devs.as_ref().map(|d| d.speaker_monitor.clone()),
            "moi": devs.as_ref().filter(|_| self.cfg.audio.mic_enabled).map(|d| d.mic.clone()),
            "transcription": (!engine.is_empty()).then_some(engine),
            "ia": llm_name,
            "latence": last.then(|| self.stats.lock().unwrap().summary()),
        });
        // Écrit à côté puis renommé : jamais de session.json à moitié écrit (il porte
        // « confidentiel », qu'un fichier illisible ne doit pas faire perdre).
        let tmp = self.out_dir.join("session.json.tmp");
        let text = serde_json::to_string_pretty(&meta).unwrap_or_default();
        if let Err(e) = fs::write(&tmp, text).and_then(|()| fs::rename(&tmp, self.out_dir.join("session.json"))) {
            self.log("error", format!("Impossible d'écrire session.json : {e}"));
        }
    }

    /// Arrêt demandé : `start()` s'interrompt à l'étape suivante, les boucles s'arrêtent.
    fn stop_requested(&self) -> bool {
        self.stopping.load(Ordering::SeqCst)
    }

    /// Arrête l'écoute, transcrit les dernières phrases, écrit session.json.
    ///
    /// Un seul appelant fait l'arrêt (choix atomique) et reçoit le dossier de la réunion.
    /// Les autres (second clic, fermeture de l'appli pendant l'arrêt) attendent qu'il soit
    /// fini et reçoivent None : rien n'est compté ni fermé deux fois. None aussi pour une
    /// séance jamais démarrée (rien à synthétiser).
    pub fn stop(self: &Arc<Self>) -> Option<PathBuf> {
        if self.stop_claimed.swap(true, Ordering::SeqCst) {
            while self.state() != "stopped" {
                std::thread::sleep(Duration::from_millis(50));
            }
            return None;
        }
        // Vu par start() à chaque étape : un démarrage en cours s'interrompt…
        self.stopping.store(true, Ordering::SeqCst);
        // … et on attend qu'il ait rendu la main avant de libérer ce qu'il a chargé.
        let _starting = self.start_lock.lock().unwrap_or_else(|e| e.into_inner());
        let state = self.state();
        if state == "idle" {
            self.set_state("stopped", false);
            return None;
        }
        if state == "recording" {
            let mut c = self.clock.lock().unwrap();
            c.active_s += c.resumed_at.elapsed().as_secs_f64();
        }
        self.set_state("stopping", false);
        self.paused.store(false, Ordering::SeqCst);
        self.stopping.store(true, Ordering::SeqCst);
        self.log("info", "Arrêt : transcription des dernières phrases…");
        for cap in self.caps.lock().unwrap().values() {
            cap.stop(); // débloque la lecture en cours
        }
        let captures: Vec<JoinHandle<()>> = self.capture_threads.lock().unwrap().drain(..).collect();
        let stuck = join_within(captures, CAPTURE_JOIN);
        if !stuck.is_empty() {
            // Fil bloqué (ffmpeg figé et tube plein, lecture qui ne rend pas la main…) : on
            // tue capture et sauvegarde pour le débloquer, puis on n'attend plus.
            let stoppers: Vec<Stopper> =
                self.caps.lock().unwrap().values().chain(self.writers.lock().unwrap().values()).cloned().collect();
            for s in stoppers {
                s.stop();
            }
            let stuck = join_within(stuck, Duration::from_secs(1));
            if !stuck.is_empty() {
                self.log(
                    "warn",
                    format!(
                        "{} capture(s) ne répond(ent) plus : arrêt sans l'attendre (la fin de l'audio peut manquer).",
                        stuck.len()
                    ),
                );
            }
        }
        if self.voice.lock().unwrap().take().is_some() {
            // question à la voix : abandonnée
            self.sink.emit(json!({"type": "voice", "state": "done", "text": ""}));
        }
        self.queue.put(2, Item::End);
        self.jobs_ready.notify_all();
        // Toute phrase capturée est transcrite avant de fermer le fichier, sans limite de
        // temps, en disant où on en est.
        let threads: Vec<JoinHandle<()>> = self.threads.lock().unwrap().drain(..).collect();
        let mut threads = threads.into_iter();
        if let Some(transcriber) = threads.next() {
            let mut said = Instant::now();
            while !transcriber.is_finished() {
                std::thread::sleep(Duration::from_millis(100));
                if said.elapsed() >= Duration::from_secs(5) {
                    said = Instant::now();
                    self.log("info", format!("Encore {} phrase(s) à transcrire…", self.queue.len()));
                }
            }
            let _ = transcriber.join();
        }
        for h in threads {
            let _ = h.join();
        }
        self.closing.store(true, Ordering::SeqCst);
        if let Some(e) = self.engine.lock().unwrap().as_mut() {
            e.stop();
            if let Some((empty, language, reviewed)) = e.net_uses().filter(|(a, b, c)| a + b + c > 0) {
                let mut text =
                    format!("Filet Whisper : {empty} phrase(s) vide(s), {language} hors français reprise(s)");
                if reviewed > 0 {
                    text += &format!(", {reviewed} corrigée(s) à la relecture");
                }
                self.log("info", text);
            }
        }
        if let Some(l) = self.llm.lock().unwrap().as_mut() {
            l.stop();
        }
        if let Some(t) = self.transcript.lock().unwrap().as_ref() {
            t.close();
        }
        self.write_meta(true);
        self.log("info", format!("Latence : {}", self.stats.lock().unwrap().describe()));
        self.log("info", format!("Transcription : {}", self.out_dir.join("transcription.txt").display()));
        self.set_state("stopped", false);
        Some(self.out_dir.clone())
    }
}

/// Attend les fils au plus `limit` ; rend ceux qui tournent encore.
fn join_within(handles: Vec<JoinHandle<()>>, limit: Duration) -> Vec<JoinHandle<()>> {
    let deadline = Instant::now() + limit;
    while Instant::now() < deadline && handles.iter().any(|h| !h.is_finished()) {
        std::thread::sleep(Duration::from_millis(20));
    }
    let (done, left): (Vec<_>, Vec<_>) = handles.into_iter().partition(JoinHandle::is_finished);
    for h in done {
        let _ = h.join();
    }
    left
}

/// Dossier de la séance, pour la page.
pub fn dir_name(path: &Path) -> String {
    path.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finished_phrases_pass_before_previews() {
        let q = Queue::default();
        q.put(1, Item::Preview { who: "Eux".into(), seg_no: 1, pcm: vec![] });
        q.put(2, Item::End);
        q.put(0, Item::Voice(vec![1]));
        q.put(0, Item::Phrase { who: "Moi".into(), pcm: vec![], stamp: "10:00:00".into(), speech_end: Instant::now() });
        assert!(matches!(q.get(), Item::Voice(_)));
        assert!(matches!(q.get(), Item::Phrase { .. }));
        assert!(matches!(q.get(), Item::Preview { .. }));
        assert!(matches!(q.get(), Item::End));
    }

    fn session(dir: &Path) -> (Arc<LiveSession>, Arc<crate::events::Collect>) {
        let cfg = Config { meetings_dir: dir.into(), data_dir: dir.join("data"), ..Config::default() };
        let sink = Arc::new(crate::events::Collect::default());
        let s = LiveSession::new(cfg, dir.join("reunion"), sink.clone(), "");
        fs::create_dir_all(&s.out_dir).unwrap();
        (s, sink)
    }

    struct NoAi;
    impl Llm for NoAi {
        fn name(&self) -> String {
            "aucune".into()
        }
        fn context_words(&self) -> Option<usize> {
            None
        }
        fn start(&mut self) -> llm::LlmResult<()> {
            Ok(())
        }
        fn stream(&mut self, _: &Request, _: &mut dyn FnMut(&str)) -> llm::LlmResult<()> {
            Ok(())
        }
    }

    /// Un document de l'onglet Documents, ajouté pendant l'appel, part avec la question
    /// suivante, avant la transcription ; et la réponse peut contenir l'exercice entier.
    #[test]
    fn documents_go_with_the_questions() {
        let dir = tempfile::tempdir().unwrap();
        let (s, _) = session(dir.path());
        let job = AiJob::new("ask", "fais l'exercice 1");
        let before = s.request(&job, &NoAi);
        assert!(!before.context.iter().any(|c| c.contains("MES DOCUMENTS")));
        let txt = dir.path().join("td.txt");
        fs::write(&txt, "Exercice 1 : calcule 2 + 2").unwrap();
        Library::of(&s.cfg).import(&txt).unwrap();
        let req = s.request(&job, &NoAi);
        assert!(req.context[0].contains("MES DOCUMENTS") && req.context[0].contains("calcule 2 + 2"));
        assert!(req.context[1].starts_with("TRANSCRIPTION DE LA RÉUNION"));
        assert!(req.max_tokens as i64 >= DOC_ANSWER_TOKENS);
    }

    /// Réglage faux : dit au démarrage, avant tout le reste. Ici le dossier des réunions ne peut
    /// pas être créé (un fichier est à sa place) : le démarrage s'arrête là, sans rien capter.
    #[test]
    fn wrong_settings_are_reported_at_start() {
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("fichier");
        fs::write(&blocker, b"x").unwrap();
        let mut cfg =
            Config { meetings_dir: blocker.join("Reunions"), data_dir: dir.path().join("data"), ..Config::default() };
        cfg.llm.backend = "gemini".into();
        let sink = Arc::new(crate::events::Collect::default());
        let s = LiveSession::new(cfg, blocker.join("Reunions").join("reunion"), sink.clone(), "");
        assert!(s.start().is_err());
        let logs = sink.of("log");
        assert!(
            logs.iter().any(|l| l["level"] == "warn"
                && l["text"].as_str().unwrap_or_default().starts_with("Réglage : llm.backend inconnu : gemini")),
            "{logs:?}"
        );
    }

    /// Plusieurs arrêts en même temps (deux clics, ou clic + fermeture) : un seul arrête,
    /// la durée n'est comptée qu'une fois (sinon la retranscription refuse l'audio).
    #[test]
    fn concurrent_stops_count_once() {
        let dir = tempfile::tempdir().unwrap();
        let (s, _sink) = session(dir.path());
        s.set_state("recording", true);
        s.clock.lock().unwrap().resumed_at = Instant::now().checked_sub(Duration::from_secs(2)).unwrap();
        let barrier = Arc::new(std::sync::Barrier::new(8));
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let (s, b) = (s.clone(), barrier.clone());
                std::thread::spawn(move || {
                    b.wait();
                    s.stop().is_some()
                })
            })
            .collect();
        let stopped: usize = handles.into_iter().map(|h| usize::from(h.join().unwrap())).sum();
        assert_eq!(stopped, 1);
        assert_eq!(s.state(), "stopped");
        let meta: Value = serde_json::from_str(&fs::read_to_string(s.out_dir.join("session.json")).unwrap()).unwrap();
        assert_eq!(meta["duree_enregistree_s"], 2);
        assert!(s.stop().is_none());
    }

    /// Arrêt avant que le démarrage commence : start() ne fait plus rien.
    #[test]
    fn stop_before_start_cancels_it() {
        let dir = tempfile::tempdir().unwrap();
        let (s, sink) = session(dir.path());
        assert!(s.stop().is_none()); // jamais démarrée : rien à synthétiser
        assert_eq!(s.state(), "stopped");
        s.start().unwrap();
        assert_eq!(s.state(), "stopped");
        assert!(sink.of("state").iter().all(|e| e["state"] != "starting" && e["state"] != "recording"));
        assert!(s.threads.lock().unwrap().is_empty() && s.capture_threads.lock().unwrap().is_empty());
    }

    /// Arrêt pendant le démarrage : demandé tout de suite (start() le voit à l'étape
    /// suivante et ne passe pas en « recording »), fait quand start() a rendu la main.
    #[test]
    fn stop_waits_for_a_start_in_progress() {
        let dir = tempfile::tempdir().unwrap();
        let (s, _sink) = session(dir.path());
        let starting = s.start_lock.lock().unwrap(); // start() en plein chargement du modèle
        s.set_state("starting", false);
        let stopper = {
            let s = s.clone();
            std::thread::spawn(move || s.stop())
        };
        std::thread::sleep(Duration::from_millis(200));
        assert!(s.stop_requested(), "start() doit voir l'arrêt");
        assert!(!stopper.is_finished(), "l'arrêt attend la fin du démarrage");
        drop(starting);
        assert!(stopper.join().unwrap().is_some());
        assert_eq!(s.state(), "stopped");
    }

    /// Fil de capture bloqué : l'arrêt ne l'attend pas indéfiniment, et le dit.
    #[test]
    fn stuck_capture_does_not_block_stop() {
        let dir = tempfile::tempdir().unwrap();
        let (s, sink) = session(dir.path());
        s.set_state("recording", true);
        s.spawn(true, |_| std::thread::sleep(Duration::from_secs(20)));
        let t = Instant::now();
        assert!(s.stop().is_some());
        assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
        assert_eq!(s.state(), "stopped");
        assert!(sink.of("log").iter().any(|l| l["text"].as_str().unwrap_or_default().contains("ne répond")));
    }
}
