//! Multi-plane rank fusion with transparent provenance.

use std::collections::{BTreeMap, HashMap};

use crate::types::{Chunk, CorpusKind, PlaneHit, Provenance, QueryIntent};

/// Ranked candidate after combining all retrieval planes.
#[derive(Debug, Clone)]
pub struct RankedCandidate {
    pub chunk: Chunk,
    pub score: f32,
    pub provenance: Provenance,
    pub is_authority: bool,
    pub structural_score: f32,
}

/// Plane result submitted to fusion.
pub struct PlaneResults<'a> {
    pub lexical: &'a [PlaneHit],
    pub semantic: &'a [PlaneHit],
    pub recency: &'a [PlaneHit],
    pub authority: &'a [PlaneHit],
    pub structural: &'a [PlaneHit],
}

/// Fuse normalized scores and reciprocal ranks. Conversation candidates are
/// not collapsed into project candidates; their corpus identity is retained.
#[must_use]
pub fn fuse(
    chunks: &[Chunk],
    planes: PlaneResults<'_>,
    intent: QueryIntent,
    authority_ids: &std::collections::HashSet<String>,
    limit: usize,
) -> Vec<RankedCandidate> {
    let by_id = chunks
        .iter()
        .map(|chunk| (chunk.id.as_str(), chunk))
        .collect::<HashMap<_, _>>();
    let weights = weights(intent);
    let mut accumulators: BTreeMap<String, Accumulator> = BTreeMap::new();
    add_plane(
        &mut accumulators,
        "lexical",
        planes.lexical,
        weights.lexical,
    );
    add_plane(
        &mut accumulators,
        "semantic",
        planes.semantic,
        weights.semantic,
    );
    add_plane(
        &mut accumulators,
        "recency",
        planes.recency,
        weights.recency,
    );
    add_plane(
        &mut accumulators,
        "authority",
        planes.authority,
        weights.authority,
    );
    add_plane(
        &mut accumulators,
        "structural",
        planes.structural,
        weights.structural,
    );

    let structural = planes
        .structural
        .iter()
        .map(|hit| (hit.chunk_id.as_str(), hit.score))
        .collect::<HashMap<_, _>>();
    let mut candidates = accumulators
        .into_iter()
        .filter_map(|(id, accumulator)| {
            let chunk = by_id.get(id.as_str())?;
            let coverage_bonus = 0.025 * accumulator.planes.len() as f32;
            let corpus_balance = if chunk.corpus == CorpusKind::Conversation {
                0.985
            } else {
                1.0
            };
            Some(RankedCandidate {
                chunk: (*chunk).clone(),
                score: (accumulator.score + coverage_bonus) * corpus_balance,
                provenance: Provenance {
                    planes: accumulator.planes,
                    scores: accumulator.scores,
                    reason: accumulator.reasons.join(" | "),
                },
                is_authority: authority_ids.contains(&id),
                structural_score: structural.get(id.as_str()).copied().unwrap_or_default(),
            })
        })
        .collect::<Vec<_>>();
    candidates.sort_by(|left, right| {
        right
            .score
            .total_cmp(&left.score)
            .then_with(|| left.chunk.file_path.cmp(&right.chunk.file_path))
            .then_with(|| left.chunk.line_start.cmp(&right.chunk.line_start))
            .then_with(|| left.chunk.id.cmp(&right.chunk.id))
    });
    candidates.truncate(limit);
    candidates
}

#[derive(Default)]
struct Accumulator {
    score: f32,
    planes: Vec<String>,
    scores: Vec<f32>,
    reasons: Vec<String>,
}

fn add_plane(
    accumulators: &mut BTreeMap<String, Accumulator>,
    name: &str,
    hits: &[PlaneHit],
    weight: f32,
) {
    for (rank, hit) in hits.iter().enumerate() {
        let reciprocal_rank = 1.0 / (60.0 + rank as f32 + 1.0);
        let contribution = weight * (0.82 * hit.score + 0.18 * reciprocal_rank * 61.0);
        let accumulator = accumulators.entry(hit.chunk_id.clone()).or_default();
        accumulator.score += contribution;
        accumulator.planes.push(name.to_owned());
        accumulator.scores.push(hit.score);
        if let Some(reason) = &hit.reason {
            accumulator.reasons.push(format!("{name}: {reason}"));
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Weights {
    lexical: f32,
    semantic: f32,
    recency: f32,
    authority: f32,
    structural: f32,
}

const fn weights(intent: QueryIntent) -> Weights {
    match intent {
        QueryIntent::SymbolPath => Weights {
            lexical: 0.36,
            semantic: 0.18,
            recency: 0.08,
            authority: 0.12,
            structural: 0.26,
        },
        QueryIntent::Governance => Weights {
            lexical: 0.20,
            semantic: 0.20,
            recency: 0.08,
            authority: 0.40,
            structural: 0.12,
        },
        QueryIntent::Exploratory => Weights {
            lexical: 0.20,
            semantic: 0.36,
            recency: 0.14,
            authority: 0.16,
            structural: 0.14,
        },
        QueryIntent::ChangeLocal => Weights {
            lexical: 0.18,
            semantic: 0.20,
            recency: 0.34,
            authority: 0.08,
            structural: 0.20,
        },
        QueryIntent::Relationship => Weights {
            lexical: 0.14,
            semantic: 0.24,
            recency: 0.08,
            authority: 0.10,
            structural: 0.44,
        },
    }
}
