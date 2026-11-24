//! Corpus-aware temporal ranking.

use crate::config::RetrievalConfig;
use crate::types::{Chunk, CorpusKind, PlaneHit};

/// Exponential decay over file modification time.
#[must_use]
pub fn search(
    chunks: &[Chunk],
    now_unix_ms: i64,
    config: &RetrievalConfig,
    limit: usize,
) -> Vec<PlaneHit> {
    let mut hits = chunks
        .iter()
        .map(|chunk| {
            let half_life_hours = match chunk.corpus {
                CorpusKind::Project => config.code_recency_half_life_hours,
                CorpusKind::Conversation => config.conversation_recency_half_life_hours,
            }
            .max(0.01);
            let age_hours = ((now_unix_ms - chunk.modified_at_unix_ms).max(0) as f64) / 3_600_000.0;
            let score = 2.0_f64.powf(-age_hours / half_life_hours) as f32;
            PlaneHit {
                chunk_id: chunk.id.clone(),
                score,
                reason: Some(format!("modified {:.1}h ago", age_hours)),
            }
        })
        .collect::<Vec<_>>();
    hits.sort_by(|left, right| {
        right
            .score
            .total_cmp(&left.score)
            .then_with(|| left.chunk_id.cmp(&right.chunk_id))
    });
    hits.truncate(limit);
    hits
}
