//! Dense-vector semantic retrieval.

use std::collections::BTreeMap;

use crate::types::PlaneHit;

/// Rank normalized embeddings by cosine similarity.
#[must_use]
pub fn search(
    embeddings: &BTreeMap<String, Vec<f32>>,
    query: &[f32],
    limit: usize,
) -> Vec<PlaneHit> {
    let mut hits = embeddings
        .iter()
        .filter_map(|(chunk_id, vector)| {
            if vector.len() != query.len() {
                return None;
            }
            let score = vector
                .iter()
                .zip(query)
                .map(|(left, right)| left * right)
                .sum::<f32>();
            (score.is_finite() && score > 0.0).then(|| PlaneHit {
                chunk_id: chunk_id.clone(),
                score,
                reason: Some("cosine similarity".into()),
            })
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
