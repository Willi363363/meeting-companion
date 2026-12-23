//! Questions posées par les autres participants (réponse suggérée, optionnelle).

use std::sync::LazyLock;

use regex::Regex;

/// Sans « ? » final, seules ces tournures comptent.
static QUESTION_START: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(est-ce qu|qu'est-ce|pourquoi|comment|combien|quel|quelle|lequel|laquelle|y a-t-il|(tu|vous) (pourrais|pourriez|peux|pouvez|sais|savez|penses|pensez) )").unwrap()
});
/// « …, d'accord ? » en fin de phrase n'attend pas de réponse.
static TAG_QUESTION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)[,.]?\s*(d'accord|ok|okay|hein|non|oui|vous voyez|tu vois|c'est bon|ça va)\s*\?$").unwrap()
});
const MIN_WORDS: usize = 3;

pub fn is_question(text: &str) -> bool {
    let text = TAG_QUESTION.replace(text.trim(), ".");
    if text.split_whitespace().count() < MIN_WORDS {
        return false;
    }
    text.ends_with('?') || QUESTION_START.is_match(&text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn questions() {
        assert!(is_question("Tu peux nous donner le budget ?"));
        assert!(is_question("Comment on organise la salle"));
        assert!(!is_question("On fait comme ça, d'accord ?"));
        assert!(!is_question("Vous avez une hypothèse"));
        assert!(!is_question("Ça va ?"));
    }
}
