//! Actions d'une réunion → liste de tâches à cocher et rappels d'agenda `.ics`.
//!
//! Lit le tableau « ## Actions » de `synthese.md` (Qui | Quoi | Quand) et transforme les
//! échéances écrites en français en dates, par rapport au jour de la réunion : « demain »,
//! « mardi » (le prochain), « 05/11 », « le 5 novembre », « fin du mois », « semaine
//! prochaine »… Une échéance illisible ou « ? » reste dans la liste, sans rappel d'agenda.

use std::sync::LazyLock;

use jiff::civil::Date;
use jiff::{Timestamp, ToSpan};
use regex::Regex;

use crate::meetings::fold;

const WEEKDAYS: [&str; 7] = ["lundi", "mardi", "mercredi", "jeudi", "vendredi", "samedi", "dimanche"];
const MONTHS: [&str; 12] = [
    "janvier",
    "fevrier",
    "mars",
    "avril",
    "mai",
    "juin",
    "juillet",
    "aout",
    "septembre",
    "octobre",
    "novembre",
    "decembre",
];

#[derive(Debug, Clone, PartialEq)]
pub struct Action {
    pub who: String,
    pub what: String,
    pub when: String,
    pub due: Option<Date>,
}

/// Cellules d'une ligne de tableau Markdown ; `\|` est une barre dans le texte.
fn cells(row: &str) -> Vec<String> {
    let mut row = row.trim();
    row = row.strip_prefix('|').unwrap_or(row);
    if row.ends_with('|') && !row.ends_with("\\|") {
        row = &row[..row.len() - 1];
    }
    let mut out = vec![];
    let mut cur = String::new();
    let mut prev = '\0';
    for c in row.chars() {
        if c == '|' && prev != '\\' {
            out.push(cur.trim().replace("\\|", "|"));
            cur.clear();
        } else {
            cur.push(c);
        }
        prev = c;
    }
    out.push(cur.trim().replace("\\|", "|"));
    out
}

static SECTION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?im)^#+\s*Actions\s*$").unwrap());
static HEADING: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^#+\s").unwrap());

/// Lignes du tableau de la section « Actions » (en-tête et séparateur ignorés).
pub fn parse_actions(markdown: &str) -> Vec<Action> {
    let Some(m) = SECTION.find(markdown) else { return vec![] };
    let rest = &markdown[m.end()..];
    let body = match HEADING.find(rest) {
        Some(h) => &rest[..h.start()],
        None => rest,
    };
    let mut out = vec![];
    for line in body.lines() {
        if !line.trim().starts_with('|') {
            continue;
        }
        let c = cells(line);
        if c.len() < 2 || c.iter().all(|x| x.chars().all(|ch| "-: ".contains(ch))) {
            continue;
        }
        let get = |i: usize| c.get(i).cloned().unwrap_or_default();
        let (who, what, when) = (get(0), get(1), get(2));
        if fold(&who) == "qui" && fold(&what) == "quoi" {
            continue; // ligne d'en-tête
        }
        let what_folded = fold(&what);
        if what.trim_matches('?').trim().is_empty() || matches!(what_folded.trim(), "aucune" | "aucun") {
            continue;
        }
        let who = who.trim();
        let when = when.trim();
        out.push(Action {
            who: if who.is_empty() { "?".into() } else { who.into() },
            what: what.trim().into(),
            when: if when.is_empty() { "?".into() } else { when.into() },
            due: None,
        });
    }
    out
}

/// Même date l'an prochain ; un 29 février devient le 28 si l'année n'est pas bissextile.
fn next_year(d: Date) -> Date {
    Date::new(d.year() + 1, d.month(), d.day()).unwrap_or_else(|_| Date::new(d.year() + 1, d.month(), 28).unwrap())
}

fn monday_index(d: Date) -> i64 {
    i64::from(d.weekday().to_monday_zero_offset())
}

static NUMERIC: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b(\d{1,2})[/.](\d{1,2})(?:[/.](\d{4}|\d{2}))?\b").unwrap());
static WRITTEN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!(r"\b(\d{{1,2}})(?:er)?\s+({})\b", MONTHS.join("|"))).unwrap());
static WEEKDAY_RES: LazyLock<Vec<Regex>> =
    LazyLock::new(|| WEEKDAYS.iter().map(|n| Regex::new(&format!(r"\b{n}\b")).unwrap()).collect());

/// Échéance en clair → date, à partir du jour de la réunion ; None si illisible.
pub fn due_date(text: &str, meeting: Date) -> Option<Date> {
    let t = fold(text);
    if t.trim_matches(['?', ' ']).is_empty() || matches!(t.trim(), "?" | "non precise" | "inconnu") {
        return None;
    }
    let plus = |days: i64| meeting.checked_add(days.days()).ok();
    if t.contains("apres-demain") || t.contains("apres demain") {
        return plus(2);
    }
    if t.contains("demain") {
        return plus(1);
    }
    if t.contains("aujourd") || t.contains("ce soir") || t.contains("fin de journee") {
        return Some(meeting);
    }
    if let Some(m) = NUMERIC.captures(&t) {
        let day: i8 = m[1].parse().ok()?;
        let month: i8 = m[2].parse().ok()?;
        let year = m.get(3).map(|y| y.as_str());
        let y: i16 = match year {
            Some(y) if y.len() == 2 => 2000 + y.parse::<i16>().ok()?,
            Some(y) => y.parse().ok()?,
            None => meeting.year(),
        };
        let d = Date::new(y, month, day).ok()?;
        return Some(if year.is_some() || d >= meeting { d } else { next_year(d) });
    }
    if let Some(m) = WRITTEN.captures(&t) {
        let month = MONTHS.iter().position(|x| *x == &m[2])? as i8 + 1;
        let d = Date::new(meeting.year(), month, m[1].parse().ok()?).ok()?;
        return Some(if d >= meeting { d } else { next_year(d) });
    }
    if t.contains("fin du mois") || t.contains("fin de mois") {
        return Some(meeting.last_of_month());
    }
    let wd = monday_index(meeting);
    for (i, re) in WEEKDAY_RES.iter().enumerate() {
        if re.is_match(&t) {
            if t.contains("semaine prochaine") {
                // « mardi de la semaine prochaine »
                return plus(7 - wd + i as i64);
            }
            let ahead = (i as i64 - wd).rem_euclid(7);
            return plus(if ahead == 0 { 7 } else { ahead }); // le prochain, jamais le jour même
        }
    }
    if t.contains("fin de semaine") || t.contains("cette semaine") {
        return plus((4 - wd).rem_euclid(7));
    }
    if t.contains("semaine prochaine") {
        return plus(7 - wd); // lundi suivant
    }
    None
}

pub fn with_dates(mut actions: Vec<Action>, meeting: Date) -> Vec<Action> {
    for a in &mut actions {
        a.due = due_date(&a.when, meeting);
    }
    actions
}

pub fn checklist(title: &str, actions: &[Action]) -> String {
    let mut lines = vec![format!("# Actions : {title}"), String::new()];
    for a in actions {
        let due = match (a.due, a.when.as_str()) {
            (Some(d), _) => format!(" · {}", d.strftime("%d/%m/%Y")),
            (None, "?") => String::new(),
            (None, w) => format!(" · {w}"),
        };
        lines.push(format!("- [ ] **{}** : {}{due}", a.who, a.what));
    }
    lines.join("\n") + "\n"
}

fn ics_text(s: &str) -> String {
    s.replace('\\', "\\\\").replace(';', "\\;").replace(',', "\\,").replace('\n', "\\n")
}

/// Lignes de 75 octets au plus (RFC 5545), suite précédée d'une espace, sans couper un caractère.
fn fold_line(line: &str) -> String {
    let (mut parts, mut current) = (Vec::<String>::new(), String::new());
    for ch in line.chars() {
        let limit = if parts.is_empty() { 75 } else { 74 };
        if current.len() + ch.len_utf8() > limit {
            parts.push(std::mem::take(&mut current));
        }
        current.push(ch);
    }
    parts.push(current);
    parts.join("\r\n ")
}

/// Un rappel sur la journée de chaque échéance connue (importable dans tout agenda).
pub fn ics(title: &str, actions: &[Action]) -> String {
    let stamp = Timestamp::now().strftime("%Y%m%dT%H%M%SZ").to_string();
    let mut out: Vec<String> =
        ["BEGIN:VCALENDAR", "VERSION:2.0", "PRODID:-//meeting-companion//actions//FR", "CALSCALE:GREGORIAN"]
            .map(String::from)
            .to_vec();
    for a in actions {
        let Some(due) = a.due else { continue };
        // UID stable : réimporter le fichier met l'événement à jour au lieu de le dupliquer.
        let name = format!("meeting-companion:{title}:{}:{}:{}", a.who, a.what, due);
        let uid = uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_URL, name.as_bytes());
        let end = due.checked_add(1.day()).unwrap_or(due);
        out.extend([
            "BEGIN:VEVENT".into(),
            format!("UID:{uid}@meeting-companion"),
            format!("DTSTAMP:{stamp}"),
            format!("DTSTART;VALUE=DATE:{}", due.strftime("%Y%m%d")),
            format!("DTEND;VALUE=DATE:{}", end.strftime("%Y%m%d")),
            format!("SUMMARY:{}", ics_text(&format!("À faire ({}) : {}", a.who, a.what))),
            format!("DESCRIPTION:{}", ics_text(&format!("Réunion {title}. Échéance notée : {}", a.when))),
            "BEGIN:VALARM".into(),
            "ACTION:DISPLAY".into(),
            "TRIGGER:-PT15H".into(),
            format!("DESCRIPTION:{}", ics_text(&a.what)),
            "END:VALARM".into(),
            "END:VEVENT".into(),
        ]);
    }
    out.push("END:VCALENDAR".into());
    out.iter().map(|l| fold_line(l)).collect::<Vec<_>>().join("\r\n") + "\r\n" // la norme impose CRLF
}

/// Jour de la réunion, lu dans son nom (« 2026-11-03_10h00 »).
pub fn meeting_date(name: &str) -> Option<Date> {
    let b = name.as_bytes();
    if b.len() < 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let num = |r: std::ops::Range<usize>| name.get(r)?.parse::<i16>().ok();
    Date::new(num(0..4)?, num(5..7)? as i8, num(8..10)? as i8).ok()
}

pub fn today() -> Date {
    jiff::Zoned::now().date()
}

/// Lundi de la semaine d'un jour.
pub fn monday_of(day: Date) -> Date {
    day.checked_sub(monday_index(day).days()).unwrap_or(day)
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::civil::date;

    const RECAP: &str = "## Résumé\nx\n## Actions\n| Qui | Quoi | Quand |\n|---|---|---|\n\
        | Alex | Envoyer le devis \\| v2 | demain |\n| | Relire | ? |\n| Sam | Aucune | |\n\
        ## Points importants à retenir\n| a | b | c |\n";

    #[test]
    fn reads_the_actions_table_only() {
        let acts = parse_actions(RECAP);
        assert_eq!(acts.len(), 2);
        assert_eq!(
            (acts[0].who.as_str(), acts[0].what.as_str(), acts[0].when.as_str()),
            ("Alex", "Envoyer le devis | v2", "demain")
        );
        assert_eq!((acts[1].who.as_str(), acts[1].when.as_str()), ("?", "?"));
        assert!(parse_actions("## Résumé\nrien").is_empty());
    }

    #[test]
    fn french_due_dates() {
        let m = date(2026, 11, 4); // un mercredi
        let cases = [
            ("demain", Some(date(2026, 11, 5))),
            ("après-demain", Some(date(2026, 11, 6))),
            ("aujourd'hui", Some(m)),
            ("05/11", Some(date(2026, 11, 5))),
            ("01/02", Some(date(2027, 2, 1))),
            ("3/1/27", Some(date(2027, 1, 3))),
            ("le 1er décembre", Some(date(2026, 12, 1))),
            ("fin du mois", Some(date(2026, 11, 30))),
            ("mardi", Some(date(2026, 11, 10))),
            ("mercredi", Some(date(2026, 11, 11))),
            ("mardi semaine prochaine", Some(date(2026, 11, 10))),
            ("fin de semaine", Some(date(2026, 11, 6))),
            ("semaine prochaine", Some(date(2026, 11, 9))),
            ("?", None),
            ("un jour", None),
            ("31/02", None),
        ];
        for (text, want) in cases {
            assert_eq!(due_date(text, m), want, "{text}");
        }
    }

    #[test]
    fn checklist_and_calendar() {
        let acts = with_dates(parse_actions(RECAP), date(2026, 11, 4));
        let list = checklist("2026-11-04_10h00", &acts);
        assert!(list.contains("- [ ] **Alex** : Envoyer le devis | v2 · 05/11/2026"));
        assert!(list.contains("- [ ] **?** : Relire\n"));
        let cal = ics("2026-11-04_10h00", &acts);
        assert_eq!(cal.matches("BEGIN:VEVENT").count(), 1);
        assert!(cal.contains("DTSTART;VALUE=DATE:20261105\r\n") && cal.ends_with("END:VCALENDAR\r\n"));
        assert!(cal.lines().all(|l| l.trim_end_matches('\r').len() <= 75));
        // UID stable : réimporter ne crée pas de doublon
        // (uuid5(NAMESPACE_URL, "meeting-companion:…:2026-11-05"))
        assert!(cal.contains("UID:ffddd7eb-b3d2-5ee6-aa6f-c2e6977fe1c3@meeting-companion"));
        assert_eq!(meeting_date("2026-11-04_10h00"), Some(date(2026, 11, 4)));
        assert_eq!(meeting_date("rapports"), None);
    }
}
