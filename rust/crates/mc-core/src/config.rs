//! Réglages : `config.toml` et variables `MEETING_COMPANION_…`.
//!
//! La variable d'environnement passe devant le fichier. Conversions souples (« oui », `"1"`,
//! liste séparée par des virgules…). Un réglage inconnu est ignoré et reste dans le fichier.

use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use toml::{Table, Value};

use crate::paths;

/// Cœurs physiques, approximés par la moitié des fils disponibles.
pub fn physical_cores() -> i64 {
    let logical = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
    (logical / 2).max(1) as i64
}

pub fn config_file() -> PathBuf {
    paths::config_home().join("meeting-companion").join("config.toml")
}

#[derive(Debug, Clone)]
pub struct Config {
    pub meetings_dir: PathBuf,
    pub data_dir: PathBuf,
    pub audio: Audio,
    pub vad: Vad,
    pub stt: Stt,
    pub llm: Llm,
    pub live: Live,
    pub camera: Camera,
}

#[derive(Debug, Clone)]
pub struct Audio {
    /// auto | parec | ffmpeg | wasapi (Windows)
    pub capture: String,
    /// Sortie à écouter (« Eux ») ; "" = automatique.
    pub speaker: String,
    /// Micro (« Moi ») ; "" = automatique.
    pub mic: String,
    pub mic_enabled: bool,
    /// audio-eux.ogg / audio-moi.ogg en Opus.
    pub save_audio: bool,
    /// Applis de visio suivies, par ordre de préférence.
    pub apps: Vec<String>,
    /// Ignore le micro pendant que « Eux » parle (haut-parleurs).
    pub echo_guard_s: f64,
    /// En automatique, suit les changements (casque Bluetooth branché en cours d'appel…).
    pub follow_devices: bool,
}

/// Découpage du son en phrases (`VadConfig`).
#[derive(Debug, Clone)]
pub struct Vad {
    /// silero | energy | auto
    pub engine: String,
    pub silence_end_s: f64,
    pub max_segment_s: f64,
    pub min_segment_s: f64,
    pub min_speech_s: f64,
    pub pre_roll_s: f64,
    pub threshold_ratio: f64,
    pub min_level: f64,
}

#[derive(Debug, Clone)]
pub struct Stt {
    pub backend: String,
    pub language: String,
    pub model: String,
    /// Fils de calcul de la transcription (cœurs physiques, entre 2 et 6).
    pub threads: i64,
    pub vocabulary: String,
    /// Whisper sur la carte graphique : auto (carte dédiée, sur secteur) | gpu | cpu.
    pub device: String,
}

#[derive(Debug, Clone)]
pub struct Llm {
    pub backend: String,
    pub litellm_url: String,
    pub litellm_model: String,
    pub litellm_key_file: String,
    pub free_model: String,
    pub claude_model: String,
    pub claude_live_effort: String,
    pub claude_recap_effort: String,
    pub ollama_model: String,
    pub ollama_url: String,
    pub ollama_threads: i64,
    pub ollama_ctx: i64,
}

#[derive(Debug, Clone)]
pub struct Live {
    pub name: String,
    pub subject: String,
    pub confidential: bool,
    /// Expérimental : à la retranscription, sépare les voix des autres (« Eux 1 »…).
    pub voices: bool,
    /// Expérimental : la même chose dès le direct.
    pub voices_live: bool,
    /// Plus bas = plus de voix distinguées.
    pub voices_threshold: f64,
    /// Se souvenir des voix nommées d'une réunion à l'autre (données biométriques : non par défaut).
    pub voices_remember: bool,
    pub auto_answer: bool,
    pub max_answer_tokens: i64,
    /// Résumé glissant toutes les N minutes (0 = jamais).
    pub rolling_summary_min: f64,
    /// Aperçu du texte pendant un long monologue.
    pub previews: bool,
    pub preview_after_s: f64,
    pub preview_every_s: f64,
}

/// Caméra : boucle vidéo diffusée comme webcam.
#[derive(Debug, Clone)]
pub struct Camera {
    /// Enregistrements et boucles (dossier `camera` des données de l'appli).
    pub data_dir: PathBuf,
    /// `/dev/videoN` de la caméra virtuelle.
    pub video_nr: i64,
    /// Nom affiché dans Teams, Zoom, Meet…
    pub card_label: String,
    /// Hauteur de la boucle (la largeur suit le ratio).
    pub height: i64,
    pub fps: i64,
    /// Qualité x264 (plus bas = meilleur).
    pub crf: i64,
    /// Durée des morceaux inversés (s) : borne la mémoire.
    pub chunk: i64,
    pub webcam: String,
    pub webcam_size: String,
    /// x11 | wlroots | portal ; vide = selon la session.
    pub screen_backend: String,
    /// Vignette prise sans demander (1 = la plus grande) ; 0 = demander.
    pub tile: i64,
    /// Passage propre le plus court accepté (s).
    pub min_clean_s: f64,
    /// Durée du passage repris (joué à l'endroit puis à l'envers).
    pub loop_s: f64,
    /// « Je m'absente » : 0 = coupure nette (la moins visible).
    pub fade_s: f64,
}

impl Camera {
    /// La caméra virtuelle.
    pub fn vcam(&self) -> PathBuf {
        PathBuf::from(format!("/dev/video{}", self.video_nr))
    }

    /// (largeur, hauteur) de la webcam, `webcam_size` illisible : 1280×720.
    pub fn size(&self) -> (usize, usize) {
        self.webcam_size
            .split_once('x')
            .and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))
            .filter(|&(w, h): &(usize, usize)| w >= 64 && h >= 36 && w % 2 == 0 && h % 2 == 0)
            .unwrap_or((1280, 720))
    }

    /// Incohérences de réglage, en clair.
    pub fn problems(&self) -> Vec<String> {
        let mut out = vec![];
        if !["", "x11", "wlroots", "portal"].contains(&self.screen_backend.as_str()) {
            out.push(format!("camera.screen_backend inconnu : {}", self.screen_backend));
        }
        let size_ok = self.webcam_size.split_once('x').is_some_and(|(w, h)| {
            !w.is_empty() && !h.is_empty() && w.bytes().chain(h.bytes()).all(|b| b.is_ascii_digit())
        });
        if !size_ok {
            out.push(format!("camera.webcam_size devrait ressembler à 1280x720 : {}", self.webcam_size));
        }
        if self.fps < 1 || self.height < 16 || self.chunk < 1 {
            out.push("camera : fps, height et chunk doivent être positifs".into());
        }
        out
    }
}

impl Default for Camera {
    fn default() -> Self {
        Camera {
            data_dir: paths::data_home().join("meeting-companion").join("camera"),
            video_nr: 42,
            card_label: "Integrated Camera".into(),
            height: 720,
            fps: 30,
            crf: 18,
            chunk: 5,
            webcam: "/dev/video0".into(),
            webcam_size: "1280x720".into(),
            screen_backend: String::new(),
            tile: 0,
            min_clean_s: 20.0,
            loop_s: 20.0,
            fade_s: 0.0,
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Config {
            meetings_dir: paths::home().join("Reunions"),
            data_dir: paths::data_home().join("meeting-companion"),
            audio: Audio {
                capture: "auto".into(),
                speaker: String::new(),
                mic: String::new(),
                mic_enabled: true,
                save_audio: true,
                apps: [
                    "teams",
                    "zoom",
                    "meet",
                    "webex",
                    "discord",
                    "slack",
                    "skype",
                    "chrome",
                    "chromium",
                    "msedge.exe",
                    "firefox",
                    "brave",
                    "vivaldi",
                ]
                .map(String::from)
                .to_vec(),
                echo_guard_s: 0.4,
                follow_devices: true,
            },
            vad: Vad {
                engine: "auto".into(),
                silence_end_s: 0.5,
                max_segment_s: 8.5,
                min_segment_s: 0.6,
                min_speech_s: 0.09,
                pre_roll_s: 0.3,
                threshold_ratio: 3.0,
                min_level: 200.0,
            },
            stt: Stt {
                backend: "auto".into(),
                language: "fr".into(),
                model: "parakeet".into(),
                threads: physical_cores().clamp(2, 6),
                vocabulary: String::new(),
                device: "auto".into(),
            },
            llm: Llm {
                backend: "auto".into(),
                litellm_url: "http://127.0.0.1:4000/v1".into(),
                litellm_model: "auto".into(),
                litellm_key_file: "~/.config/litellm/master-key".into(),
                free_model: "auto".into(),
                claude_model: "claude-opus-5-5".into(),
                claude_live_effort: "low".into(),
                claude_recap_effort: "high".into(),
                ollama_model: "qwen2.5:3b".into(),
                ollama_url: "http://127.0.0.1:11434".into(),
                ollama_threads: 4,
                ollama_ctx: 8192,
            },
            live: Live {
                name: String::new(),
                subject: String::new(),
                confidential: false,
                voices: false,
                voices_live: false,
                voices_threshold: 0.6,
                voices_remember: false,
                auto_answer: false,
                max_answer_tokens: 400,
                rolling_summary_min: 5.0,
                previews: true,
                preview_after_s: 2.5,
                preview_every_s: 2.0,
            },
            camera: Camera::default(),
        }
    }
}

/// Lecture d'une section : valeur du fichier, puis variable d'environnement (qui passe devant).
struct Reader<'a> {
    values: Option<&'a Table>,
    prefix: String,
    env: &'a HashMap<String, String>,
}

impl Reader<'_> {
    fn raw(&self, key: &str) -> Result<Option<Value>, String> {
        let env_key = format!("{}{}", self.prefix, key.to_uppercase());
        if let Some(v) = self.env.get(&env_key) {
            return Ok(Some(Value::String(v.clone())));
        }
        Ok(self.values.and_then(|t| t.get(key)).cloned())
    }

    fn string(&self, key: &str, current: &mut String) -> Result<(), String> {
        match self.raw(key)? {
            None => {}
            Some(Value::String(s)) => *current = s,
            Some(v @ (Value::Integer(_) | Value::Float(_) | Value::Boolean(_))) => *current = scalar_text(&v),
            Some(v) => return Err(wrong(key, &v, "du texte")),
        }
        Ok(())
    }

    fn boolean(&self, key: &str, current: &mut bool) -> Result<(), String> {
        let Some(v) = self.raw(key)? else { return Ok(()) };
        *current = match &v {
            Value::Boolean(b) => *b,
            _ => match scalar_text(&v).trim().to_lowercase().as_str() {
                "1" | "true" | "yes" | "oui" | "on" => true,
                "0" | "false" | "no" | "non" | "off" | "" => false,
                _ => return Err(wrong(key, &v, "oui/non (true/false)")),
            },
        };
        Ok(())
    }

    fn integer(&self, key: &str, current: &mut i64) -> Result<(), String> {
        let Some(v) = self.raw(key)? else { return Ok(()) };
        *current = match &v {
            Value::Integer(i) => *i,
            Value::Float(f) if f.fract() == 0.0 => *f as i64,
            Value::String(s) => s.trim().parse().map_err(|_| wrong(key, &v, "un nombre entier"))?,
            _ => return Err(wrong(key, &v, "un nombre entier")),
        };
        Ok(())
    }

    fn float(&self, key: &str, current: &mut f64) -> Result<(), String> {
        let Some(v) = self.raw(key)? else { return Ok(()) };
        *current = match &v {
            Value::Integer(i) => *i as f64,
            Value::Float(f) => *f,
            Value::String(s) => s.trim().parse().map_err(|_| wrong(key, &v, "un nombre"))?,
            _ => return Err(wrong(key, &v, "un nombre")),
        };
        Ok(())
    }

    /// Liste TOML, ou texte séparé par des virgules (variable d'environnement).
    fn list(&self, key: &str, current: &mut Vec<String>) -> Result<(), String> {
        let Some(v) = self.raw(key)? else { return Ok(()) };
        *current = match &v {
            Value::Array(a) => a.iter().map(scalar_text).collect(),
            Value::Table(_) => return Err(wrong(key, &v, "une liste")),
            other => scalar_text(other).split(',').map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect(),
        };
        Ok(())
    }

    fn path(&self, key: &str, current: &mut PathBuf) -> Result<(), String> {
        let mut s = String::new();
        if self.raw(key)?.is_some() {
            self.string(key, &mut s).map_err(|_| format!("réglage {key} : devrait être un chemin"))?;
            *current = paths::expand_user(&s);
        }
        Ok(())
    }
}

fn scalar_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Boolean(true) => "True".into(),
        Value::Boolean(false) => "False".into(),
        other => other.to_string(),
    }
}

fn wrong(key: &str, v: &Value, kind: &str) -> String {
    format!("réglage {key} : {v} devrait être {kind}")
}

impl Config {
    /// Charge la configuration (fichier `MEETING_COMPANION_CONFIG` ou `config.toml`).
    pub fn load() -> Result<Config, String> {
        let env: HashMap<String, String> = env::vars().collect();
        let path = env.get("MEETING_COMPANION_CONFIG").map(PathBuf::from).unwrap_or_else(config_file);
        Config::load_from(&path, &env)
    }

    /// `env` sert aux tests.
    pub fn load_from(path: &Path, env: &HashMap<String, String>) -> Result<Config, String> {
        let data: Table = match fs::read_to_string(path) {
            Ok(text) => text.parse().map_err(|e| format!("{} illisible : {e}", path.display()))?,
            Err(_) => Table::new(),
        };
        let section = |name: &str| -> Result<Reader<'_>, String> {
            let values = match data.get(name) {
                None => None,
                Some(Value::Table(t)) => Some(t),
                Some(_) => return Err(format!("{} : [{name}] devrait être une section", path.display())),
            };
            Ok(Reader { values, prefix: format!("MEETING_COMPANION_{}_", name.to_uppercase()), env })
        };
        let top = Reader { values: Some(&data), prefix: "MEETING_COMPANION_".into(), env };

        let mut c = Config::default();
        top.path("meetings_dir", &mut c.meetings_dir)?;
        top.path("data_dir", &mut c.data_dir)?;
        let audio = section("audio")?;
        audio.string("capture", &mut c.audio.capture)?;
        audio.string("speaker", &mut c.audio.speaker)?;
        audio.string("mic", &mut c.audio.mic)?;
        audio.boolean("mic_enabled", &mut c.audio.mic_enabled)?;
        audio.boolean("save_audio", &mut c.audio.save_audio)?;
        audio.list("apps", &mut c.audio.apps)?;
        audio.float("echo_guard_s", &mut c.audio.echo_guard_s)?;
        audio.boolean("follow_devices", &mut c.audio.follow_devices)?;
        let vad = section("vad")?;
        vad.string("engine", &mut c.vad.engine)?;
        for (key, field) in [
            ("silence_end_s", &mut c.vad.silence_end_s),
            ("max_segment_s", &mut c.vad.max_segment_s),
            ("min_segment_s", &mut c.vad.min_segment_s),
            ("min_speech_s", &mut c.vad.min_speech_s),
            ("pre_roll_s", &mut c.vad.pre_roll_s),
            ("threshold_ratio", &mut c.vad.threshold_ratio),
            ("min_level", &mut c.vad.min_level),
        ] {
            vad.float(key, field)?;
        }
        let stt = section("stt")?;
        stt.string("backend", &mut c.stt.backend)?;
        stt.string("language", &mut c.stt.language)?;
        stt.string("model", &mut c.stt.model)?;
        stt.integer("threads", &mut c.stt.threads)?;
        stt.string("vocabulary", &mut c.stt.vocabulary)?;
        stt.string("device", &mut c.stt.device)?;
        let llm = section("llm")?;
        llm.string("backend", &mut c.llm.backend)?;
        for (key, field) in [
            ("litellm_url", &mut c.llm.litellm_url),
            ("litellm_model", &mut c.llm.litellm_model),
            ("litellm_key_file", &mut c.llm.litellm_key_file),
            ("free_model", &mut c.llm.free_model),
            ("claude_model", &mut c.llm.claude_model),
            ("claude_live_effort", &mut c.llm.claude_live_effort),
            ("claude_recap_effort", &mut c.llm.claude_recap_effort),
            ("ollama_model", &mut c.llm.ollama_model),
            ("ollama_url", &mut c.llm.ollama_url),
        ] {
            llm.string(key, field)?;
        }
        llm.integer("ollama_threads", &mut c.llm.ollama_threads)?;
        llm.integer("ollama_ctx", &mut c.llm.ollama_ctx)?;
        let live = section("live")?;
        live.string("name", &mut c.live.name)?;
        live.string("subject", &mut c.live.subject)?;
        live.boolean("confidential", &mut c.live.confidential)?;
        live.boolean("voices", &mut c.live.voices)?;
        live.boolean("voices_live", &mut c.live.voices_live)?;
        live.float("voices_threshold", &mut c.live.voices_threshold)?;
        live.boolean("voices_remember", &mut c.live.voices_remember)?;
        live.boolean("auto_answer", &mut c.live.auto_answer)?;
        live.integer("max_answer_tokens", &mut c.live.max_answer_tokens)?;
        live.float("rolling_summary_min", &mut c.live.rolling_summary_min)?;
        live.boolean("previews", &mut c.live.previews)?;
        live.float("preview_after_s", &mut c.live.preview_after_s)?;
        live.float("preview_every_s", &mut c.live.preview_every_s)?;
        let camera = section("camera")?;
        let k = &mut c.camera;
        camera.path("data_dir", &mut k.data_dir)?;
        camera.integer("video_nr", &mut k.video_nr)?;
        camera.string("card_label", &mut k.card_label)?;
        camera.integer("height", &mut k.height)?;
        camera.integer("fps", &mut k.fps)?;
        camera.integer("crf", &mut k.crf)?;
        camera.integer("chunk", &mut k.chunk)?;
        camera.string("webcam", &mut k.webcam)?;
        camera.string("webcam_size", &mut k.webcam_size)?;
        camera.string("screen_backend", &mut k.screen_backend)?;
        camera.integer("tile", &mut k.tile)?;
        camera.float("min_clean_s", &mut k.min_clean_s)?;
        camera.float("loop_s", &mut k.loop_s)?;
        camera.float("fade_s", &mut k.fade_s)?;
        Ok(c)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn load(text: &str, env: &[(&str, &str)]) -> Result<Config, String> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, text).unwrap();
        let env = env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        Config::load_from(&path, &env)
    }

    #[test]
    fn defaults_without_a_file() {
        let c = Config::load_from(Path::new("/nonexistent/config.toml"), &HashMap::new()).unwrap();
        assert_eq!(c.stt.model, "parakeet");
        assert_eq!(c.stt.language, "fr");
        assert!(c.audio.mic_enabled && !c.live.confidential);
        assert!(c.meetings_dir.ends_with("Reunions"));
    }

    #[test]
    fn file_then_environment() {
        let c = load(
            "meetings_dir = \"~/Mes réunions\"\n[live]\nname = \"Alex\"\nconfidential = \"oui\"\n[stt]\nmodel = \"small\"\n",
            &[("MEETING_COMPANION_STT_MODEL", "medium"), ("MEETING_COMPANION_AUDIO_MIC_ENABLED", "non")],
        )
        .unwrap();
        assert_eq!(c.live.name, "Alex");
        assert!(c.live.confidential);
        assert_eq!(c.stt.model, "medium"); // la variable passe devant
        assert!(!c.audio.mic_enabled);
        assert_eq!(c.meetings_dir, paths::home().join("Mes réunions"));
    }

    #[test]
    fn clear_errors() {
        assert!(load("[live]\nconfidential = \"peut-être\"\n", &[]).unwrap_err().contains("confidential"));
        assert!(load("live = 3\n", &[]).unwrap_err().contains("[live] devrait être une section"));
        assert!(load("[live\n", &[]).unwrap_err().contains("illisible"));
    }

    #[test]
    fn camera_section_then_environment() {
        let env = [("MEETING_COMPANION_CAMERA_CRF", "20"), ("MEETING_COMPANION_CAMERA_DATA_DIR", "/maison/boucles")];
        let c = load("[camera]\nvideo_nr = 7\nfps = 24\ncrf = 22\n", &env).unwrap();
        assert_eq!(c.camera.video_nr, 7);
        assert_eq!(c.camera.data_dir, PathBuf::from("/maison/boucles"));
        assert_eq!((c.camera.fps, c.camera.crf), (24, 20)); // la variable passe devant
        assert_eq!(c.camera.vcam(), PathBuf::from("/dev/video7"));
        assert!(c.camera.problems().is_empty());
        let c = load("[camera]\nwebcam_size = \"grand\"\n", &env).unwrap();
        assert_eq!(c.camera.problems().len(), 1);
        assert_eq!(c.camera.size(), (1280, 720));
        assert!(Camera::default().data_dir.ends_with("meeting-companion/camera"));
    }
}
