//! Path, symbol, and lightweight import-neighborhood retrieval.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use crate::types::{Chunk, PlaneHit};

/// Search structural neighbors without requiring a language server.
#[must_use]
pub fn search(
    chunks: &[Chunk],
    query: &str,
    boost_paths: &[String],
    limit: usize,
) -> Vec<PlaneHit> {
    let query_lower = query.to_ascii_lowercase();
    let terms = query_lower
        .split(|character: char| {
            !character.is_ascii_alphanumeric() && !matches!(character, '_' | '/' | '.')
        })
        .filter(|term| term.len() > 1)
        .collect::<Vec<_>>();
    let mut referenced = HashSet::new();
    for chunk in chunks {
        if terms.iter().any(|term| {
            chunk.file_path.to_ascii_lowercase().contains(term)
                || chunk
                    .symbol
                    .as_deref()
                    .unwrap_or_default()
                    .to_ascii_lowercase()
                    .contains(term)
        }) {
            referenced.insert(chunk.file_path.clone());
        }
    }
    referenced.extend(boost_paths.iter().cloned());

    let directories = referenced
        .iter()
        .filter_map(|path| {
            Path::new(path)
                .parent()
                .map(|value| value.to_string_lossy().to_string())
        })
        .collect::<HashSet<_>>();
    let referenced_names = referenced
        .iter()
        .filter_map(|path| Path::new(path).file_stem().and_then(|value| value.to_str()))
        .map(ToOwned::to_owned)
        .collect::<HashSet<_>>();

    let mut scores: HashMap<String, (f32, Vec<String>)> = HashMap::new();
    for chunk in chunks {
        let mut score = 0.0_f32;
        let mut reasons = Vec::new();
        if chunk
            .symbol
            .as_deref()
            .is_some_and(|symbol| terms.iter().any(|term| symbol.eq_ignore_ascii_case(term)))
        {
            score += 3.0;
            reasons.push("exact symbol match".into());
        }
        if referenced.iter().any(|path| {
            let scope = path.trim_start_matches("./").trim_end_matches('/');
            chunk.file_path == scope
                || chunk
                    .file_path
                    .strip_prefix(scope)
                    .is_some_and(|r| r.starts_with('/'))
        }) {
            score += 1.0;
            reasons.push("direct structural match".into());
        }
        let directory = Path::new(&chunk.file_path)
            .parent()
            .map(|value| value.to_string_lossy().to_string())
            .unwrap_or_default();
        if directories.contains(&directory) {
            score += 0.55;
            reasons.push("same directory".into());
        }
        let lower_content = chunk.content.to_ascii_lowercase();
        let imported = referenced_names
            .iter()
            .filter(|name| lower_content.contains(&name.to_ascii_lowercase()))
            .count();
        if imported > 0 {
            score += (imported as f32 * 0.22).min(0.66);
            reasons.push("references matched module".into());
        }
        if score > 0.0 {
            scores.insert(chunk.id.clone(), (score, reasons));
        }
    }
    let mut hits = scores
        .into_iter()
        .map(|(chunk_id, (score, reasons))| PlaneHit {
            chunk_id,
            score,
            reason: Some(reasons.join("; ")),
        })
        .collect::<Vec<_>>();
    hits.sort_by(|left, right| {
        right
            .score
            .total_cmp(&left.score)
            .then_with(|| left.chunk_id.cmp(&right.chunk_id))
    });
    hits.truncate(limit);
    let max = hits.first().map_or(0.0, |hit| hit.score);
    if max > f32::EPSILON {
        for hit in &mut hits {
            hit.score /= max;
        }
    }
    hits
}
