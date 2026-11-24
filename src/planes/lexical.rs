//! Field-aware lexical retrieval.

use std::collections::{HashMap, HashSet};

use crate::types::{Chunk, LexicalField, PlaneHit};

/// Score chunks using a compact BM25-inspired token model.
#[must_use]
pub fn search(
    chunks: &[Chunk],
    query: &str,
    field: Option<LexicalField>,
    limit: usize,
) -> Vec<PlaneHit> {
    let terms = tokens(query);
    if terms.is_empty() {
        return Vec::new();
    }
    let mut document_frequency: HashMap<&str, usize> = HashMap::new();
    for chunk in chunks {
        let haystack = selected_text(chunk, field);
        let present: HashSet<String> = tokens(&haystack).into_iter().collect();
        for term in &terms {
            if present.contains(term) {
                *document_frequency.entry(term).or_default() += 1;
            }
        }
    }
    let corpus_size = chunks.len().max(1) as f32;
    let mut hits = Vec::new();
    for chunk in chunks {
        let haystack = selected_text(chunk, field);
        let chunk_tokens = tokens(&haystack);
        let length = chunk_tokens.len().max(1) as f32;
        let mut frequencies: HashMap<&str, usize> = HashMap::new();
        for token in &chunk_tokens {
            *frequencies.entry(token).or_default() += 1;
        }
        let mut score = 0.0_f32;
        let mut matched = Vec::new();
        for term in &terms {
            let frequency = *frequencies.get(term.as_str()).unwrap_or(&0) as f32;
            if frequency == 0.0 {
                continue;
            }
            let df = *document_frequency.get(term.as_str()).unwrap_or(&0) as f32;
            let inverse = ((corpus_size - df + 0.5) / (df + 0.5) + 1.0).ln();
            let normalized = frequency * 2.2 / (frequency + 1.2 * (0.25 + 0.75 * length / 120.0));
            score += inverse * normalized;
            matched.push(term.clone());
        }
        let exact_phrase = haystack
            .to_ascii_lowercase()
            .contains(&query.to_ascii_lowercase());
        if exact_phrase {
            score += 3.0;
        }
        if score > 0.0 {
            hits.push(PlaneHit {
                chunk_id: chunk.id.clone(),
                score,
                reason: Some(format!(
                    "matched {}{}",
                    matched.join(", "),
                    if exact_phrase { "; exact phrase" } else { "" }
                )),
            });
        }
    }
    hits.sort_by(|left, right| {
        right
            .score
            .total_cmp(&left.score)
            .then_with(|| left.chunk_id.cmp(&right.chunk_id))
    });
    hits.truncate(limit);
    normalize_scores(&mut hits);
    hits
}

fn selected_text(chunk: &Chunk, field: Option<LexicalField>) -> String {
    match field {
        Some(LexicalField::Path) => chunk.file_path.clone(),
        Some(LexicalField::Symbol) => chunk.symbol.clone().unwrap_or_default(),
        Some(LexicalField::Heading) => chunk.section_headers.join(" "),
        Some(LexicalField::Body) | None => format!(
            "{} {} {} {}",
            chunk.file_path,
            chunk.symbol.as_deref().unwrap_or_default(),
            chunk.section_headers.join(" "),
            chunk.content
        ),
    }
}

fn tokens(value: &str) -> Vec<String> {
    value
        .to_ascii_lowercase()
        .split(|character: char| !character.is_ascii_alphanumeric() && character != '_')
        .filter(|token| token.len() > 1)
        .take(100_000)
        .map(ToOwned::to_owned)
        .collect()
}

fn normalize_scores(hits: &mut [PlaneHit]) {
    let maximum = hits.first().map_or(0.0, |hit| hit.score);
    if maximum > f32::EPSILON {
        for hit in hits {
            hit.score /= maximum;
        }
    }
}
