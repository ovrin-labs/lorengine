//! `lorengine contradictions`: pairs his stated words of a period (voice passages and ledger
//! entries, decision entries) with rule-file passages on the same subject that lean the other way.
//! The output is candidates with both sources, never verdicts: a reader opens both and decides.
//!
//! Today's technique: words near a shared subject are read for opposed poles (shared/private,
//! local/cloud, keep/remove, allow/forbid); a pair needs two subjects each side leans opposite ways on.
use super::{
    db::{self, Db, Passage},
    decisions,
    text::{self, Names},
    SpokenSide, StoreKind,
};
use crate::{Error, Result};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

/// Opposed poles: a name, words leaning one way, words leaning the other (today's setting).
pub const POLES: &[(&str, &[&str], &[&str])] = &[
    (
        "shared or private",
        &[
            "shared",
            "share",
            "shares",
            "sharing",
            "once",
            "single",
            "symlink",
            "symlinking",
            "symlinked",
            "link",
            "linking",
            "linked",
            "common",
            "reuse",
            "reused",
            "reuses",
        ],
        &["private", "own", "separate", "isolated"],
    ),
    (
        "local or cloud",
        &["local", "locally", "offline"],
        &["cloud", "online", "hosted", "remote"],
    ),
    (
        "keep or remove",
        &[
            "keep",
            "keeps",
            "kept",
            "preserve",
            "preserved",
            "retain",
            "retained",
        ],
        &[
            "delete",
            "deleted",
            "remove",
            "removed",
            "prune",
            "pruned",
            "discard",
            "discarded",
        ],
    ),
    (
        "allow or forbid",
        &[
            "allow",
            "allowed",
            "allows",
            "enable",
            "enabled",
            "welcome",
            "permitted",
        ],
        &[
            "forbid",
            "forbidden",
            "banned",
            "refuse",
            "refused",
            "disable",
            "disabled",
            "never",
        ],
    ),
];
/// Words on either side of a pole word that it is read as leaning on (today's setting).
pub const WINDOW: usize = 4;
/// Subjects both sides must lean opposite ways on (today's setting).
pub const MIN_SHARED: usize = 2;
/// Pairs kept per passage on either side, so one passage cannot fill the list (today's setting).
const PER_PASSAGE: usize = 2;

fn normal(word: &str) -> String {
    let w = word.to_lowercase();
    let mapped = match w.as_str() {
        "target" | "targets" | "folder" | "folders" | "directory" | "directories" | "dir"
        | "dirs" => "folder",
        "build" | "builds" | "building" | "built" | "compile" | "compiles" | "compiled"
        | "compiling" | "cargo" => "build",
        "disk" | "disc" | "disks" | "discs" | "storage" => "disk",
        "agent" | "agents" | "worker" | "workers" | "swarm" | "swarms" => "agent",
        "model" | "models" => "model",
        "test" | "tests" | "testing" | "tested" => "test",
        _ => "",
    };
    if !mapped.is_empty() {
        return mapped.to_owned();
    }
    for suffix in ["ing", "ed", "es", "s"] {
        if w.len() > suffix.len() + 3 && w.ends_with(suffix) {
            return w[..w.len() - suffix.len()].to_owned();
        }
    }
    w
}

fn pole_of(word: &str) -> Option<(usize, usize)> {
    POLES.iter().enumerate().find_map(|(group, (_, a, b))| {
        if a.contains(&word) {
            Some((group, 0))
        } else if b.contains(&word) {
            Some((group, 1))
        } else {
            None
        }
    })
}

/// A passage read for subjects and leanings.
struct Reading {
    subjects: BTreeSet<String>,
    /// (group, subject) -> lean: positive toward the first pole, negative toward the second.
    lean: BTreeMap<(usize, String), i32>,
    /// (group, subject) -> pole words seen near it.
    words: BTreeMap<(usize, String), BTreeSet<String>>,
}

fn read(text_body: &str) -> Reading {
    let raw = text::words(text_body);
    let tokens: Vec<(String, Option<(usize, usize)>)> =
        raw.iter().map(|w| (normal(w), pole_of(w))).collect();
    let is_subject = |t: &str, pole: Option<(usize, usize)>| {
        pole.is_none()
            && t.len() >= 3
            && !text::is_stopword(t)
            && !t.chars().all(|c| c.is_ascii_digit())
    };
    let subjects: BTreeSet<String> = tokens
        .iter()
        .filter(|(t, p)| is_subject(t, *p))
        .map(|(t, _)| t.clone())
        .collect();
    let mut lean: BTreeMap<(usize, String), i32> = BTreeMap::new();
    let mut words: BTreeMap<(usize, String), BTreeSet<String>> = BTreeMap::new();
    for (at, (_, pole)) in tokens.iter().enumerate() {
        let Some((group, side)) = pole else { continue };
        let lo = at.saturating_sub(WINDOW);
        let hi = (at + WINDOW + 1).min(tokens.len());
        let near: BTreeSet<&String> = tokens[lo..hi]
            .iter()
            .filter(|(t, p)| is_subject(t, *p))
            .map(|(t, _)| t)
            .collect();
        for subject in near {
            *lean.entry((*group, subject.clone())).or_default() += if *side == 0 { 1 } else { -1 };
            words
                .entry((*group, subject.clone()))
                .or_default()
                .insert(raw[at].clone());
        }
    }
    Reading {
        subjects,
        lean,
        words,
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Side {
    pub store: String,
    #[serde(flatten)]
    pub passage: Passage,
    pub excerpt: String,
    pub leaning: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Candidate {
    pub score: f64,
    pub question: String,
    pub opposed_on: Vec<String>,
    pub shared: Vec<String>,
    pub his: Side,
    pub rule: Side,
}

#[derive(Debug, Clone, Serialize)]
pub struct Report {
    pub since: String,
    pub his_passages: usize,
    pub rule_passages: usize,
    pub candidates: Vec<Candidate>,
    pub notes: Vec<String>,
    pub milliseconds: u128,
}

/// Score, his passage, rule passage, opposed subjects, shared subjects, pole questions.
type Found = (f64, usize, usize, Vec<String>, Vec<String>, BTreeSet<usize>);

fn load(db: &Db, kinds: &[&str], since: Option<&str>) -> Result<Vec<Passage>> {
    let marks = kinds
        .iter()
        .enumerate()
        .map(|(i, _)| format!("?{}", i + 1))
        .collect::<Vec<_>>();
    let mut sql = format!(
        "SELECT {} FROM passages p WHERE p.kind IN ({})",
        db::passage_columns(db)?,
        marks.join(",")
    );
    let mut values: Vec<String> = kinds.iter().map(|k| k.to_string()).collect();
    if let Some(since) = since {
        values.push(since.to_owned());
        sql.push_str(&format!(" AND p.date >= ?{}", values.len()));
    }
    sql.push_str(" ORDER BY p.date, p.time, p.path, p.line");
    let mut statement = db.connection.prepare(&sql).map_err(db::sql)?;
    let rows = statement
        .query_map(rusqlite::params_from_iter(values.iter()), db::passage_row)
        .map_err(db::sql)?;
    let mut passages: Vec<Passage> = rows
        .collect::<std::result::Result<_, _>>()
        .map_err(db::sql)?;
    for passage in &mut passages {
        passage.indexed_blake3 = super::source::indexed_fingerprint(db, &passage.path);
    }
    Ok(passages)
}

/// An excerpt of a passage around the first of the given words.
fn around(body: &str, words: &BTreeSet<String>) -> String {
    let lower = body.to_lowercase();
    let at = words
        .iter()
        .filter_map(|w| {
            lower.match_indices(w.as_str()).find(|(i, _)| {
                let before = lower[..*i].chars().next_back();
                let after = lower[i + w.len()..].chars().next();
                before.is_none_or(|c| !c.is_alphanumeric())
                    && after.is_none_or(|c| !c.is_alphanumeric())
            })
        })
        .map(|(i, _)| i)
        .min()
        .unwrap_or(0);
    let mut start = at.saturating_sub(200);
    while !body.is_char_boundary(start) {
        start -= 1;
    }
    let mut end = (at + 200).min(body.len());
    while !body.is_char_boundary(end) {
        end += 1;
    }
    let mut out = String::new();
    if start > 0 {
        out.push('…');
    }
    out.push_str(&text::clip(&body[start..end], 420));
    if end < body.len() && !out.ends_with('…') {
        out.push('…');
    }
    out
}

/// Finds candidate pairs since a date. Extra rule files (an archived copy, a fixture) are read for
/// this run only and never written to a store.
pub fn contradictions(
    stores_dir: &Path,
    names: &Names,
    since: &str,
    extra_rules: &[PathBuf],
    limit: usize,
    spoken: &SpokenSide,
) -> Result<Report> {
    let started = std::time::Instant::now();
    if text::parse_iso(since).is_none() {
        return Err(Error::InvalidInput(format!(
            "--since is YYYY-MM-DD, not {since:?}"
        )));
    }
    if !spoken.allowed {
        return Ok(Report {
            since: since.into(),
            his_passages: 0,
            rule_passages: 0,
            candidates: Vec::new(),
            notes: vec!["contradictions withheld for this caller".into()],
            milliseconds: started.elapsed().as_millis(),
        });
    }
    let mut notes = Vec::new();
    let mut his: Vec<(StoreKind, Passage)> = Vec::new();
    if spoken.allowed {
        match super::open_for(stores_dir, StoreKind::Voice, spoken)? {
            Some(db) => his.extend(
                load(&db, &["passage", "ledger"], Some(since))?
                    .into_iter()
                    .map(|p| (StoreKind::Voice, p)),
            ),
            None => notes.push("voice store not built yet: run `lorengine stores update`".into()),
        }
    } else {
        notes.push(format!("voice store withheld: {}", spoken.reason));
    }
    let mut rules: Vec<(String, Passage)> = Vec::new();
    match Db::open_read(&StoreKind::Decisions.file(stores_dir))? {
        Some(db) => {
            his.extend(
                load(&db, &["decision"], Some(since))?
                    .into_iter()
                    .map(|p| (StoreKind::Decisions, p)),
            );
            rules.extend(
                load(&db, &["agents", "memory", "skill"], None)?
                    .into_iter()
                    .map(|p| ("decisions".to_owned(), p)),
            );
        }
        None => notes.push("decisions store not built yet: run `lorengine stores update`".into()),
    }
    for path in extra_rules {
        let name = path.display().to_string();
        let passages = decisions::rule_file(names, path, "rule-file", &name, "rule")?;
        rules.extend(passages.into_iter().map(|p| ("given".to_owned(), p)));
    }

    let his_read: Vec<Reading> = his.iter().map(|(_, p)| read(&p.text)).collect();
    let rule_read: Vec<Reading> = rules.iter().map(|(_, p)| read(&p.text)).collect();
    // Inverse document frequency over both sides.
    let mut df: HashMap<&str, usize> = HashMap::new();
    for r in his_read.iter().chain(rule_read.iter()) {
        for s in &r.subjects {
            *df.entry(s.as_str()).or_default() += 1;
        }
    }
    let n = (his_read.len() + rule_read.len()).max(1) as f64;
    let idf = |s: &str| (n / *df.get(s).unwrap_or(&1) as f64).ln().max(0.1);
    // Index rule leanings by (group, subject, sign).
    let mut index: HashMap<(usize, &str, bool), Vec<usize>> = HashMap::new();
    for (i, r) in rule_read.iter().enumerate() {
        for ((group, subject), lean) in &r.lean {
            if *lean != 0 {
                index
                    .entry((*group, subject.as_str(), *lean > 0))
                    .or_default()
                    .push(i);
            }
        }
    }
    // A pair: subjects near opposed leaning words on both sides, each side leaning on balance.
    // Subjects are paired within one question of poles, never mixed across questions.
    let mut pairs: HashMap<(usize, usize, usize), BTreeSet<String>> = HashMap::new();
    for (h, r) in his_read.iter().enumerate() {
        for ((group, subject), lean) in &r.lean {
            if *lean == 0 {
                continue;
            }
            for &rule in index
                .get(&(*group, subject.as_str(), *lean < 0))
                .into_iter()
                .flatten()
            {
                pairs
                    .entry((h, rule, *group))
                    .or_default()
                    .insert(subject.clone());
            }
        }
    }
    let mut found: Vec<Found> = Vec::new();
    for ((h, rule, group), opposed) in pairs {
        let groups = BTreeSet::from([group]);
        // The same subject: at least two subjects lean opposite ways, so one shared word is not enough.
        if opposed.len() < MIN_SHARED {
            continue;
        }
        let shared: Vec<String> = his_read[h]
            .subjects
            .intersection(&rule_read[rule].subjects)
            .cloned()
            .collect();
        let norm = |r: &Reading| {
            r.subjects
                .iter()
                .map(|s| idf(s).powi(2))
                .sum::<f64>()
                .sqrt()
        };
        let cosine = shared.iter().map(|s| idf(s).powi(2)).sum::<f64>()
            / (norm(&his_read[h]) * norm(&rule_read[rule])).max(f64::EPSILON);
        // More distinct leaning words on each side is a firmer opposition than one stray word.
        let leaning_words = |r: &Reading| {
            groups
                .iter()
                .flat_map(|g| opposed.iter().map(move |s| (*g, s.clone())))
                .filter_map(|key| r.words.get(&key))
                .flatten()
                .collect::<BTreeSet<_>>()
                .len()
                .max(1) as f64
        };
        let firmness = (leaning_words(&his_read[h]) * leaning_words(&rule_read[rule])).sqrt();
        let score: f64 =
            opposed.iter().map(|s| idf(s)).sum::<f64>() * (1.0 + 4.0 * cosine) * firmness;
        found.push((
            score,
            h,
            rule,
            opposed.into_iter().collect(),
            shared,
            groups,
        ));
    }
    found.sort_by(|a, b| {
        b.0.partial_cmp(&a.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then((a.1, a.2).cmp(&(b.1, b.2)))
    });
    let mut per_his: HashMap<usize, usize> = HashMap::new();
    let mut per_rule: HashMap<usize, usize> = HashMap::new();
    let mut candidates = Vec::new();
    let mut kept: Vec<(usize, usize)> = Vec::new();
    for (score, h, rule, opposed, shared, groups) in found {
        if candidates.len() >= limit.max(1) {
            break;
        }
        // Overlapping passages of one source (windows of one spoken segment) against the same
        // rule passage are one candidate: the better-scored stands.
        if kept
            .iter()
            .any(|&(k, r)| r == rule && his[k].0 == his[h].0 && his[k].1.overlaps(&his[h].1))
        {
            continue;
        }
        let a = per_his.entry(h).or_default();
        let b = per_rule.entry(rule).or_default();
        if *a >= PER_PASSAGE || *b >= PER_PASSAGE {
            continue;
        }
        *a += 1;
        *b += 1;
        kept.push((h, rule));
        let leaning = |reading: &Reading| -> BTreeSet<String> {
            groups
                .iter()
                .flat_map(|g| opposed.iter().map(move |s| (*g, s.clone())))
                .filter_map(|key| reading.words.get(&key))
                .flatten()
                .cloned()
                .collect()
        };
        let his_words = leaning(&his_read[h]);
        let rule_words = leaning(&rule_read[rule]);
        let (store, his_passage) = &his[h];
        let (rule_store, rule_passage) = &rules[rule];
        candidates.push(Candidate {
            score: (score * 100.0).round() / 100.0,
            question: groups
                .iter()
                .map(|g| POLES[*g].0)
                .collect::<Vec<_>>()
                .join(", "),
            opposed_on: opposed,
            shared: shared.into_iter().take(12).collect(),
            his: Side {
                store: store.name().into(),
                excerpt: around(&his_passage.text, &his_words),
                leaning: his_words.into_iter().collect(),
                passage: his_passage.clone(),
            },
            rule: Side {
                store: rule_store.clone(),
                excerpt: around(&rule_passage.text, &rule_words),
                leaning: rule_words.into_iter().collect(),
                passage: rule_passage.clone(),
            },
        });
    }
    Ok(Report {
        since: since.to_owned(),
        his_passages: his.len(),
        rule_passages: rules.len(),
        candidates,
        notes,
        milliseconds: started.elapsed().as_millis(),
    })
}

fn cite(p: &Passage) -> String {
    let mut out = if p.line > 0 {
        format!("{}:{}", p.path, p.line)
    } else {
        p.path.clone()
    };
    if !p.locator.is_empty() && p.kind != "decision" {
        out.push_str(&format!(" [{}]", text::clip(&p.locator, 100)));
    }
    out
}

impl Report {
    pub fn lines(&self) -> Vec<String> {
        let mut out = vec![format!(
            "candidates since {}: his passages {}, rule passages {}; each pair shares a subject and leans the other way; open both sources before calling it a contradiction",
            self.since, self.his_passages, self.rule_passages
        )];
        if self.candidates.is_empty() {
            out.push("no candidate".into());
        }
        for (i, c) in self.candidates.iter().enumerate() {
            let h = &c.his.passage;
            let r = &c.rule.passage;
            out.push(format!(
                "candidate {} (score {}): {} on {}; he leans {}; the rule leans {}",
                i + 1,
                c.score,
                c.question,
                c.opposed_on.join(", "),
                c.his.leaning.join("/"),
                c.rule.leaning.join("/")
            ));
            out.push(format!(
                "  he: {} {} {}/{} {}: {} -- {}",
                h.date.as_deref().unwrap_or("undated"),
                h.time.as_deref().unwrap_or(""),
                c.his.store,
                h.kind,
                h.reference,
                c.his.excerpt,
                cite(h)
            ));
            out.push(format!(
                "  rule: {} {}: {} -- {}",
                r.kind,
                r.reference,
                c.rule.excerpt,
                cite(r)
            ));
        }
        out.extend(self.notes.iter().map(|n| format!("note: {n}")));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn leanings_read_near_subjects() {
        let his = read("he talked about sim linking a build folder so that his swarm would only have to build once");
        let rule = read(
            "the cargo home is the task's own copy, and the target folder is private to the task",
        );
        assert!(his.lean.get(&(0, "folder".into())).is_some_and(|l| *l > 0));
        assert!(rule.lean.get(&(0, "folder".into())).is_some_and(|l| *l < 0));
    }
}
