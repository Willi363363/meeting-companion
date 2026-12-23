//! Qui parle parmi « Eux » : regroupe les phrases par voix (« Eux 1 », « Eux 2 »…).
//!
//! L'audio de chaque phrase passe dans un petit réseau qui résume la voix en quelques
//! centaines de nombres (une « empreinte vocale ») ; les phrases dont les empreintes se
//! ressemblent sont regroupées : même groupe = même personne.
//!
//! - Modèle : TitaNet small (NVIDIA NeMo, ≈ 40 Mo), téléchargé au premier usage, par
//!   sherpa-onnx.
//! - Les phrases trop courtes (« oui ») ne servent pas à former les groupes : elles
//!   rejoignent ensuite le groupe le plus proche.
//! - Une empreinte vocale est une donnée biométrique : rien n'est gardé sans l'option
//!   `live.voices_remember`, tout reste sur la machine (fichiers 600).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};
use sherpa_onnx::{SpeakerEmbeddingExtractor, SpeakerEmbeddingExtractorConfig};

use crate::audio::vad::seconds;
use crate::audio::{RATE, samples};
use crate::config::Config;
use crate::llm::http::agent;
use crate::store::write_private;

pub const MODEL: &str = "nemo_en_titanet_small.onnx";
const URL: &str =
    "https://github.com/k2-fsa/sherpa-onnx/releases/download/speaker-recongition-models/nemo_en_titanet_small.onnx";
/// Audio utilisé au plus pour une empreinte (le milieu de la phrase).
const EMBED_MAX_S: usize = 10;
/// Durée minimale d'une phrase pour former les groupes.
const MIN_S: f64 = 1.5;
/// Ressemblance minimale pour reconnaître une voix connue.
const MATCH_SIM: f32 = 0.6;
pub const MEETING_PRINTS: &str = "voix.json";

pub type Embedding = Vec<f32>;

fn dot(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

fn normalized(mut v: Vec<f32>) -> Vec<f32> {
    let n = dot(&v, &v).sqrt();
    if n > 0.0 {
        v.iter_mut().for_each(|x| *x /= n);
    }
    v
}

pub fn model_file(cfg: &Config) -> Result<PathBuf, String> {
    let path = cfg.data_dir.join("models").join(MODEL);
    if path.is_file() {
        return Ok(path);
    }
    fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
    let mut resp = agent().get(URL).call().map_err(|e| format!("téléchargement du modèle de voix : {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("téléchargement du modèle de voix impossible ({})", resp.status()));
    }
    let bytes = resp.body_mut().with_config().limit(200_000_000).read_to_vec().map_err(|e| e.to_string())?;
    let part = path.with_extension("part");
    fs::write(&part, bytes).and_then(|()| fs::rename(&part, &path)).map_err(|e| e.to_string())?;
    Ok(path)
}

pub struct VoicePrints(SpeakerEmbeddingExtractor);

// SAFETY : un extracteur n'est utilisé que par un fil à la fois (verrou de la séance ou
// fil de la retranscription).
unsafe impl Send for VoicePrints {}

impl VoicePrints {
    pub fn new(cfg: &Config) -> Result<VoicePrints, String> {
        let config = SpeakerEmbeddingExtractorConfig {
            model: Some(model_file(cfg)?.display().to_string()),
            num_threads: 2,
            provider: Some("cpu".into()),
            ..Default::default()
        };
        SpeakerEmbeddingExtractor::create(&config).map(VoicePrints).ok_or("modèle de voix illisible".into())
    }

    /// Empreinte normalisée. Le modèle refuse plus de ≈ 2 min d'audio ; 10 s suffisent à
    /// reconnaître une voix : on prend le milieu de la phrase.
    pub fn embed(&self, pcm: &[u8]) -> Result<Embedding, String> {
        let max = EMBED_MAX_S * RATE as usize * 2;
        let pcm = if pcm.len() > max {
            let start = (pcm.len() / 2 - EMBED_MAX_S * RATE as usize) / 2 * 2;
            &pcm[start..start + max]
        } else {
            pcm
        };
        let stream = self.0.create_stream().ok_or("empreinte impossible")?;
        stream.accept_waveform(RATE as i32, &samples(pcm));
        stream.input_finished();
        self.0.compute(&stream).map(normalized).ok_or("empreinte impossible".into())
    }
}

/// Regroupement hiérarchique (liaison moyenne, distance cosinus) jusqu'au seuil ; les
/// groupes sont numérotés dans l'ordre où leur première phrase apparaît.
pub fn cluster(embeddings: &[Embedding], threshold: f32) -> Vec<usize> {
    let n = embeddings.len();
    if n == 0 {
        return vec![];
    }
    let sim: Vec<Vec<f32>> = embeddings.iter().map(|a| embeddings.iter().map(|b| dot(a, b)).collect()).collect();
    let mut groups: Vec<Vec<usize>> = (0..n).map(|i| vec![i]).collect();
    while groups.len() > 1 {
        let mut best = (-2.0f32, 0, 0);
        for i in 0..groups.len() {
            for j in i + 1..groups.len() {
                let total: f32 = groups[i]
                    .iter()
                    .flat_map(|&a| groups[j].iter().map(move |&b| (a, b)))
                    .map(|(a, b)| sim[a][b])
                    .sum();
                let s = total / (groups[i].len() * groups[j].len()) as f32;
                if s > best.0 {
                    best = (s, i, j);
                }
            }
        }
        if 1.0 - best.0 > threshold {
            break;
        }
        let merged = groups.remove(best.2);
        groups[best.1].extend(merged);
    }
    groups.sort_by_key(|g| *g.iter().min().unwrap());
    let mut labels = vec![0; n];
    for (g, members) in groups.iter().enumerate() {
        for &m in members {
            labels[m] = g;
        }
    }
    labels
}

/// (numéro de voix de chaque phrase, empreinte moyenne normalisée de chaque voix).
pub fn label_segments(cfg: &Config, segments: &[(f64, Vec<u8>)]) -> Result<(Vec<usize>, Vec<Embedding>), String> {
    if segments.is_empty() {
        return Ok((vec![], vec![]));
    }
    let prints = VoicePrints::new(cfg)?;
    let long: Vec<usize> = (0..segments.len()).filter(|&i| seconds(&segments[i].1) >= MIN_S).collect();
    if long.is_empty() {
        return Ok((vec![0; segments.len()], vec![]));
    }
    let mut embs = BTreeMap::new();
    for &i in &long {
        embs.insert(i, prints.embed(&segments[i].1)?);
    }
    let long_embs: Vec<Embedding> = long.iter().map(|i| embs[i].clone()).collect();
    let labels_long = cluster(&long_embs, cfg.live.voices_threshold as f32);
    let mut labels = vec![0; segments.len()];
    for (&i, &lab) in long.iter().zip(&labels_long) {
        labels[i] = lab;
    }
    let k = labels_long.iter().max().map_or(1, |m| m + 1);
    let dim = long_embs[0].len();
    let centroids: Vec<Embedding> = (0..k)
        .map(|g| {
            let members: Vec<&Embedding> =
                long.iter().zip(&labels_long).filter(|(_, l)| **l == g).map(|(i, _)| &embs[i]).collect();
            let mut c = vec![0.0; dim];
            for e in &members {
                c.iter_mut().zip(e.iter()).for_each(|(a, b)| *a += b / members.len() as f32);
            }
            c
        })
        .collect();
    for (i, (_, pcm)) in segments.iter().enumerate() {
        if !embs.contains_key(&i) && seconds(pcm) >= 0.3 {
            let v = prints.embed(pcm)?;
            let scores: Vec<f32> =
                centroids.iter().map(|c| dot(&v, c) / dot(c, c).sqrt().max(f32::MIN_POSITIVE)).collect();
            labels[i] = (0..k).max_by(|a, b| scores[*a].total_cmp(&scores[*b])).unwrap_or(0);
        }
    }
    Ok((labels, centroids.into_iter().map(normalized).collect()))
}

/// Voix au fil du direct : chaque phrase rejoint la voix la plus proche, ou en ouvre une
/// nouvelle si aucune ne ressemble assez (moins sûr qu'à la retranscription).
pub struct OnlineVoices {
    prints: VoicePrints,
    threshold: f32,
    prefix: String,
    known: BTreeMap<String, Embedding>,
    sums: Vec<Embedding>,
    names: Vec<String>,
}

impl OnlineVoices {
    pub fn new(cfg: &Config, prefix: &str, known: BTreeMap<String, Embedding>) -> Result<OnlineVoices, String> {
        Ok(OnlineVoices {
            prints: VoicePrints::new(cfg)?,
            threshold: cfg.live.voices_threshold as f32,
            prefix: prefix.into(),
            known,
            sums: vec![],
            names: vec![],
        })
    }

    pub fn name(&mut self, pcm: &[u8]) -> Result<String, String> {
        let e = self.prints.embed(pcm)?;
        let long = seconds(pcm) >= MIN_S;
        let sims: Vec<f32> = self.sums.iter().map(|c| dot(&e, &normalized(c.clone()))).collect();
        let best = (0..sims.len()).max_by(|a, b| sims[*a].total_cmp(&sims[*b]));
        match best {
            Some(k) if !(long && 1.0 - sims[k] > self.threshold) => {
                if long {
                    // une phrase courte ne déplace pas l'empreinte d'une voix
                    self.sums[k].iter_mut().zip(&e).for_each(|(a, b)| *a += b);
                }
                Ok(self.names[k].clone())
            }
            _ => {
                let name =
                    best_match(&e, &self.known).unwrap_or_else(|| format!("{} {}", self.prefix, self.sums.len() + 1));
                self.sums.push(e);
                self.names.push(name.clone());
                Ok(name)
            }
        }
    }
}

// --- voix connues d'une réunion à l'autre (option, désactivée par défaut) -----------------

fn store(cfg: &Config) -> PathBuf {
    cfg.data_dir.join("voix-connues.json")
}

fn read(path: &Path) -> Map<String, Value> {
    match fs::read_to_string(path).ok().and_then(|t| serde_json::from_str(&t).ok()) {
        Some(Value::Object(m)) => m,
        _ => Map::new(),
    }
}

fn to_vec(v: &Value) -> Option<Embedding> {
    v.as_array()?.iter().map(|x| x.as_f64().map(|f| f as f32)).collect()
}

fn rounded(v: &[f32]) -> Value {
    json!(v.iter().map(|x| (f64::from(*x) * 1e5).round() / 1e5).collect::<Vec<_>>())
}

/// Voix connues ; une empreinte d'un autre modèle n'est pas comparable : ignorée.
pub fn known(cfg: &Config) -> BTreeMap<String, Embedding> {
    read(&store(cfg))
        .into_iter()
        .filter(|(_, v)| v["modele"] == MODEL)
        .filter_map(|(name, v)| Some((name, to_vec(&v["empreinte"])?)))
        .collect()
}

/// Ajoute (ou affine, par moyenne) l'empreinte d'une personne nommée.
pub fn remember(cfg: &Config, name: &str, emb: &[f32]) -> Result<(), String> {
    let mut data = read(&store(cfg));
    let old = data.get(name).filter(|o| o["modele"] == MODEL).cloned();
    let n = old.as_ref().and_then(|o| o["n"].as_u64()).unwrap_or(0) as f32;
    let v: Vec<f32> = match old.as_ref().and_then(|o| to_vec(&o["empreinte"])) {
        Some(prev) => prev.iter().zip(emb).map(|(a, b)| (a * n + b) / (n + 1.0)).collect(),
        None => emb.to_vec(),
    };
    data.insert(name.into(), json!({"empreinte": rounded(&normalized(v)), "n": n as u64 + 1, "modele": MODEL}));
    write_private(&store(cfg), &serde_json::to_string(&data).unwrap_or_default())
}

pub fn best_match(emb: &[f32], voices: &BTreeMap<String, Embedding>) -> Option<String> {
    voices
        .iter()
        .map(|(name, v)| (name, dot(v, emb)))
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .filter(|(_, s)| *s >= MATCH_SIM)
        .map(|(n, _)| n.clone())
}

pub fn save_meeting_prints(dir: &Path, prints: BTreeMap<String, Embedding>) {
    let voix: Map<String, Value> = prints.iter().map(|(k, v)| (k.clone(), rounded(v))).collect();
    let _ = write_private(&dir.join(MEETING_PRINTS), &json!({"modele": MODEL, "voix": voix}).to_string());
}

pub fn meeting_prints(dir: &Path) -> BTreeMap<String, Embedding> {
    let data = read(&dir.join(MEETING_PRINTS));
    if data.get("modele") != Some(&json!(MODEL)) {
        return BTreeMap::new();
    }
    data.get("voix")
        .and_then(Value::as_object)
        .map(|m| m.iter().filter_map(|(k, v)| Some((k.clone(), to_vec(v)?))).collect())
        .unwrap_or_default()
}

/// Efface les voix connues et les empreintes de toutes les réunions ; rend le nombre de fichiers.
pub fn forget_all(cfg: &Config) -> usize {
    let mut files = vec![store(cfg)];
    if let Ok(entries) = fs::read_dir(&cfg.meetings_dir) {
        files.extend(entries.flatten().map(|e| e.path().join(MEETING_PRINTS)));
    }
    files.into_iter().filter(|p| p.is_file() && fs::remove_file(p).is_ok()).count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clustering_by_cosine() {
        let a = normalized(vec![1.0, 0.0, 0.1]);
        let a2 = normalized(vec![0.9, 0.1, 0.0]);
        let b = normalized(vec![0.0, 1.0, 0.0]);
        assert_eq!(cluster(&[b.clone(), a.clone(), a2.clone(), b.clone()], 0.6), [0, 1, 1, 0]);
        assert_eq!(cluster(&[a.clone(), a2], 0.6), [0, 0]);
        assert!(cluster(&[], 0.6).is_empty());
    }

    #[test]
    fn remembered_voices() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Config { data_dir: dir.path().into(), meetings_dir: dir.path().join("R"), ..Config::default() };
        let v = normalized(vec![1.0, 0.0]);
        remember(&cfg, "Alex", &v).unwrap();
        remember(&cfg, "Alex", &normalized(vec![0.8, 0.2])).unwrap();
        let k = known(&cfg);
        assert_eq!(best_match(&v, &k).as_deref(), Some("Alex"));
        assert_eq!(best_match(&normalized(vec![0.0, 1.0]), &k), None);
        fs::create_dir_all(cfg.meetings_dir.join("m")).unwrap();
        save_meeting_prints(&cfg.meetings_dir.join("m"), BTreeMap::from([("Eux 1".into(), v)]));
        assert_eq!(meeting_prints(&cfg.meetings_dir.join("m")).len(), 1);
        assert_eq!(forget_all(&cfg), 2);
        assert!(known(&cfg).is_empty());
    }
}
