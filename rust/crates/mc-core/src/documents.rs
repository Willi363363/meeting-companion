//! Documents donnés à l'IA : un PDF (ou un texte) importé est converti en texte brut,
//! gardé dans `~/.local/share/meeting-companion/documents/`, puis donné à l'IA pour qu'elle
//! fasse l'exercice demandé, dans l'onglet Documents ou pendant une réunion.
//!
//! On ne remplit pas le PDF : on en garde une version tout texte (`pdftotext`, de
//! poppler), que l'IA lit en entier. Un PDF scanné (des images, sans texte) est refusé.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::config::Config;
use crate::events::Sink;
use crate::llm::{self, Request};

/// Extensions acceptées à l'import.
pub const EXTENSIONS: [&str; 4] = ["pdf", "txt", "md", "markdown"];

/// Réponse aux exercices : plus longue qu'une réponse pendant l'appel.
const MAX_TOKENS: u32 = 8000;
/// Échanges précédents renvoyés à l'IA (question suivante, correction…).
const MAX_TURNS: usize = 4;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Doc {
    /// Nom du fichier importé (« TD3 - fractions.pdf »).
    pub name: String,
    /// Version texte, dans le dossier des documents.
    pub file: String,
    pub pages: usize,
    pub words: usize,
    /// Donné à l'IA (onglet Documents et réunions).
    pub active: bool,
    pub added: String,
}

/// La bibliothèque : un dossier, et la liste de ses documents (`index.json`).
pub struct Library {
    dir: PathBuf,
}

impl Library {
    /// `~/.local/share/meeting-companion/documents`, à côté des autres données des réunions.
    pub fn of(cfg: &Config) -> Library {
        Library::at(cfg.data_dir.join("documents"))
    }

    pub fn at(dir: impl Into<PathBuf>) -> Library {
        Library { dir: dir.into() }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn index(&self) -> PathBuf {
        self.dir.join("index.json")
    }

    pub fn list(&self) -> Vec<Doc> {
        std::fs::read_to_string(self.index()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
    }

    fn save(&self, docs: &[Doc]) -> Result<(), String> {
        std::fs::create_dir_all(&self.dir).map_err(|e| format!("dossier {} : {e}", self.dir.display()))?;
        let tmp = self.dir.join("index.json.tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(docs).unwrap()).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, self.index()).map_err(|e| e.to_string())
    }

    /// Convertit `path` en texte et l'ajoute (donné à l'IA). Un document du même nom est
    /// remplacé.
    pub fn import(&self, path: &Path) -> Result<Doc, String> {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).ok_or("fichier sans nom")?;
        let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
        if !EXTENSIONS.contains(&ext.as_str()) {
            return Err(format!("{name} : seuls les PDF et les fichiers texte (.txt, .md) sont acceptés"));
        }
        let (text, pages) = if ext == "pdf" {
            pdf_to_text(path)?
        } else {
            let t = std::fs::read(path).map_err(|e| format!("{name} : {e}"))?;
            (String::from_utf8_lossy(&t).into_owned(), 1)
        };
        let words = text.split_whitespace().count();
        if words == 0 {
            return Err(format!("{name} : aucun texte trouvé"));
        }
        let mut docs = self.list();
        docs.retain(|d| d.name != name);
        let file = format!("{}.txt", safe_stem(&name));
        std::fs::create_dir_all(&self.dir).map_err(|e| format!("dossier {} : {e}", self.dir.display()))?;
        std::fs::write(self.dir.join(&file), &text).map_err(|e| e.to_string())?;
        let doc = Doc {
            name,
            file,
            pages,
            words,
            active: true,
            added: jiff::Zoned::now().strftime("%Y-%m-%d %H:%M").to_string(),
        };
        docs.push(doc.clone());
        self.save(&docs)?;
        Ok(doc)
    }

    pub fn set_active(&self, name: &str, on: bool) -> Result<(), String> {
        let mut docs = self.list();
        let d = docs.iter_mut().find(|d| d.name == name).ok_or(format!("{name} : document introuvable"))?;
        d.active = on;
        self.save(&docs)
    }

    pub fn remove(&self, name: &str) -> Result<(), String> {
        let mut docs = self.list();
        let Some(i) = docs.iter().position(|d| d.name == name) else {
            return Err(format!("{name} : document introuvable"));
        };
        let d = docs.remove(i);
        let _ = std::fs::remove_file(self.dir.join(&d.file));
        self.save(&docs)
    }

    /// Texte d'un document.
    pub fn text(&self, name: &str) -> Result<String, String> {
        let d = self.list().into_iter().find(|d| d.name == name).ok_or(format!("{name} : document introuvable"))?;
        std::fs::read_to_string(self.dir.join(&d.file)).map_err(|e| format!("{name} : {e}"))
    }

    /// Les documents donnés à l'IA, en un seul bloc ; rien s'il n'y en a pas. `max_words` :
    /// limite d'une IA au petit contexte (le surplus est coupé, en le signalant).
    pub fn context(&self, max_words: Option<usize>) -> Option<String> {
        let mut parts = vec![];
        for d in self.list().into_iter().filter(|d| d.active) {
            if let Ok(t) = std::fs::read_to_string(self.dir.join(&d.file)) {
                let pages = if d.pages > 1 { format!(", {} pages", d.pages) } else { String::new() };
                parts.push(format!("=== DOCUMENT « {} »{pages} ===\n{}", d.name, t.trim()));
            }
        }
        if parts.is_empty() {
            return None;
        }
        let all = format!(
            "MES DOCUMENTS (convertis en texte : la mise en page, les tableaux et les \
             formules peuvent être abîmés) :\n\n{}",
            parts.join("\n\n")
        );
        Some(match max_words {
            Some(max) if all.split_whitespace().count() > max => {
                let cut: Vec<&str> = all.split_whitespace().take(max).collect();
                format!("{}\n[… documents coupés : trop longs pour cette IA]", cut.join(" "))
            }
            _ => all,
        })
    }
}

/// Nom de fichier sûr, sans extension.
fn safe_stem(name: &str) -> String {
    let stem = Path::new(name).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let s: String =
        stem.chars().map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '-' }).take(60).collect();
    let s = s.trim_matches('-').to_string();
    if s.is_empty() { "document".into() } else { s }
}

/// Texte d'un PDF, page par page (`pdftotext -layout`) ; et son nombre de pages.
pub fn pdf_to_text(path: &Path) -> Result<(String, usize), String> {
    let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let out = Command::new("pdftotext")
        .args(["-layout", "-enc", "UTF-8"])
        .arg(path)
        .arg("-")
        .output()
        .map_err(|_| "pdftotext introuvable : installe poppler (Arch : sudo pacman -S poppler · Ubuntu : sudo apt install poppler-utils)".to_string())?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let reason = if err.contains("Incorrect password") || err.contains("encrypted") {
            "PDF protégé par un mot de passe".to_string()
        } else {
            format!("PDF illisible ({})", err.lines().last().unwrap_or("erreur inconnue").trim())
        };
        return Err(format!("{name} : {reason}"));
    }
    let raw = String::from_utf8_lossy(&out.stdout);
    let pages: Vec<&str> = raw.split('\x0c').collect();
    // Le dernier saut de page est suivi d'un reste vide.
    let pages: Vec<&str> = match pages.split_last() {
        Some((last, rest)) if last.trim().is_empty() && !rest.is_empty() => rest.to_vec(),
        _ => pages,
    };
    let text: String = if pages.len() > 1 {
        pages
            .iter()
            .enumerate()
            .map(|(i, p)| format!("--- page {} ---\n{}", i + 1, tidy(p)))
            .collect::<Vec<_>>()
            .join("\n\n")
    } else {
        tidy(pages.first().copied().unwrap_or_default())
    };
    if text.split_whitespace().filter(|w| !w.starts_with("---") && w.parse::<usize>().is_err() && *w != "page").count()
        == 0
    {
        return Err(format!(
            "{name} : ce PDF ne contient pas de texte (document scanné ?) ; \
             il faudrait d'abord le passer en reconnaissance de caractères (OCR)"
        ));
    }
    Ok((text, pages.len().max(1)))
}

/// Fin des lignes et lignes vides en trop.
fn tidy(page: &str) -> String {
    let mut out = String::new();
    let mut blank = 0;
    for line in page.lines().map(str::trim_end) {
        if line.is_empty() {
            blank += 1;
            if blank > 1 {
                continue;
            }
        } else {
            blank = 0;
        }
        out.push_str(line);
        out.push('\n');
    }
    out.trim_matches('\n').to_string()
}

const ASK_SYSTEM: &str = "Tu m'aides à faire des exercices et à travailler sur mes documents. \
    Tu reçois le texte de mes documents (des PDF convertis en texte : la mise en page, les \
    tableaux et les formules peuvent être abîmés, reconstitue-les au plus plausible).\n\
    Quand je te demande de faire un exercice :\n\
    - fais-le en entier, question par question, dans l'ordre et avec la numérotation du document ;\n\
    - recopie brièvement chaque consigne avant ta réponse ;\n\
    - montre le raisonnement ou le calcul quand il y en a un, puis donne le résultat clairement ;\n\
    - si une consigne renvoie à un élément absent du texte (image, schéma), dis-le et fais au mieux.\n\
    Écris les calculs en texte simple (3/4 + 5/6 = 19/12, 80 × 0,85 = 68, √2) : jamais de \
    LaTeX ni de $…$, l'affichage ne les comprend pas.\n\
    Sinon, réponds directement à ma demande en t'appuyant sur les documents. \
    Réponds en français (sauf si le document ou ma demande est dans une autre langue), en Markdown.";

/// Un échange précédent de la conversation (question, réponse).
#[derive(Debug, Clone, Deserialize)]
pub struct Turn {
    #[serde(default)]
    pub q: String,
    #[serde(default)]
    pub a: String,
}

pub fn request(docs: String, turns: &[Turn], question: &str) -> Request {
    let mut context = vec![docs];
    let turns = &turns[turns.len().saturating_sub(MAX_TURNS)..];
    if !turns.is_empty() {
        let past: Vec<String> = turns.iter().map(|t| format!("MOI : {}\n\nTOI : {}", t.q.trim(), t.a.trim())).collect();
        context.push(format!("NOTRE CONVERSATION JUSQU'ICI :\n\n{}", past.join("\n\n---\n\n")));
    }
    Request {
        system: ASK_SYSTEM.into(),
        context,
        question: format!("MA DEMANDE : {}", question.trim()),
        max_tokens: MAX_TOKENS,
        effort: "high".into(),
    }
}

/// Demande sur les documents donnés à l'IA, en événements `doc_start` / `doc_chunk` /
/// `doc_end`.
pub fn ask(
    cfg: &Config,
    lib: &Library,
    question: &str,
    turns: &[Turn],
    sink: &dyn Sink,
    forced: Option<(String, Option<String>)>,
) {
    let t0 = Instant::now();
    let end_err = |e: String| sink.emit(json!({"type": "doc_end", "text": "", "error": e}));
    let (backend, model) = match forced {
        Some(f) => f,
        None => {
            let c = llm::choose(cfg);
            if c.backend == "none" {
                return end_err(c.reason);
            }
            (c.backend, None)
        }
    };
    let mut ai = match llm::make(cfg, &backend, model.as_deref()) {
        Ok(ai) => ai,
        Err(e) => return end_err(e),
    };
    let Some(docs) = lib.context(ai.context_words()) else {
        return end_err("aucun document donné à l'IA : importe un PDF, ou coche un document".into());
    };
    let active: Vec<String> = lib.list().into_iter().filter(|d| d.active).map(|d| d.name).collect();
    sink.emit(json!({"type": "doc_start", "question": question, "docs": active, "model": ai.name()}));
    let mut text = String::new();
    let result = ai.start().and_then(|()| {
        ai.stream(&request(docs, turns, question), &mut |c| {
            text.push_str(c);
            sink.emit(json!({"type": "doc_chunk", "text": c}));
        })
    });
    ai.stop();
    sink.emit(json!({"type": "doc_end", "text": text.trim(), "error": result.err(),
                     "model": ai.last_model(), "seconds": (t0.elapsed().as_secs_f64() * 10.0).round() / 10.0}));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Petit PDF de deux pages, écrit à la main (texte en Helvetica).
    fn tiny_pdf(pages: &[&str]) -> Vec<u8> {
        let n = pages.len();
        let mut objs: Vec<String> = vec![
            "<< /Type /Catalog /Pages 2 0 R >>".into(),
            format!(
                "<< /Type /Pages /Kids [{}] /Count {n} >>",
                (0..n).map(|i| format!("{} 0 R", 4 + 2 * i)).collect::<Vec<_>>().join(" ")
            ),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
        ];
        for (i, text) in pages.iter().enumerate() {
            objs.push(format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << /Font << /F1 3 0 R >> >> /Contents {} 0 R >>",
                5 + 2 * i
            ));
            let stream = format!("BT /F1 14 Tf 72 760 Td ({text}) Tj ET");
            objs.push(format!("<< /Length {} >>\nstream\n{stream}\nendstream", stream.len()));
        }
        let mut pdf = b"%PDF-1.4\n".to_vec();
        let mut offsets = vec![];
        for (i, o) in objs.iter().enumerate() {
            offsets.push(pdf.len());
            pdf.extend(format!("{} 0 obj\n{o}\nendobj\n", i + 1).bytes());
        }
        let xref = pdf.len();
        pdf.extend(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).bytes());
        for off in offsets {
            pdf.extend(format!("{off:010} 00000 n \n").bytes());
        }
        pdf.extend(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objs.len() + 1).bytes());
        pdf
    }

    fn has_pdftotext() -> bool {
        llm::http::which("pdftotext").is_some()
    }

    #[test]
    fn pdf_is_converted_page_by_page_and_given_to_the_ai() {
        if !has_pdftotext() {
            eprintln!("pdftotext absent : test sauté");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let pdf = dir.path().join("TD 3 fractions.pdf");
        std::fs::write(&pdf, tiny_pdf(&["Exercice 1 : calcule 1/2 + 1/3", "Exercice 2 : simplifie 6/8"])).unwrap();
        let lib = Library::at(dir.path().join("docs"));
        let doc = lib.import(&pdf).unwrap();
        assert_eq!((doc.pages, doc.active, doc.file.as_str()), (2, true, "TD-3-fractions.txt"));
        let text = lib.text("TD 3 fractions.pdf").unwrap();
        assert!(text.contains("--- page 1 ---") && text.contains("Exercice 2 : simplifie 6/8"), "{text}");
        let ctx = lib.context(None).unwrap();
        assert!(ctx.contains("=== DOCUMENT « TD 3 fractions.pdf », 2 pages ===") && ctx.contains("1/2 + 1/3"));

        // Décoché : plus donné à l'IA ; réimporté : remplacé, pas en double.
        lib.set_active("TD 3 fractions.pdf", false).unwrap();
        assert!(lib.context(None).is_none());
        lib.import(&pdf).unwrap();
        assert_eq!(lib.list().len(), 1);
        lib.remove("TD 3 fractions.pdf").unwrap();
        assert!(lib.list().is_empty() && !lib.dir().join("TD-3-fractions.txt").exists());
    }

    #[test]
    fn pdf_without_text_is_refused() {
        if !has_pdftotext() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let pdf = dir.path().join("scan.pdf");
        std::fs::write(&pdf, tiny_pdf(&[""])).unwrap();
        let err = Library::at(dir.path().join("docs")).import(&pdf).unwrap_err();
        assert!(err.contains("scanné"), "{err}");
    }

    #[test]
    fn text_files_and_limits() {
        let dir = tempfile::tempdir().unwrap();
        let txt = dir.path().join("consignes.md");
        std::fs::write(&txt, "un deux trois quatre cinq six").unwrap();
        let lib = Library::at(dir.path().join("docs"));
        assert!(lib.import(&dir.path().join("photo.png")).unwrap_err().contains("PDF"));
        lib.import(&txt).unwrap();
        let cut = lib.context(Some(8)).unwrap();
        assert!(cut.contains("coupés") && !cut.contains("six"), "{cut}");
    }

    #[test]
    fn request_keeps_the_last_turns() {
        let turns: Vec<Turn> = (0..6).map(|i| Turn { q: format!("q{i}"), a: format!("a{i}") }).collect();
        let r = request("DOCS".into(), &turns, " fais l'exercice 2 ");
        assert_eq!(r.context[0], "DOCS");
        assert!(r.context[1].contains("q2") && !r.context[1].contains("q1"));
        assert_eq!(r.question, "MA DEMANDE : fais l'exercice 2");
        assert_eq!(r.max_tokens, MAX_TOKENS);
    }
}
