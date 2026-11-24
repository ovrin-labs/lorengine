//! The campaigns store: every campaign folder under the runs folder (a folder holding OUTCOME.md or
//! DEPLOYMENT_ORDER.md that is not inside another campaign) with its dates, declared close, verdict,
//! outcome, result lines, rows served, faults, deferred items and tasks with their reports.
use super::{stamp, text, Passage, Scanner, Sources, Unit};
use crate::Result;
use regex::Regex;
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    sync::OnceLock,
};

/// Folders never searched for campaigns: source trees, build output, fixtures and copies (today's setting).
pub const PRUNED: &[&str] = &[
    ".git",
    "target",
    "node_modules",
    "vendor",
    "cargo-home",
    "fixtures",
    "tests",
    "candidate",
    "evidence",
    "generations",
    "__pycache__",
];
/// Entries a campaign's last-activity walk reads at most (today's setting).
const ACTIVITY_ENTRIES: usize = 3000;
/// Lines of faults or deferred items kept per campaign (today's setting).
const LINES_PER_KIND: usize = 30;

pub(crate) struct CampaignScanner {
    runs: PathBuf,
}

impl CampaignScanner {
    pub fn new(sources: &Sources) -> Self {
        Self {
            runs: sources.runs.clone(),
        }
    }
}

/// Levels below a folder searched for a campaign of its own before a state record makes the
/// folder itself one (today's setting).
const NESTED_DEPTH: usize = 4;

fn has_kernel(dir: &Path) -> bool {
    dir.join("OUTCOME.md").is_file() || dir.join("DEPLOYMENT_ORDER.md").is_file()
}

/// Whether a campaign's kernel record stands in a folder below `dir`.
fn holds_campaign(dir: &Path, depth: usize) -> bool {
    if depth == 0 {
        return false;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    entries.filter_map(|e| e.ok()).any(|entry| {
        let name = entry.file_name().to_string_lossy().into_owned();
        !name.starts_with('.')
            && !PRUNED.contains(&name.as_str())
            && entry.file_type().is_ok_and(|t| t.is_dir())
            && (has_kernel(&entry.path()) || holds_campaign(&entry.path(), depth - 1))
    })
}

/// A campaign folder: its outcome or deployment order, or a campaign kept by its state record
/// alone (`STATE_OF_PLAY.md`, `status.md`) when no campaign of its own stands below it, so a
/// programme folder never hides the campaigns it holds.
fn is_campaign(dir: &Path) -> bool {
    has_kernel(dir)
        || ((dir.join("STATE_OF_PLAY.md").is_file() || dir.join("status.md").is_file())
            && !holds_campaign(dir, NESTED_DEPTH))
}

/// Campaign folders under `runs`, as paths relative to it, outermost only.
pub fn discover(runs: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![runs.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut children = Vec::new();
        let mut source_tree = false;
        for entry in entries.filter_map(|e| e.ok()) {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name == "Cargo.toml" || name == ".git" {
                source_tree = true;
            }
            if name.starts_with('.') || PRUNED.contains(&name.as_str()) {
                continue;
            }
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                children.push(entry.path());
            }
        }
        if dir != runs && is_campaign(&dir) {
            if let Ok(relative) = dir.strip_prefix(runs) {
                out.push(relative.to_string_lossy().into_owned());
            }
            continue;
        }
        if source_tree {
            continue;
        }
        stack.extend(children);
    }
    out.sort();
    out
}

impl Scanner for CampaignScanner {
    fn units(&self) -> Result<Vec<Unit>> {
        Ok(discover(&self.runs)
            .into_iter()
            .map(|key| {
                let dir = self.runs.join(&key);
                let mut parts = vec![stamp(&dir)];
                let mut entries: Vec<(String, String)> = std::fs::read_dir(&dir)
                    .ok()
                    .into_iter()
                    .flatten()
                    .filter_map(|e| e.ok())
                    .map(|e| {
                        (
                            e.file_name().to_string_lossy().into_owned(),
                            stamp(&e.path()),
                        )
                    })
                    .collect();
                entries.sort();
                for sub in ["reports", "reviews", "reports/chief"] {
                    parts.push(stamp(&dir.join(sub)));
                }
                parts.extend(entries.into_iter().map(|(n, s)| format!("{n}={s}")));
                Unit {
                    key,
                    fingerprint: blake3::hash(parts.join("|").as_bytes())
                        .to_hex()
                        .to_string(),
                }
            })
            .collect())
    }

    fn parse(&self, unit: &str) -> Result<Vec<Passage>> {
        Ok(read_campaign(&self.runs, unit).passages())
    }
}

/// What a campaign folder says about itself.
#[derive(Debug, Clone, Default)]
pub struct Campaign {
    pub dir: PathBuf,
    pub project: String,
    pub name: String,
    pub first: Option<String>,
    pub last: Option<String>,
    pub close: Option<(String, String, u32)>,
    pub verdict: Option<Verdict>,
    pub stopped: bool,
    pub outcome: Option<(String, String, u32)>,
    pub results: Vec<(String, String, u32)>,
    pub rows: Vec<String>,
    pub rows_at: Option<(String, u32)>,
    pub faults: Vec<(String, String, u32)>,
    pub deferred: Vec<(String, String, u32)>,
    pub tasks: Vec<Task>,
}

/// A verdict word, the line it came from, and where that line is.
#[derive(Debug, Clone, Default)]
pub struct Verdict {
    pub word: String,
    pub line_text: String,
    pub path: String,
    pub line: u32,
}

#[derive(Debug, Clone, Default)]
pub struct Task {
    pub id: String,
    pub what: String,
    pub path: String,
    pub line: u32,
    pub report: Option<String>,
}

fn read(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > 4 << 20 {
        return None;
    }
    std::fs::read_to_string(path).ok()
}

fn row_ids() -> &'static Regex {
    static IDS: OnceLock<Regex> = OnceLock::new();
    IDS.get_or_init(|| {
        Regex::new(
            r"\b(?:OUT-[A-Z]+-\d{2,4}|T\d{3,4}-\d{3}|[A-Z][A-Z0-9]*(?:-[A-Z0-9]+)*-R\d{2})\b",
        )
        .expect("a fixed, valid pattern")
    })
}

fn task_row() -> &'static Regex {
    static TASK: OnceLock<Regex> = OnceLock::new();
    TASK.get_or_init(|| {
        Regex::new(r"^\|\s*`?(T\d{2,4}[A-Za-z0-9]*)`?\s*\|(.*)$").expect("a fixed, valid pattern")
    })
}

/// Today's verdict words, most specific first.
pub fn verdict_word(line: &str) -> Option<&'static str> {
    let lower = line.to_lowercase();
    let word = |w: &str| {
        lower.match_indices(w).any(|(at, _)| {
            let before = lower[..at].chars().next_back();
            let after = lower[at + w.len()..].chars().next();
            before.is_none_or(|c| !c.is_alphanumeric())
                && after.is_none_or(|c| !c.is_alphanumeric())
        })
    };
    if word("not met") || word("unmet") {
        Some("not met")
    } else if word("partly met") || word("partly") || word("partially met") {
        Some("partly met")
    } else if lower.contains("ready_for_final_acceptance") || word("ready for final acceptance") {
        Some("ready for final acceptance")
    } else if word("met") {
        Some("met")
    } else if word("failed") || word("fail") {
        Some("failed")
    } else if word("passed") || word("pass") {
        Some("passed")
    } else if word("accepted") {
        Some("accepted")
    } else {
        None
    }
}

fn date_from_name(name: &str) -> Option<String> {
    let last = name.rsplit('/').next().unwrap_or(name);
    if let Some(date) = last.get(0..10).and_then(text::parse_iso) {
        return Some(text::iso(date));
    }
    let digits = last.get(0..8)?;
    if digits.chars().all(|c| c.is_ascii_digit()) {
        let iso = format!("{}-{}-{}", &digits[0..4], &digits[4..6], &digits[6..8]);
        return text::parse_iso(&iso).map(text::iso);
    }
    None
}

fn activity(dir: &Path) -> (Option<std::time::SystemTime>, Option<std::time::SystemTime>) {
    let mut first = None::<std::time::SystemTime>;
    let mut last = None::<std::time::SystemTime>;
    let mut seen = 0usize;
    let mut stack = vec![(dir.to_path_buf(), 0usize)];
    while let Some((folder, depth)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.filter_map(|e| e.ok()) {
            seen += 1;
            if seen > ACTIVITY_ENTRIES {
                return (first, last);
            }
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let Ok(meta) = entry.metadata() else { continue };
            if let Ok(time) = meta.modified() {
                if meta.is_file() {
                    first = Some(first.map_or(time, |f| f.min(time)));
                }
                last = Some(last.map_or(time, |l| l.max(time)));
            }
            if meta.is_dir()
                && depth < 2
                && !name.starts_with('.')
                && !PRUNED.contains(&name.as_ref())
            {
                stack.push((entry.path(), depth + 1));
            }
        }
    }
    (first, last)
}

fn section(body: &str, wanted: &[&str]) -> Option<(usize, Vec<(usize, String)>)> {
    let mut inside = None;
    let mut lines = Vec::new();
    for (index, line) in body.lines().enumerate() {
        if let Some(title) = line.strip_prefix("## ") {
            if inside.is_some() {
                break;
            }
            let lower = title.to_lowercase();
            if wanted.iter().any(|w| lower.starts_with(w)) {
                inside = Some(index + 1);
            }
            continue;
        }
        if inside.is_some() {
            lines.push((index + 1, line.to_owned()));
        }
    }
    inside.map(|at| (at, lines))
}

/// Reads one campaign folder.
pub fn read_campaign(runs: &Path, relative: &str) -> Campaign {
    let dir = runs.join(relative);
    let (project, name) = relative
        .split_once('/')
        .map(|(p, n)| (p.to_owned(), n.to_owned()))
        .unwrap_or_else(|| (relative.to_owned(), relative.to_owned()));
    let mut campaign = Campaign {
        dir: dir.clone(),
        project,
        name,
        stopped: dir.join("STOP").exists(),
        ..Campaign::default()
    };
    let outcome_path = dir.join("OUTCOME.md");
    let order_path = dir.join("DEPLOYMENT_ORDER.md");
    let outcome_body = read(&outcome_path);
    let order_body = read(&order_path);
    // A campaign kept by its state record alone states its outcome there, if anywhere.
    let state_path = dir.join("STATE_OF_PLAY.md");
    let state_body = read(&state_path);
    let close_path = dir.join("CLOSE.json");
    let close: Option<Value> = read(&close_path).and_then(|b| serde_json::from_str(&b).ok());

    // Dates: the folder's own date, else the declaration, else the earliest file; last activity.
    let (earliest, latest) = activity(&dir);
    let string = |v: &Option<Value>, k: &str| {
        v.as_ref()
            .and_then(|v| v.get(k))
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    campaign.first = date_from_name(relative)
        .or_else(|| string(&close, "declared_at").and_then(|d| d.get(0..10).map(str::to_owned)))
        .or_else(|| earliest.map(|t| text::iso(text::file_date(t).0)));
    let mut last = latest.map(|t| text::iso(text::file_date(t).0));
    for key in ["actual_close", "closed_at"] {
        if let Some(day) = string(&close, key).and_then(|d| d.get(0..10).and_then(text::parse_iso))
        {
            let day = text::iso(day);
            if last.as_ref().is_none_or(|l| *l < day) {
                last = Some(day);
            }
        }
    }
    if let (Some(first), Some(l)) = (&campaign.first, &last) {
        if l < first {
            last = Some(first.clone());
        }
    }
    campaign.last = last;

    // Declared close.
    if let Some(value) = &close {
        let mut said = Vec::new();
        if let Some(wave) = value.get("last_wave") {
            said.push(format!("last wave {wave}"));
        }
        if let Some(at) = string(&close, "expected_close") {
            said.push(format!(
                "expected {}",
                at.replace('T', " ").chars().take(16).collect::<String>()
            ));
        }
        if let Some(at) = string(&close, "actual_close").or_else(|| string(&close, "closed_at")) {
            said.push(format!(
                "closed {}",
                at.replace('T', " ").chars().take(16).collect::<String>()
            ));
        }
        if !said.is_empty() {
            campaign.close = Some((said.join(", "), close_path.display().to_string(), 1));
        }
        for key in ["verdict", "status", "state"] {
            let Some(v) = value.get(key) else { continue };
            let said = match v {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            let word = verdict_word(&said).unwrap_or("recorded").to_owned();
            let body = read(&close_path).unwrap_or_default();
            let line = body
                .lines()
                .position(|l| l.contains(&format!("\"{key}\"")))
                .map_or(1, |i| i as u32 + 1);
            campaign.verdict = Some(Verdict {
                word,
                line_text: text::clip(&said, 240),
                path: close_path.display().to_string(),
                line,
            });
            break;
        }
    }

    // Verdict from the closing papers, in order of authority.
    let mut papers = vec![
        dir.join("reports/chief/CLOSING_VERDICT.md"),
        dir.join("CLOSING_VERDICT.md"),
        dir.join("RETROSPECTIVE.md"),
        dir.join("FINAL_ACCEPTANCE_PACKET.md"),
    ];
    let mut reviews: Vec<PathBuf> = std::fs::read_dir(dir.join("reviews"))
        .ok()
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            let n = p
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_lowercase();
            n.ends_with(".md")
                && (n.contains("final") || n.contains("verdict") || n.contains("clos"))
        })
        .collect();
    reviews.sort();
    papers.extend(reviews);
    if campaign.verdict.is_none() {
        'papers: for paper in &papers {
            let Some(body) = read(paper) else { continue };
            for (index, line) in body.lines().take(80).enumerate() {
                let lower = line.to_lowercase();
                let about = ["verdict", "outcome", "status", "closed", "result:"]
                    .iter()
                    .any(|w| lower.contains(w));
                if let (true, Some(word)) = (about, verdict_word(line)) {
                    campaign.verdict = Some(Verdict {
                        word: word.into(),
                        line_text: text::clip(line.trim_start_matches(['#', ' ', '-', '*']), 240),
                        path: paper.display().to_string(),
                        line: index as u32 + 1,
                    });
                    break 'papers;
                }
            }
        }
    }

    // A campaign carried into another folder, or one whose log closed it without a verdict.
    if campaign.verdict.is_none() {
        let resumed = dir.join("RESUMED_AS.md");
        if let Some(body) = read(&resumed) {
            if let Some((index, line)) =
                body.lines().enumerate().find(|(_, l)| !l.trim().is_empty())
            {
                campaign.verdict = Some(Verdict {
                    word: "resumed elsewhere".into(),
                    line_text: text::clip(line.trim_start_matches(['#', ' ']), 240),
                    path: resumed.display().to_string(),
                    line: index as u32 + 1,
                });
            }
        }
    }
    if campaign.verdict.is_none() {
        let log = dir.join("status.md");
        if let Some(body) = read(&log) {
            let lines: Vec<&str> = body.lines().collect();
            let from = lines.len().saturating_sub(5);
            if let Some((index, line)) = lines[from..].iter().enumerate().rev().find(|(_, l)| {
                let lower = l.to_lowercase();
                lower.contains(" closed") || lower.contains("paused")
            }) {
                campaign.verdict = Some(Verdict {
                    word: "closed without a verdict".into(),
                    line_text: text::clip(line, 240),
                    path: log.display().to_string(),
                    line: (from + index) as u32 + 1,
                });
            }
        }
    }

    // Outcome sentence and result lines.
    for (path, body) in [
        (&outcome_path, &outcome_body),
        (&order_path, &order_body),
        (&state_path, &state_body),
    ] {
        let Some(body) = body else { continue };
        if campaign.outcome.is_none() {
            if let Some((_, lines)) = section(
                body,
                &["outcome", "campaign summary", "summary", "goal", "purpose"],
            ) {
                let mut paragraph = lines
                    .iter()
                    .skip_while(|(_, l)| l.trim().is_empty())
                    .take_while(|(_, l)| !l.trim().is_empty());
                if let Some((line, first)) = paragraph.next() {
                    let mut said = first.trim().to_owned();
                    for (_, more) in paragraph {
                        said.push(' ');
                        said.push_str(more.trim());
                    }
                    campaign.outcome = Some((
                        text::clip(&said, 600),
                        path.display().to_string(),
                        *line as u32,
                    ));
                }
            }
        }
        if campaign.results.is_empty() {
            if let Some((_, lines)) = section(body, &["result"]) {
                for (line, said) in lines {
                    let trimmed = said.trim();
                    let cells: Vec<&str> = trimmed
                        .trim_matches('|')
                        .split('|')
                        .map(str::trim)
                        .collect();
                    let numbered_row = trimmed.starts_with('|')
                        && cells.first().is_some_and(|c| {
                            !c.is_empty() && c.chars().all(|ch| ch.is_ascii_digit())
                        });
                    let numbered_item = trimmed.split_once(". ").is_some_and(|(n, _)| {
                        !n.is_empty() && n.chars().all(|c| c.is_ascii_digit())
                    });
                    if numbered_row {
                        campaign.results.push((
                            cells[1..].join(" — "),
                            path.display().to_string(),
                            line as u32,
                        ));
                    } else if numbered_item {
                        campaign.results.push((
                            trimmed.to_owned(),
                            path.display().to_string(),
                            line as u32,
                        ));
                    }
                }
            }
        }
        if campaign.tasks.is_empty() {
            for (index, line) in body.lines().enumerate() {
                if let Some(found) = task_row().captures(line.trim()) {
                    let id = found.get(1).map_or("", |m| m.as_str()).to_owned();
                    let rest: Vec<&str> = found
                        .get(2)
                        .map_or("", |m| m.as_str())
                        .split('|')
                        .map(str::trim)
                        .filter(|c| !c.is_empty())
                        .collect();
                    campaign.tasks.push(Task {
                        id,
                        what: rest.join(" — "),
                        path: path.display().to_string(),
                        line: index as u32 + 1,
                        report: None,
                    });
                }
            }
        }
    }
    if campaign.outcome.is_none() {
        if let Some((path, body)) = [(&outcome_path, &outcome_body), (&order_path, &order_body)]
            .into_iter()
            .find_map(|(p, b)| b.as_ref().map(|b| (p, b)))
        {
            if let Some((index, line)) = body
                .lines()
                .enumerate()
                .find(|(_, l)| !l.trim().is_empty() && !l.starts_with('#') && !l.contains(':'))
            {
                campaign.outcome = Some((
                    text::clip(line, 400),
                    path.display().to_string(),
                    index as u32 + 1,
                ));
            }
        }
    }

    // Rows served.
    let mut rows: Vec<String> = Vec::new();
    for (path, body) in [
        (&outcome_path, &outcome_body),
        (&order_path, &order_body),
        (&state_path, &state_body),
    ] {
        let Some(body) = body else { continue };
        for (index, line) in body.lines().enumerate() {
            for found in row_ids().find_iter(line) {
                let id = found.as_str().to_owned();
                if !rows.contains(&id) {
                    if campaign.rows_at.is_none() {
                        campaign.rows_at = Some((path.display().to_string(), index as u32 + 1));
                    }
                    rows.push(id);
                }
            }
        }
    }
    campaign.rows = rows;

    // Faults and deferred items.
    let mut fault_files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .ok()
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            let n = p
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_uppercase();
            n.contains("FAULT") && p.is_file()
        })
        .collect();
    fault_files.sort();
    let mut fault_sources: Vec<PathBuf> = papers.clone();
    fault_sources.extend(fault_files);
    for path in &fault_sources {
        let Some(body) = read(path) else { continue };
        for (index, line) in body.lines().enumerate() {
            let lower = line.to_lowercase();
            if campaign.faults.len() < LINES_PER_KIND
                && lower.contains("fault")
                && !line.starts_with('#')
            {
                campaign.faults.push((
                    text::clip(line, 400),
                    path.display().to_string(),
                    index as u32 + 1,
                ));
            }
        }
    }
    let mut deferred_sources = vec![outcome_path.clone(), order_path.clone()];
    deferred_sources.extend(papers.iter().cloned());
    for path in &deferred_sources {
        let Some(body) = read(path) else { continue };
        for (index, line) in body.lines().enumerate() {
            if campaign.deferred.len() < LINES_PER_KIND
                && line.to_lowercase().contains("defer")
                && !line.starts_with('#')
            {
                campaign.deferred.push((
                    text::clip(line, 400),
                    path.display().to_string(),
                    index as u32 + 1,
                ));
            }
        }
    }

    // Task reports.
    let reports = report_files(&dir);
    if campaign.tasks.is_empty() {
        for report in &reports {
            let n = report
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            if let Some(id) = n.split(['_', '.', '-']).next().filter(|id| task_id(id)) {
                if !campaign.tasks.iter().any(|t| t.id == id) {
                    campaign.tasks.push(Task {
                        id: id.to_owned(),
                        what: n.trim_end_matches(".md").replace('_', " "),
                        path: report.display().to_string(),
                        line: 1,
                        report: Some(report.display().to_string()),
                    });
                }
            }
        }
    }
    for task in &mut campaign.tasks {
        if task.report.is_some() {
            continue;
        }
        task.report = reports
            .iter()
            .find(|p| {
                let n = p.file_name().unwrap_or_default().to_string_lossy();
                n.strip_prefix(task.id.as_str())
                    .is_some_and(|rest| rest.starts_with(['_', '.', '-']))
            })
            .map(|p| p.display().to_string())
            .or_else(|| {
                let own = dir.join("work").join(&task.id).join("REPORT.md");
                own.is_file().then(|| own.display().to_string())
            });
    }
    campaign
}

fn task_id(word: &str) -> bool {
    word.len() >= 3
        && word.starts_with('T')
        && word[1..].chars().take(2).all(|c| c.is_ascii_digit())
}

fn report_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![(dir.join("reports"), 0usize)];
    while let Some((folder, depth)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.filter_map(|e| e.ok()) {
            let path = entry.path();
            if path.is_dir() && depth < 1 {
                stack.push((path, depth + 1));
            } else if path.extension().is_some_and(|x| x == "md") {
                out.push(path);
            }
        }
    }
    out.sort();
    out
}

impl Campaign {
    /// The campaign's passages for the store.
    pub fn passages(&self) -> Vec<Passage> {
        let project = text::project_key(&self.project);
        let base = Passage {
            indexed_blake3: None,
            author: None,
            projects: vec![project],
            date: self.first.clone(),
            date_end: self.last.clone().or(self.first.clone()),
            reference: format!("{}/{}", self.project, self.name),
            ..Passage::default()
        };
        let mut out = Vec::new();
        let at = |p: &str, l: u32| (p.to_owned(), l);
        let main_source = self
            .outcome
            .as_ref()
            .map(|(_, p, l)| at(p, *l))
            .unwrap_or_else(|| at(&self.dir.display().to_string(), 0));

        let verdict = match &self.verdict {
            Some(v) => format!("{} ({})", v.word, v.line_text),
            None if self.stopped => "none recorded; STOP present".into(),
            None => "none recorded".into(),
        };
        let close = self
            .close
            .as_ref()
            .map_or("none declared".to_owned(), |(c, _, _)| c.clone());
        let (path, line) = self
            .verdict
            .as_ref()
            .map(|v| at(&v.path, v.line))
            .unwrap_or_else(|| main_source.clone());
        out.push(Passage {
            indexed_blake3: None,
            author: None,
            kind: "campaign".into(),
            category: self
                .verdict
                .as_ref()
                .map_or("none".into(), |v| v.word.clone()),
            standing: if self.stopped {
                "stopped".into()
            } else {
                String::new()
            },
            text: format!(
                "{} campaign {}: {} to {}; close: {}; verdict: {}; outcome: {}",
                self.project,
                self.name,
                self.first.as_deref().unwrap_or("?"),
                self.last.as_deref().unwrap_or("?"),
                close,
                verdict,
                self.outcome
                    .as_ref()
                    .map_or("not stated".into(), |(o, _, _)| text::clip(o, 300)),
            ),
            path,
            line,
            locator: self
                .close
                .as_ref()
                .map(|(_, p, _)| format!("close {p}"))
                .unwrap_or_default(),
            ..base.clone()
        });
        if let Some((said, path, line)) = &self.outcome {
            out.push(Passage {
                indexed_blake3: None,
                author: None,
                kind: "outcome".into(),
                text: said.clone(),
                path: path.clone(),
                line: *line,
                ..base.clone()
            });
        }
        for (said, path, line) in &self.results {
            out.push(Passage {
                indexed_blake3: None,
                author: None,
                kind: "result".into(),
                text: said.clone(),
                path: path.clone(),
                line: *line,
                ..base.clone()
            });
        }
        if let (false, Some((path, line))) = (self.rows.is_empty(), &self.rows_at) {
            out.push(Passage {
                indexed_blake3: None,
                author: None,
                kind: "rows".into(),
                text: format!("rows served: {}", self.rows.join(", ")),
                path: path.clone(),
                line: *line,
                ..base.clone()
            });
        }
        for (kind, items) in [("fault", &self.faults), ("deferred", &self.deferred)] {
            for (said, path, line) in items {
                out.push(Passage {
                    indexed_blake3: None,
                    author: None,
                    kind: kind.into(),
                    text: said.clone(),
                    path: path.clone(),
                    line: *line,
                    ..base.clone()
                });
            }
        }
        for task in &self.tasks {
            out.push(Passage {
                indexed_blake3: None,
                author: None,
                kind: "task".into(),
                reference: format!("{}/{} {}", self.project, self.name, task.id),
                text: format!(
                    "{}: {}; report: {}",
                    task.id,
                    text::clip(&task.what, 300),
                    task.report.as_deref().unwrap_or("none found")
                ),
                path: task.report.clone().unwrap_or_else(|| task.path.clone()),
                line: if task.report.is_some() { 1 } else { task.line },
                ..base.clone()
            });
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn verdict_words() {
        assert_eq!(verdict_word("Verdict: not met."), Some("not met"));
        assert_eq!(verdict_word("Outcome partly met"), Some("partly met"));
        assert_eq!(
            verdict_word("Status: **READY_FOR_FINAL_ACCEPTANCE**"),
            Some("ready for final acceptance")
        );
        assert_eq!(verdict_word("closed on the declared wave"), None);
        assert_eq!(verdict_word("the metric"), None);
    }
    #[test]
    fn row_ids_found() {
        let ids: Vec<&str> = row_ids()
            .find_iter(
                "OUT-QROC-001 and T661-250, RW-01-R10, OD-2026-10-16-04-R02, OD-2026-10-16-04",
            )
            .map(|m| m.as_str())
            .collect();
        assert_eq!(
            ids,
            vec![
                "OUT-QROC-001",
                "T661-250",
                "RW-01-R10",
                "OD-2026-10-16-04-R02"
            ]
        );
    }
    #[test]
    fn a_state_record_alone_makes_a_campaign_unless_it_holds_campaigns() {
        let runs = tempfile::tempdir().unwrap();
        let write = |relative: &str, body: &str| {
            let path = runs.path().join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, body).unwrap();
        };
        write("lorengine/2026-10-20_kernel/OUTCOME.md", "# Kernel\n");
        write(
            "zerde/2026-10-21_state/STATE_OF_PLAY.md",
            "# State\n\n## Outcome\nThe record holds.\n",
        );
        write("qroc/2026-10-22_log/status.md", "- 22 Oct: wave 1 closed\n");
        // A programme folder with a state record and campaigns of its own below it.
        write("qream/2026-10-23_programme/status.md", "- programme log\n");
        write("qream/2026-10-23_programme/p01_fix/OUTCOME.md", "# Fix\n");
        write(
            "qream/2026-10-23_programme/packs/p02/DEPLOYMENT_ORDER.md",
            "# Order\n",
        );
        let mut found = discover(runs.path());
        found.sort();
        assert_eq!(
            found,
            vec![
                "lorengine/2026-10-20_kernel",
                "qream/2026-10-23_programme/p01_fix",
                "qream/2026-10-23_programme/packs/p02",
                "qroc/2026-10-22_log",
                "zerde/2026-10-21_state",
            ]
        );
        let state = read_campaign(runs.path(), "zerde/2026-10-21_state");
        assert!(state
            .outcome
            .is_some_and(|(o, _, _)| o.contains("The record holds")));
    }
}
