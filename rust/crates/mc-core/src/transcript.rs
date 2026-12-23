//! Format de la transcription : une ligne par phrase,
//! `[HH:MM:SS] Eux : texte`. Locuteurs : `Eux` (ou « Eux 1 », un prénom…), `Moi`, `Note`.

use std::fmt;

/// Une fois écrit, un paquet de lignes ne change plus : l'IA n'a pas à tout relire.
pub const CHUNK_LINES: usize = 40;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub stamp: String,
    pub who: String,
    pub text: String,
}

impl fmt::Display for Line {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{}] {} : {}", self.stamp, self.who, self.text)
    }
}

/// Relit une ligne du fichier ; None si elle n'a pas le format horodaté.
/// Même règle que `^\[(\d{2}:\d{2}:\d{2})\]\s+([^:]+?)\s+:\s+(.*)$` sur la ligne sans
/// espaces autour.
pub fn parse_line(raw: &str) -> Option<Line> {
    let s = raw.trim();
    let rest = s.strip_prefix('[')?;
    let stamp = rest.get(..8)?;
    let b = stamp.as_bytes();
    let digits = [0, 1, 3, 4, 6, 7].iter().all(|&i| b[i].is_ascii_digit());
    if !digits || b[2] != b':' || b[5] != b':' || rest.as_bytes().get(8) != Some(&b']') {
        return None;
    }
    let after = &rest[9..];
    let who_start = after.trim_start();
    if who_start.len() == after.len() {
        return None; // au moins un espace après « ] »
    }
    // Locuteur : sans « : », suivi d'espaces puis « : » puis d'espaces.
    let colon = who_start.find(':')?;
    let who = &who_start[..colon];
    if who.trim_end().len() == who.len() || who.trim().is_empty() {
        return None;
    }
    let text = &who_start[colon + 1..];
    let trimmed = text.trim_start();
    if trimmed.len() == text.len() && !text.is_empty() {
        return None; // au moins un espace après « : »
    }
    if text.is_empty() {
        return None;
    }
    Some(Line { stamp: stamp.into(), who: who.trim_end().into(), text: trimmed.into() })
}

/// Mots d'une liste de lignes, comme l'IA les compte (texte + 3 pour l'en-tête).
pub fn word_count(lines: &[Line]) -> usize {
    lines.iter().map(|l| l.text.split_whitespace().count() + 3).sum()
}

/// Transcription de la séance : en mémoire pour l'IA, et sur disque ligne par ligne.
///
/// Chaque ligne est écrite puis forcée sur le disque (`fsync`) : en cas de plantage ou de
/// coupure de courant, rien de ce qui a été affiché n'est perdu.
pub struct Transcript {
    inner: std::sync::Mutex<Inner>,
}

struct Inner {
    lines: Vec<Line>,
    file: Option<std::fs::File>,
    /// Début de la fenêtre envoyée à l'IA (multiple de CHUNK_LINES).
    start: usize,
}

impl Transcript {
    pub fn open(path: Option<&std::path::Path>) -> std::io::Result<Transcript> {
        let file = match path {
            Some(p) => Some(std::fs::OpenOptions::new().create(true).append(true).open(p)?),
            None => None,
        };
        Ok(Transcript { inner: std::sync::Mutex::new(Inner { lines: vec![], file, start: 0 }) })
    }

    pub fn add(&self, line: Line) -> std::io::Result<()> {
        use std::io::Write;
        let mut inner = self.inner.lock().unwrap();
        inner.lines.push(line.clone());
        if let Some(f) = &mut inner.file {
            writeln!(f, "{line}")?;
            f.sync_data()?;
        }
        Ok(())
    }

    pub fn len(&self) -> usize {
        self.inner.lock().unwrap().lines.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn recent(&self, n: usize) -> Vec<Line> {
        let inner = self.inner.lock().unwrap();
        inner.lines[inner.lines.len().saturating_sub(n)..].to_vec()
    }

    /// Transcription en paquets stables de `CHUNK_LINES` lignes. Avec `max_words`, le début
    /// de la fenêtre avance par paquets entiers quand elle devient trop longue, jusqu'à
    /// n'en occuper que 60 % : il bouge rarement, et le cache de l'IA reste valable.
    pub fn chunks(&self, max_words: Option<usize>) -> Vec<String> {
        let mut inner = self.inner.lock().unwrap();
        let lines = inner.lines.clone();
        let start = match max_words {
            Some(max) => {
                if word_count(&lines[inner.start..]) > max {
                    while inner.start + CHUNK_LINES < lines.len()
                        && word_count(&lines[inner.start..]) as f64 > 0.6 * max as f64
                    {
                        inner.start += CHUNK_LINES;
                    }
                }
                inner.start
            }
            None => 0,
        };
        lines[start.min(lines.len())..]
            .chunks(CHUNK_LINES)
            .map(|c| c.iter().map(Line::to_string).collect::<Vec<_>>().join("\n"))
            .collect()
    }

    pub fn close(&self) {
        self.inner.lock().unwrap().file = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_line() {
        let l = parse_line("  [10:02:03] Eux 2 :  On commence ?  ").unwrap();
        assert_eq!((l.stamp.as_str(), l.who.as_str(), l.text.as_str()), ("10:02:03", "Eux 2", "On commence ?"));
        assert_eq!(l.to_string(), "[10:02:03] Eux 2 : On commence ?");
        assert_eq!(parse_line("[10:02:03] Note : a : b").unwrap().text, "a : b");
        for bad in [
            "texte libre",
            "[1:02:03] Moi : x",
            "[10:02:03]Moi : x",
            "[10:02:03] Moi: x",
            "[10:02:03] Moi :x",
            "[10:02:03]  : x",
            "## Résumé",
        ] {
            assert!(parse_line(bad).is_none(), "{bad}");
        }
    }
}
