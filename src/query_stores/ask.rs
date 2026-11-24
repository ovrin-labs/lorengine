//! `lorengine ask`: a targeted question answered from the stores, each line ending with its source.
//! Free words are read for dates, project names, which store and which kind; flags override them.
use super::{
    collections,
    db::{self, Db, Passage, StoreWords},
    text::{self, Names},
    SpokenSide, StoreKind,
};
use crate::subject::{self, setting, Subject};
use crate::{Error, Result};
use serde::Serialize;
use std::path::Path;
use time::{Date, Duration, Month, Weekday};

/// Kinds that hold his own words (voice passages and ledger entries, decision entries).
pub const HIS_WORDS: &[&str] = &["passage", "ledger", "decision"];

#[derive(Debug, Clone, Default)]
pub struct AskRequest {
    pub question: String,
    pub stores: Vec<StoreKind>,
    pub project: Option<String>,
    pub from: Option<String>,
    pub to: Option<String>,
    pub kind: Option<String>,
    pub limit: usize,
    /// The day questions such as "this week" are read against (default: today).
    pub today: Option<Date>,
}

/// How the question was read; printed first so the reader sees what was asked of the stores.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Interpretation {
    pub stores: Vec<StoreKind>,
    pub projects: Vec<String>,
    pub dates: Vec<String>,
    pub from: Option<String>,
    pub to: Option<String>,
    pub kinds: Vec<String>,
    pub terms: Vec<String>,
    /// The question asks for a time series (dates named, a month, a timeline): the relevant
    /// passages are listed in date order instead of by relevance.
    pub series: bool,
    /// The steps recall took on its own because the first reading found little, in order.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub widened: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Hit {
    pub store: StoreKind,
    #[serde(flatten)]
    pub passage: Passage,
    /// Word-match rank (lower is better) when the question had search words.
    pub rank: Option<f64>,
    /// Share of the question's subject the passage covers (0 to 1), when it had subject words.
    pub relevance: Option<f32>,
    pub excerpt: String,
    /// Who wrote the source: him, an assistant, a tool, or unrecorded.
    pub written_by: &'static str,
    /// The question's words the passage holds: why it matched.
    pub matched: Vec<String>,
    /// Places the subject is used as the question uses it; ranks after the share.
    #[serde(skip)]
    uses: usize,
    /// The passage belongs to the subject (see `Subject::relevant`).
    #[serde(skip)]
    on_subject: bool,
    /// The passage holds one of the subject's specific words (see `SPECIFIC`).
    #[serde(skip)]
    specific: bool,
    /// Which reading of the question found it (0 the first; then each widening).
    #[serde(skip)]
    pass: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct Answer {
    pub asked: String,
    pub interpretation: Interpretation,
    pub hits: Vec<Hit>,
    pub total: usize,
    pub notes: Vec<String>,
    pub milliseconds: u128,
}

const CAMPAIGN_WORDS: &[&str] = &["campaign", "campaigns", "ran", "run", "runs"];
const SAID_WORDS: &[&str] = &[
    "say",
    "said",
    "says",
    "saying",
    "spoke",
    "speak",
    "voice",
    "note",
    "notes",
    "told",
    "tell",
    "mention",
    "mentioned",
    "mentions",
    "stated",
    "talked",
    "talk",
];
const DECISION_WORDS: &[&str] = &["decision", "decisions", "rule", "rules", "ledger", "memory"];
const SESSION_WORDS: &[&str] = &["sessions", "chats", "chat"];
const NAMESPACE_WORDS: &[&str] = &["namespace"];
const KIND_WORDS: &[(&str, &str)] = &[
    ("verdict", "campaign"),
    ("verdicts", "campaign"),
    ("fault", "fault"),
    ("faults", "fault"),
    ("deferred", "deferred"),
    ("task", "task"),
    ("tasks", "task"),
    ("report", "task"),
    ("reports", "task"),
    ("result", "result"),
    ("results", "result"),
    ("outcome", "outcome"),
    ("outcomes", "outcome"),
];
const QUESTION_WORDS: &[&str] = &[
    "week",
    "month",
    "today",
    "yesterday",
    "last",
    "since",
    "between",
    "until",
    "till",
    "dates",
    "date",
    "day",
    "days",
    "ever",
    "his",
    "he",
    "him",
    "operator",
    "ian",
    "lines",
    "line",
    "timeline",
    "timelines",
    "chronology",
    "chronological",
    "chronologically",
];

/// Words that ask for a time series: list by date, not by relevance (today's list).
const SERIES_WORDS: &[&str] = &[
    "timeline",
    "timelines",
    "chronology",
    "chronological",
    "chronologically",
    "dates",
];
const SERIES_PHRASES: &[&str] = &[
    "over time",
    "by date",
    "date order",
    "in order of",
    "day by day",
];

/// Candidates read per store before ranking by relevance (today's setting).
const POOL: usize = 400;
/// A hit covering this share of its subject, with one of its specific words, is strong (today's setting).
const STRONG: f32 = 0.75;
/// A concept this specific (inverse document frequency in its store) is a specific word of the
/// question; a hit holding only commoner ones matches by common words (today's setting).
const SPECIFIC: f32 = 5.0;
/// Fewer strong sources than this, or fewer matches than twice the list asked for, and recall
/// widens the question (today's setting).
const THIN: usize = 5;
/// Fewer strong sources than this after widening, and the answer says it found little (today's setting).
const FEW: usize = 3;
/// Candidates read per collection by a widening reading (today's setting).
const WIDEN_POOL: usize = 40;
/// Days added on each side of the question's dates by the looser window (today's setting).
const LOOSE_DAYS: i64 = 7;
/// Most other names of the subject tried, and strong hits they are read from (today's settings).
const ALIASES: usize = 2;
const ALIAS_SOURCES: usize = 12;
/// No widening reading starts after this many milliseconds; the namespace reading taken ahead
/// is not one (today's setting).
const WIDEN_MS: f32 = 120.0;
/// Hits listed when even the best covers only a small share of the question (today's setting).
const WEAK_SHOWN: usize = 2;

fn add_days(date: Date, days: i64) -> Date {
    date.checked_add(Duration::days(days)).unwrap_or(date)
}

fn month_range(month: Month, today: Date) -> (Date, Date) {
    let mut year = today.year();
    if u8::from(month) > u8::from(today.month()) {
        year -= 1;
    }
    let first = Date::from_calendar_date(year, month, 1).unwrap_or(today);
    let next = if month == Month::December {
        Date::from_calendar_date(year + 1, Month::January, 1)
    } else {
        Date::from_calendar_date(year, month.next(), 1)
    }
    .unwrap_or(today);
    (first, add_days(next, -1))
}

const WEEKDAYS: &[(&str, Weekday)] = &[
    ("monday", Weekday::Monday),
    ("tuesday", Weekday::Tuesday),
    ("wednesday", Weekday::Wednesday),
    ("thursday", Weekday::Thursday),
    ("friday", Weekday::Friday),
    ("saturday", Weekday::Saturday),
    ("sunday", Weekday::Sunday),
];
const NUMBER_WORDS: &[&str] = &[
    "zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten",
];

fn count_word(word: &str) -> Option<i64> {
    match word {
        "a" | "an" => Some(1),
        _ => word.parse::<i64>().ok().or_else(|| {
            NUMBER_WORDS
                .iter()
                .position(|n| *n == word)
                .map(|n| n as i64)
        }),
    }
    .filter(|n| (0..=366).contains(n))
}

/// A day the question names relative to the day it is asked ("yesterday", "on Monday", "two days
/// ago", "last night", "this morning"), with the words it was read from.
fn relative_day(words: &[String], today: Date) -> Option<(Date, Vec<String>)> {
    let used = |list: &[&str]| list.iter().map(|w| (*w).to_owned()).collect::<Vec<_>>();
    let at = |w: &str| words.iter().position(|x| x == w);
    let after = |i: usize, w: &str| words.get(i + 1).is_some_and(|x| x == w);
    if let Some(i) = at("before") {
        if after(i, "yesterday") && i > 0 && words[i - 1] == "day" {
            return Some((add_days(today, -2), used(&["day", "before", "yesterday"])));
        }
    }
    for (i, word) in words.iter().enumerate() {
        if word == "ago" && i >= 2 {
            let unit = words[i - 1].as_str();
            let days = match unit {
                "day" | "days" => 1,
                "week" | "weeks" => 7,
                _ => continue,
            };
            if let Some(n) = count_word(&words[i - 2]) {
                let mut list = vec![words[i - 2].clone(), unit.to_owned(), "ago".to_owned()];
                list.dedup();
                return Some((add_days(today, -n * days), list));
            }
        }
    }
    if at("today").is_some() {
        return Some((today, used(&["today"])));
    }
    if at("tonight").is_some() {
        return Some((today, used(&["tonight"])));
    }
    if let Some(i) = at("this") {
        if let Some(part) = words
            .get(i + 1)
            .filter(|p| matches!(p.as_str(), "morning" | "afternoon" | "evening"))
        {
            return Some((today, vec![part.clone()]));
        }
    }
    if at("yesterday").is_some() {
        return Some((add_days(today, -1), used(&["yesterday"])));
    }
    if let Some(i) = at("last") {
        if after(i, "night") {
            return Some((add_days(today, -1), used(&["night"])));
        }
    }
    for (i, word) in words.iter().enumerate() {
        let Some((_, weekday)) = WEEKDAYS.iter().find(|(name, _)| *name == word.as_str()) else {
            continue;
        };
        // "last Monday" is the latest Monday before today; "Monday" or "on Monday" may be today.
        let last = i > 0 && words[i - 1] == "last";
        let mut back = (today.weekday().number_days_from_monday() as i64
            - weekday.number_days_from_monday() as i64)
            .rem_euclid(7);
        if last && back == 0 {
            back = 7;
        }
        return Some((add_days(today, -back), vec![word.clone()]));
    }
    None
}

/// Month names that are also ordinary words: "may" a modal verb, "march" a verb, "august" an
/// adjective (today's list).
const PLAIN_WORD_MONTHS: &[&str] = &["may", "march", "august"];
/// Words that make such a month name beside them a date: "in May", "since March" (today's list).
const MONTH_CONTEXT: &[&str] = &[
    "in", "on", "since", "of", "during", "until", "till", "from", "early", "late", "mid", "last",
    "next",
];

/// The month the word at `i` names, if it names one: a month name written out, or one that is
/// also an ordinary word only beside a day or year number or a date word ("before a build may
/// start" names no month).
fn month_at(words: &[String], i: usize) -> Option<Month> {
    let word = words[i].as_str();
    if word.len() <= 3 && word != "may" {
        return None;
    }
    let month = text::month_word(word)?;
    if !PLAIN_WORD_MONTHS.contains(&word) {
        return Some(month);
    }
    let number = |w: &String| w.chars().all(|c| c.is_ascii_digit());
    let before = i
        .checked_sub(1)
        .and_then(|j| words.get(j))
        .is_some_and(|w| number(w) || MONTH_CONTEXT.contains(&w.as_str()));
    let after = words.get(i + 1).is_some_and(number);
    (before || after).then_some(month)
}

/// Whether the question writes `word` with a capital first letter.
fn capitalised(question: &str, word: &str) -> bool {
    question
        .split(|c: char| !c.is_alphanumeric() && c != '-' && c != '_')
        .any(|raw| raw.to_lowercase() == word && raw.chars().next().is_some_and(char::is_uppercase))
}

/// Reads the question's dates, names, store and kind words; the rest are search terms.
pub fn interpret(
    question: &str,
    names: &Names,
    projects: &[String],
    today: Date,
) -> Interpretation {
    let mut out = Interpretation::default();
    let lower = question.to_lowercase();
    // Dates written as YYYY-MM-DD, or a day and a month word.
    let mut dates: Vec<Date> = Vec::new();
    let mut rest = String::new();
    let raw: Vec<&str> = question.split_whitespace().collect();
    let mut i = 0;
    while i < raw.len() {
        let word = raw[i].trim_matches(|c: char| !c.is_alphanumeric() && c != '-');
        if let Some(date) = word.get(0..10).and_then(text::parse_iso) {
            dates.push(date);
            i += 1;
            continue;
        }
        if let (Ok(day), Some(month)) = (
            word.parse::<u8>(),
            raw.get(i + 1)
                .and_then(|w| text::month_word(w.trim_matches(|c: char| !c.is_alphabetic()))),
        ) {
            let explicit_year = raw
                .get(i + 2)
                .and_then(|w| {
                    w.trim_matches(|c: char| !c.is_ascii_digit())
                        .parse::<i32>()
                        .ok()
                })
                .filter(|y| (2000..2100).contains(y));
            let year = explicit_year.unwrap_or(today.year());
            if let Ok(date) = Date::from_calendar_date(year, month, day) {
                dates.push(date);
                i += if explicit_year.is_some() { 3 } else { 2 };
                continue;
            }
        }
        rest.push_str(raw[i]);
        rest.push(' ');
        i += 1;
    }
    let words = text::words(&rest);
    let mut range: Option<(Date, Date)> = None;
    // Words a relative date was read from; they are no search words.
    let mut date_words: Vec<String> = Vec::new();
    if lower.contains("this week") {
        let back = today.weekday().number_days_from_monday() as i64;
        range = Some((add_days(today, -back), today));
    } else if lower.contains("last week") {
        let back = today.weekday().number_days_from_monday() as i64 + 7;
        range = Some((add_days(today, -back), add_days(today, -back + 6)));
    } else if lower.contains("this month") {
        range = Some(month_range(today.month(), today));
    } else if lower.contains("last month") {
        range = Some(month_range(today.month().previous(), today));
    } else if let Some((day, used)) = relative_day(&words, today) {
        dates.push(day);
        date_words = used;
    }
    let month_words: Vec<Month> = (0..words.len())
        .filter_map(|i| month_at(&words, i))
        .filter(|_| dates.is_empty())
        .collect();
    if let (None, Some(month)) = (range, month_words.first()) {
        let (first, _) = month_range(*month, today);
        let (_, last) = month_range(*month_words.last().unwrap_or(month), today);
        range = Some((first, last));
    }
    let named_dates = !dates.is_empty();
    if range.is_none() && !dates.is_empty() {
        let since = lower.contains("since") || lower.contains("after");
        let between =
            lower.contains("between") || (lower.contains("from") && lower.contains(" to "));
        if since && dates.len() == 1 {
            range = Some((dates[0], today));
            dates.clear();
        } else if between && dates.len() == 2 {
            range = Some((dates[0].min(dates[1]), dates[0].max(dates[1])));
            dates.clear();
        }
    }
    if let Some((from, to)) = range {
        out.from = Some(text::iso(from));
        out.to = Some(text::iso(to));
    }
    // A time series: dates or a month named, or words asking for one ("this week" is a window, not a series).
    out.series = named_dates
        || (!month_words.is_empty() && out.from.is_some())
        || words.iter().any(|w| SERIES_WORDS.contains(&w.as_str()))
        || SERIES_PHRASES.iter().any(|p| lower.contains(p));
    out.dates = dates.into_iter().map(text::iso).collect();
    out.dates.dedup();

    // Projects: names from the names list, and project folders of the runs.
    out.projects = names.detect(&rest);
    // A project folder's name is also an ordinary word ("decide"): it names a project only when
    // the question writes it with a capital.
    for word in &words {
        if projects.iter().any(|p| p == word)
            && !out.projects.contains(word)
            && capitalised(question, word)
        {
            out.projects.push(word.clone());
        }
    }
    let name_words: Vec<String> = out
        .projects
        .iter()
        .flat_map(|p| text::words(p))
        .chain(
            words
                .iter()
                .filter(|w| names.key_of(w).is_some_and(|k| out.projects.contains(&k)))
                .cloned(),
        )
        .collect();

    // Store and kind words.
    let has = |set: &[&str]| words.iter().any(|w| set.contains(&w.as_str()));
    if has(CAMPAIGN_WORDS) {
        out.stores.push(StoreKind::Campaigns);
    }
    if has(SAID_WORDS) {
        out.stores.extend([StoreKind::Voice, StoreKind::Decisions]);
        out.kinds.extend(HIS_WORDS.iter().map(|k| k.to_string()));
    }
    if has(DECISION_WORDS) && !out.stores.contains(&StoreKind::Decisions) {
        out.stores.push(StoreKind::Decisions);
    }
    if has(SESSION_WORDS) {
        out.stores.push(StoreKind::Sessions);
    }
    if has(NAMESPACE_WORDS) {
        out.stores.push(StoreKind::Namespace);
    }
    let mut kind_hits = Vec::new();
    for (word, kind) in KIND_WORDS {
        if words.iter().any(|w| w == word) && !kind_hits.contains(&kind.to_string()) {
            kind_hits.push(kind.to_string());
        }
    }
    let kinds_applied =
        !kind_hits.is_empty() && out.stores.iter().all(|s| *s == StoreKind::Campaigns);
    if kinds_applied {
        if out.stores.is_empty() {
            out.stores.push(StoreKind::Campaigns);
        }
        out.kinds = kind_hits;
    }
    let month_names: Vec<String> = (0..words.len())
        .filter(|i| month_at(&words, *i).is_some())
        .map(|i| words[i].clone())
        .collect();
    out.terms = words
        .iter()
        .filter(|w| !text::is_stopword(w))
        .filter(|w| !CAMPAIGN_WORDS.contains(&w.as_str()) && !SAID_WORDS.contains(&w.as_str()))
        .filter(|w| !SESSION_WORDS.contains(&w.as_str()) && !NAMESPACE_WORDS.contains(&w.as_str()))
        .filter(|w| {
            !DECISION_WORDS.contains(&w.as_str()) || !out.stores.contains(&StoreKind::Decisions)
        })
        .filter(|w| !(kinds_applied && KIND_WORDS.iter().any(|(k, _)| k == w)))
        .filter(|w| !QUESTION_WORDS.contains(&w.as_str()))
        .filter(|w| !name_words.contains(w) && !month_names.contains(w))
        .filter(|w| !date_words.contains(w))
        .filter(|w| !w.chars().all(|c| c.is_ascii_digit()))
        .filter(|w| !subject::is_tone(w))
        .cloned()
        .collect();
    out.terms.dedup();
    // Filler words never name the subject (as for the hook), unless nothing else is left.
    if out.terms.iter().any(|w| !subject::is_filler(w)) {
        out.terms.retain(|w| !subject::is_filler(w));
    }
    if out.stores == [StoreKind::Campaigns] && out.kinds.is_empty() && out.terms.is_empty() {
        out.kinds.push("campaign".into());
    }
    out
}

/// Answers a question from the stores in `stores_dir` and the indexes installed beside them.
pub fn ask(
    stores_dir: &Path,
    names: &Names,
    request: &AskRequest,
    spoken: &SpokenSide,
) -> Result<Answer> {
    ask_in(
        stores_dir,
        &collections::Indexes::for_side(stores_dir, spoken),
        names,
        request,
        spoken,
    )
}

/// `ask` with the index collections read from `indexes`.
pub fn ask_in(
    stores_dir: &Path,
    indexes: &collections::Indexes,
    names: &Names,
    request: &AskRequest,
    spoken: &SpokenSide,
) -> Result<Answer> {
    let started = std::time::Instant::now();
    let today = request.today.unwrap_or_else(text::today);
    let projects = project_folders(stores_dir);
    let mut reading = interpret(&request.question, names, &projects, today);
    // Only the caller narrows (`--store`, `--kind`): stores the question's free words picked
    // still widen.
    let defaulted = request.stores.is_empty() && request.kind.is_none();
    if !request.stores.is_empty() {
        reading.stores = request.stores.clone();
    }
    if reading.stores.is_empty() {
        reading.stores = StoreKind::STORES.to_vec();
    }
    reading.stores.sort();
    reading.stores.dedup();
    if let Some(project) = &request.project {
        reading.projects = vec![text::project_key(project)];
    }
    if request.from.is_some() || request.to.is_some() {
        reading.dates.clear();
        reading.from = request.from.clone().or(reading.from);
        reading.to = request.to.clone().or(reading.to);
    }
    for bound in [&reading.from, &reading.to].into_iter().flatten() {
        if text::parse_iso(bound).is_none() {
            return Err(Error::InvalidInput(format!(
                "dates are YYYY-MM-DD, not {bound:?}"
            )));
        }
    }
    if let Some(kind) = &request.kind {
        reading.kinds = kind
            .split(',')
            .map(|k| match k.trim() {
                "verdict" | "verdicts" => "campaign".to_owned(),
                other => other.to_owned(),
            })
            .collect();
    }
    if request.kind.is_none() {
        keep_named_stores(&mut reading, spoken);
    }
    let limit = if request.limit == 0 {
        20
    } else {
        request.limit
    };
    let mut notes = Vec::new();
    let stores = reading.stores.clone();
    let widen = !reading.terms.is_empty() && request.kind.is_none();
    // The namespace reading the widening would take, and the code pass, run beside the first
    // reading instead of after it: three read-only connections at once, so the answer waits for
    // the slowest, not for their sum. The namespace reading is used only if the first is thin.
    let (spelled, _) = joined_forms(&request.question, &reading.terms);
    let namespace_ahead =
        widen && defaulted && !stores.contains(&StoreKind::Namespace) && indexes.working.is_some();
    let mut namespace_reading = reading.clone();
    namespace_reading.terms = spelled;
    // The question's kind words name kinds of the other stores; the namespace is read whole.
    namespace_reading.kinds.clear();
    // Code and scripts, found by what the question would name in them and by its meaning: a
    // reading of its own whose passages take turns with the others, unless the caller put the
    // question to other collections or kinds only.
    let code_asked = (request.stores.is_empty() || request.stores.contains(&StoreKind::Namespace))
        && request
            .kind
            .as_deref()
            .is_none_or(|k| k.split(',').any(|k| k.trim() == "code"));
    let words = code_words(&request.question);
    let mut code_reading = reading.clone();
    code_reading.kinds.clear();
    let pool = (setting("ASK_WIDEN_POOL", WIDEN_POOL as f32) as usize).max(limit);
    let (first, ahead, code_found) = std::thread::scope(|scope| -> Result<_> {
        let ahead = namespace_ahead.then(|| {
            scope.spawn(|| {
                let mut notes = Vec::new();
                gather(
                    stores_dir,
                    indexes,
                    &request.question,
                    &namespace_reading,
                    &[StoreKind::Namespace],
                    spoken,
                    (pool, limit),
                    &mut notes,
                )
                .map(|pass| (pass, notes))
            })
        });
        let code = (code_asked && !words.is_empty()).then(|| {
            scope.spawn(|| collections::code(indexes, &code_reading, &words, limit, spoken))
        });
        let first = gather(
            stores_dir,
            indexes,
            &request.question,
            &reading,
            &stores,
            spoken,
            (POOL.max(limit), limit),
            &mut notes,
        );
        let ahead = ahead.map(join).transpose()?;
        let code = code.map(join).transpose()?.flatten();
        Ok((first?, ahead, code))
    })?;
    let mut passes = Vec::new();
    push_pass(&mut passes, first);
    let mut code_hits = Vec::new();
    let mut code_subject = None;
    if let Some(mut found) = code_found {
        for hit in &mut found.hits {
            let text = hit.passage.text.clone();
            weigh(hit, &found.subject, &[], &text, false);
        }
        code_hits = found.hits;
        code_subject = Some(found.subject);
    }
    // The words every pass searched with: the question's own, then each widening's.
    let mut searched = reading.terms.clone();
    let mut stand_ins: Vec<StandIn> = Vec::new();
    if widen {
        let widening = Widening {
            stores_dir,
            indexes,
            request,
            spoken,
            limit,
            open_stores: defaulted,
        };
        stand_ins = widening.run(
            &mut reading,
            (&mut passes, ahead, &code_hits),
            &mut searched,
            &mut notes,
        )?;
    }
    let code_pass = passes.len();
    if let Some(subject) = code_subject {
        for hit in &mut code_hits {
            hit.pass = code_pass;
        }
        passes.push(Pass {
            hits: Vec::new(),
            subjects: vec![(StoreKind::Namespace, subject)],
            total: 0,
        });
    }
    let mut little = strong_sources(
        passes
            .iter()
            .flat_map(|p| p.hits.iter())
            .chain(code_hits.iter()),
    ) < FEW.min(limit);
    let subjects: Vec<(usize, StoreKind, Subject)> = passes
        .iter_mut()
        .enumerate()
        .flat_map(|(n, p)| {
            std::mem::take(&mut p.subjects)
                .into_iter()
                .map(move |(s, subject)| (n, s, subject))
        })
        .collect();
    let (mut hits, mut total) = merge(passes);
    // A file both the code pass and another reading found keeps the code pass's place.
    let before = hits.len();
    hits.retain(|h| {
        !code_hits
            .iter()
            .any(|c| h.passage.path == c.passage.path && h.passage.line == c.passage.line)
    });
    let doubles = before - hits.len();
    total = (total + code_hits.len())
        .saturating_sub(doubles)
        .max(hits.len() + code_hits.len());
    let code_first = words.iter().any(|w| CODE_WORDS.contains(&w.as_str()));
    let mut hits = interleave(hits, code_hits, limit, code_first);
    // The strength of the match against the whole question: when even the best hit of the list
    // holds only a small share of the question's words weighed by rarity (a common word among
    // rarer ones nothing matched), the answer found little and lists only a few.
    let question = question_subject(
        &reading.terms,
        &subjects.iter().map(|(_, _, s)| s).collect::<Vec<_>>(),
        &stand_ins,
    );
    let best = hits
        .iter()
        .take(limit)
        .map(|h| question.coverage(&about(h)).share)
        .fold(0.0, f32::max);
    let weak = !question.concepts.is_empty()
        && !hits.is_empty()
        && best < setting("ASK_WEAK", subject::SHARE_FLOOR);
    little |= weak;
    hits.truncate(if weak { WEAK_SHOWN.min(limit) } else { limit });
    // A question about code says so when no listed script or source file holds most of its
    // words weighed by rarity, whatever the other stores gave.
    let code_listed: Vec<Hit> = hits
        .iter()
        .filter(|h| h.pass == code_pass || h.passage.kind == "code")
        .cloned()
        .collect();
    // Words that only ask for code ("which function") are no part of what the code must hold.
    let mut code_question = question.clone();
    code_question.concepts.retain(|c| {
        !CODE_WORDS.contains(&c.label.as_str()) && !CODE_ASKING.contains(&c.label.as_str())
    });
    let code_little = code_asked
        && !code_question.concepts.is_empty()
        && about_code(&request.question)
        && !code_listed
            .iter()
            .any(|h| code_question.coverage(&about(h)).share > setting("ASK_CODE_MOST", CODE_MOST));
    for hit in &mut hits {
        let subject = subjects
            .iter()
            .find(|(n, s, _)| *n == hit.pass && *s == hit.store)
            .map(|(_, _, s)| s);
        hit.excerpt = excerpt(&hit.passage.text, subject, hit.excerpt.as_str());
        let lower = hit.passage.text.to_lowercase();
        hit.matched = searched
            .iter()
            .filter(|t| lower.contains(t.as_str()))
            .cloned()
            .collect();
    }
    if reading.series && !reading.terms.is_empty() {
        by_date(&mut hits);
    }
    if total > hits.len() && !weak {
        notes.push(format!(
            "{} of {} matching passages shown; raise -n for more",
            hits.len(),
            total
        ));
    }
    if code_little {
        let missing = unmatched(&code_question, &code_listed);
        let n = code_listed.len();
        let mut note = format!(
            "found little for code: no script or source file listed holds most of the question's words ({n} code passage{} among {} listed)",
            if n == 1 { "" } else { "s" },
            hits.len()
        );
        if !code_listed.is_empty() && !missing.is_empty() {
            note.push_str(&format!("; no code listed holds: {}", missing.join(", ")));
        }
        notes.push(note);
    }
    if little && !reading.terms.is_empty() {
        let missing = unmatched(&question, &hits);
        notes.push(found_little(
            &hits,
            (weak, best, &missing),
            &reading,
            spoken,
            indexes,
        ));
    }
    let mut seen = std::collections::BTreeSet::new();
    notes.retain(|n| seen.insert(n.clone()));
    Ok(Answer {
        asked: request.question.clone(),
        interpretation: reading,
        hits,
        total,
        notes,
        milliseconds: started.elapsed().as_millis(),
    })
}

/// What one reading of the question found: its hits ranked, the subject each collection weighed
/// them by, and how many passages matched in all.
struct Pass {
    hits: Vec<Hit>,
    subjects: Vec<(StoreKind, Subject)>,
    total: usize,
}

/// One reading of the question asked of `stores`. `sizes` is (candidates read per collection,
/// passages wanted).
#[allow(clippy::too_many_arguments)]
fn gather(
    stores_dir: &Path,
    indexes: &collections::Indexes,
    question: &str,
    reading: &Interpretation,
    stores: &[StoreKind],
    spoken: &SpokenSide,
    (pool, limit): (usize, usize),
    notes: &mut Vec<String>,
) -> Result<Pass> {
    let mut all: Vec<Hit> = Vec::new();
    let mut subjects: Vec<(StoreKind, Subject)> = Vec::new();
    let mut total = 0usize;
    for &store in stores {
        if store == StoreKind::Voice && !spoken.allowed {
            notes.push(format!("voice store withheld: {}", spoken.reason));
            continue;
        }
        if store.is_index() {
            let found = match store {
                StoreKind::Namespace => collections::namespace(indexes, reading, pool, spoken)?,
                _ => collections::sessions(indexes, reading, pool, spoken)?,
            };
            let Some(found) = found else {
                notes.push(format!(
                    "{} index not built yet: run `lorengine update`",
                    store.name()
                ));
                continue;
            };
            if let Some(at) = &found.as_of {
                notes.push(format!("{} index as of {at}", store.name()));
            }
            let subject = found.subject;
            let as_things = subject.named_as_things(question);
            let mut hits = found.hits;
            if !subject.concepts.is_empty() {
                for hit in &mut hits {
                    // A file's path (its project and name) is part of what it is about, as for the hook.
                    let about = if store == StoreKind::Namespace {
                        format!("{}\n{}", hit.passage.path, hit.passage.text)
                    } else {
                        hit.passage.text.clone()
                    };
                    weigh(hit, &subject, &as_things, &about, true);
                }
                // Better none than wrong: a passage off the question's subject is not offered.
                hits.retain(|h| h.on_subject);
            }
            total += hits.len();
            subjects.push((store, subject));
            all.extend(hits);
            continue;
        }
        let Some(db) = super::open_for(stores_dir, store, spoken)? else {
            notes.push(format!(
                "{} store not built yet: run `lorengine stores update`",
                store.name()
            ));
            continue;
        };
        if let Some(at) = db.meta("updated_at") {
            notes.push(format!("{} store as of {at}", store.name()));
        }
        // The question's subject weighed against this store's words, as the hook weighs a prompt.
        let subject = if reading.terms.is_empty() {
            Subject::default()
        } else {
            let words = StoreWords::open(&db);
            Subject::of(
                &reading.terms.join(" "),
                words.as_ref().map(|w| w as &dyn subject::Vocabulary),
            )
        };
        let as_things = subject.named_as_things(question);
        let pool = if reading.terms.is_empty() {
            limit
        } else {
            pool
        };
        let (mut found, count) = query(&db, store, reading, &subject, pool, spoken.allowed)?;
        if !subject.concepts.is_empty() {
            // The stores' passages are ordered by the subject, never dropped by it: his speech and
            // his decisions say a thing in other words than the question, and a word gate measured
            // on the eighteen-question check removed the right notes with the padding.
            for hit in &mut found {
                let text = hit.passage.text.clone();
                weigh(hit, &subject, &as_things, &text, false);
            }
        }
        total += count;
        subjects.push((store, subject));
        all.extend(found);
    }
    let mut hits = all;
    if reading.terms.is_empty() {
        by_date(&mut hits);
    } else {
        // Relevance to the subject first (how much of it a passage covers, then how often it uses
        // it as the question does), then the word rank; date only breaks what remains (newest first).
        hits.sort_by(|a, b| {
            let share = |h: &Hit| h.relevance.unwrap_or(0.0);
            share(b)
                .total_cmp(&share(a))
                .then(b.uses.cmp(&a.uses))
                .then(a.rank.unwrap_or(0.0).total_cmp(&b.rank.unwrap_or(0.0)))
                .then(
                    (b.passage.date.as_deref(), b.passage.time.as_deref())
                        .cmp(&(a.passage.date.as_deref(), a.passage.time.as_deref())),
                )
        });
    }
    let merged = collapse(&mut hits);
    Ok(Pass {
        hits,
        subjects,
        total: total.saturating_sub(merged),
    })
}

/// A reading run beside the first one, once it is done (its panic, if any, carried on).
fn join<T>(handle: std::thread::ScopedJoinHandle<'_, T>) -> T {
    handle
        .join()
        .unwrap_or_else(|e| std::panic::resume_unwind(e))
}

/// Adds a reading's pass, numbering its hits by their place.
fn push_pass(passes: &mut Vec<Pass>, mut pass: Pass) {
    let n = passes.len();
    for hit in &mut pass.hits {
        hit.pass = n;
    }
    passes.push(pass);
}

/// A hit that covers most of its reading's subject and holds one of its specific words.
fn strong(hit: &Hit) -> bool {
    hit.specific
        && hit
            .relevance
            .is_some_and(|r| r >= setting("ASK_STRONG", STRONG))
}

/// Distinct sources (a file, or one entry of a ledger) among the strong hits.
fn strong_sources<'a>(hits: impl Iterator<Item = &'a Hit>) -> usize {
    hits.filter(|h| strong(h))
        .map(|h| (h.passage.path.as_str(), h.passage.reference.as_str()))
        .collect::<std::collections::BTreeSet<_>>()
        .len()
}

/// The same passage found by two readings.
fn same(a: &Hit, b: &Hit) -> bool {
    a.store == b.store
        && a.passage.path == b.passage.path
        && a.passage.line == b.passage.line
        && a.passage.kind == b.passage.kind
        && a.passage.reference == b.passage.reference
}

/// One list from every reading: the strong hits of each reading take turns, each in its own
/// order (a widening's finds stand beside the first reading's instead of under them), then the
/// rest by relevance. Returns the list and how many passages matched in all.
fn merge(passes: Vec<Pass>) -> (Vec<Hit>, usize) {
    let mut total = 0usize;
    let mut strong_lists: Vec<std::collections::VecDeque<Hit>> = Vec::new();
    let mut rest: Vec<Hit> = Vec::new();
    for pass in passes {
        total += pass.total;
        let (s, r): (Vec<Hit>, Vec<Hit>) = pass.hits.into_iter().partition(strong);
        strong_lists.push(s.into());
        rest.extend(r);
    }
    let mut out: Vec<Hit> = Vec::new();
    let mut doubles = 0usize;
    let mut push = |hit: Hit, out: &mut Vec<Hit>| {
        if out.iter().any(|k| same(k, &hit)) {
            doubles += 1;
        } else {
            out.push(hit);
        }
    };
    while strong_lists.iter().any(|l| !l.is_empty()) {
        for list in &mut strong_lists {
            if let Some(hit) = list.pop_front() {
                push(hit, &mut out);
            }
        }
    }
    rest.sort_by(|a, b| {
        b.relevance
            .unwrap_or(0.0)
            .total_cmp(&a.relevance.unwrap_or(0.0))
            .then(b.uses.cmp(&a.uses))
    });
    for hit in rest {
        push(hit, &mut out);
    }
    (out, total.saturating_sub(doubles))
}

/// The closing note of an answer that found little: what it found, and what it could not search.
fn found_little(
    hits: &[Hit],
    (weak, best, missing): (bool, f32, &[String]),
    reading: &Interpretation,
    spoken: &SpokenSide,
    indexes: &collections::Indexes,
) -> String {
    let mut note = if hits.is_empty() {
        "found little: nothing in the searched stores matches the question".to_owned()
    } else if weak {
        format!(
            "found little: the best passages hold only {}% of the question's words weighed by rarity",
            (best * 100.0).round() as u32
        )
    } else {
        let n = strong_sources(hits.iter());
        format!(
            "found little: {n} source{} cover{} the question with one of its specific words; the rest match it only in part or by common words",
            if n == 1 { "" } else { "s" },
            if n == 1 { "s" } else { "" }
        )
    };
    if !hits.is_empty() && !missing.is_empty() {
        note.push_str(&format!("; nothing listed holds: {}", missing.join(", ")));
    }
    let mut unsearched = Vec::new();
    if !spoken.allowed {
        unsearched.push(
            "his voice notes (withheld from this seat; ask from one that may read them)".to_owned(),
        );
    }
    if indexes.working.is_none() {
        unsearched.push("the namespace (its index is not built)".to_owned());
    } else if !reading.stores.contains(&StoreKind::Namespace) {
        unsearched.push("the namespace (name it to search it)".to_owned());
    }
    if !reading.stores.contains(&StoreKind::Sessions) {
        unsearched.push("past sessions (name them to search them)".to_owned());
    }
    if !unsearched.is_empty() {
        note.push_str(&format!("; not searched: {}", unsearched.join(", ")));
    }
    note
}

/// The steps recall takes on its own when the first reading finds little. Each step runs only
/// while the answer is still thin, and each is named in the answer's `read as` line.
struct Widening<'a> {
    stores_dir: &'a Path,
    indexes: &'a collections::Indexes,
    request: &'a AskRequest,
    spoken: &'a SpokenSide,
    limit: usize,
    /// The question named no store: widening may add one.
    open_stores: bool,
}

impl Widening<'_> {
    fn thin(&self, passes: &[Pass]) -> bool {
        let total: usize = passes.iter().map(|p| p.total).sum();
        strong_sources(passes.iter().flat_map(|p| p.hits.iter())) < THIN.min(self.limit)
            || total < 2 * self.limit
    }

    fn pass(
        &self,
        reading: &Interpretation,
        stores: &[StoreKind],
        passes: &mut Vec<Pass>,
        notes: &mut Vec<String>,
    ) -> Result<()> {
        let pass = gather(
            self.stores_dir,
            self.indexes,
            &self.request.question,
            reading,
            stores,
            self.spoken,
            (
                (setting("ASK_WIDEN_POOL", WIDEN_POOL as f32) as usize).max(self.limit),
                self.limit,
            ),
            notes,
        )?;
        push_pass(passes, pass);
        Ok(())
    }

    /// `readings` holds the passes so far, the namespace reading taken ahead (used only if the
    /// answer is thin), and the code pass's passages (read for other names of the subject).
    fn run(
        &self,
        reading: &mut Interpretation,
        (passes, ahead, code): (&mut Vec<Pass>, Option<Ahead>, &[Hit]),
        searched: &mut Vec<String>,
        notes: &mut Vec<String>,
    ) -> Result<Vec<StandIn>> {
        let started = std::time::Instant::now();
        let mut stand_ins: Vec<StandIn> = Vec::new();
        let budget = std::time::Duration::from_millis(setting("ASK_WIDEN_MS", WIDEN_MS) as u64);
        let mut stores = reading.stores.clone();
        let mut terms = reading.terms.clone();
        let mut steps: Vec<String> = Vec::new();
        let with = |terms: &[String]| {
            let mut r = reading.clone();
            r.terms = terms.to_vec();
            r
        };
        let add = |searched: &mut Vec<String>, words: &[String]| {
            for w in words {
                if !searched.contains(w) {
                    searched.push(w.clone());
                }
            }
        };
        // 1. Joined and split spellings of the question's words ("hand-off" ~ "handoff").
        if self.thin(passes) {
            let (spelled, new) = joined_forms(&self.request.question, &terms);
            if !new.is_empty() {
                let replaced: Vec<String> = terms
                    .iter()
                    .filter(|t| !spelled.contains(t))
                    .cloned()
                    .collect();
                stand_ins.extend(new.iter().map(|w| (w.clone(), replaced.clone())));
                terms = spelled;
                steps.push(format!("spellings {}", new.join(" ")));
                add(searched, &new);
                self.pass(&with(&terms), &stores, passes, notes)?;
            }
        }
        // 2. The namespace beside the default stores.
        if self.thin(passes)
            && self.open_stores
            && !stores.contains(&StoreKind::Namespace)
            && self.indexes.working.is_some()
        {
            stores.push(StoreKind::Namespace);
            steps.push("store namespace".into());
            match ahead {
                Some((pass, more)) => {
                    push_pass(passes, pass);
                    notes.extend(more);
                }
                None => {
                    // The question's kind words name kinds of the other stores; the namespace
                    // is read whole.
                    let mut whole = with(&terms);
                    whole.kinds.clear();
                    self.pass(&whole, &[StoreKind::Namespace], passes, notes)?;
                }
            }
        }
        // 3. Other names the found passages give the subject: compounds holding one of the
        //    question's words ("bricks" in a name the passages use beside it).
        if self.thin(passes) && started.elapsed() < budget {
            for (alias, replaced) in aliases(passes, code, &terms) {
                let mut other: Vec<String> = terms
                    .iter()
                    .filter(|t| !replaced.contains(t))
                    .cloned()
                    .collect();
                other.insert(0, alias.clone());
                steps.push(format!("also as {alias}"));
                stand_ins.push((alias.clone(), replaced.clone()));
                add(searched, std::slice::from_ref(&alias));
                self.pass(&with(&other), &stores, passes, notes)?;
                if started.elapsed() >= budget {
                    break;
                }
            }
        }
        // 4. A looser date window around the dates the question's words named.
        let dated = !reading.dates.is_empty() || reading.from.is_some() || reading.to.is_some();
        let from_words = self.request.from.is_none() && self.request.to.is_none();
        if self.thin(passes) && dated && from_words && started.elapsed() < budget {
            let days: Vec<Date> = reading
                .dates
                .iter()
                .chain(reading.from.iter())
                .chain(reading.to.iter())
                .filter_map(|d| text::parse_iso(d))
                .collect();
            if let (Some(first), Some(last)) = (days.iter().min(), days.iter().max()) {
                let mut loose = with(&terms);
                loose.dates.clear();
                let from = text::iso(add_days(*first, -LOOSE_DAYS));
                let to = text::iso(add_days(*last, LOOSE_DAYS));
                loose.from = Some(from.clone());
                loose.to = Some(to.clone());
                steps.push(format!("dates {from} to {to}"));
                self.pass(&loose, &stores, passes, notes)?;
            }
        }
        if started.elapsed() >= budget && self.thin(passes) {
            notes.push("widening stopped at its time budget".into());
        }
        reading.stores = stores;
        reading.stores.sort();
        reading.widened = steps;
        Ok(stand_ins)
    }
}

/// A reading taken ahead of need, with the notes it wrote.
type Ahead = (Pass, Vec<String>);

/// Where each other name was seen (source, entry) and the question's words it stands for.
type Seen = (std::collections::BTreeSet<(String, String)>, Vec<String>);

/// A word a widening searched with, and the question's words it stands for.
type StandIn = (String, Vec<String>);

/// The question's own words as one subject, each weighed by how rare the searched collections
/// find it: a word none of them knows weighs as the rarest, since nothing there can match it. A
/// widening's word counts for the question's words it stands for.
fn question_subject(terms: &[String], subjects: &[&Subject], stand_ins: &[StandIn]) -> Subject {
    let weighed = subjects.iter().any(|s| s.weighed);
    // A subject cut at its most concepts may have left a known word out: it is not called unknown.
    let full = subjects
        .iter()
        .any(|s| s.concepts.len() >= subject::MAX_CONCEPTS);
    let mut concepts = Vec::new();
    for term in terms {
        let k = subject::key(term);
        let known: Vec<&subject::Concept> = subjects
            .iter()
            .flat_map(|s| s.concepts.iter())
            .filter(|c| c.keys.contains(&k) || c.label.split(' ').any(|w| w == term))
            .collect();
        let mut keys: std::collections::BTreeSet<String> =
            known.iter().flat_map(|c| c.keys.iter().cloned()).collect();
        keys.insert(k);
        for (word, replaced) in stand_ins {
            if replaced.contains(term) {
                keys.insert(subject::key(word));
            }
        }
        let weight = match known.iter().map(|c| c.weight).reduce(f32::max) {
            Some(_) if !weighed => 1.0,
            Some(w) => w,
            None if full || subject::subject_words(term).is_empty() => continue,
            None if weighed => subject::CONCEPT_CEILING,
            None => 1.0,
        };
        concepts.push(subject::Concept {
            label: term.clone(),
            keys,
            clauses: Vec::new(),
            weight,
            anchor: false,
        });
    }
    Subject { concepts, weighed }
}

/// What a hit is read as when judging its strength: its source's path and its text.
fn about(hit: &Hit) -> String {
    format!("{}\n{}", hit.passage.path, hit.passage.text)
}

/// The question's words none of `hits` holds.
fn unmatched(question: &Subject, hits: &[Hit]) -> Vec<String> {
    let texts: Vec<String> = hits.iter().map(about).collect();
    question
        .concepts
        .iter()
        .filter(|c| {
            let one = Subject {
                concepts: vec![(*c).clone()],
                weighed: question.weighed,
            };
            texts.iter().all(|t| one.coverage(t).matched == 0)
        })
        .map(|c| c.label.clone())
        .collect()
}

/// The question's hyphenated or joined-by-sign words written as one ("hand-off" ~ "handoff"),
/// in place of their parts among the search words; and the new words.
fn joined_forms(question: &str, terms: &[String]) -> (Vec<String>, Vec<String>) {
    let mut out = terms.to_vec();
    let mut new = Vec::new();
    for raw in question.split_whitespace() {
        let word = raw.trim_matches(|c: char| !c.is_alphanumeric());
        let parts: Vec<String> = word
            .split(['-', '_', '/', '.'])
            .map(str::to_lowercase)
            .collect();
        if parts.len() < 2
            || parts
                .iter()
                .any(|p| p.is_empty() || !p.chars().all(char::is_alphabetic))
        {
            continue;
        }
        let joined = parts.concat();
        if out.contains(&joined) || joined.chars().count() < 5 {
            continue;
        }
        let at = out
            .iter()
            .position(|t| parts.contains(t))
            .unwrap_or(out.len());
        out.retain(|t| !parts.contains(t));
        out.insert(at.min(out.len()), joined.clone());
        new.push(joined);
    }
    (out, new)
}

/// Other names the found passages give the subject, in at least two sources, the most used
/// first. From the strong hits: words that hold one of the question's words as part of a longer
/// compound ("…bricks"). From the code pass's passages also: the short forms code writes a
/// question's word in ("temp" for temperature). Each comes with the question's words it stands
/// for. Joins of two question words are spellings of the question itself and are left out.
fn aliases(passes: &[Pass], code: &[Hit], terms: &[String]) -> Vec<(String, Vec<String>)> {
    // Any two of the question's words written as one are a spelling of the question itself.
    let joins: Vec<String> = terms
        .iter()
        .flat_map(|a| {
            terms
                .iter()
                .filter(move |b| *b != a)
                .map(move |b| format!("{a}{b}"))
        })
        .collect();
    let mut counts: std::collections::BTreeMap<String, Seen> = Default::default();
    let sources = passes
        .iter()
        .flat_map(|p| p.hits.iter())
        .filter(|h| strong(h))
        .take(ALIAS_SOURCES)
        .map(|h| (h, false))
        .chain(code.iter().take(ALIAS_SOURCES).map(|h| (h, true)));
    for (hit, in_code) in sources {
        let words: std::collections::BTreeSet<String> =
            subject::words(&about(hit)).into_iter().collect();
        for w in words {
            if !w.chars().all(|c| c.is_ascii_alphabetic())
                || terms.contains(&w)
                || joins.contains(&w)
            {
                continue;
            }
            let replaced =
                compound_of(&w, terms).or_else(|| in_code.then(|| short_for(&w, terms)).flatten());
            if let Some(replaced) = replaced {
                let entry = counts.entry(w).or_default();
                entry
                    .0
                    .insert((hit.passage.path.clone(), hit.passage.reference.clone()));
                entry.1 = replaced;
            }
        }
    }
    let mut found: Vec<(String, usize, Vec<String>)> = counts
        .into_iter()
        .map(|(w, (s, r))| (w, s.len(), r))
        .filter(|(_, n, _)| *n >= 2)
        .collect();
    found.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    found
        .into_iter()
        .take(ALIASES)
        .map(|(w, _, r)| (w, r))
        .collect()
}

/// The question's words a compound holds as one of its halves ("motionbricks" holds "bricks"),
/// with the word beside it in the question that the other half replaces ("magic").
fn compound_of(w: &str, terms: &[String]) -> Option<Vec<String>> {
    let n = w.chars().count();
    if n < 6 {
        return None;
    }
    let mut replaced = Vec::new();
    for (i, t) in terms.iter().enumerate() {
        if t.chars().count() < 4 || n < t.chars().count() + 3 {
            continue;
        }
        if w.ends_with(t.as_str()) {
            replaced.push(t.clone());
            if i > 0 {
                replaced.push(terms[i - 1].clone());
            }
        } else if w.starts_with(t.as_str()) {
            replaced.push(t.clone());
            if let Some(next) = terms.get(i + 1) {
                replaced.push(next.clone());
            }
        }
    }
    replaced.dedup();
    (!replaced.is_empty()).then_some(replaced)
}

/// The question's word a short form in code stands for: a word of at least four letters that
/// opens a question word at least three letters longer ("temp" for "temperature"), and is not
/// merely its stem ("build" for "building").
fn short_for(w: &str, terms: &[String]) -> Option<Vec<String>> {
    let n = w.chars().count();
    if n < 4 {
        return None;
    }
    let long: Vec<String> = terms
        .iter()
        .filter(|t| {
            t.chars().count() >= n + 3 && t.starts_with(w) && subject::key(t) != subject::key(w)
        })
        .cloned()
        .collect();
    (!long.is_empty()).then_some(long)
}

/// A code passage must hold more than this share of the question's words, weighed by rarity, for
/// a question about code to have found its code (today's setting).
const CODE_MOST: f32 = 0.5;
/// Words that make a question one about code beside those that name code (today's list).
const CODE_ASKING: &[&str] = &["file", "files", "tool", "tools"];

/// A question about code: it names code ("which script", "the function", "what file", "the
/// tool"), or asks where or how something does a thing ("where does X decide", "how do I
/// send"), which a tool's code answers.
fn about_code(question: &str) -> bool {
    let words = text::words(question);
    words
        .iter()
        .any(|w| CODE_WORDS.contains(&w.as_str()) || CODE_ASKING.contains(&w.as_str()))
        || (words
            .first()
            .is_some_and(|w| matches!(w.as_str(), "where" | "how" | "which"))
            && words
                .get(1)
                .is_some_and(|w| matches!(w.as_str(), "does" | "do")))
}

/// Words that name code: a question holding one lists code before other passages.
const CODE_WORDS: &[&str] = &[
    "script",
    "scripts",
    "code",
    "function",
    "functions",
    "source",
    "command",
    "commands",
    "program",
    "module",
    "binary",
    "implementation",
    "implemented",
    "implements",
    "symbol",
    "variable",
    "constant",
    "crate",
];

/// The question's words as code would be named by them: every word that says what is asked
/// about, the collection, kind and project words included (a script's path names its project),
/// without the words that only shape the question.
fn code_words(question: &str) -> Vec<String> {
    let mut words: Vec<String> = text::words(question)
        .into_iter()
        .filter(|w| !text::is_stopword(w))
        .filter(|w| !QUESTION_WORDS.contains(&w.as_str()))
        .filter(|w| !SESSION_WORDS.contains(&w.as_str()) && !NAMESPACE_WORDS.contains(&w.as_str()))
        .filter(|w| !w.chars().all(|c| c.is_ascii_digit()))
        .filter(|w| text::month_word(w).is_none() || (w.len() <= 3 && *w != "may"))
        .filter(|w| !subject::is_tone(w))
        .collect();
    let mut seen = std::collections::BTreeSet::new();
    words.retain(|w| seen.insert(w.clone()));
    if words.iter().any(|w| !subject::is_filler(w)) {
        words.retain(|w| !subject::is_filler(w));
    }
    words
}

/// The answer's list: the other passages and the code passages taken in turn (code first when the
/// question names code), code holding at most half the places while both last.
fn interleave(main: Vec<Hit>, code: Vec<Hit>, limit: usize, code_first: bool) -> Vec<Hit> {
    let cap = limit.div_ceil(2);
    let (mut main, mut code) = (main.into_iter(), code.into_iter());
    let mut out = Vec::with_capacity(limit);
    let mut from_code = 0;
    let mut turn_code = code_first;
    while out.len() < limit {
        let next = if turn_code && from_code < cap {
            code.next()
                .inspect(|_| from_code += 1)
                .or_else(|| main.next())
        } else {
            main.next().or_else(|| code.next())
        };
        let Some(hit) = next else {
            break;
        };
        out.push(hit);
        turn_code = !turn_code;
    }
    out
}

/// How one passage uses the subject. With `gate`, the hook's own tests decide whether it is
/// offered at all: it is about the subject (a name of his the question uses is there; a
/// one-concept subject matched; otherwise two concepts and the share floor) and holds the
/// subject's distinctive terms, not merely its common ones.
fn weigh(hit: &mut Hit, subject: &Subject, as_things: &[bool], text: &str, gate: bool) {
    let r = subject.relevance(as_things, text);
    hit.on_subject = !gate || {
        let coverage = subject.coverage(text);
        subject.about(&coverage) && subject.agrees(&coverage)
    };
    hit.relevance = Some(r.share);
    hit.uses = r.uses;
    hit.specific = subject.heaviest(text) >= setting("ASK_SPECIFIC", SPECIFIC);
}

/// A store the picker or the question names keeps its own passages: kinds read from the
/// question's words ("said" asks for his words) narrow only the stores that hold such kinds.
/// With "said", the sessions collection gives his typed turns and his sessions' references in
/// his seat, and the agents' references for anyone else.
fn keep_named_stores(reading: &mut Interpretation, spoken: &SpokenSide) {
    if reading.kinds.is_empty() {
        return;
    }
    let said = HIS_WORDS
        .iter()
        .all(|k| reading.kinds.iter().any(|r| r == k));
    let own = spoken.allowed && spoken.identity == crate::source_readers::CallerIdentity::Own;
    let mut added: Vec<&str> = Vec::new();
    for &store in &reading.stores {
        if reading.kinds.iter().any(|k| store_has_kind(store, k)) {
            continue;
        }
        added.extend_from_slice(match store {
            StoreKind::Sessions if said && own => &["typed", "reference"],
            StoreKind::Sessions if said => &["reference"],
            StoreKind::Sessions => &["reference", "typed"],
            StoreKind::Namespace => &["document", "code"],
            StoreKind::Voice => &["passage", "ledger"],
            StoreKind::Decisions => &["decision", "memory", "agents", "skill"],
            StoreKind::Campaigns => &[
                "campaign", "outcome", "result", "rows", "fault", "deferred", "task",
            ],
        });
    }
    for kind in added {
        if !reading.kinds.iter().any(|k| k == kind) {
            reading.kinds.push(kind.to_owned());
        }
    }
}

/// Project folder names the campaigns store knows, read from its passages.
fn project_folders(stores_dir: &Path) -> Vec<String> {
    let Ok(Some(db)) = Db::open_read(&StoreKind::Campaigns.file(stores_dir)) else {
        return Vec::new();
    };
    let Ok(mut statement) = db
        .connection
        .prepare("SELECT DISTINCT projects FROM passages WHERE kind='campaign'")
    else {
        return Vec::new();
    };
    let rows = statement.query_map([], |r| r.get::<_, String>(0));
    let mut out: Vec<String> = rows
        .into_iter()
        .flatten()
        .filter_map(|r| r.ok())
        .flat_map(|p| {
            p.split(',')
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .collect();
    out.sort();
    out.dedup();
    out
}

/// Earliest first: the order of a time series and of a question with no subject words.
fn by_date(hits: &mut [Hit]) {
    hits.sort_by(|a, b| {
        (
            a.passage.date.as_deref(),
            a.passage.time.as_deref(),
            a.store,
            &a.passage.path,
            a.passage.line,
        )
            .cmp(&(
                b.passage.date.as_deref(),
                b.passage.time.as_deref(),
                b.store,
                &b.passage.path,
                b.passage.line,
            ))
    });
}

/// Overlapping passages of one source (windows of one spoken segment) become one line: the
/// better-ranked keeps its place and takes the joined text. Returns how many were folded in.
fn collapse(hits: &mut Vec<Hit>) -> usize {
    let mut kept: Vec<Hit> = Vec::with_capacity(hits.len());
    let mut merged = 0usize;
    for hit in hits.drain(..) {
        let into = kept
            .iter_mut()
            .find(|k| k.store == hit.store && k.passage.overlaps(&hit.passage));
        let Some(into) = into else {
            kept.push(hit);
            continue;
        };
        merged += 1;
        if let Some(joined) = db::join_overlap(&into.passage.text, &hit.passage.text, 40) {
            // The citation points at where the joined text begins.
            if !joined.starts_with(&into.passage.text) && joined.starts_with(&hit.passage.text) {
                into.passage.locator = hit.passage.locator.clone();
                into.passage.line = hit.passage.line;
            }
            into.passage.text = joined;
        }
    }
    *hits = kept;
    merged
}

/// The part of a passage to show: around the subject's words when the question had a subject.
fn excerpt(body: &str, subject: Option<&Subject>, fallback: &str) -> String {
    match subject.filter(|s| !s.concepts.is_empty()) {
        Some(s) => text::clip(&s.passage(body, 360), 372),
        None if body.chars().count() <= 360 => text::clip(body, 360),
        None => fallback.to_owned(),
    }
}

fn query(
    db: &Db,
    store: StoreKind,
    reading: &Interpretation,
    subject: &Subject,
    limit: usize,
    private_allowed: bool,
) -> Result<(Vec<Hit>, usize)> {
    let mut clauses: Vec<String> = Vec::new();
    if !private_allowed {
        clauses.push("p.kind != 'memory'".into());
        if db::has_author(db)? {
            clauses.push(crate::source_readers::authored_sql(
                crate::source_readers::CallerIdentity::Unknown,
                "p.author",
                "p.kind IN ('memory','conversation','chat','native_chat','typed')",
            ));
        } else {
            clauses.push("p.kind NOT IN ('conversation','chat','native_chat','typed')".into());
        }
    }
    let mut values: Vec<String> = Vec::new();
    let bind = |value: String, values: &mut Vec<String>| {
        values.push(value);
        format!("?{}", values.len())
    };
    if !reading.dates.is_empty() {
        let mut any = Vec::new();
        for day in &reading.dates {
            let a = bind(day.clone(), &mut values);
            any.push(format!(
                "(p.date <= {a} AND coalesce(p.date_end, p.date) >= {a})"
            ));
        }
        clauses.push(format!("({})", any.join(" OR ")));
    }
    if let Some(from) = &reading.from {
        let a = bind(from.clone(), &mut values);
        clauses.push(format!("coalesce(p.date_end, p.date) >= {a}"));
    }
    if let Some(to) = &reading.to {
        let a = bind(to.clone(), &mut values);
        clauses.push(format!("p.date <= {a}"));
    }
    if !reading.projects.is_empty() {
        let any: Vec<String> = reading
            .projects
            .iter()
            .map(|p| {
                let a = bind(format!("%,{p},%"), &mut values);
                format!("p.projects LIKE {a}")
            })
            .collect();
        clauses.push(format!("({})", any.join(" OR ")));
    }
    let kinds: Vec<&String> = reading
        .kinds
        .iter()
        .filter(|k| store_has_kind(store, k))
        .collect();
    if !reading.kinds.is_empty() {
        if kinds.is_empty() {
            return Ok((Vec::new(), 0));
        }
        let any: Vec<String> = kinds
            .iter()
            .map(|k| bind((*k).clone(), &mut values))
            .map(|a| format!("p.kind = {a}"))
            .collect();
        clauses.push(format!("({})", any.join(" OR ")));
    }
    let terms: Vec<String> = reading
        .terms
        .iter()
        .map(|t| t.replace('"', ""))
        .filter(|t| !t.is_empty())
        .map(|t| format!("\"{t}\""))
        .collect();
    let filter = if clauses.is_empty() {
        String::new()
    } else {
        format!(" AND {}", clauses.join(" AND "))
    };
    let (select, count_sql) = if terms.is_empty() {
        (
            format!(
                "SELECT {cols}, NULL, NULL FROM passages p WHERE 1=1{filter}
                 ORDER BY p.date, p.time, p.path, p.line LIMIT {limit}",
                cols = db::passage_columns(db)?
            ),
            format!("SELECT count(*) FROM passages p WHERE 1=1{filter}"),
        )
    } else {
        // The words as asked, and every spelling of the subject this store knows ("sim linking" ~
        // "symlink"), as the hook searches.
        let mut any = terms.join(" OR ");
        if let Some(variants) = subject.any_of() {
            any = format!("{any} OR {variants}");
        }
        let m = bind(any, &mut values);
        (
            format!(
                "SELECT {cols}, bm25(passages_fts), snippet(passages_fts, 0, '', '', '…', 40)
                 FROM passages_fts JOIN passages p ON p.id = passages_fts.rowid
                 WHERE passages_fts MATCH {m}{filter} ORDER BY bm25(passages_fts) LIMIT {limit}",
                cols = db::passage_columns(db)?
            ),
            format!(
                "SELECT count(*) FROM passages_fts JOIN passages p ON p.id = passages_fts.rowid
                 WHERE passages_fts MATCH {m}{filter}"
            ),
        )
    };
    let params = rusqlite::params_from_iter(values.iter());
    let mut statement = db.connection.prepare(&select).map_err(db::sql)?;
    let rows = statement
        .query_map(params, |row| {
            let passage = db::passage_row(row)?;
            let rank: Option<f64> = row.get(13)?;
            let snippet: Option<String> = row.get(14)?;
            Ok((passage, rank, snippet))
        })
        .map_err(db::sql)?;
    let mut hits = Vec::new();
    for row in rows {
        let (mut passage, rank, snippet) = row.map_err(db::sql)?;
        passage.indexed_blake3 = super::source::indexed_fingerprint(db, &passage.path);
        let excerpt = match snippet {
            Some(s) if passage.text.len() > 360 => text::clip(&s, 360),
            _ => text::clip(&passage.text, 360),
        };
        let mut hit = Hit::found(store, passage, rank);
        hit.excerpt = excerpt;
        hits.push(hit);
    }
    let count: i64 = db
        .connection
        .query_row(&count_sql, rusqlite::params_from_iter(values.iter()), |r| {
            r.get(0)
        })
        .map_err(db::sql)?;
    Ok((hits, count as usize))
}

pub(super) fn store_has_kind(store: StoreKind, kind: &str) -> bool {
    match store {
        StoreKind::Campaigns => matches!(
            kind,
            "campaign" | "outcome" | "result" | "rows" | "fault" | "deferred" | "task"
        ),
        StoreKind::Voice => matches!(kind, "passage" | "ledger"),
        StoreKind::Decisions => matches!(kind, "decision" | "memory" | "agents" | "skill"),
        StoreKind::Sessions => matches!(kind, "reference" | "typed"),
        StoreKind::Namespace => matches!(kind, "document" | "code"),
    }
}

/// Who wrote a passage, from its recorded author, else from what the collection holds.
pub fn writer(store: StoreKind, passage: &Passage) -> &'static str {
    match passage
        .author
        .as_deref()
        .map(|a| a.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("operator" | "user" | "human" | "you") => return "him",
        Some("assistant" | "agent") => return "an assistant",
        Some("tool" | "system") => return "a tool",
        Some("editor") => return "an editor",
        _ => {}
    }
    if store == StoreKind::Voice || matches!(passage.kind.as_str(), "decision" | "typed") {
        "him"
    } else if passage.kind == "reference" {
        "an assistant"
    } else {
        "unrecorded"
    }
}

impl Hit {
    /// A hit as read, before ranking.
    pub(super) fn found(store: StoreKind, passage: Passage, rank: Option<f64>) -> Self {
        let excerpt = text::clip(&passage.text, 360);
        Self {
            written_by: writer(store, &passage),
            store,
            passage,
            rank,
            relevance: None,
            excerpt,
            matched: Vec::new(),
            uses: 0,
            on_subject: true,
            specific: true,
            pass: 0,
        }
    }
    /// The words of his own a hand-off never carries: his notes, his decisions, his typed turns
    /// and private memory; such a source travels as its locator only.
    pub fn his_words(&self) -> bool {
        self.store == StoreKind::Voice
            || self.written_by == "him"
            || matches!(
                self.passage.kind.as_str(),
                "passage" | "ledger" | "decision" | "memory" | "typed" | "agents"
            )
    }
    /// One plain line: when, which store and kind, what, and the source to reopen.
    pub fn line(&self) -> String {
        let p = &self.passage;
        let when = match (&p.date, &p.date_end) {
            (Some(a), Some(b)) if a != b => format!("{a}..{b}"),
            (Some(a), _) => match &p.time {
                Some(t) => format!("{a} {t}"),
                None => a.clone(),
            },
            _ => "undated".into(),
        };
        let mut tags = Vec::new();
        if !p.category.is_empty() && p.kind != "campaign" {
            tags.push(p.category.clone());
        }
        if !p.standing.is_empty() && p.kind != "memory" && p.standing != "rule" {
            tags.push(p.standing.clone());
        }
        let tags = if tags.is_empty() {
            String::new()
        } else {
            format!(" ({})", text::clip(&tags.join("; "), 80))
        };
        let mut source = if p.line > 0 {
            format!("{}:{}", p.path, p.line)
        } else {
            p.path.clone()
        };
        if !p.locator.is_empty() && p.kind != "campaign" {
            source.push_str(&format!(" [{}]", text::clip(&p.locator, 120)));
        }
        format!(
            "{when} {}/{} {}{tags}: {} -- {source}",
            self.store.name(),
            p.kind,
            p.reference,
            self.excerpt
        )
    }
}

impl Answer {
    pub fn lines(&self) -> Vec<String> {
        let r = &self.interpretation;
        let mut read = vec![format!(
            "stores {}",
            r.stores
                .iter()
                .map(|s| s.name())
                .collect::<Vec<_>>()
                .join(",")
        )];
        if !r.projects.is_empty() {
            read.push(format!("project {}", r.projects.join(",")));
        }
        if !r.dates.is_empty() {
            read.push(format!("on {}", r.dates.join(",")));
        }
        if r.from.is_some() || r.to.is_some() {
            read.push(format!(
                "from {} to {}",
                r.from.as_deref().unwrap_or("start"),
                r.to.as_deref().unwrap_or("now")
            ));
        }
        if !r.kinds.is_empty() {
            read.push(format!("kind {}", r.kinds.join(",")));
        }
        if !r.terms.is_empty() {
            read.push(format!("words {}", r.terms.join(" ")));
        }
        if !r.widened.is_empty() {
            read.push(format!("widened: {}", r.widened.join(", ")));
        }
        let mut out = vec![format!(
            "asked: {} | read as: {}",
            self.asked,
            read.join("; ")
        )];
        if self.hits.is_empty() {
            out.push("no passage matches".into());
        }
        out.extend(self.hits.iter().map(Hit::line));
        out.extend(self.notes.iter().map(|n| format!("note: {n}")));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn day(s: &str) -> Date {
        text::parse_iso(s).unwrap_or_else(|| panic!("date {s}"))
    }
    fn names() -> Names {
        Names::from_names(&["Lorengine".into(), "QROC".into()])
    }
    #[test]
    fn reads_dates_and_his_words() {
        let r = interpret(
            "what did he say about Lorengine on 2026-10-20 and 2026-10-21",
            &names(),
            &[],
            day("2026-10-21"),
        );
        assert_eq!(r.dates, vec!["2026-10-20", "2026-10-21"]);
        assert_eq!(r.projects, vec!["lorengine"]);
        assert_eq!(r.stores, vec![StoreKind::Voice, StoreKind::Decisions]);
        assert!(r.terms.is_empty(), "{:?}", r.terms);
        assert!(r.series, "dates named: listed in date order");
    }
    #[test]
    fn reads_month_and_campaign_verdicts() {
        let r = interpret(
            "campaigns for qroc in October with their verdicts",
            &names(),
            &["qroc".into()],
            day("2026-10-21"),
        );
        assert_eq!(
            (r.from.as_deref(), r.to.as_deref()),
            (Some("2026-10-01"), Some("2026-10-31"))
        );
        assert_eq!(r.stores, vec![StoreKind::Campaigns]);
        assert_eq!(r.kinds, vec!["campaign"]);
        assert!(r.terms.is_empty(), "{:?}", r.terms);
        assert!(r.series, "a month named: listed in date order");
    }
    #[test]
    fn reads_this_week() {
        let r = interpret(
            "what has he said about builds this week",
            &names(),
            &[],
            day("2026-10-21"),
        );
        assert_eq!(
            (r.from.as_deref(), r.to.as_deref()),
            (Some("2026-10-19"), Some("2026-10-21"))
        );
        assert_eq!(r.terms, vec!["builds"]);
        assert!(!r.series, "a window, not a series: listed by relevance");
        let t = interpret("a timeline of builds", &names(), &[], day("2026-10-21"));
        assert!(t.series);
        assert_eq!(t.terms, vec!["builds"]);
    }
    #[test]
    fn reads_days_relative_to_the_day_asked() {
        // Thursday 29 October 2026.
        let today = day("2026-10-29");
        let read = |q: &str| interpret(q, &names(), &[], today);
        for (question, wanted) in [
            ("what did we change yesterday", "2026-10-28"),
            ("what did we change on Monday", "2026-10-26"),
            ("what did we change last Thursday", "2026-10-22"),
            ("what did we change on Thursday", "2026-10-29"),
            ("what did we change two days ago", "2026-10-27"),
            ("what did we change 3 days ago", "2026-10-26"),
            ("what did we change a week ago", "2026-10-22"),
            ("what did we change last night", "2026-10-28"),
            ("what did we change this morning", "2026-10-29"),
            ("what did we change the day before yesterday", "2026-10-27"),
        ] {
            let r = read(question);
            assert_eq!(r.dates, vec![wanted], "{question}");
            assert_eq!(
                r.terms,
                vec!["change"],
                "{question}: date words are no search words"
            );
        }
        let r = read("what changed last month");
        assert_eq!(
            (r.from.as_deref(), r.to.as_deref()),
            (Some("2026-09-01"), Some("2026-09-30"))
        );
        let january = interpret("builds last month", &names(), &[], day("2027-01-12"));
        assert_eq!(
            (january.from.as_deref(), january.to.as_deref()),
            (Some("2026-12-01"), Some("2026-12-31"))
        );
    }
    #[test]
    fn code_writes_short_forms_and_compounds_of_the_question_words() {
        let terms = vec!["processor".to_owned(), "temperature".to_owned()];
        assert_eq!(
            short_for("temp", &terms),
            Some(vec!["temperature".to_owned()])
        );
        assert_eq!(
            short_for("tem", &terms),
            None,
            "too short to stand for a word"
        );
        let builds = vec!["building".to_owned()];
        assert_eq!(
            short_for("build", &builds),
            None,
            "a stem is a spelling, not a short form"
        );
        let magic = vec!["magic".to_owned(), "bricks".to_owned()];
        assert_eq!(
            compound_of("motionbricks", &magic),
            Some(vec!["bricks".to_owned(), "magic".to_owned()])
        );
    }
    #[test]
    fn questions_about_code_are_told_apart() {
        assert!(about_code("which script checks the outcome"));
        assert!(about_code(
            "where does lorengine decide that a session is his own"
        ));
        assert!(about_code("how do I send a message to the orchestrator"));
        assert!(!about_code("Surface Laptop 4"));
        assert!(!about_code("where did he say the laptop goes"));
    }
    #[test]
    fn a_month_that_is_also_a_word_needs_a_date_beside_it() {
        let today = day("2026-10-29");
        let r = interpret("what limits when a build may start", &names(), &[], today);
        assert!(r.from.is_none() && r.to.is_none(), "{:?}", (r.from, r.to));
        assert!(!r.series);
        for question in ["builds in May", "builds since May", "builds May 2026"] {
            let r = interpret(question, &names(), &[], today);
            assert_eq!(r.from.as_deref(), Some("2026-05-01"), "{question}");
        }
        let r = interpret("campaigns for qroc in October", &names(), &[], today);
        assert_eq!(r.from.as_deref(), Some("2026-10-01"));
    }
    #[test]
    fn free_words_that_pick_a_store_do_not_narrow_the_widening() {
        let home = tempfile::tempdir().unwrap();
        let sources = super::super::Sources::under_home(home.path());
        std::fs::create_dir_all(sources.names.parent().unwrap()).unwrap();
        std::fs::write(&sources.names, "[]").unwrap();
        let folder = home.path().join("stores");
        super::super::update(&folder, &sources, &StoreKind::STORES).unwrap();
        let side = SpokenSide {
            identity: crate::source_readers::CallerIdentity::Worker,
            allowed: false,
            reason: "worker".into(),
        };
        let ask_with = |stores: Vec<StoreKind>| {
            ask_in(
                &folder,
                &collections::Indexes::default(),
                &Names::load(&sources.names),
                &AskRequest {
                    question: "the rule list for kernel copies".into(),
                    stores,
                    today: Some(day("2026-10-29")),
                    limit: 10,
                    ..Default::default()
                },
                &side,
            )
            .unwrap()
        };
        // "rule" picks the decisions store, yet the answer still widens and says what it
        // could not search; an explicit store keeps the answer to that store.
        let free = ask_with(Vec::new());
        let note = free
            .notes
            .iter()
            .find(|n| n.contains("found little"))
            .unwrap();
        assert!(
            note.contains("namespace (its index is not built)"),
            "{note}"
        );
        let named = ask_with(vec![StoreKind::Decisions]);
        assert_eq!(named.interpretation.stores, vec![StoreKind::Decisions]);
    }
    #[test]
    fn a_project_folder_named_like_a_word_needs_a_capital() {
        let folders = vec!["decide".to_owned(), "zerde".to_owned()];
        let r = interpret(
            "what did we decide yesterday about the ask mode",
            &names(),
            &folders,
            day("2026-10-29"),
        );
        assert!(r.projects.is_empty(), "{:?}", r.projects);
        let r = interpret("Zerde faults", &names(), &folders, day("2026-10-29"));
        assert_eq!(r.projects, vec!["zerde"]);
    }
    #[test]
    fn a_named_store_keeps_its_passages_whatever_the_kind_words() {
        let side = |own: bool| SpokenSide {
            identity: if own {
                crate::source_readers::CallerIdentity::Own
            } else {
                crate::source_readers::CallerIdentity::Worker
            },
            allowed: own,
            reason: String::new(),
        };
        let question = "what did I say about the hook latency";
        for (own, wanted) in [(true, "typed"), (false, "reference")] {
            let mut r = interpret(question, &names(), &[], day("2026-10-29"));
            r.stores = vec![StoreKind::Sessions];
            keep_named_stores(&mut r, &side(own));
            assert!(r.kinds.iter().any(|k| k == wanted), "{own}: {:?}", r.kinds);
            assert!(r
                .kinds
                .iter()
                .any(|k| store_has_kind(StoreKind::Sessions, k)));
        }
        let mut r = interpret("campaign faults", &names(), &[], day("2026-10-29"));
        r.stores = vec![StoreKind::Namespace];
        keep_named_stores(&mut r, &side(false));
        assert!(r.kinds.iter().any(|k| k == "document"), "{:?}", r.kinds);
    }
    #[test]
    fn weak_one_word_matches_are_gated_on_the_indexes_and_ranked_last_in_the_stores() {
        let subject = Subject::of("hook latency budget", None);
        let as_things = subject.named_as_things("hook latency budget");
        let passage = |text: &str| {
            Hit::found(
                StoreKind::Sessions,
                Passage {
                    text: text.into(),
                    ..Default::default()
                },
                None,
            )
        };
        let full = "The hook latency stays inside its budget.";
        let weak = "The hook moved to a new folder.";
        let mut on_index = [passage(full), passage(weak)];
        for hit in &mut on_index {
            let text = hit.passage.text.clone();
            weigh(hit, &subject, &as_things, &text, true);
        }
        assert!(
            on_index[0].on_subject,
            "a passage about the subject is offered"
        );
        assert!(!on_index[1].on_subject, "a one-word match is not padded in");
        let mut in_store = passage(weak);
        weigh(&mut in_store, &subject, &as_things, weak, false);
        assert!(in_store.on_subject, "a store orders, never drops");
        assert!(in_store.relevance < on_index[0].relevance);
    }
    #[test]
    fn hyphenated_words_are_also_read_joined() {
        let terms = vec!["laptop".to_owned(), "hand".to_owned()];
        let (spelled, new) = joined_forms("the 27 Oct laptop hand-off", &terms);
        assert_eq!(new, vec!["handoff"]);
        assert_eq!(spelled, vec!["laptop", "handoff"]);
        let (same, none) = joined_forms("surface laptop", &terms);
        assert!(none.is_empty());
        assert_eq!(same, terms);
    }
    fn strong_hit(path: &str, text: &str) -> Hit {
        let mut hit = Hit::found(
            StoreKind::Namespace,
            Passage {
                path: path.into(),
                text: text.into(),
                ..Default::default()
            },
            None,
        );
        hit.relevance = Some(1.0);
        hit
    }
    #[test]
    fn other_names_come_from_compounds_the_found_passages_share() {
        let terms = vec!["lantern".to_owned(), "cogs".to_owned(), "gears".to_owned()];
        let pass = Pass {
            hits: vec![
                strong_hit(
                    "a.md",
                    "Lantern gears is what the team calls the SpinnerGears kit.",
                ),
                strong_hit(
                    "b.md",
                    "lantern gears: see spinnergears and its gearsmith tool",
                ),
                strong_hit("c.md", "lantern gears, the gearsmith"),
                strong_hit("d.md", "lanterngears written joined"),
                strong_hit("e.md", "lanterngears again"),
            ],
            subjects: Vec::new(),
            total: 5,
        };
        let found = aliases(std::slice::from_ref(&pass), &[], &terms);
        let names: Vec<&str> = found.iter().map(|(w, _)| w.as_str()).collect();
        assert_eq!(names, vec!["gearsmith", "spinnergears"], "{found:?}");
        // The compound's other half stands for the word beside it in the question.
        assert_eq!(found[1].1, vec!["gears", "cogs"]);
        // A plain join of two adjacent question words is a spelling, not another name.
        assert!(!names.contains(&"cogsgears"));
    }
    #[test]
    fn a_widening_stands_beside_the_first_reading() {
        let first = Pass {
            hits: (0..4)
                .map(|n| strong_hit(&format!("first{n}"), "x"))
                .collect(),
            subjects: Vec::new(),
            total: 4,
        };
        let mut wide = Pass {
            hits: vec![strong_hit("wide0", "x"), strong_hit("first0", "x")],
            subjects: Vec::new(),
            total: 2,
        };
        for hit in &mut wide.hits {
            hit.pass = 1;
        }
        let (hits, total) = merge(vec![first, wide]);
        let order: Vec<&str> = hits.iter().map(|h| h.passage.path.as_str()).collect();
        assert_eq!(order, vec!["first0", "wide0", "first1", "first2", "first3"]);
        assert_eq!(total, 5, "the passage both readings found counts once");
    }
    #[test]
    fn a_thin_answer_says_it_found_little_and_what_it_could_not_search() {
        use std::fs;
        let home = tempfile::tempdir().unwrap();
        let sources = super::super::Sources::under_home(home.path());
        let write = |path: &std::path::Path, text: &str| {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        };
        write(&sources.names, r#"[{"canonical":"Lorengine"}]"#);
        write(
            &sources.runs.join("lorengine/2026-10-09_shadow/OUTCOME.md"),
            "# Shadow copies\n\n## Outcome\nShadow copies of campaign records leave the kernel.\n",
        );
        for n in 0..6 {
            write(
                &sources
                    .runs
                    .join(format!("lorengine/2026-10-1{n}_kernel{n}/OUTCOME.md")),
                &format!("# Kernel {n}\n\n## Outcome\nThe kernel keeps part {n}.\n"),
            );
        }
        let folder = home.path().join("stores");
        super::super::update(&folder, &sources, &StoreKind::STORES).unwrap();
        let side = SpokenSide {
            identity: crate::source_readers::CallerIdentity::Worker,
            allowed: false,
            reason: "worker".into(),
        };
        let asked = |question: &str| {
            ask_in(
                &folder,
                &collections::Indexes::default(),
                &Names::load(&sources.names),
                &AskRequest {
                    question: question.into(),
                    today: Some(day("2026-10-29")),
                    limit: 10,
                    ..Default::default()
                },
                &side,
            )
            .unwrap()
        };
        let thin = asked("shadow copies kernel");
        let note = thin
            .notes
            .iter()
            .find(|n| n.contains("found little"))
            .unwrap_or_else(|| panic!("{:?}", thin.notes));
        assert!(note.contains("voice notes (withheld"), "{note}");
        assert!(
            note.contains("namespace (its index is not built)"),
            "{note}"
        );
        assert!(
            !thin.interpretation.stores.contains(&StoreKind::Namespace),
            "no namespace index: none added"
        );
        // Rare words nothing holds beside one common word several passages hold: a weak match,
        // cut to a few, with the words nothing matched named.
        let weak = asked("campaign kernel zorblax quuxite frobnitz");
        assert!(weak.hits.len() <= 2, "{:?}", weak.hits.len());
        let note = weak
            .notes
            .iter()
            .find(|n| n.contains("found little"))
            .unwrap_or_else(|| panic!("{:?}", weak.notes));
        assert!(note.contains("zorblax"), "{note}");
        assert!(
            !weak.notes.iter().any(|n| n.contains("raise -n")),
            "{:?}",
            weak.notes
        );
        let nonsense = asked("zorblax quantum teapot");
        assert!(nonsense.hits.is_empty());
        assert!(nonsense.notes.iter().any(|n| n.contains("found little")));
        assert!(nonsense.lines().iter().any(|l| l == "no passage matches"));
    }
    #[test]
    fn code_takes_turns_with_other_passages_and_at_most_half_the_places() {
        let hit = |path: &str| {
            Hit::found(
                StoreKind::Namespace,
                Passage {
                    path: path.into(),
                    ..Default::default()
                },
                None,
            )
        };
        let paths = |hits: Vec<Hit>| hits.into_iter().map(|h| h.passage.path).collect::<Vec<_>>();
        let main = || vec![hit("m1"), hit("m2"), hit("m3")];
        let code = || vec![hit("c1"), hit("c2"), hit("c3"), hit("c4")];
        assert_eq!(
            paths(interleave(main(), code(), 4, false)),
            ["m1", "c1", "m2", "c2"]
        );
        assert_eq!(
            paths(interleave(main(), code(), 4, true)),
            ["c1", "m1", "c2", "m2"]
        );
        // When one list runs out the other fills the answer.
        assert_eq!(
            paths(interleave(vec![hit("m1")], code(), 4, false)),
            ["m1", "c1", "c2", "c3"]
        );
        assert_eq!(paths(interleave(main(), Vec::new(), 2, true)), ["m1", "m2"]);
    }

    #[test]
    fn code_words_keep_what_routes_the_question_and_drop_its_shape() {
        assert_eq!(
            code_words("the script that checks a campaign pack's outcome before launch"),
            ["script", "checks", "campaign", "pack", "outcome", "launch"]
        );
        assert!(code_words("what did he say this week").is_empty());
    }

    #[test]
    fn a_store_lists_the_full_match_first() {
        use std::fs;
        let home = tempfile::tempdir().unwrap();
        let sources = super::super::Sources::under_home(home.path());
        let write = |path: &std::path::Path, text: &str| {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        };
        write(&sources.names, r#"[{"canonical":"Lorengine"}]"#);
        let runs = &sources.runs;
        for (n, word) in ["shadow", "copies", "kernel", "rule"].iter().enumerate() {
            write(
                &runs.join(format!("lorengine/2026-10-2{n}_other{n}/OUTCOME.md")),
                &format!("# Other work {n}\n\n## Outcome\nThe {word} of the planner moves to a new place.\n"),
            );
        }
        // The full match is the oldest: date never lifts a weaker passage over it.
        write(
            &runs.join("lorengine/2026-10-09_shadow/OUTCOME.md"),
            "# Shadow copies\n\n## Outcome\nShadow copies of campaign records leave the kernel; the copy rule drops them.\n",
        );
        let folder = home.path().join("stores");
        super::super::update(&folder, &sources, &[StoreKind::Campaigns]).unwrap();
        let side = SpokenSide {
            identity: crate::source_readers::CallerIdentity::Worker,
            allowed: false,
            reason: "worker".into(),
        };
        let answer = ask_in(
            &folder,
            &collections::Indexes::default(),
            &Names::load(&sources.names),
            &AskRequest {
                question: "shadow copies kernel rule".into(),
                stores: vec![StoreKind::Campaigns],
                today: Some(day("2026-10-29")),
                limit: 20,
                ..Default::default()
            },
            &side,
        )
        .unwrap();
        assert!(
            answer.hits[0].passage.path.contains("2026-10-09_shadow"),
            "{:#?}",
            answer
                .hits
                .iter()
                .map(|h| &h.passage.path)
                .collect::<Vec<_>>()
        );
        assert_eq!(answer.total, answer.hits.len());
    }
}
