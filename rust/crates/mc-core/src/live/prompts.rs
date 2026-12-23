//! Consignes envoyées à l'IA pendant la réunion. Elles ne
//! dépendent que de la séance : identiques d'un appel à l'autre, donc lues depuis le cache.

use crate::transcript::Line;

fn speakers(name: &str) -> String {
    let me = if name.is_empty() { "moi, l'utilisateur".to_string() } else { format!("moi, {name}") };
    format!(
        "« Moi » = {me} (mon micro) ; « Eux » = les autres participants (le son de \
             l'appel, plusieurs personnes possibles sous ce même nom) ; « Note » = une note \
             que j'ai tapée pendant la réunion."
    )
}

fn session(subject: &str, notes: &str) -> String {
    let mut out = if subject.is_empty() { String::new() } else { format!("\nSujet de la réunion : {subject}\n") };
    if !notes.is_empty() {
        out += &format!("\nMES DOCUMENTS DE PRÉPARATION :\n{}\n", notes.trim());
    }
    out
}

pub fn ask_system(name: &str, subject: &str, notes: &str) -> String {
    format!(
        "Tu m'assistes pendant une réunion en cours. Tu reçois sa transcription \
         automatique horodatée. {}\n\
         La reconnaissance vocale fait des erreurs (mots mal entendus, noms écorchés) : \
         interprète au sens le plus plausible.\n\n\
         Je lis ta réponse pendant l'appel, d'un coup d'œil. Donc :\n\
         - réponds directement, sans préambule ni reformulation de la question ;\n\
         - 1 à 5 phrases courtes, ou une liste de quelques puces ;\n\
         - appuie-toi d'abord sur la transcription, en citant l'heure quand c'est utile \
         (« à 14:32, Eux a dit… ») ;\n\
         - si la transcription ne contient pas la réponse, dis-le en une phrase, puis \
         réponds avec tes connaissances en le signalant ;\n\
         - réponds en français, sauf si je te parle dans une autre langue.\n\
         Si tu reçois « MES DOCUMENTS » et que je te demande d'en faire un exercice, fais-le \
         en entier, question par question avec la numérotation du document (la limite de \
         longueur ne s'applique pas alors).{}",
        speakers(name),
        session(subject, notes)
    )
}

pub fn suggest_system(name: &str, subject: &str, notes: &str) -> String {
    format!(
        "Tu me souffles quoi dire pendant un appel en visio. Tu reçois sa transcription \
         automatique horodatée, qui contient des erreurs de reconnaissance. {}\n\
         Quelqu'un vient de poser une question. Écris EXACTEMENT ce que je peux dire à voix \
         haute pour y répondre : à la première personne, ton oral, 1 ou 2 phrases courtes, \
         avec une vraie réponse sur le fond (transcription, mes documents, connaissances \
         générales). Jamais de « bonne question », de « je vais vérifier », de question en \
         retour ni de didascalie. Si la question ne m'est visiblement pas adressée ou est \
         incompréhensible, écris seulement : (rien à répondre){}",
        speakers(name),
        session(subject, notes)
    )
}

pub fn ask_question(question: &str, stamp: &str) -> String {
    format!("MA QUESTION ({stamp}) : {question}")
}

pub fn suggest_question(question: &Line, recent: &[Line]) -> String {
    let last: Vec<String> = recent.iter().map(Line::to_string).collect();
    format!(
        "DERNIÈRES PHRASES :\n{}\n\nQUESTION POSÉE PAR « {} » À {} : {}",
        last.join("\n"),
        question.who,
        question.stamp,
        question.text
    )
}

pub const ROLLING: &str = "Résumé de la réunion jusqu'ici, pour quelqu'un qui arrive en cours de route : \
    5 puces maximum (sujets, décisions, actions qui/quoi), du plus ancien au plus récent. \
    Uniquement ce que dit la transcription.";
/// Pas de nouveau résumé pour moins de nouvelles phrases.
pub const ROLLING_MIN_LINES: usize = 12;

pub const RECAP_SO_FAR: &str = "Fais le point sur la réunion jusqu'ici, en 6 puces maximum : sujets \
    abordés, décisions prises, actions à faire (qui, quoi), questions en suspens.";

/// Préfixe le premier paquet pour que l'IA sache ce qu'elle lit.
pub fn transcript_header(chunks: Vec<String>) -> Vec<String> {
    if chunks.is_empty() {
        return vec!["TRANSCRIPTION DE LA RÉUNION : (rien n'a encore été dit)".into()];
    }
    let mut out = chunks;
    out[0] = format!("TRANSCRIPTION DE LA RÉUNION :\n{}", out[0]);
    out
}
