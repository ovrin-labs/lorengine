//! Recorded tool activity in native transcripts (Claude Code and Codex), read as data.
//!
//! Nothing recorded is executed, expanded or interpolated. A path is taken only where it is
//! literal, and a relative one only against a recorded working directory that is still certain.
//! A call is an edit, write or read only when its recorded outcome says it succeeded; a call that
//! failed, or whose outcome is missing, stays a mention.
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet, HashSet, VecDeque},
    io::BufRead,
    path::{Component, Path, PathBuf},
};
use time::{Date, PrimitiveDateTime, Time, UtcOffset};

/// What a recorded call did to a path, weakest first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Operation {
    Mention,
    Read,
    Edit,
    Write,
    Delete,
}
impl Operation {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Mention => "mention",
            Self::Read => "read",
            Self::Edit => "edit",
            Self::Write => "write",
            Self::Delete => "delete",
        }
    }
    /// Ranking weight of an episode's evidence: changes first, then reads, then mentions.
    pub fn weight(self) -> u8 {
        match self {
            Self::Edit | Self::Write | Self::Delete => 3,
            Self::Read => 2,
            Self::Mention => 1,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Touch {
    pub path: PathBuf,
    pub operation: Operation,
    /// One-based transcript line of the call.
    pub line: usize,
    /// The call's UTC instant (`YYYY-MM-DDTHH:MM:SSZ`).
    pub at: Option<String>,
}

/// Everything one transcript records about where its session worked.
#[derive(Clone, Debug, Default)]
pub struct Activity {
    pub touches: Vec<Touch>,
    /// Recorded working directories.
    pub cwds: BTreeSet<PathBuf>,
    /// Absolute paths named in the session's own prompts (hand-over files).
    pub named: BTreeSet<PathBuf>,
    /// Earliest and latest recorded UTC instants.
    pub first: Option<String>,
    pub last: Option<String>,
    /// The session id the harness recorded (`claude:<id>` or `codex:<id>`), if any.
    pub session: Option<String>,
    /// The agent's own words: its first and last substantial messages, in transcript order.
    /// A person's turn is never an excerpt.
    pub excerpts: Vec<Excerpt>,
}

/// One message the agent wrote, whitespace collapsed and bounded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Excerpt {
    /// One-based transcript line of the message.
    pub line: usize,
    pub at: Option<String>,
    pub text: String,
}

/// Lines longer than this are hashed by the caller but not parsed (today's setting).
pub const MAX_LINE: usize = 64 << 20;
/// Distinct touches kept per transcript (today's setting).
pub const MAX_TOUCHES: usize = 8192;
/// Paths named in prompts kept per transcript (today's setting).
const MAX_NAMED: usize = 64;
/// Agent messages kept per transcript: the first ones and the last ones (today's settings).
const EXCERPTS_FIRST: usize = 2;
const EXCERPTS_LAST: usize = 4;
/// An agent message shorter than this says too little to stand for the session; a longer one is
/// cut at this many characters (today's settings).
const EXCERPT_MIN_CHARS: usize = 60;
const EXCERPT_MAX_CHARS: usize = 1200;

/// A timestamp's parts: its day, its clock if written, and its zone if written.
fn stamp_parts(stamp: &str) -> Option<(Date, Option<Time>, Option<UtcOffset>)> {
    let day = crate::query_stores::text::parse_iso(stamp.get(..10)?)?;
    let rest = stamp.get(10..).unwrap_or_default();
    let Some(clock) = rest.strip_prefix('T').or_else(|| rest.strip_prefix(' ')) else {
        return Some((day, None, None));
    };
    let number = |s: Option<&str>| s.and_then(|s| s.parse::<u8>().ok());
    let time = match (
        number(clock.get(0..2)),
        number(clock.get(3..5)),
        number(clock.get(6..8)),
    ) {
        (Some(h), Some(m), Some(s)) => Time::from_hms(h, m, s).ok(),
        _ => None,
    };
    let Some(time) = time else {
        return Some((day, None, None));
    };
    let zone = clock
        .get(8..)
        .unwrap_or_default()
        .trim_start_matches(|c: char| c == '.' || c.is_ascii_digit());
    let offset = if zone.starts_with(['Z', 'z']) {
        Some(UtcOffset::UTC)
    } else if let (Some(sign), Some(h), Some(m)) = (
        zone.chars().next().filter(|c| matches!(c, '+' | '-')),
        number(zone.get(1..3)),
        number(zone.get(4..6)).or(number(zone.get(3..5))),
    ) {
        let sign = if sign == '-' { -1 } else { 1 };
        UtcOffset::from_hms(sign * h as i8, sign * m as i8, 0).ok()
    } else {
        None
    };
    Some((day, Some(time), offset))
}

/// A Unix time in milliseconds as a UTC instant (`YYYY-MM-DDTHH:MM:SSZ`).
pub fn utc_of_ms(ms: i64) -> Option<String> {
    time::OffsetDateTime::from_unix_timestamp(ms.div_euclid(1000))
        .ok()
        .map(utc_text)
}

fn utc_text(at: time::OffsetDateTime) -> String {
    let at = at.to_offset(UtcOffset::UTC);
    format!(
        "{}T{:02}:{:02}:{:02}Z",
        crate::query_stores::text::iso(at.date()),
        at.hour(),
        at.minute(),
        at.second()
    )
}

/// A recorded clock as a fixed-width UTC instant (`YYYY-MM-DDTHH:MM:SSZ`), which sorts as text.
/// A clock written without a zone is read as UTC; a bare day has no instant.
pub fn utc_instant(stamp: &str) -> Option<String> {
    let (day, time, offset) = stamp_parts(stamp)?;
    Some(utc_text(
        PrimitiveDateTime::new(day, time?).assume_offset(offset.unwrap_or(UtcOffset::UTC)),
    ))
}

/// The zone a clock was written in, if it names one.
pub fn stamp_offset(stamp: &str) -> Option<UtcOffset> {
    stamp_parts(stamp)?.2
}

/// A timestamp's calendar day in the given offset. A day or a clock without a zone keeps its
/// own day: it is already local to whoever wrote it.
pub fn local_day(stamp: &str, offset: UtcOffset) -> Option<String> {
    let (day, time, zone) = stamp_parts(stamp)?;
    let (Some(time), Some(zone)) = (time, zone) else {
        return Some(crate::query_stores::text::iso(day));
    };
    let at = PrimitiveDateTime::new(day, time)
        .assume_offset(zone)
        .to_offset(offset);
    Some(crate::query_stores::text::iso(at.date()))
}

/// The UTC instants bounding one calendar day in the given offset: `[start, end)`.
pub fn day_bounds(day: &str, offset: UtcOffset) -> Option<(String, String)> {
    let date = crate::query_stores::text::parse_iso(day)?;
    let start = PrimitiveDateTime::new(date, Time::MIDNIGHT).assume_offset(offset);
    Some((utc_text(start), utc_text(start + time::Duration::days(1))))
}

/// The machine's offset now; UTC when it cannot be read safely.
pub fn machine_offset() -> UtcOffset {
    UtcOffset::current_local_offset().unwrap_or(UtcOffset::UTC)
}

/// Normalise a literal path. No expansion, interpolation, home or glob; `..` is lexical.
pub fn literal_path(value: &str, cwd: Option<&Path>) -> Option<PathBuf> {
    if value.is_empty()
        || value.len() > 4096
        || value.contains("://")
        || value
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || "$`*?{}[];|&<>~\\\"'".contains(c))
    {
        return None;
    }
    let path = Path::new(value);
    let path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.filter(|c| c.is_absolute())?.join(path)
    };
    let mut clean = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => (),
            Component::ParentDir => {
                clean.pop();
            }
            other => clean.push(other.as_os_str()),
        }
    }
    (clean.is_absolute() && clean.parent().is_some()).then_some(clean)
}

// ---- shell words -------------------------------------------------------------------------------

#[derive(Debug, Default)]
struct Word {
    text: String,
    /// False once an unquoted expansion, glob, home or substitution character appears.
    literal: bool,
}

#[derive(Debug, Default)]
struct Simple {
    words: Vec<Word>,
    /// Redirection targets: (written, word).
    redirects: Vec<(bool, Word)>,
    depth: usize,
}

/// Split recorded shell text into simple commands. A here-document ends the reading at the end
/// of its line: its body is data, and what follows it cannot be placed with certainty.
fn simple_commands(command: &str) -> Vec<Simple> {
    struct Lexer {
        out: Vec<Simple>,
        current: Simple,
        word: Option<Word>,
        redirect: Option<bool>,
        drop_next: bool,
        depth: usize,
    }
    impl Lexer {
        fn word(&mut self) -> &mut Word {
            self.word.get_or_insert_with(|| Word {
                literal: true,
                ..Default::default()
            })
        }
        fn finish(&mut self) {
            if let Some(w) = self.word.take() {
                if std::mem::take(&mut self.drop_next) {
                    return;
                }
                match self.redirect.take() {
                    Some(written) => self.current.redirects.push((written, w)),
                    None => self.current.words.push(w),
                }
            }
        }
        fn end(&mut self) {
            self.finish();
            // A redirection with no target names nothing.
            self.redirect = None;
            self.current.depth = self.depth;
            self.out.push(std::mem::take(&mut self.current));
        }
    }
    let mut lex = Lexer {
        out: Vec::new(),
        current: Simple::default(),
        word: None,
        redirect: None,
        drop_next: false,
        depth: 0,
    };
    let mut heredoc = false;
    let mut chars = command.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                let w = lex.word();
                for q in chars.by_ref() {
                    if q == '\'' {
                        break;
                    }
                    w.text.push(q);
                }
            }
            '"' => {
                let w = lex.word();
                while let Some(q) = chars.next() {
                    match q {
                        '"' => break,
                        '\\' => {
                            if let Some(n) = chars.next() {
                                w.text.push(n);
                            }
                        }
                        '$' | '`' => {
                            w.literal = false;
                            w.text.push(q);
                        }
                        _ => w.text.push(q),
                    }
                }
            }
            '\\' => match chars.next() {
                Some('\n') | None => (),
                Some(n) => lex.word().text.push(n),
            },
            '#' if lex.word.is_none() => {
                for n in chars.by_ref() {
                    if n == '\n' {
                        break;
                    }
                }
                lex.end();
                if heredoc {
                    return lex.out;
                }
            }
            ' ' | '\t' => lex.finish(),
            '&' if chars.peek() == Some(&'>') => {
                // `&>` and `&>>` write both streams to the next word.
                lex.finish();
                chars.next();
                if chars.peek() == Some(&'>') {
                    chars.next();
                }
                lex.redirect = Some(true);
            }
            ';' | '&' | '|' | '\n' | '(' | ')' => {
                lex.end();
                if heredoc && c == '\n' {
                    return lex.out;
                }
                match c {
                    '(' => lex.depth += 1,
                    ')' => lex.depth = lex.depth.saturating_sub(1),
                    _ => (),
                }
            }
            '<' | '>' => {
                // A descriptor number written just before the operator belongs to it.
                if lex.word.as_ref().is_some_and(|w| {
                    w.literal && !w.text.is_empty() && w.text.chars().all(|d| d.is_ascii_digit())
                }) {
                    lex.word = None;
                }
                lex.finish();
                if chars.peek() == Some(&'(') {
                    // Process substitution: its inside is another command.
                    continue;
                }
                if c == '<' && chars.peek() == Some(&'<') {
                    chars.next();
                    if chars.peek() == Some(&'<') {
                        // A here-string's word is data.
                        chars.next();
                    } else {
                        heredoc = true;
                        if chars.peek() == Some(&'-') {
                            chars.next();
                        }
                    }
                    lex.drop_next = true;
                    continue;
                }
                while matches!(chars.peek(), Some('>' | '|')) {
                    chars.next();
                }
                if chars.peek() == Some(&'&') {
                    // Descriptor duplication names no file.
                    chars.next();
                    while chars
                        .peek()
                        .is_some_and(|d| d.is_ascii_digit() || *d == '-')
                    {
                        chars.next();
                    }
                    continue;
                }
                lex.redirect = Some(c == '>');
            }
            _ => {
                let w = lex.word();
                if matches!(c, '$' | '`' | '*' | '?' | '[' | '{' | '}')
                    || c == '~' && w.text.is_empty()
                {
                    w.literal = false;
                }
                w.text.push(c);
            }
        }
    }
    lex.end();
    lex.out
}

/// Programs whose path arguments are read.
const READERS: &[&str] = &[
    "cat",
    "head",
    "tail",
    "less",
    "more",
    "bat",
    "wc",
    "grep",
    "rg",
    "jq",
    "diff",
    "cmp",
    "nl",
    "sha256sum",
    "b3sum",
    "md5sum",
    "file",
    "stat",
    "awk",
    "sort",
    "uniq",
    "cut",
    "strings",
    "xxd",
    "od",
    "column",
    "sed",
];
/// Programs whose first operand is a pattern or script.
const PATTERN_FIRST: &[&str] = &["sed", "awk", "grep", "egrep", "fgrep", "rg", "jq", "perl"];
/// Wrappers that run another program; their arguments are mentions.
const WRAPPERS: &[&str] = &[
    "sudo",
    "env",
    "nice",
    "ionice",
    "taskset",
    "timeout",
    "flock",
    "time",
    "nohup",
    "command",
    "exec",
    "stdbuf",
    "systemd-run",
    "xargs",
    "watch",
];

fn file_like(text: &str) -> bool {
    if text.contains('/') {
        return !text.contains(':') && text != "/";
    }
    // A bare name counts only with a short alphanumeric extension and no version shape.
    let Some((stem, extension)) = text.rsplit_once('.') else {
        return false;
    };
    !stem.is_empty()
        && !stem.starts_with('-')
        && (1..=8).contains(&extension.len())
        && extension.chars().all(|c| c.is_ascii_alphanumeric())
        && extension.chars().any(|c| c.is_ascii_alphabetic())
        && !text.contains(':')
}

/// Path touches in recorded shell text, resolved against a recorded directory that a `cd` in
/// the same text may move. A `cd` that cannot be followed makes every later relative path
/// unknown; absolute paths stay certain.
pub fn shell_touches(command: &str, cwd: Option<&Path>) -> Vec<(PathBuf, Operation)> {
    let mut found = Vec::new();
    let mut cwd = cwd.filter(|c| c.is_absolute()).map(Path::to_path_buf);
    for simple in simple_commands(command) {
        let mut words = simple.words.iter().peekable();
        // Leading assignments (`NAME=value`) set the environment, not a program.
        while words.peek().is_some_and(|w| {
            w.text.split_once('=').is_some_and(|(k, _)| {
                !k.is_empty() && k.chars().all(|c| c.is_alphanumeric() || c == '_')
            })
        }) {
            words.next();
        }
        let Some(program) = words.next() else {
            for (written, target) in &simple.redirects {
                push_word(
                    &mut found,
                    target,
                    cwd.as_deref(),
                    redirect_operation(*written),
                );
            }
            continue;
        };
        let name = program.text.rsplit('/').next().unwrap_or_default();
        if matches!(name, "cd" | "pushd" | "popd") {
            let target = words.find(|w| !w.text.starts_with('-'));
            cwd = match (name, target) {
                ("cd" | "pushd", Some(t)) if t.literal && simple.depth == 0 => {
                    literal_path(&t.text, cwd.as_deref()).filter(|_| t.text != "-")
                }
                _ => None,
            };
            continue;
        }
        let mut args: Vec<&Word> = words.collect();
        let in_place = match name {
            "sed" => args
                .iter()
                .any(|w| w.text.starts_with("-i") || w.text == "--in-place"),
            "perl" => args
                .iter()
                .any(|w| w.text.starts_with("-pi") || w.text.starts_with("-i")),
            _ => false,
        };
        if PATTERN_FIRST.contains(&name) {
            // The pattern or script is not a path: the word after `-e`, else the first operand.
            if let Some(at) = args
                .iter()
                .position(|w| matches!(w.text.as_str(), "-e" | "--regexp" | "--expression"))
            {
                if at + 1 < args.len() {
                    args.remove(at + 1);
                }
            } else if let Some(at) = args.iter().position(|w| !w.text.starts_with('-')) {
                args.remove(at);
            }
        }
        let operation = if WRAPPERS.contains(&name) {
            Operation::Mention
        } else if in_place {
            Operation::Edit
        } else if READERS.contains(&name) {
            Operation::Read
        } else if name == "tee" {
            Operation::Write
        } else if name == "rm" {
            Operation::Delete
        } else {
            Operation::Mention
        };
        let last = args.len().saturating_sub(1);
        for (n, arg) in args.iter().enumerate() {
            let operation = match name {
                "cp" | "install" if n == last && n > 0 => Operation::Write,
                "cp" | "install" => Operation::Read,
                "mv" if n == last && n > 0 => Operation::Write,
                "mv" => Operation::Delete,
                _ => operation,
            };
            push_word(&mut found, arg, cwd.as_deref(), operation);
        }
        for (written, target) in &simple.redirects {
            push_word(
                &mut found,
                target,
                cwd.as_deref(),
                redirect_operation(*written),
            );
        }
    }
    found
}

/// Whether recorded shell text changes its own working directory anywhere.
fn moves_directory(command: &str) -> bool {
    simple_commands(command).iter().any(|simple| {
        simple
            .words
            .iter()
            .find(|w| {
                !w.text.split_once('=').is_some_and(|(k, _)| {
                    !k.is_empty() && k.chars().all(|c| c.is_alphanumeric() || c == '_')
                })
            })
            .is_some_and(|w| matches!(w.text.as_str(), "cd" | "pushd" | "popd"))
    })
}

/// Recorded paths under a retired namespace root, rebased to the root that replaced it. The
/// table is the namespace manifest's own; a root retired without a successor maps to nothing.
pub fn rebase(path: &Path, retired: &[(PathBuf, Option<PathBuf>)]) -> Option<PathBuf> {
    for (old, new) in retired {
        if let Ok(rest) = path.strip_prefix(old) {
            return new.as_ref().map(|n| n.join(rest));
        }
    }
    Some(path.to_path_buf())
}

fn redirect_operation(written: bool) -> Operation {
    if written {
        Operation::Write
    } else {
        Operation::Read
    }
}

fn push_word(
    found: &mut Vec<(PathBuf, Operation)>,
    word: &Word,
    cwd: Option<&Path>,
    operation: Operation,
) {
    if !word.literal {
        return;
    }
    let text = if word.text.starts_with('-') {
        match word.text.split_once('=') {
            Some((_, value)) => value,
            None => return,
        }
    } else {
        word.text.as_str()
    };
    if text.starts_with("/dev/") || text.starts_with("/proc/") || !file_like(text) {
        return;
    }
    if let Some(path) = literal_path(text, cwd) {
        found.push((path, operation));
    }
}

// ---- transcript records ------------------------------------------------------------------------

/// A call waiting for its recorded outcome.
struct Pending {
    touches: Vec<(PathBuf, Operation)>,
    line: usize,
    at: Option<String>,
}

struct Reader {
    cwd: Option<PathBuf>,
    activity: Activity,
    pending: BTreeMap<String, Pending>,
    seen: BTreeSet<(PathBuf, Operation, Option<String>)>,
    tail: VecDeque<Excerpt>,
    said: HashSet<blake3::Hash>,
}

fn text(value: Option<&Value>) -> Option<&str> {
    value.and_then(Value::as_str)
}

/// Markers a parsed line must carry; any other line is read for its clock only.
const MARKERS: &[&str] = &[
    "\"tool_use\"",
    "\"tool_result\"",
    "\"cwd\"",
    "\"function_call",
    "\"custom_tool_call",
    "\"item_completed\"",
    "\"user_message\"",
    "\"exec_command_end\"",
    "\"patch_apply_end\"",
    "\"workdir\"",
    "\"assistant\"",
    "\"agent_message\"",
    "\"session_meta\"",
];

impl Reader {
    fn record(&mut self, path: PathBuf, operation: Operation, line: usize, at: Option<String>) {
        if self.activity.touches.len() >= MAX_TOUCHES {
            return;
        }
        if self.seen.insert((path.clone(), operation, at.clone())) {
            self.activity.touches.push(Touch {
                path,
                operation,
                line,
                at,
            });
        }
    }

    fn settle(&mut self, id: &str, success: bool) {
        if let Some(call) = self.pending.remove(id) {
            for (path, operation) in call.touches {
                let operation = if success {
                    operation
                } else {
                    Operation::Mention
                };
                self.record(path, operation, call.line, call.at.clone());
            }
        }
    }

    fn wait(
        &mut self,
        id: &str,
        touches: Vec<(PathBuf, Operation)>,
        line: usize,
        at: Option<String>,
    ) {
        if touches.is_empty() {
            return;
        }
        if id.is_empty() {
            // No id to match an outcome against: a mention only.
            for (path, _) in touches {
                self.record(path, Operation::Mention, line, at.clone());
            }
            return;
        }
        self.pending
            .entry(id.into())
            .or_insert(Pending {
                touches: Vec::new(),
                line,
                at,
            })
            .touches
            .extend(touches);
    }

    /// Keep an agent message as an excerpt: the first few, then a window over the last few.
    fn excerpt(&mut self, line: usize, at: Option<String>, message: &str) {
        let words: Vec<&str> = message.split_whitespace().collect();
        let text = words.join(" ");
        if text.chars().count() < EXCERPT_MIN_CHARS
            || !self.said.insert(blake3::hash(text.as_bytes()))
        {
            return;
        }
        let text = match text.char_indices().nth(EXCERPT_MAX_CHARS - 1) {
            Some((cut, _)) => format!("{}…", &text[..cut]),
            None => text,
        };
        let excerpt = Excerpt { line, at, text };
        if self.activity.excerpts.len() < EXCERPTS_FIRST {
            self.activity.excerpts.push(excerpt);
            return;
        }
        if self.tail.len() == EXCERPTS_LAST {
            self.tail.pop_front();
        }
        self.tail.push_back(excerpt);
    }

    fn named_paths(&mut self, prompt: &str) {
        for token in prompt.split(|c: char| c.is_whitespace() || "`\"'()<>[]{},;".contains(c)) {
            if self.activity.named.len() >= MAX_NAMED {
                return;
            }
            let token = token.trim_end_matches(['.', ':', '!', '?']);
            if token.starts_with('/') {
                if let Some(path) = literal_path(token, None) {
                    self.activity.named.insert(path);
                }
            }
        }
    }

    fn set_cwd(&mut self, dir: Option<&str>) {
        if let Some(dir) = dir.filter(|d| Path::new(d).is_absolute()) {
            if let Some(path) = literal_path(dir, None) {
                self.activity.cwds.insert(path.clone());
                self.cwd = Some(path);
            }
        }
    }

    fn line(&mut self, number: usize, record: &str) {
        let at = clock(record).and_then(utc_instant);
        if let Some(instant) = &at {
            if self.activity.first.as_ref().is_none_or(|d| instant < d) {
                self.activity.first = Some(instant.clone());
            }
            if self.activity.last.as_ref().is_none_or(|d| instant > d) {
                self.activity.last = Some(instant.clone());
            }
        }
        if self.activity.session.is_none() {
            // Claude Code writes the session id on every record; found without parsing.
            if let Some(id) = record
                .find("\"sessionId\":\"")
                .and_then(|at| record.get(at + 13..))
                .and_then(|rest| rest.get(..rest.find('"')?))
                .filter(|id| !id.is_empty())
            {
                self.activity.session = Some(format!("claude:{id}"));
            }
        }
        if !MARKERS.iter().any(|m| record.contains(m)) {
            return;
        }
        let Ok(value) = serde_json::from_str::<Value>(record) else {
            return;
        };
        let payload = value.get("payload").unwrap_or(&value);
        if text(value.get("type")) == Some("session_meta") {
            if let Some(id) = text(payload.get("id")).filter(|id| !id.is_empty()) {
                self.activity.session = Some(format!("codex:{id}"));
            }
        }
        self.set_cwd(text(value.get("cwd")).or(text(payload.get("cwd"))));
        if let Some(content) = value.pointer("/message/content") {
            self.claude(number, &value, content, at);
        } else {
            self.codex(number, payload, at);
        }
    }

    /// Claude Code: `tool_use` blocks in assistant messages, `tool_result` blocks in user ones.
    fn claude(&mut self, line: usize, value: &Value, content: &Value, at: Option<String>) {
        let user = text(value.get("type")) == Some("user")
            && value.get("isMeta").and_then(Value::as_bool) != Some(true);
        let agent = text(value.get("type")) == Some("assistant")
            && text(value.pointer("/message/role")) == Some("assistant");
        let parts: Vec<&Value> = match content {
            Value::Array(parts) => parts.iter().collect(),
            Value::String(said) => {
                if user {
                    self.named_paths(said);
                } else if agent {
                    self.excerpt(line, at, said);
                }
                return;
            }
            _ => return,
        };
        for part in parts {
            match text(part.get("type")) {
                Some("text") if user => {
                    if let Some(prompt) = text(part.get("text")) {
                        self.named_paths(prompt);
                    }
                }
                Some("text") if agent => {
                    if let Some(said) = text(part.get("text")) {
                        self.excerpt(line, at.clone(), said);
                    }
                }
                Some("tool_use") => {
                    let name = text(part.get("name")).unwrap_or_default();
                    let input = part.get("input").unwrap_or(&Value::Null);
                    let id = text(part.get("id")).unwrap_or_default().to_owned();
                    let cwd = self.cwd.clone();
                    let file = |key: &str| {
                        text(input.get(key)).and_then(|p| literal_path(p, cwd.as_deref()))
                    };
                    let touches = match name {
                        "Read" | "NotebookRead" => file("file_path")
                            .or_else(|| file("notebook_path"))
                            .map(|p| vec![(p, Operation::Read)])
                            .unwrap_or_default(),
                        "Write" => file("file_path")
                            .map(|p| vec![(p, Operation::Write)])
                            .unwrap_or_default(),
                        "Edit" | "MultiEdit" | "NotebookEdit" => file("file_path")
                            .or_else(|| file("notebook_path"))
                            .map(|p| vec![(p, Operation::Edit)])
                            .unwrap_or_default(),
                        "Glob" | "Grep" | "LS" => file("path")
                            .map(|p| vec![(p, Operation::Mention)])
                            .unwrap_or_default(),
                        "Bash" => text(input.get("command"))
                            .map(|c| shell_touches(c, cwd.as_deref()))
                            .unwrap_or_default(),
                        _ => Vec::new(),
                    };
                    self.wait(&id, touches, line, at.clone());
                }
                Some("tool_result") => {
                    let id = text(part.get("tool_use_id")).unwrap_or_default().to_owned();
                    // Claude Code writes the error bit only when a call failed.
                    let failed = part.get("is_error").and_then(Value::as_bool) == Some(true)
                        || text(part.get("content"))
                            .is_some_and(|c| c.starts_with("<tool_use_error>"));
                    self.settle(&id, !failed);
                }
                _ => (),
            }
        }
    }

    /// Codex rollouts: completed items and end events carry outcomes; older tool calls are
    /// matched to their outputs by call id.
    fn codex(&mut self, line: usize, payload: &Value, at: Option<String>) {
        let kind = text(payload.get("type")).unwrap_or_default();
        match kind {
            "user_message" => {
                if let Some(prompt) = text(payload.get("message")) {
                    self.named_paths(prompt);
                }
            }
            "message" if text(payload.get("role")) == Some("assistant") => {
                for part in payload
                    .get("content")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    if let Some(said) = text(part.get("text")) {
                        self.excerpt(line, at.clone(), said);
                    }
                }
            }
            "agent_message" => {
                if let Some(said) = text(payload.get("message")) {
                    self.excerpt(line, at, said);
                }
            }
            "item_completed" => {
                let Some(item) = payload.get("item") else {
                    return;
                };
                match text(item.get("type")).unwrap_or_default() {
                    "CommandExecution" | "commandExecution" | "command_execution" => {
                        let success = text(item.get("status")) == Some("completed")
                            && item.get("exit_code").and_then(Value::as_i64) == Some(0);
                        self.command(item, success, line, at);
                    }
                    "FileChange" | "fileChange" | "file_change" => {
                        let success = text(item.get("status")) == Some("completed");
                        self.changes(item.get("changes"), success, line, at);
                    }
                    "ImageView" | "imageView" | "image_view" => {
                        let cwd = self.cwd.clone();
                        if let Some(path) =
                            text(item.get("path")).and_then(|p| literal_path(p, cwd.as_deref()))
                        {
                            self.record(path, Operation::Read, line, at);
                        }
                    }
                    "AgentMessage" | "agentMessage" | "agent_message" => {
                        if let Some(said) = text(item.get("text")) {
                            self.excerpt(line, at, said);
                        }
                    }
                    "UserMessage" | "userMessage" | "user_message" => {
                        for part in item
                            .get("content")
                            .and_then(Value::as_array)
                            .into_iter()
                            .flatten()
                        {
                            if let Some(prompt) = text(part.get("text")) {
                                self.named_paths(prompt);
                            }
                        }
                    }
                    _ => (),
                }
            }
            "exec_command_end" => {
                let success = payload.get("exit_code").and_then(Value::as_i64) == Some(0);
                self.command(payload, success, line, at);
            }
            "patch_apply_end" => {
                let success = payload.get("success").and_then(Value::as_bool) == Some(true);
                self.changes(payload.get("changes"), success, line, at);
            }
            "function_call" | "custom_tool_call" => {
                let name = text(payload.get("name")).unwrap_or_default();
                let name = name.rsplit('.').next().unwrap_or(name);
                let id = text(payload.get("call_id")).unwrap_or_default().to_owned();
                let args = payload
                    .get("arguments")
                    .and_then(Value::as_str)
                    .and_then(|s| serde_json::from_str::<Value>(s).ok())
                    .unwrap_or(Value::Null);
                let base = text(args.get("workdir"))
                    .and_then(|d| literal_path(d, None))
                    .or_else(|| self.cwd.clone());
                let touches = match name {
                    "exec_command" | "shell" | "shell_command" | "local_shell" => {
                        let command = match args.get("cmd").or_else(|| args.get("command")) {
                            Some(Value::String(s)) => Some(s.clone()),
                            Some(Value::Array(words)) => shell_script(words),
                            _ => None,
                        };
                        command
                            .map(|c| shell_touches(&c, base.as_deref()))
                            .unwrap_or_default()
                    }
                    "apply_patch" => text(payload.get("input"))
                        .or(text(args.get("input")))
                        .map(|patch| patch_touches(patch, base.as_deref()))
                        .unwrap_or_default(),
                    "read_file" | "view_image" => text(args.get("path"))
                        .and_then(|p| literal_path(p, base.as_deref()))
                        .map(|p| vec![(p, Operation::Read)])
                        .unwrap_or_default(),
                    _ => Vec::new(),
                };
                self.wait(&id, touches, line, at);
            }
            "function_call_output" | "custom_tool_call_output" => {
                let id = text(payload.get("call_id")).unwrap_or_default().to_owned();
                if self.pending.contains_key(&id) {
                    let success = output_succeeded(payload.get("output"));
                    self.settle(&id, success);
                }
            }
            _ => (),
        }
    }

    fn command(&mut self, item: &Value, success: bool, line: usize, at: Option<String>) {
        let cwd = text(item.get("cwd"))
            .and_then(|d| literal_path(d, None))
            .or_else(|| self.cwd.clone());
        if let Some(dir) = &cwd {
            self.activity.cwds.insert(dir.clone());
        }
        let script = match item.get("command") {
            Some(Value::Array(words)) => shell_script(words),
            Some(Value::String(s)) => Some(s.clone()),
            _ => None,
        };
        // The harness types paths relative to wherever its script moved; after a `cd` only an
        // absolute typed path is certain, and the script is lexed for the rest.
        let moved = script.as_deref().is_some_and(moves_directory);
        let parsed: Vec<&Value> = item
            .get("parsed_cmd")
            .and_then(Value::as_array)
            .map(|a| a.iter().collect())
            .unwrap_or_default();
        let mut lex = parsed.is_empty() || moved;
        let mut touches = Vec::new();
        for entry in &parsed {
            let typed = text(entry.get("path")).filter(|p| !moved || Path::new(p).is_absolute());
            let path = typed.and_then(|p| literal_path(p, cwd.as_deref()));
            match (text(entry.get("type")), path) {
                (Some("read"), Some(path)) => touches.push((path, Operation::Read)),
                (Some("list_files" | "search"), Some(path)) => {
                    touches.push((path, Operation::Mention))
                }
                // A read without a certain path, or a command the harness could not type: lex it.
                (Some("read"), None) | (Some("unknown"), _) => lex = true,
                _ => (),
            }
        }
        if lex {
            if let Some(script) = &script {
                touches.extend(shell_touches(script, cwd.as_deref()));
            }
        }
        for (path, operation) in touches {
            let operation = if success {
                operation
            } else {
                Operation::Mention
            };
            self.record(path, operation, line, at.clone());
        }
    }

    fn changes(&mut self, changes: Option<&Value>, success: bool, line: usize, at: Option<String>) {
        let Some(changes) = changes.and_then(Value::as_object) else {
            return;
        };
        let cwd = self.cwd.clone();
        for (path, change) in changes {
            let Some(path) = literal_path(path, cwd.as_deref()) else {
                continue;
            };
            let (operation, moved) = match text(change.get("type")) {
                Some("add") => (Operation::Write, None),
                Some("delete") => (Operation::Delete, None),
                Some("update") => (
                    Operation::Edit,
                    text(change.get("move_path")).and_then(|p| literal_path(p, cwd.as_deref())),
                ),
                _ if change.get("add").is_some() => (Operation::Write, None),
                _ if change.get("delete").is_some() => (Operation::Delete, None),
                _ => (Operation::Edit, None),
            };
            let operation = if success {
                operation
            } else {
                Operation::Mention
            };
            self.record(path, operation, line, at.clone());
            if let Some(moved) = moved {
                let operation = if success {
                    Operation::Write
                } else {
                    Operation::Mention
                };
                self.record(moved, operation, line, at.clone());
            }
        }
    }
}

/// The script of `bash -lc <script>` style argument vectors, or the words joined plainly.
fn shell_script(words: &[Value]) -> Option<String> {
    let words: Vec<&str> = words.iter().filter_map(Value::as_str).collect();
    let program = words.first()?.rsplit('/').next()?;
    if matches!(program, "bash" | "sh" | "zsh" | "dash") {
        let at = words
            .iter()
            .position(|w| w.starts_with('-') && w.contains('c'))?;
        return words.get(at + 1).map(|s| s.to_string());
    }
    // A plain vector has no shell grammar; quote nothing and keep only literal words.
    Some(
        words
            .iter()
            .map(|w| format!("'{}'", w.replace('\'', "")))
            .collect::<Vec<_>>()
            .join(" "),
    )
}

fn patch_touches(patch: &str, cwd: Option<&Path>) -> Vec<(PathBuf, Operation)> {
    patch
        .lines()
        .filter_map(|line| {
            [
                ("*** Update File: ", Operation::Edit),
                ("*** Add File: ", Operation::Write),
                ("*** Delete File: ", Operation::Delete),
                ("*** Move to: ", Operation::Write),
            ]
            .iter()
            .find_map(|(prefix, operation)| {
                line.strip_prefix(prefix)
                    .and_then(|value| literal_path(value.trim(), cwd))
                    .map(|path| (path, *operation))
            })
        })
        .collect()
}

/// A recorded tool output that states success: an exit code of zero, or the patch tool's word.
fn output_succeeded(output: Option<&Value>) -> bool {
    let text = match output {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|p| p.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        Some(Value::Object(_)) => output.map(Value::to_string).unwrap_or_default(),
        _ => return false,
    };
    if let Ok(json) = serde_json::from_str::<Value>(&text) {
        let code = json
            .get("exit_code")
            .or_else(|| json.pointer("/metadata/exit_code"))
            .and_then(Value::as_i64);
        if let Some(code) = code {
            return code == 0;
        }
        return text_says_success(
            json.get("output")
                .and_then(Value::as_str)
                .unwrap_or_default(),
        );
    }
    text_says_success(&text)
}

fn text_says_success(text: &str) -> bool {
    for marker in ["Process exited with code ", "Exit code: ", "exit code "] {
        if let Some(rest) = text.find(marker).map(|at| &text[at + marker.len()..]) {
            return rest.split(|c: char| !c.is_ascii_digit()).next() == Some("0");
        }
    }
    text.starts_with("Success.")
}

/// The record's own clock, found without parsing the record.
fn clock(record: &str) -> Option<&str> {
    let at = record.find("\"timestamp\":\"")? + 13;
    let rest = record.get(at..)?;
    rest.get(..rest.find('"')?)
}

/// Read one transcript as data. `feed` sees every byte, in order, so a caller can hash exactly
/// what was read; a line over the limit is passed to `feed` but not parsed.
pub fn read(mut input: impl BufRead, mut feed: impl FnMut(&[u8])) -> std::io::Result<Activity> {
    let mut reader = Reader {
        cwd: None,
        activity: Activity::default(),
        pending: BTreeMap::new(),
        seen: BTreeSet::new(),
        tail: VecDeque::new(),
        said: HashSet::new(),
    };
    let mut buffer = Vec::new();
    let mut number = 0usize;
    loop {
        buffer.clear();
        let n = input.read_until(b'\n', &mut buffer)?;
        if n == 0 {
            break;
        }
        number += 1;
        feed(&buffer);
        if buffer.len() > MAX_LINE {
            continue;
        }
        if let Ok(record) = std::str::from_utf8(&buffer) {
            reader.line(number, record.trim_end());
        }
    }
    // Calls without a recorded outcome are mentions.
    let ids: Vec<String> = reader.pending.keys().cloned().collect();
    for id in ids {
        reader.settle(&id, false);
    }
    let tail = std::mem::take(&mut reader.tail);
    reader.activity.excerpts.extend(tail);
    Ok(reader.activity)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str, root: &Path) -> String {
        let raw = match name {
            "claude" => include_str!("../../tests/fixtures/transcripts/claude_code.jsonl"),
            _ => include_str!("../../tests/fixtures/transcripts/codex_rollout.jsonl"),
        };
        raw.replace("@ROOT@", &root.display().to_string())
    }

    fn touches(activity: &Activity) -> BTreeSet<(String, &'static str)> {
        activity
            .touches
            .iter()
            .map(|t| (t.path.display().to_string(), t.operation.as_str()))
            .collect()
    }

    #[test]
    fn local_day_follows_the_offset_and_keeps_bare_dates() {
        let eastern = UtcOffset::from_hms(-4, 0, 0).unwrap();
        assert_eq!(
            local_day("2026-10-25T01:30:00.000Z", eastern).as_deref(),
            Some("2026-10-24")
        );
        assert_eq!(
            local_day("2026-10-24T22:00:00-04:00", UtcOffset::UTC).as_deref(),
            Some("2026-10-25")
        );
        assert_eq!(
            local_day("2026-10-24", eastern).as_deref(),
            Some("2026-10-24")
        );
        assert_eq!(
            local_day("2026-10-24T09:00:00", eastern).as_deref(),
            Some("2026-10-24")
        );
        assert_eq!(local_day("not a date", eastern), None);
        assert_eq!(
            utc_instant("2026-10-24T22:15:07.123-04:00").as_deref(),
            Some("2026-10-25T02:15:07Z")
        );
        assert_eq!(utc_instant("2026-10-24"), None);
        assert_eq!(
            day_bounds("2026-10-24", eastern),
            Some(("2026-10-24T04:00:00Z".into(), "2026-10-25T04:00:00Z".into()))
        );
        assert_eq!(stamp_offset("2026-10-24T22:00:00-04:00"), Some(eastern));
        assert_eq!(stamp_offset("2026-10-24T22:00:00"), None);
    }

    #[test]
    fn claude_code_shapes_give_reads_edits_and_failed_calls_stay_mentions() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let data = fixture("claude", root);
        let mut bytes = 0usize;
        let activity = read(data.as_bytes(), |b| bytes += b.len()).unwrap();
        assert_eq!(bytes, data.len(), "every byte is fed to the caller's hash");
        let r = |p: &str| format!("{}/{p}", root.display());
        let found = touches(&activity);
        for expected in [
            (r("repo/src/alpha.rs"), "read"),
            (r("repo/src/alpha.rs"), "edit"),
            (r("repo/src/beta.rs"), "mention"),
            (r("repo/src/gamma.rs"), "read"),
            (r("repo/docs/notes.md"), "read"),
            (r("runs/demo_campaign/out.txt"), "write"),
            (r("repo/src/delta.rs"), "mention"),
            (r("repo/src"), "mention"),
            (r("repo/notebook.ipynb"), "edit"),
        ] {
            assert!(
                found.contains(&(expected.0.clone(), expected.1)),
                "{expected:?} in {found:?}"
            );
        }
        assert!(
            !found
                .iter()
                .any(|(p, _)| p.contains("hidden") || p.contains("$")),
            "expansions and globs are never resolved: {found:?}"
        );
        assert!(
            !found.contains(&(r("repo/src/beta.rs"), "write")),
            "a failed write is not a write"
        );
        assert!(activity.cwds.contains(&root.join("repo")));
        assert!(activity
            .named
            .contains(&root.join("runs/demo_campaign/BRIEF.md")));
        assert!(
            !activity.named.iter().any(|p| p.ends_with("META.md")),
            "meta records are not his prompts"
        );
        assert_eq!(activity.first.as_deref(), Some("2026-10-24T13:00:00Z"));
        assert_eq!(activity.last.as_deref(), Some("2026-10-25T09:00:00Z"));
        assert_eq!(activity.session.as_deref(), Some("claude:cc-synthetic-1"));
        let said: Vec<&str> = activity.excerpts.iter().map(|e| e.text.as_str()).collect();
        assert_eq!(
            said.len(),
            2,
            "short agent lines are not excerpts: {said:?}"
        );
        assert!(
            said[0].starts_with("The alpha parser now reads"),
            "{said:?}"
        );
        assert!(said[1].starts_with("Summary: alpha parser"), "{said:?}");
        assert!(
            !said.iter().any(|t| t.contains("Please keep")),
            "a person's turn is never an excerpt"
        );
    }

    #[test]
    fn codex_shapes_give_typed_reads_file_changes_and_older_calls() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let activity = read(fixture("codex", root).as_bytes(), |_| ()).unwrap();
        let r = |p: &str| format!("{}/{p}", root.display());
        let found = touches(&activity);
        for expected in [
            (r("repo/src/lib.rs"), "read"),
            (r("repo/src/missing.rs"), "mention"),
            (r("repo/src"), "mention"),
            (r("repo/src/lib.rs"), "edit"),
            (r("repo/src/new.rs"), "write"),
            (r("repo/src/gone.rs"), "delete"),
            (r("repo/shots/view.png"), "read"),
            (r("repo/README.md"), "read"),
            (r("repo/src/old.rs"), "edit"),
            (r("repo/src/failed_patch.rs"), "mention"),
            (r("repo/Cargo.toml"), "read"),
        ] {
            assert!(
                found.contains(&(expected.0.clone(), expected.1)),
                "{expected:?} in {found:?}"
            );
        }
        assert!(!found.contains(&(r("repo/src/failed_patch.rs"), "edit")));
        assert!(
            !found.iter().any(|(p, _)| p.ends_with("script.js")),
            "the scripted exec wrapper is not parsed; its completed items are"
        );
        assert!(activity
            .cwds
            .contains(&root.join("runs/demo_campaign/work/trees/W1")));
        assert!(activity
            .named
            .contains(&root.join("runs/demo_campaign/work/CONTINUATION/W1.md")));
        assert_eq!(activity.session.as_deref(), Some("codex:cx-synthetic-1"));
        let said: Vec<&str> = activity.excerpts.iter().map(|e| e.text.as_str()).collect();
        assert_eq!(
            said,
            ["Patched the old module and read the cargo manifest; the failed patch was left alone and the demo work is ready."],
            "one agent message recorded twice is one excerpt; a person's words are none"
        );
    }

    #[test]
    fn excerpts_keep_the_first_and_last_agent_messages_bounded() {
        let mut lines = String::new();
        for n in 0..12 {
            let text = format!("Message {n:02} {}", "word ".repeat(400));
            lines.push_str(&serde_json::json!({"type":"assistant","sessionId":"s","message":{"role":"assistant","content":[{"type":"text","text":text}]}}).to_string());
            lines.push('\n');
        }
        let activity = read(lines.as_bytes(), |_| ()).unwrap();
        let heads: Vec<&str> = activity.excerpts.iter().map(|e| &e.text[..10]).collect();
        assert_eq!(
            heads,
            [
                "Message 00",
                "Message 01",
                "Message 08",
                "Message 09",
                "Message 10",
                "Message 11"
            ]
        );
        assert!(activity
            .excerpts
            .iter()
            .all(|e| e.text.chars().count() == EXCERPT_MAX_CHARS && e.text.ends_with('…')));
    }

    #[test]
    fn typed_relative_paths_after_a_cd_are_lexed_from_the_script() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let record = serde_json::json!({"timestamp":"2026-10-24T14:00:00.000Z","type":"event_msg","payload":{"type":"item_completed","item":{
            "type":"CommandExecution","command":["/bin/bash","-lc","cd repo && sed -n 1,9p src/lib.rs"],"cwd":root,
            "parsed_cmd":[{"type":"read","cmd":"sed -n 1,9p src/lib.rs","name":"lib.rs","path":"src/lib.rs"}],
            "status":"completed","exit_code":0}}});
        let activity = read(format!("{record}\n").as_bytes(), |_| ()).unwrap();
        let found = touches(&activity);
        assert!(
            found.contains(&(root.join("repo/src/lib.rs").display().to_string(), "read")),
            "{found:?}"
        );
        assert!(!found
            .iter()
            .any(|(p, _)| p == &root.join("src/lib.rs").display().to_string()));
        let retired = [
            (
                PathBuf::from("/n/04_memory"),
                Some(PathBuf::from("/n/06_memory")),
            ),
            (PathBuf::from("/n/02_divisions"), None),
        ];
        assert_eq!(
            rebase(Path::new("/n/04_memory/runs/a.md"), &retired),
            Some(PathBuf::from("/n/06_memory/runs/a.md"))
        );
        assert_eq!(rebase(Path::new("/n/02_divisions/a.md"), &retired), None);
        assert_eq!(
            rebase(Path::new("/n/04_memoryx/a.md"), &retired),
            Some(PathBuf::from("/n/04_memoryx/a.md"))
        );
    }

    #[test]
    fn shell_text_is_lexed_never_run_and_cd_is_followed_only_when_certain() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().join("base");
        let marker = tmp.path().join("must-not-exist");
        let at = |p: &str| base.join(p);
        let set = |command: &str| -> BTreeSet<(PathBuf, Operation)> {
            shell_touches(command, Some(&base)).into_iter().collect()
        };
        assert!(set(&format!("touch {}", marker.display()))
            .contains(&(marker.clone(), Operation::Mention)));
        assert!(!marker.exists(), "recorded commands are never executed");
        assert_eq!(
            set("cd sub && cat a.rs | grep -n x b/c.txt > out.log 2>&1"),
            [
                (base.join("sub/a.rs"), Operation::Read),
                (base.join("sub/b/c.txt"), Operation::Read),
                (base.join("sub/out.log"), Operation::Write),
            ]
            .into_iter()
            .collect()
        );
        assert_eq!(
            set("cd \"$DIR\" && cat rel.rs /abs/keep.rs"),
            [(PathBuf::from("/abs/keep.rs"), Operation::Read)]
                .into_iter()
                .collect(),
            "an unfollowable cd leaves only absolute paths"
        );
        assert!(set("cat $(pwd)/secret ~/x.rs src/*.rs {a,b}.rs").is_empty());
        assert!(
            set("(cd elsewhere; cat in.rs); cat after.rs").is_empty(),
            "a cd inside a subshell leaves the directory unknown"
        );
        assert_eq!(
            set("sed -i 's/a/b/' src/x.rs && cp a.md b.md && rm -f old.txt"),
            [
                (at("src/x.rs"), Operation::Edit),
                (at("a.md"), Operation::Read),
                (at("b.md"), Operation::Write),
                (at("old.txt"), Operation::Delete),
            ]
            .into_iter()
            .collect()
        );
        assert_eq!(
            set("cat <<'EOF' > note.md\n/abs/inside/heredoc.md\nEOF\ncat later.rs"),
            [(at("note.md"), Operation::Write)].into_iter().collect(),
            "a here-document body is data"
        );
        assert!(
            set("git log origin/main -- 1.5 v2.0 HEAD:src/a.rs https://x.org/a.rs")
                .iter()
                .all(|(p, _)| p == &at("origin/main"))
        );
        assert!(set("ls --manifest-path=/abs/Cargo.toml")
            .contains(&(PathBuf::from("/abs/Cargo.toml"), Operation::Mention)));
        assert!(
            shell_touches("cat rel.rs", None).is_empty(),
            "no recorded directory, no relative path"
        );
    }
}
