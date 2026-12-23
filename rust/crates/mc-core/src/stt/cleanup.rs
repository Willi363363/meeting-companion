//! Nettoyage du texte transcrit : annotations, phrases
//! inventées connues, boucles.

use std::sync::LazyLock;

use regex::Regex;

/// Phrases qu'un modèle invente sur du silence ou du bruit (apprises sur des sous-titres).
const HALLUCINATIONS: [&str; 9] = [
    "amara.org",
    "sous-titres",
    "sous-titrage",
    "merci d'avoir regardé",
    "abonnez-vous",
    "à bientôt pour une nouvelle vidéo",
    "thanks for watching",
    "subtitles by",
    "n'oubliez pas de vous abonner",
];
/// On parle ≈ 3 mots/s : au-delà de 5, le modèle répète en boucle ou invente.
const MAX_WORDS_PER_SECOND: f64 = 5.0;

static ANNOTATION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\[[^\]]*\]|\([^)]*\)|\*[^*]*\*|♪+").unwrap());
static WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\w+").unwrap());

/// « oui oui oui oui oui » → « oui oui » : un motif de 1 à 4 mots répété au moins 4 fois
/// de suite est ramené à 2 fois (sans rétro-référence).
fn collapse_repeats(text: &str) -> String {
    let words: Vec<(usize, usize, String)> =
        WORD.find_iter(text).map(|m| (m.start(), m.end(), m.as_str().to_lowercase())).collect();
    let mut out = String::new();
    let (mut pos, mut i) = (0, 0);
    while i < words.len() {
        let mut done = false;
        for n in 1..=4 {
            if i + n * 4 > words.len() {
                break;
            }
            let same = |k: usize| (0..n).all(|j| words[i + j].2 == words[i + k * n + j].2);
            let mut reps = 1;
            while i + (reps + 1) * n <= words.len() && same(reps) {
                reps += 1;
            }
            if reps >= 4 {
                let unit = &text[words[i].0..words[i + n - 1].1];
                let end = words[i + reps * n - 1].1;
                out.push_str(&text[pos..words[i].0]);
                out.push_str(&format!("{unit} {unit}"));
                pos = end;
                i += reps * n;
                done = true;
                break;
            }
        }
        if !done {
            i += 1;
        }
    }
    out.push_str(&text[pos..]);
    out
}

/// Texte propre, ou "" si la phrase doit être ignorée.
pub fn clean(text: &str, duration_s: Option<f64>) -> String {
    let text = ANNOTATION.replace_all(text, "");
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if !text.chars().any(|c| c.is_alphanumeric() || c == '_') {
        return String::new();
    }
    let low = text.to_lowercase();
    if HALLUCINATIONS.iter().any(|h| low.contains(h)) {
        return String::new();
    }
    let text = collapse_repeats(&text);
    if let Some(d) = duration_s
        && text.split_whitespace().count() as f64 > d * MAX_WORDS_PER_SECOND + 3.0
    {
        return String::new();
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleans_noise_and_loops() {
        assert_eq!(clean("  [Musique] Bonjour (rires)  à tous ♪♪ ", None), "Bonjour à tous");
        assert_eq!(clean("...", None), "");
        assert_eq!(clean("Sous-titres réalisés par la communauté d'Amara.org", None), "");
        assert_eq!(clean("oui oui oui oui oui d'accord", None), "oui oui d'accord");
        assert_eq!(clean("on y va, on y va, on y va, on y va. Bien.", None), "on y va on y va. Bien.");
        assert_eq!(clean("oui oui oui", None), "oui oui oui"); // 3 fois : gardé
        assert_eq!(clean("un deux trois quatre cinq six sept huit neuf", Some(1.0)), "");
        assert_eq!(clean("un deux trois", Some(1.0)), "un deux trois");
    }
}
