//! An answer saved as one Markdown file an agent can be handed: the question, the collections,
//! and each source's locator, origin and date. Working-side excerpts travel with it; his own
//! words never do (his sources travel as locators only, for an agent he hands it to to open).
use super::{ask::Answer, source, text, SpokenSide, StoreKind};
use crate::{error::IoContext, Result};
use std::{
    io::Write,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

/// Words of the question kept in the file name (today's setting).
const NAME_WORDS: usize = 6;

/// The hand-off folder inside a Lorengine state folder (`<state>/.lorengine/handoff`), beside
/// the stores folder.
pub fn folder(stores: &Path) -> PathBuf {
    stores.parent().unwrap_or(stores).join("handoff")
}

fn slug(question: &str) -> String {
    let words: Vec<String> = text::words(question)
        .into_iter()
        .filter(|w| !text::is_stopword(w))
        .take(NAME_WORDS)
        .collect();
    if words.is_empty() {
        "answer".into()
    } else {
        words.join("-")
    }
}

/// Where a source reopens: its path and line or segment, as the source pane shows it.
pub fn locator(store: StoreKind, passage: &super::Passage) -> String {
    // A worker's session reference carries no transcript path (OD-2026-10-29-03): the
    // reference and its excerpt are what travels.
    if store == StoreKind::Sessions && passage.path.is_empty() {
        return format!(
            "session {} (record {}); reference only, its transcript is not open to this caller",
            passage.reference, passage.line
        );
    }
    let location = source::passage_location(passage);
    let place = match &location {
        super::SourceLocation::Lines { start, end } if start == end => {
            format!("{}:{start}", passage.path)
        }
        super::SourceLocation::Lines { start, end } => format!("{}:{start}-{end}", passage.path),
        super::SourceLocation::Segment { id } => format!("{} (segment {id})", passage.path),
        super::SourceLocation::JsonLine { line, .. } => {
            format!("{} (record {line})", passage.path)
        }
        super::SourceLocation::JsonPointer { pointer } => {
            format!("{} (field {pointer})", passage.path)
        }
        super::SourceLocation::JsonRecord { id } => format!("{} (record {id})", passage.path),
    };
    if store == StoreKind::Sessions && !passage.locator.is_empty() {
        format!("{place}; reopen with `{}`", passage.locator)
    } else {
        place
    }
}

/// A working file may quote someone's speech; what stands inside curly double quotes travels
/// as a mark, never as words, since it may be his.
fn without_quotes(text: &str) -> String {
    text::without_quotes(text)
}

/// The file's text. Pure: the same answer gives the same text.
pub fn render(answer: &Answer, side: &SpokenSide, saved_at: &str) -> String {
    let stores: Vec<&str> = answer
        .interpretation
        .stores
        .iter()
        .filter(|s| side.allows_store(**s))
        .map(|s| s.name())
        .collect();
    let mut out = vec![
        format!("# Sources: {}", text::clip(&answer.asked, 120)),
        String::new(),
        format!("- Question: {}", answer.asked),
        format!("- Collections: {}", stores.join(", ")),
        format!(
            "- Sources: {} shown of {} matching",
            answer.hits.len(),
            answer.total
        ),
        format!("- Saved: {saved_at}, by Lorengine"),
        String::new(),
        "Each source below is a pointer: open it at its locator before relying on it. Excerpts \
         are working-side text as indexed; a source marked \"locator only\" holds his own words \
         and is opened only on his side."
            .into(),
    ];
    for (n, hit) in answer.hits.iter().enumerate() {
        let p = &hit.passage;
        let when = match (&p.date, &p.date_end) {
            (Some(a), Some(b)) if a != b => format!("{a} to {b}"),
            (Some(a), _) => match &p.time {
                Some(t) => format!("{a} {t}"),
                None => a.clone(),
            },
            _ => "date unknown".into(),
        };
        out.push(String::new());
        out.push(format!(
            "## {}. {} · {} · {when}",
            n + 1,
            hit.store.name(),
            if p.kind.is_empty() {
                "kind unknown"
            } else {
                &p.kind
            }
        ));
        out.push(String::new());
        out.push(format!("- Source: {}", locator(hit.store, p)));
        let mut origin = vec![if hit.written_by == "unrecorded" {
            "author not recorded".to_owned()
        } else {
            format!("written by {}", hit.written_by)
        }];
        if !p.reference.is_empty() {
            origin.push(format!("reference {}", p.reference));
        }
        if !p.projects.is_empty() {
            origin.push(format!("project {}", p.projects.join(", ")));
        }
        if !p.category.is_empty() {
            origin.push(text::clip(&p.category, 120));
        }
        if !p.standing.is_empty() {
            origin.push(format!("standing {}", p.standing));
        }
        out.push(format!("- Origin: {}", origin.join(" · ")));
        if !hit.matched.is_empty() {
            out.push(format!("- Matched: {}", hit.matched.join(", ")));
        }
        if hit.his_words() {
            out.push("- Excerpt: locator only (his own words)".into());
        } else {
            out.push("- Excerpt:".into());
            out.push(String::new());
            for line in without_quotes(&hit.excerpt).lines() {
                out.push(format!("  > {line}"));
            }
        }
    }
    out.push(String::new());
    out.join("\n")
}

/// Saves the answer as a new file in the hand-off folder and returns its path. Never
/// overwrites: a second save in the same minute takes the next free name.
pub fn save(stores: &Path, answer: &Answer, side: &SpokenSide) -> Result<PathBuf> {
    let dir = folder(stores);
    std::fs::create_dir_all(&dir).at(&dir)?;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).at(&dir)?;
    let stamp = text::now_stamp();
    let base = format!(
        "{}_{}",
        stamp.get(..16).unwrap_or(&stamp).replace([' ', ':'], "-"),
        slug(&answer.asked)
    );
    let body = render(answer, side, &stamp);
    for n in 1..1000 {
        let name = if n == 1 {
            format!("{base}.md")
        } else {
            format!("{base}-{n}.md")
        };
        let path = dir.join(name);
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
        {
            Ok(mut file) => {
                file.write_all(body.as_bytes()).at(&path)?;
                return Ok(path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e).at(&path),
        }
    }
    Err(crate::Error::Storage("no free hand-off file name".into()))
}

#[cfg(test)]
mod tests {
    #[test]
    fn quoted_speech_travels_as_a_mark() {
        assert_eq!(
            super::without_quotes("voice: \u{201c}keep it\u{201d} and \u{201c}more"),
            "voice: \u{201c}[quote withheld]\u{201d} and \u{201c}[quote withheld]"
        );
        assert_eq!(super::without_quotes("\"plain\" text"), "\"plain\" text");
    }
}
