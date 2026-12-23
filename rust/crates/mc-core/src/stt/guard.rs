//! Filet Whisper autour de Parakeet : une phrase ne disparaît pas et ne sort pas en anglais.
//!
//! Parakeet rend parfois "" (« D'accord. ») ou passe à l'anglais (« Not on. ») ; Whisper
//! small jamais. Whisper reste donc chargé à côté et ne reprend que les phrases suspectes :
//!
//! - Parakeet rend "" alors que la phrase dure au moins `MIN_NET_S` ;
//! - `stt.language` vaut « fr » et le texte n'a pas l'air français (`not_french`).
//!
//! **Relecture** (avec une carte graphique) : Whisper `large-v3-turbo`, sur la carte, relit
//! *chaque* phrase finale, la langue forcée : Parakeet devine la langue phrase par phrase
//! et passe parfois à un pseudo-anglais que `not_french` ne voit pas (« He travers la rue
//! Poparley Clean Kis »). Le texte relu remplace celui de Parakeet, sauf s'il est vide,
//! grossier, bien plus court, ou une invention connue de Whisper (`keep_review`). Coût :
//! ≈ 0,1-0,3 s par phrase sur la carte ; sans carte, pas de relecture (trop lent).
//!
//! Le filet ne télécharge jamais rien au début d'une réunion. S'il traîne (au-delà de
//! `net_timeout`) ou échoue, il est coupé pour la suite (un seul avertissement) et le
//! texte de Parakeet est gardé. Les aperçus ne passent pas par lui.

use std::collections::BTreeSet;
use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;

use super::Transcriber;
use super::whisper::Whisper;
use crate::audio::RATE;

/// Phrase vide plus courte : bruit, on ne la reprend pas.
const MIN_NET_S: f64 = 0.4;
/// Silence ajouté autour de la phrase pour le 2e essai.
const RETRY_PAD_S: f64 = 0.15;
/// Relecture : seulement les phrases d'au moins 1 s (« oui », « d'accord » : Parakeet suffit,
/// et Whisper invente plus facilement sur une phrase très brève).
const MIN_REVIEW_S: f64 = 1.0;

/// Délai d'une reprise : Whisper small répond en moins d'une seconde sur une phrase.
pub fn net_timeout(seconds: f64) -> f64 {
    4.0 + seconds
}

static WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[a-zà-öø-ÿœæ]+(?:['-][a-zà-öø-ÿœæ]+)*").unwrap());
/// Écritures non latines (cyrillique, grec, arabe, CJK…) : jamais du français.
static NON_LATIN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[\u{0370}-\u{03FF}\u{0400}-\u{04FF}\u{0590}-\u{06FF}\u{0E00}-\u{0E7F}\u{3040}-\u{30FF}\u{3400}-\u{9FFF}\u{AC00}-\u{D7AF}]").unwrap()
});
/// Anglicismes courants en réunion : retirés avant de compter (« C'est du nice to have. »).
static ANGLICISMS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b(?:nice to have|to do list|pull request|use case|one to one|peer to peer|to do)\b").unwrap()
});

fn set(words: &str) -> BTreeSet<&str> {
    words.split_whitespace().collect()
}

/// Mots grossiers : Whisper en invente sur une phrase brève sans marge (« D'accord » sur
/// 0,7 s → « à con »). Absents chez Parakeet : on ne les accepte pas du filet.
static GROSS: LazyLock<BTreeSet<&str>> = LazyLock::new(|| {
    set("con cons conne connes connard connards connasse merde merdes putain pute putes salope salopes \
         enculé enculés enculer bite bites chier foutre nique niquer couille couilles bordel cul")
});
/// Mots-outils sans ambiguïté entre les deux langues.
static FRENCH: LazyLock<BTreeSet<&str>> = LazyLock::new(|| {
    set("le la les l de des du d un une et est sont que qu qui je j tu il ils elle elles nous vous \
         ne n pas plus à au aux en pour sur dans avec par ce cet cette ces c ça se s y mais ou donc \
         car mon ma mes ton ta tes sa ses notre nos votre vos leur leurs oui non très bien voilà \
         alors aussi tout tous toute toutes être avoir fait faut va vais peut quoi comme où là ici \
         bonjour merci accord")
});
static ENGLISH: LazyLock<BTreeSet<&str>> = LazyLock::new(|| {
    set("the and is are was were be been you your yours i'm it's its that this these those \
         what which who with for of to from not no yes so if then than they them their we \
         our us he she his her him have has had do does did don't can can't will would should could \
         just about there here at by well")
});

fn normalize(text: &str) -> String {
    text.to_lowercase().replace('’', "'")
}

/// Phrases que Whisper invente sur du silence ou du bruit (apprises des sous-titres).
static INVENTED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"sous-titr|abonnez-vous|merci d'avoir regardé|amara\.org|à la prochaine vidéo|radio-canada").unwrap()
});

/// Texte relu par Whisper gardé à la place de celui de Parakeet ? Non s'il est vide, s'il
/// invente (sous-titres…), s'il est bien plus court (moins de la moitié des mots : Whisper a
/// perdu une partie de la phrase) ou s'il n'a pas l'air français alors que la langue l'est.
pub fn keep_review(parakeet: &str, whisper: &str, language: &str) -> bool {
    let count = |t: &str| WORD.find_iter(&normalize(t)).count();
    let (p, w) = (count(parakeet), count(whisper));
    w > 0
        && !gross(whisper)
        && !(INVENTED.is_match(&normalize(whisper)) && !INVENTED.is_match(&normalize(parakeet)))
        && w * 2 >= p
        && !(language == "fr" && not_french(whisper))
}

pub fn gross(text: &str) -> bool {
    WORD.find_iter(&normalize(text)).any(|w| GROSS.contains(w.as_str()))
}

/// Texte manifestement pas (tout) français : plus de mots-outils anglais que français, au
/// moins deux mots-outils anglais, ou une écriture non latine. « Not on. » est repris ;
/// « on fait le point », un anglicisme ou un « So, » en tête ne le sont pas.
pub fn not_french(text: &str) -> bool {
    if NON_LATIN.is_match(text) {
        return true;
    }
    let text = ANGLICISMS.replace_all(&normalize(text), " ").into_owned();
    // Mots composés (« to-do », « est-ce ») : pas comptés.
    let mut words: Vec<&str> = WORD.find_iter(&text).map(|m| m.as_str()).filter(|w| !w.contains('-')).collect();
    if words.first() == Some(&"so") && words.len() > 1 {
        words.remove(0); // « So, on commence ? » : simple tic de langage
    }
    let en = words.iter().filter(|w| ENGLISH.contains(**w)).count();
    // « d'accord », « qu'il » : la partie avant l'apostrophe compte comme mot français.
    let fr =
        words.iter().filter(|w| FRENCH.contains(**w) || FRENCH.contains(w.split('\'').next().unwrap_or(""))).count();
    en > fr || en >= 2
}

/// Parakeet + Whisper de secours. `uses` compte les phrases reprises (vide, langue).
pub struct Guarded {
    engine: Box<dyn Transcriber>,
    net: Option<Whisper>,
    language: String,
    /// Chaque phrase finale relue par le filet (sur la carte graphique).
    review: bool,
    pub uses_empty: usize,
    pub uses_language: usize,
    /// Phrases dont la relecture a changé le texte.
    pub uses_review: usize,
    warn: Box<dyn Fn(String) + Send>,
}

impl Guarded {
    pub fn new(
        engine: Box<dyn Transcriber>,
        net: Option<Whisper>,
        language: &str,
        warn: Box<dyn Fn(String) + Send>,
    ) -> Guarded {
        Guarded {
            engine,
            net,
            language: language.into(),
            review: false,
            uses_empty: 0,
            uses_language: 0,
            uses_review: 0,
            warn,
        }
    }

    /// Relecture de chaque phrase (le filet doit tourner sur la carte graphique).
    pub fn with_review(mut self) -> Guarded {
        self.review = true;
        self
    }

    pub fn reviewing(&self) -> bool {
        self.review && self.net.is_some()
    }

    /// Filet sur la carte graphique (après `start`) ?
    pub fn net_on_gpu(&self) -> bool {
        self.net.as_ref().is_some_and(Whisper::on_gpu)
    }

    /// Remplace le filet (relecture impossible : retour au filet habituel, sans relecture).
    pub fn replace_net(&mut self, net: Option<Whisper>) -> Result<(), String> {
        if let Some(mut old) = self.net.take() {
            old.stop();
        }
        self.review = false;
        self.net = net;
        if let Some(n) = self.net.as_mut()
            && let Err(e) = n.start()
        {
            self.net = None;
            (self.warn)(format!("Filet Whisper indisponible ({e}) : Parakeet seul."));
        }
        Ok(())
    }

    /// Relecture d'une phrase que Parakeet n'a pas rendue suspecte : le texte de Whisper
    /// s'il est retenu (`keep_review`), sinon None.
    fn review(&mut self, pcm: &[u8], parakeet: &str, timed: bool, count: bool) -> Option<Vec<(f64, f64, String)>> {
        if !self.review || (pcm.len() as f64 / 2.0 / f64::from(RATE)) < MIN_REVIEW_S {
            return None;
        }
        let out = self.call(pcm, timed)?;
        let text: String = out.iter().map(|p| p.2.as_str()).collect();
        if !keep_review(parakeet, &text, &self.language) {
            return None;
        }
        if count && words_differ(parakeet, &text) {
            self.uses_review += 1;
        }
        Some(out)
    }

    fn suspect(&self, pcm: &[u8], text: &str) -> Option<&'static str> {
        if text.trim().is_empty() {
            return (pcm.len() as f64 / 2.0 / f64::from(RATE) >= MIN_NET_S).then_some("vide");
        }
        (self.language == "fr" && not_french(text)).then_some("langue")
    }

    fn disable(&mut self, why: &str) {
        if let Some(mut n) = self.net.take() {
            n.stop();
            (self.warn)(format!("Filet Whisper coupé ({why}) : Parakeet seul, son texte est gardé."));
        }
    }

    /// Une reprise par Whisper ; None (texte de Parakeet gardé) si échec ou trop lente.
    fn call(&mut self, pcm: &[u8], timed: bool) -> Option<Vec<(f64, f64, String)>> {
        let net = self.net.as_mut()?;
        let limit = Duration::from_secs_f64(net_timeout(pcm.len() as f64 / 2.0 / f64::from(RATE)));
        let out =
            if timed { net.timed_within(pcm, limit) } else { net.text_within(pcm, limit).map(|t| vec![(0.0, 0.0, t)]) };
        match out {
            Err(e) => {
                self.disable(&e);
                None
            }
            Ok(o) => Some(o),
        }
    }

    /// Texte (ou morceaux datés) de Whisper, None pour garder celui de Parakeet.
    fn net(&mut self, why: &str, pcm: &[u8], timed: bool, count: bool) -> Option<Vec<(f64, f64, String)>> {
        let text = |r: &[(f64, f64, String)]| r.iter().map(|p| p.2.as_str()).collect::<String>();
        let mut out = self.call(pcm, timed);
        if out.as_ref().is_some_and(|o| gross(&text(o))) {
            let pad = vec![0u8; (RETRY_PAD_S * f64::from(RATE)) as usize * 2];
            out = self.call(&[pad.as_slice(), pcm, pad.as_slice()].concat(), timed);
            if timed && let Some(o) = out.as_mut() {
                let end = pcm.len() as f64 / 2.0 / f64::from(RATE);
                for p in o.iter_mut() {
                    p.0 = (p.0 - RETRY_PAD_S).clamp(0.0, end);
                    p.1 = (p.1 - RETRY_PAD_S).clamp(0.0, end);
                }
            }
            if out.as_ref().is_some_and(|o| gross(&text(o))) {
                return None;
            }
        }
        let out = out.filter(|o| !text(o).trim().is_empty())?;
        if count {
            // seules les reprises retenues sont comptées
            if why == "vide" { self.uses_empty += 1 } else { self.uses_language += 1 }
        }
        Some(out)
    }

    fn guarded(&mut self, pcm: &[u8], use_net: bool, count: bool) -> Result<String, String> {
        let pcm = &pcm[..pcm.len() / 2 * 2];
        let text = self.engine.transcribe(pcm)?;
        if !use_net {
            return Ok(text);
        }
        let join = |o: Vec<(f64, f64, String)>| o.iter().map(|p| p.2.as_str()).collect::<String>().trim().to_string();
        match self.suspect(pcm, &text) {
            Some(why) => {
                if let Some(other) = self.net(why, pcm, false, count) {
                    return Ok(join(other));
                }
            }
            None => {
                if let Some(other) = self.review(pcm, &text, false, count) {
                    return Ok(join(other));
                }
            }
        }
        Ok(text)
    }

    /// Question à la voix : filet si suspecte, non comptée.
    pub fn transcribe_question(&mut self, pcm: &[u8]) -> Result<String, String> {
        self.guarded(pcm, true, false)
    }

    pub fn has_net(&self) -> bool {
        self.net.is_some()
    }
}

impl Transcriber for Guarded {
    fn name(&self) -> String {
        match &self.net {
            Some(n) if self.review => format!("{}, relu par {}", self.engine.name(), n.name()),
            Some(n) => format!("{} + filet {}", self.engine.name(), n.name()),
            None => self.engine.name(),
        }
    }

    fn start(&mut self) -> Result<(), String> {
        self.engine.start()?;
        if let Some(n) = self.net.as_mut()
            && let Err(e) = n.start()
        {
            self.net = None;
            (self.warn)(format!("Filet Whisper indisponible ({e}) : Parakeet seul."));
        }
        if let Some(why) = self.net.as_ref().and_then(|n| n.fallback()) {
            (self.warn)(format!("Filet Whisper : {why}."));
        }
        Ok(())
    }

    /// Phrase finale : filet si suspecte, comptée.
    fn transcribe(&mut self, pcm: &[u8]) -> Result<String, String> {
        self.guarded(pcm, true, true)
    }

    /// Aperçu provisoire : Parakeet seul (la phrase finale passera par le filet).
    fn transcribe_preview(&mut self, pcm: &[u8]) -> Result<String, String> {
        self.guarded(pcm, false, false)
    }

    fn transcribe_question(&mut self, pcm: &[u8]) -> Result<String, String> {
        Guarded::transcribe_question(self, pcm)
    }

    fn transcribe_timed(&mut self, pcm: &[u8]) -> Result<Vec<(f64, f64, String)>, String> {
        let pcm = &pcm[..pcm.len() / 2 * 2];
        let pieces = self.engine.transcribe_timed(pcm)?;
        let text: String = pieces.iter().map(|p| p.2.as_str()).collect();
        let other = match self.suspect(pcm, &text) {
            Some(why) => self.net(why, pcm, true, true),
            None => self.review(pcm, &text, true, true),
        };
        Ok(other.unwrap_or(pieces))
    }

    fn net_uses(&self) -> Option<(usize, usize, usize)> {
        Some((self.uses_empty, self.uses_language, self.uses_review))
    }

    fn stop(&mut self) {
        self.engine.stop();
        if let Some(n) = self.net.as_mut() {
            n.stop();
        }
    }
}

/// Les mots changent (pas seulement la ponctuation ou les majuscules) ?
fn words_differ(a: &str, b: &str) -> bool {
    let w = |t: &str| WORD.find_iter(&normalize(t)).map(|m| m.as_str().to_string()).collect::<Vec<_>>();
    w(a) != w(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn french_or_not() {
        for (text, want) in [
            ("Not on.", true),
            ("Est-ce que c'est your food so wait?", true),
            ("Привет", true),
            ("on fait le point", false),
            ("C'est du nice to have.", false),
            ("So, on commence ?", false),
            ("La to-do est prête", false),
            ("D'accord.", false),
        ] {
            assert_eq!(not_french(text), want, "{text}");
        }
        assert!(gross("à con") && !gross("D'accord, on continue"));
    }

    #[test]
    fn review_kept_or_not() {
        let fr = "fr";
        // Le pseudo-anglais de Parakeet remplacé par la phrase relue.
        assert!(keep_review(
            "He travers la rue Poparley Clean Kis",
            "il traversa la rue pour parler à un client qui",
            fr
        ));
        // Relecture vide, inventée, ou qui perd la moitié de la phrase : Parakeet gardé.
        assert!(!keep_review("on fait le point demain", "", fr));
        assert!(!keep_review("on fait le point demain", "Sous-titres réalisés par la communauté d'Amara.org", fr));
        assert!(!keep_review("on fait le point demain matin avec toute l'équipe", "on fait", fr));
        assert!(!keep_review("on fait le point", "à con", fr));
        assert!(!keep_review("on fait le point", "the meeting is over now", fr));
        assert!(words_differ("On fait le point.", "on fait le point demain") && !words_differ("On fait.", "on fait"));
    }
}
