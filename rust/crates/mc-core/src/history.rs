//! Questions à l'IA sur tout l'historique et rapport de la semaine.
//!
//! L'IA reçoit les synthèses des réunions (courtes) et les passages qui contiennent les
//! mots de la question, du plus récent au plus ancien, dans la limite de ce qu'elle peut
//! lire. Les réunions confidentielles ne partent jamais vers une IA en ligne.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use jiff::ToSpan;
use jiff::civil::Date;
use serde_json::{Value, json};

use crate::actions::{self, Action};
use crate::config::Config;
use crate::events::Sink;
use crate::llm::{self, Request};
use crate::meetings::{RECAP, TRANSCRIPT, fold, is_confidential, meeting_dirs};

const CONTEXT_LINES: usize = 1;
/// Mots trop courants pour servir à chercher des passages.
const STOPWORDS: &str = "a au aux avec ce ces cet cette dans de des du elle en est et il ils je la le les \
    leur lui ma mais me mes moi mon ne nous on ou par pas pour qu que qui sa se ses son sur ta te tes \
    toi ton tu un une vos votre vous y quoi quel quelle quels quelles comment pourquoi quand dit a-t-il \
    été avait avons ont fait faire";

fn lines(path: &Path) -> Vec<String> {
    fs::read(path).map(|b| String::from_utf8_lossy(&b).lines().map(String::from).collect()).unwrap_or_default()
}

/// Mots de la question qui servent à chercher (`\w+` replié, plus de 2 lettres, pas courant).
pub fn keywords(question: &str) -> Vec<String> {
    let stop: BTreeSet<&str> = STOPWORDS.split_whitespace().collect();
    fold(question)
        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .filter(|w| w.chars().count() > 2 && !stop.contains(w))
        .map(String::from)
        .collect()
}

/// Synthèses puis passages pertinents, réunion par réunion, du plus récent au plus ancien.
/// `confidential` : inclure les réunions confidentielles (IA locale seulement).
pub fn build_context(cfg: &Config, question: &str, budget_words: Option<usize>, confidential: bool) -> Vec<String> {
    let words = keywords(question);
    let budget = budget_words.unwrap_or(200_000);
    let (mut chunks, mut used) = (vec![], 0);
    for d in meeting_dirs(cfg) {
        if !confidential && is_confidential(&d) {
            continue;
        }
        let mut parts = vec![];
        let synth = lines(&d.join(RECAP)).join("\n");
        if !synth.is_empty() {
            parts.push(format!("Synthèse :\n{synth}"));
        }
        let ls = lines(&d.join(TRANSCRIPT));
        let mut keep = BTreeSet::new();
        for (i, line) in ls.iter().enumerate() {
            let f = fold(line);
            if !words.is_empty() && words.iter().any(|w| f.contains(w.as_str())) {
                keep.extend(i.saturating_sub(CONTEXT_LINES)..(i + CONTEXT_LINES + 1).min(ls.len()));
            }
        }
        if !keep.is_empty() {
            let passages: Vec<&str> = keep.iter().map(|&i| ls[i].as_str()).collect();
            parts.push(format!("Passages de la transcription :\n{}", passages.join("\n")));
        }
        if parts.is_empty() {
            continue;
        }
        let name = d.file_name().unwrap_or_default().to_string_lossy();
        let chunk = format!("=== RÉUNION {name} ===\n{}", parts.join("\n\n"));
        let n = chunk.split_whitespace().count();
        if used + n > budget {
            break;
        }
        chunks.push(chunk);
        used += n;
    }
    chunks
}

const ASK_SYSTEM: &str = "Tu réponds à mes questions sur mes réunions passées. Tu reçois, pour chaque réunion \
    (nommée par sa date et son heure), sa synthèse et les passages de sa transcription \
    automatique qui contiennent les mots de ma question. « Moi » = moi ; « Eux » = les \
    autres participants (ou « Eux 1 », « Eux 2 »…, ou leurs prénoms, quand les voix ont été \
    séparées). La transcription contient des erreurs de reconnaissance.\n\
    Réponds directement et brièvement, en citant la réunion (date) d'où vient chaque \
    information. Si les documents ne contiennent pas la réponse, dis-le simplement : \
    n'invente rien. Réponds en français.";

fn round1(secs: f64) -> f64 {
    (secs * 10.0).round() / 10.0
}

/// Réponse en événements `history_start` / `history_chunk` / `history_end`.
pub fn ask(cfg: &Config, question: &str, sink: &dyn Sink, forced: Option<(String, Option<String>)>) {
    let t0 = Instant::now();
    let (backend, model) = match forced {
        Some(f) => f,
        None => {
            let c = llm::choose(cfg);
            if c.backend == "none" {
                sink.emit(json!({"type": "history_end", "text": "", "error": c.reason}));
                return;
            }
            (c.backend, None)
        }
    };
    let mut ai = match llm::make(cfg, &backend, model.as_deref()) {
        Ok(ai) => ai,
        Err(e) => {
            sink.emit(json!({"type": "history_end", "text": "", "error": e}));
            return;
        }
    };
    let context = build_context(cfg, question, ai.context_words(), llm::is_local(cfg, &backend, model.as_deref()));
    sink.emit(json!({"type": "history_start", "question": question, "meetings": context.len(), "model": ai.name()}));
    let mut text = String::new();
    let result = ai.start().and_then(|()| {
        if context.is_empty() {
            return Err("aucune réunion dans l'historique".into());
        }
        let req = Request {
            system: ASK_SYSTEM.into(),
            context,
            question: format!("MA QUESTION : {question}"),
            max_tokens: 1200,
            effort: "medium".into(),
        };
        ai.stream(&req, &mut |c| {
            text.push_str(c);
            sink.emit(json!({"type": "history_chunk", "text": c}));
        })
    });
    ai.stop();
    sink.emit(json!({"type": "history_end", "text": text.trim(), "error": result.err(),
                     "model": ai.last_model(), "seconds": round1(t0.elapsed().as_secs_f64())}));
}

// --- rapport de la semaine ------------------------------------------------------------

const WEEK_SYSTEM: &str = "Tu résumes une semaine de réunions à partir de leurs comptes rendus. 5 à 8 puces : \
    les sujets, les décisions importantes, ce qui a avancé ou bloqué. Cite la réunion \
    (date) quand c'est utile. N'invente rien. Réponds en français, en Markdown, sans titre.";

pub fn meetings_between(cfg: &Config, start: Date, end: Date) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = meeting_dirs(cfg)
        .into_iter()
        .filter(|d| {
            let name = d.file_name().unwrap_or_default().to_string_lossy();
            actions::meeting_date(&name).is_some_and(|day| start <= day && day <= end)
        })
        .collect();
    out.reverse(); // du plus ancien au plus récent
    out
}

fn synthesis(d: &Path) -> String {
    fs::read_to_string(d.join(RECAP)).unwrap_or_default()
}

fn dir_name(d: &Path) -> String {
    d.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

/// Actions par personne et échéances à venir, en Markdown (sans IA).
pub fn facts(meetings: &[PathBuf], today: Date) -> String {
    let mut by_person: BTreeMap<String, Vec<(String, Action)>> = BTreeMap::new();
    let mut order: Vec<String> = vec![];
    for d in meetings {
        let name = dir_name(d);
        let day = actions::meeting_date(&name).unwrap_or(today);
        for a in actions::with_dates(actions::parse_actions(&synthesis(d)), day) {
            if !by_person.contains_key(&a.who) {
                order.push(a.who.clone());
            }
            by_person.entry(a.who.clone()).or_default().push((name.clone(), a));
        }
    }
    if by_person.is_empty() {
        return "## Actions\n\nAucune action dans les synthèses de la semaine.\n".into();
    }
    order.sort_by_key(|w| (w == "?", w.to_lowercase()));
    let mut out = vec!["## Actions par personne".to_string(), String::new()];
    for who in &order {
        out.push(format!("### {}", if who == "?" { "Sans responsable" } else { who }));
        for (meeting, a) in &by_person[who] {
            let when = match (a.due, a.when.as_str()) {
                (Some(d), _) => d.strftime("%d/%m").to_string(),
                (None, "?") => "sans échéance".into(),
                (None, w) => w.into(),
            };
            out.push(format!("- [ ] {} · {when} ({})", a.what, meeting.chars().take(10).collect::<String>()));
        }
        out.push(String::new());
    }
    let mut upcoming: Vec<(Date, &Action)> =
        by_person.values().flatten().filter_map(|(_, a)| a.due.filter(|d| *d >= today).map(|d| (d, a))).collect();
    upcoming.sort_by_key(|(d, _)| *d);
    out.extend(["## Échéances à venir".to_string(), String::new()]);
    if upcoming.is_empty() {
        out.push("Aucune.".into());
    }
    for (due, a) in upcoming {
        out.push(format!("- **{}** : {} ({})", due.strftime("%d/%m"), a.what, a.who));
    }
    out.join("\n") + "\n"
}

/// Rapport de la semaine du jour donné, dans `~/Reunions/rapports/semaine-AAAA-Wnn.md`.
/// Événements `history_*` (affiché comme une réponse à une question).
pub fn weekly(cfg: &Config, day: Date, sink: &dyn Sink) -> Result<Option<PathBuf>, String> {
    let start = actions::monday_of(day);
    let end = start.checked_add(6.days()).unwrap_or(start);
    let meetings = meetings_between(cfg, start, end);
    let iso = day.iso_week_date();
    let title = format!("Semaine {} ({} au {})", iso.week(), start.strftime("%d/%m"), end.strftime("%d/%m/%Y"));
    if meetings.is_empty() {
        sink.emit(json!({"type": "history_end", "text": "", "error": format!("Aucune réunion : {title}.")}));
        return Ok(None);
    }
    let choice = llm::choose(cfg);
    // Réunions confidentielles : jamais envoyées à une IA en ligne (leurs actions restent listées).
    let local = llm::is_local(cfg, &choice.backend, None);
    let syntheses: Vec<String> = meetings
        .iter()
        .filter(|d| local || !is_confidential(d))
        .filter_map(|d| {
            Some(synthesis(d)).filter(|s| !s.is_empty()).map(|s| format!("=== RÉUNION {} ===\n{s}", dir_name(d)))
        })
        .collect();
    let (mut summary, mut model) = (String::new(), None::<String>);
    if !syntheses.is_empty() && choice.backend != "none" {
        let mut ai = llm::make(cfg, &choice.backend, None)?;
        sink.emit(json!({"type": "history_start", "question": format!("Rapport : {title}"),
                         "meetings": meetings.len(), "model": ai.name()}));
        let req = Request {
            system: WEEK_SYSTEM.into(),
            context: syntheses,
            question: "Résume cette semaine.".into(),
            max_tokens: 1500,
            effort: "medium".into(),
        };
        let result = ai.start().and_then(|()| {
            llm::collect(ai.as_mut(), &req, |c| {
                sink.emit(json!({"type": "history_chunk", "text": c}));
            })
        });
        ai.stop();
        match result {
            Ok(s) => (summary, model) = (s, Some(ai.last_model())),
            Err(e) => summary = format!("_Résumé indisponible : {e}_"),
        }
    }
    let listed: Vec<String> = meetings
        .iter()
        .map(|d| format!("- {}{}", dir_name(d), if synthesis(d).is_empty() { " (pas de synthèse)" } else { "" }))
        .collect();
    let mut body = format!("# Rapport : {title}\n\n");
    if let Some(m) = &model {
        body += &format!(
            "_Résumé rédigé par {m} à partir des synthèses ; actions et échéances reprises telles quelles._\n\n"
        );
    }
    if !summary.is_empty() {
        body += &format!("## Résumé de la semaine\n\n{summary}\n\n");
    }
    body += &facts(&meetings, actions::today());
    body += &format!("\n## Réunions de la semaine\n\n{}\n", listed.join("\n"));
    let out_dir = cfg.meetings_dir.join("rapports");
    fs::create_dir_all(&out_dir).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&out_dir, fs::Permissions::from_mode(0o700));
    }
    let out = out_dir.join(format!("semaine-{}-W{:02}.md", iso.year(), iso.week()));
    fs::write(&out, &body).map_err(|e| e.to_string())?;
    sink.emit(json!({"type": "history_end", "text": body, "error": Value::Null,
                     "model": model.unwrap_or("sans IA".into()), "seconds": 0, "path": out.display().to_string()}));
    Ok(Some(out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::Collect;
    use jiff::civil::date;

    fn setup() -> (tempfile::TempDir, Config) {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Config { meetings_dir: dir.path().join("Reunions"), ..Config::default() };
        for (name, transcript, recap, secret) in [
            (
                "2026-11-02_10h00",
                "[10:00:00] Eux : Le budget travaux est validé\n[10:00:05] Moi : Super\n",
                "## Actions\n| Qui | Quoi | Quand |\n|---|---|---|\n| Alex | Envoyer le devis | mardi |\n",
                false,
            ),
            ("2026-11-04_14h00", "[14:00:00] Eux : Le budget secret\n", "", true),
        ] {
            let d = cfg.meetings_dir.join(name);
            fs::create_dir_all(&d).unwrap();
            fs::write(d.join(TRANSCRIPT), transcript).unwrap();
            if !recap.is_empty() {
                fs::write(d.join(RECAP), recap).unwrap();
            }
            if secret {
                fs::write(d.join("session.json"), r#"{"confidentiel": true}"#).unwrap();
            }
        }
        (dir, cfg)
    }

    #[test]
    fn context_keeps_confidential_meetings_out() {
        let (_d, cfg) = setup();
        assert_eq!(keywords("Qu'a-t-on dit du budget des travaux ?"), ["budget", "travaux"]);
        let ctx = build_context(&cfg, "le budget ?", None, false);
        assert_eq!(ctx.len(), 1);
        assert!(ctx[0].starts_with("=== RÉUNION 2026-11-02_10h00 ===\nSynthèse :"));
        assert!(ctx[0].contains(
            "Passages de la transcription :\n[10:00:00] Eux : Le budget travaux est validé\n[10:00:05] Moi : Super"
        ));
        assert_eq!(build_context(&cfg, "le budget ?", None, true).len(), 2);
    }

    #[test]
    fn weekly_report_lists_actions_without_ai() {
        let (_d, mut cfg) = setup();
        cfg.llm.backend = "none".into();
        let sink = Collect::default();
        let out = weekly(&cfg, date(2026, 11, 5), &sink).unwrap().unwrap();
        assert!(out.ends_with("rapports/semaine-2026-W45.md"));
        let text = fs::read_to_string(out).unwrap();
        assert!(text.starts_with("# Rapport : Semaine 45 (02/11 au 08/11/2026)\n\n## Actions par personne"));
        assert!(text.contains("### Alex\n- [ ] Envoyer le devis · 03/11 (2026-11-02)"));
        assert!(text.contains("- 2026-11-04_14h00 (pas de synthèse)"));
        assert_eq!(sink.of("history_end")[0]["model"], "sans IA");
        assert!(weekly(&cfg, date(2026, 1, 5), &sink).unwrap().is_none());
    }
}
