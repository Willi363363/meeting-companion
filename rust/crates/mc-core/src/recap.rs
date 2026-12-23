//! Synthèse d'une réunion à partir de sa transcription : `synthese.md`.
//!
//! - Claude lit toute la transcription d'un coup (1M de jetons de contexte).
//! - Une IA au petit contexte (Ollama, 8k) : chaque partie est d'abord résumée en notes,
//!   puis les notes sont synthétisées.
//!
//! Les lignes `Note` sont signalées à l'IA comme prioritaires et reprises à part.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use serde_json::{Value, json};

use crate::config::{Config, physical_cores};
use crate::events::{Sink, log};
use crate::llm::{self, Llm, LlmResult, Request};
use crate::meetings::{RECAP, TRANSCRIPT, is_confidential};
use crate::transcript::{CHUNK_LINES, parse_line};

/// En dessous, un modèle « remplit » le compte rendu avec une réunion inventée.
pub const MIN_SPOKEN_WORDS: usize = 40;

pub fn system_prompt(name: &str) -> String {
    let me = if name.is_empty() { "moi, l'utilisateur".to_string() } else { format!("moi ({name})") };
    format!(
        "Tu rédiges le compte rendu d'une réunion à partir de sa transcription automatique \
         horodatée. « Moi » = {me} ; « Eux » = les autres participants (plusieurs \
         personnes possibles sous ce nom : déduis qui parle quand les prénoms apparaissent) ; \
         « Note » = une note que j'ai tapée pendant la réunion : elle signale ce que je juge \
         important, intègre-la en priorité. Si des lignes portent « Eux 1 », « Eux 2 »… ou des \
         prénoms à la place de « Eux », ce sont les voix des autres, séparées automatiquement \
         (parfois imparfaitement).\n\
         La reconnaissance vocale fait des erreurs : corrige les mots manifestement mal \
         entendus, mais n'invente rien : chaque phrase de ton compte rendu doit pouvoir être \
         rattachée à une ligne de la transcription, et une réunion courte donne un compte \
         rendu court. Si une information manque (responsable, échéance), écris « ? ».\n\
         Réponds en français, en Markdown, sans phrase d'introduction ni de conclusion."
    )
}

pub fn instructions(has_notes: bool) -> String {
    // Sans ligne « Note », un petit modèle invente des notes horodatées : on lui dit qu'il n'y en a pas.
    let notes = if has_notes {
        "Chaque note [heure] avec, en une phrase, ce à quoi elle se rapporte dans la discussion.\n"
    } else {
        "Il n'y a aucune ligne « Note » dans cette réunion : écris seulement « Aucune ».\n"
    };
    format!(
        "Rédige le compte rendu avec exactement ces sections, dans cet ordre :\n\
         ## Résumé\n3 à 6 phrases : objet de la réunion, ce qui en ressort.\n\
         ## Décisions\nListe à puces de ce qui a été décidé.\n\
         ## Actions\nTableau Markdown | Qui | Quoi | Quand |.\n\
         ## Points importants à retenir\nChiffres, dates, contraintes, informations à ne pas oublier.\n\
         ## Questions ouvertes\nCe qui reste à trancher ou sans réponse.\n\
         ## Notes manuelles\n{notes}\
         Écris « Aucune » sous une section vide."
    )
}

fn map_instructions(i: usize, n: usize) -> String {
    format!(
        "Ceci est la partie {i}/{n} de la réunion. Liste en puces courtes : sujets et \
             points importants, décisions, actions (qui, quoi, quand), questions ouvertes. \
             Recopie telles quelles les lignes « Note ». N'invente rien."
    )
}

/// Accepte un dossier de réunion ou directement un fichier texte.
pub fn find_transcript(target: &Path) -> Result<PathBuf, String> {
    let path = if target.is_dir() { target.join(TRANSCRIPT) } else { target.to_path_buf() };
    if path.is_file() { Ok(path) } else { Err(format!("transcription introuvable : {}", path.display())) }
}

/// Paquets stables de lignes, sans dépasser `max_words` par paquet.
pub fn chunk_text(text: &str, max_words: Option<usize>) -> Vec<String> {
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    let Some(max) = max_words else {
        return lines.chunks(CHUNK_LINES).map(|c| c.join("\n")).collect();
    };
    let (mut chunks, mut cur, mut words) = (vec![], Vec::<&str>::new(), 0);
    for line in lines {
        let n = line.split_whitespace().count();
        if !cur.is_empty() && words + n > max {
            chunks.push(cur.join("\n"));
            cur.clear();
            words = 0;
        }
        cur.push(line);
        words += n;
    }
    if !cur.is_empty() {
        chunks.push(cur.join("\n"));
    }
    chunks
}

/// Mots réellement prononcés (hors notes). Lignes sans horodatage : comptées en entier.
pub fn spoken_words(text: &str) -> usize {
    text.lines()
        .map(|raw| match parse_line(raw) {
            None => raw.split_whitespace().count(),
            Some(l) if l.who != "Note" => l.text.split_whitespace().count(),
            Some(_) => 0,
        })
        .sum()
}

pub fn count_notes(text: &str) -> usize {
    text.lines().filter(|raw| parse_line(raw).is_some_and(|l| l.who == "Note")).count()
}

/// Texte Markdown de la synthèse (sans l'en-tête du fichier).
pub fn summarize(
    model: &mut dyn Llm,
    text: &str,
    cfg: &Config,
    on_text: &mut dyn FnMut(&str),
    on_progress: &mut dyn FnMut(&str),
    cancel: &AtomicBool,
) -> LlmResult<String> {
    let system = system_prompt(&cfg.live.name);
    let effort = cfg.llm.claude_recap_effort.clone();
    let context = match model.context_words() {
        Some(budget) if text.split_whitespace().count() > budget => {
            let parts = chunk_text(text, Some(budget / 2));
            let mut notes = vec![];
            for (i, part) in parts.iter().enumerate() {
                if cancel.load(Ordering::SeqCst) {
                    return Err("synthèse annulée".into());
                }
                let (i, n) = (i + 1, parts.len());
                on_progress(&format!("partie {i}/{n}"));
                let req = Request {
                    system: system.clone(),
                    context: vec![format!("TRANSCRIPTION (partie {i}/{n}) :\n{part}")],
                    question: map_instructions(i, n),
                    max_tokens: 600,
                    effort: effort.clone(),
                };
                notes.push(llm::collect(model, &req, |_| {})?);
            }
            vec![format!("NOTES PRISES SUR LA RÉUNION, PARTIE PAR PARTIE :\n{}", notes.join("\n\n"))]
        }
        _ => {
            let mut chunks = chunk_text(text, None);
            if chunks.is_empty() {
                vec!["(vide)".into()]
            } else {
                chunks[0] = format!("TRANSCRIPTION :\n{}", chunks[0]);
                chunks
            }
        }
    };
    let req = Request { system, context, question: instructions(count_notes(text) > 0), max_tokens: 16000, effort };
    llm::collect(model, &req, on_text)
}

pub fn write(directory: &Path, body: &str, transcript: &Path, model_name: &str) -> std::io::Result<PathBuf> {
    let out = directory.join(RECAP);
    let rel = if transcript.parent() == Some(directory) {
        transcript.file_name().unwrap_or_default().to_string_lossy().into_owned()
    } else {
        transcript.display().to_string()
    };
    let date = jiff::Zoned::now().strftime("%d/%m/%Y %H:%M").to_string();
    let name = directory.file_name().unwrap_or_default().to_string_lossy();
    fs::write(
        &out,
        format!(
            "# Synthèse : {name}\n\n_Générée le {date} par {model_name} à partir de [{rel}]({rel}). \
         Transcription automatique : vérifie les points sensibles._\n\n{}\n",
            body.trim()
        ),
    )?;
    Ok(out)
}

/// Dossier de la réunion d'une synthèse (`target` : le dossier, ou sa transcription).
fn meeting_dir(target: &Path) -> PathBuf {
    if target.is_file() { target.parent().unwrap_or(Path::new(".")).to_path_buf() } else { target.to_path_buf() }
}

/// Événement `recap_*` rattaché à sa réunion : `dir` (chemin) et `name` (nom du dossier,
/// celui que la page affiche), plus les champs de `extra`. La page ne devine plus : les
/// morceaux d'une synthèse ne vont jamais dans une autre réunion.
fn recap_event(kind: &str, directory: &Path, extra: Value) -> Value {
    let name = directory.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let mut e = json!({"type": kind, "dir": directory.display().to_string(), "name": name});
    if let (Some(m), Value::Object(extra)) = (e.as_object_mut(), extra) {
        m.extend(extra);
    }
    e
}

/// Synthèse refusée avant de commencer (trop peu de parole, pas d'IA, une autre en cours…) :
/// `{"type": "recap_end", "dir", "name", "refused": raison}`. La raison est aussi dite à part
/// (log) ; la page qui attendait cette synthèse retire son indicateur de progression.
pub fn refused(target: &Path, why: &str) -> Value {
    recap_event("recap_end", &meeting_dir(target), json!({"refused": why}))
}

/// Synthèse complète d'une réunion, en événements `recap_*` ; None si impossible.
/// `forced` impose l'IA (sinon le choix automatique).
///
/// Tous les événements portent la réunion (`dir`, `name`) : `recap_start` {model, words,
/// notes}, `recap_chunk` {text}, puis `recap_end` : {path, markdown, seconds} si elle a
/// abouti, {error, seconds} si elle a échoué en route, {refused} si elle n'a pas commencé.
/// Toute synthèse demandée finit par un `recap_end`.
pub fn generate(
    cfg: &Config,
    target: &Path,
    sink: &dyn Sink,
    forced: Option<(String, Option<String>)>,
    cancel: &AtomicBool,
) -> Result<Option<PathBuf>, String> {
    let directory = meeting_dir(target);
    let refuse = |why: &str| sink.emit(refused(&directory, why));
    let read = find_transcript(target)
        .and_then(|t| fs::read_to_string(&t).map(|s| (t.clone(), s)).map_err(|e| format!("{} : {e}", t.display())));
    let (transcript, text) = match read {
        Ok(r) => r,
        Err(e) => {
            refuse(&e);
            return Err(e);
        }
    };
    let spoken = spoken_words(&text);
    if spoken < MIN_SPOKEN_WORDS {
        let why = format!(
            "Trop peu de parole transcrite ({spoken} mots) pour une synthèse : \
                               l'IA inventerait le reste."
        );
        log(sink, "warn", why.clone());
        refuse(&why);
        return Ok(None);
    }
    let confidential = is_confidential(&directory);
    let mut forced = forced;
    if let Some((b, m)) = &forced
        && confidential
        && !llm::is_local(cfg, b, m.as_deref())
    {
        log(sink, "warn", "Réunion confidentielle : synthèse avec l'IA locale seulement.");
        forced = None;
    }
    let (backend, model) = match forced {
        Some(f) => f,
        None => {
            let choice = if confidential { llm::local_choice(cfg) } else { llm::choose(cfg) };
            if choice.backend == "none" {
                log(sink, "warn", choice.reason.clone());
                log(sink, "warn", "Synthèse plus tard : « Refaire la synthèse » dans la réunion.");
                refuse(&choice.reason);
                return Ok(None);
            }
            if choice.warning {
                log(sink, "warn", choice.reason);
            }
            (choice.backend, None)
        }
    };
    // Plus de transcription en cours : l'IA locale peut prendre tous les cœurs.
    let mut cfg = cfg.clone();
    cfg.llm.ollama_threads = cfg.llm.ollama_threads.max(physical_cores());
    let mut model = match llm::make(&cfg, &backend, model.as_deref()) {
        Ok(m) => m,
        Err(e) => {
            refuse(&e);
            return Err(e);
        }
    };
    let t0 = Instant::now();
    let words = text.split_whitespace().count();
    let start = json!({"model": model.name(), "words": words, "notes": count_notes(&text)});
    sink.emit(recap_event("recap_start", &directory, start));
    let result = model.start().and_then(|()| {
        summarize(
            model.as_mut(),
            &text,
            &cfg,
            &mut |c| sink.emit(recap_event("recap_chunk", &directory, json!({"text": c}))),
            &mut |p| log(sink, "info", format!("  {p}…")),
            cancel,
        )
    });
    model.stop();
    let failed = |e: &str| {
        let end = json!({"error": e, "seconds": t0.elapsed().as_secs_f64()});
        sink.emit(recap_event("recap_end", &directory, end));
    };
    let body = match result {
        Ok(b) => b,
        Err(e) => {
            failed(&e);
            return Ok(None);
        }
    };
    // Synthèse faite mais impossible à écrire : la page ne doit pas l'attendre indéfiniment.
    let out = match write(&directory, &body, &transcript, &model.last_model()) {
        Ok(out) => out,
        Err(e) => {
            let e = format!("{} : {e}", directory.join(RECAP).display());
            failed(&e);
            return Err(e);
        }
    };
    let end = json!({"path": out.display().to_string(), "markdown": fs::read_to_string(&out).unwrap_or_default(),
                     "seconds": (t0.elapsed().as_secs_f64() * 10.0).round() / 10.0});
    sink.emit(recap_event("recap_end", &directory, end));
    Ok(Some(out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::Collect;

    /// IA simulée : rend un texte fixe en deux morceaux, retient ce qu'elle a reçu.
    struct Fake {
        budget: Option<usize>,
        seen: Vec<String>,
    }

    impl Llm for Fake {
        fn name(&self) -> String {
            "IA simulée".into()
        }
        fn context_words(&self) -> Option<usize> {
            self.budget
        }
        fn start(&mut self) -> LlmResult<()> {
            Ok(())
        }
        fn stream(&mut self, req: &Request, on_text: &mut dyn FnMut(&str)) -> LlmResult<()> {
            self.seen.push(format!("{}|{}", req.context.join("\n"), req.question));
            on_text("## Résumé\n");
            on_text("Une réunion.");
            Ok(())
        }
    }

    fn transcript(n: usize) -> String {
        (0..n).map(|i| format!("[10:00:{:02}] Eux : phrase numéro {i} avec quelques mots\n", i % 60)).collect()
    }

    #[test]
    fn counts_and_chunks() {
        let text = "[10:00:00] Moi : un deux trois\n[10:00:01] Note : à retenir\nligne libre de quatre\n";
        assert_eq!(spoken_words(text), 7);
        assert_eq!(count_notes(text), 1);
        assert_eq!(chunk_text(&transcript(100), None).len(), 3); // 40 lignes par paquet
        let small = chunk_text(&transcript(10), Some(20));
        assert!(small.iter().all(|c| c.split_whitespace().count() <= 20));
    }

    #[test]
    fn long_meetings_are_summarized_part_by_part() {
        let cancel = AtomicBool::new(false);
        let mut short = Fake { budget: None, seen: vec![] };
        let out =
            summarize(&mut short, &transcript(50), &Config::default(), &mut |_| {}, &mut |_| {}, &cancel).unwrap();
        assert_eq!(out, "## Résumé\nUne réunion.");
        assert_eq!(short.seen.len(), 1);
        assert!(short.seen[0].starts_with("TRANSCRIPTION :\n"));
        assert!(short.seen[0].contains("aucune ligne « Note »"));
        let mut small = Fake { budget: Some(100), seen: vec![] };
        summarize(&mut small, &transcript(50), &Config::default(), &mut |_| {}, &mut |_| {}, &cancel).unwrap();
        assert!(small.seen.len() > 2);
        assert!(small.seen.last().unwrap().starts_with("NOTES PRISES"));
    }

    #[test]
    fn too_little_speech_gives_no_recap() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(TRANSCRIPT), "[10:00:00] Moi : bonjour\n").unwrap();
        let sink = Collect::default();
        let out = generate(&Config::default(), dir.path(), &sink, None, &AtomicBool::new(false)).unwrap();
        assert!(out.is_none());
        assert!(sink.of("log")[0]["text"].as_str().unwrap().contains("Trop peu de parole"));
        // La page qui attend cette synthèse la voit refusée, pour cette réunion-là.
        let end = &sink.of("recap_end")[0];
        assert!(end["refused"].as_str().unwrap().contains("Trop peu de parole"));
        assert_eq!(end["name"], dir.path().file_name().unwrap().to_string_lossy().as_ref());
        assert_eq!(end["dir"], dir.path().display().to_string());
    }

    /// Chaque sortie avant le début finit par un recap_end refusé, avec sa réunion : sans IA,
    /// et sans transcription (même donnée par son fichier).
    #[test]
    fn refusals_name_their_meeting() {
        let dir = tempfile::tempdir().unwrap();
        let meeting = dir.path().join("2026-11-12_10h00_point");
        fs::create_dir(&meeting).unwrap();
        fs::write(meeting.join(TRANSCRIPT), transcript(20)).unwrap();
        let mut cfg = Config::default();
        cfg.llm.backend = "none".into();
        let sink = Collect::default();
        assert!(generate(&cfg, &meeting, &sink, None, &AtomicBool::new(false)).unwrap().is_none());
        let end = &sink.of("recap_end")[0];
        assert_eq!(end["name"], "2026-11-12_10h00_point");
        assert!(end["refused"].as_str().unwrap().contains("IA désactivée"));
        assert!(sink.of("recap_start").is_empty());
        assert_eq!(refused(&meeting.join(TRANSCRIPT), "x")["name"], "2026-11-12_10h00_point");

        let sink = Collect::default();
        fs::remove_file(meeting.join(TRANSCRIPT)).unwrap();
        assert!(generate(&cfg, &meeting, &sink, None, &AtomicBool::new(false)).is_err());
        assert_eq!(sink.of("recap_end")[0]["name"], "2026-11-12_10h00_point");
        // Réunion introuvable (supprimée entre-temps) : son nom reste celui demandé.
        assert_eq!(refused(&dir.path().join("2026-11-12_11h00_autre"), "x")["name"], "2026-11-12_11h00_autre");
    }

    #[test]
    fn events_carry_their_meeting() {
        let e = recap_event("recap_chunk", Path::new("/r/2026-11-12_10h00_a"), json!({"text": "Bonjour"}));
        assert_eq!(
            e,
            json!({"type": "recap_chunk", "dir": "/r/2026-11-12_10h00_a", "name": "2026-11-12_10h00_a",
                             "text": "Bonjour"})
        );
    }

    #[test]
    fn writes_the_recap_file() {
        let dir = tempfile::tempdir().unwrap();
        let t = dir.path().join(TRANSCRIPT);
        fs::write(&t, "x").unwrap();
        let out = write(dir.path(), "  ## Résumé\nTexte  ", &t, "IA simulée").unwrap();
        let text = fs::read_to_string(out).unwrap();
        assert!(text.contains("par IA simulée à partir de [transcription.txt](transcription.txt)"));
        assert!(text.ends_with("## Résumé\nTexte\n"));
    }
}
