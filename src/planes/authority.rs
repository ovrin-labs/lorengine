//! Configurable authority weighting and guarantee detection.

use globset::{Glob, GlobSet, GlobSetBuilder};

use crate::config::{AuthorityConfig, AuthorityTier};
use crate::error::{Error, Result};
use crate::types::{Chunk, PlaneHit};

#[derive(Debug)]
struct RuleSet {
    rules: Vec<(GlobSet, AuthorityTier, String)>,
}

impl RuleSet {
    fn build(values: &std::collections::BTreeMap<String, AuthorityTier>) -> Result<Self> {
        let mut rules = Vec::new();
        for (pattern, tier) in values {
            let normalized = pattern.trim_start_matches("./");
            let mut builder = GlobSetBuilder::new();
            builder.add(Glob::new(normalized).map_err(|error| {
                Error::Config(format!("invalid authority glob `{pattern}`: {error}"))
            })?);
            rules.push((
                builder
                    .build()
                    .map_err(|error| Error::Config(format!("invalid authority rule: {error}")))?,
                *tier,
                pattern.clone(),
            ));
        }
        Ok(Self { rules })
    }

    fn strongest(&self, path: &str) -> Option<(AuthorityTier, &str)> {
        self.rules
            .iter()
            .filter(|(set, _, _)| set.is_match(path))
            .max_by(|(_, left, _), (_, right, _)| left.multiplier().total_cmp(&right.multiplier()))
            .map(|(_, tier, pattern)| (*tier, pattern.as_str()))
    }
}

/// Rank chunks by explicit authority rules plus conservative conventional hints.
pub fn search(chunks: &[Chunk], config: &AuthorityConfig, limit: usize) -> Result<Vec<PlaneHit>> {
    let boost = RuleSet::build(&config.boost)?;
    let suppress = RuleSet::build(&config.suppress)?;
    let mut hits = Vec::new();
    for chunk in chunks {
        let conventional = conventional_score(&chunk.file_path);
        let explicit = boost.strongest(&chunk.file_path);
        let suppression = suppress.strongest(&chunk.file_path);
        let mut score = if has_intent_authority(chunk) {
            conventional.max(1.0)
        } else {
            conventional
        };
        let mut reasons = Vec::new();
        if has_intent_authority(chunk) {
            reasons.push("source-declared intent authority; not runtime reliability".into());
        }
        if conventional > 0.0 {
            reasons.push("conventional authority path".to_owned());
        }
        if let Some((tier, pattern)) = explicit {
            score = score.max(0.55) * tier.multiplier();
            reasons.push(format!("boost `{pattern}`"));
        }
        if let Some((tier, pattern)) = suppression {
            score *= tier.multiplier().min(1.0);
            if tier == AuthorityTier::Low {
                score *= 0.45;
            }
            reasons.push(format!("suppressed `{pattern}`"));
        }
        if score > 0.0 {
            hits.push(PlaneHit {
                chunk_id: chunk.id.clone(),
                score: score.clamp(0.0, 1.5),
                reason: Some(reasons.join("; ")),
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
    Ok(hits)
}

/// True when a path is an authority anchor for context packaging.
pub fn is_authority_path(path: &str, config: &AuthorityConfig) -> Result<bool> {
    let boost = RuleSet::build(&config.boost)?;
    Ok(boost.strongest(path).is_some() || conventional_score(path) >= 0.75)
}

fn conventional_score(path: &str) -> f32 {
    let lower = path.to_ascii_lowercase();
    // Institutional prefixes label placement, not a different document convention.
    let normalized = lower
        .split('/')
        .map(|part| part.trim_start_matches(|c: char| c.is_ascii_digit() || c == '_'))
        .collect::<Vec<_>>()
        .join("/");
    let lower = format!("/{normalized}");
    if lower.ends_with("readme.md")
        || lower.ends_with("contributing.md")
        || lower.contains("/constitution/")
        || lower.contains("/governance/")
        || lower.contains("/specifications/")
        || lower.contains("/specs/")
        || lower.ends_with("architecture.md")
    {
        0.82
    } else if lower.contains("/docs/") || lower.ends_with(".md") {
        0.48
    } else {
        0.0
    }
}

/// Resolve only explicit same-standing operator/governance supersession.
/// Timestamps, path names and semantic scores never manufacture authority.
#[must_use]
pub fn superseded_ids(chunks: &[Chunk]) -> std::collections::HashSet<String> {
    use crate::types::AuthorityStanding;
    let mut ids = std::collections::HashSet::new();
    for current in chunks {
        let Some(reference) = &current.source_reference else {
            continue;
        };
        if !matches!(
            reference.authority,
            AuthorityStanding::Operator | AuthorityStanding::Governance
        ) {
            continue;
        }
        if reference.supersedes.is_empty() {
            continue;
        }
        for old in chunks {
            let Some(previous) = &old.source_reference else {
                continue;
            };
            if previous.source_id != reference.source_id
                && previous.authority == reference.authority
                && reference.supersedes.contains(&previous.source_id)
                // Contradictory reciprocal declarations remain unresolved.
                && !previous.supersedes.contains(&reference.source_id)
            {
                ids.insert(old.id.clone());
            }
        }
    }
    ids
}

/// Source-declared intent authority, independent of observed runtime reliability.
#[must_use]
pub fn has_intent_authority(chunk: &Chunk) -> bool {
    chunk.source_reference.as_ref().is_some_and(|r| {
        matches!(
            r.authority,
            crate::types::AuthorityStanding::Operator | crate::types::AuthorityStanding::Governance
        )
    })
}

/// Suppression factors applied to every ordinary relevance plane before selection.
pub fn suppression_factors(
    chunks: &[Chunk],
    config: &AuthorityConfig,
) -> Result<std::collections::HashMap<String, f32>> {
    let rules = RuleSet::build(&config.suppress)?;
    Ok(chunks
        .iter()
        .filter_map(|chunk| {
            rules.strongest(&chunk.file_path).map(|(tier, _)| {
                let factor = tier.multiplier().min(1.0)
                    * if tier == AuthorityTier::Low {
                        0.45
                    } else {
                        1.0
                    };
                (chunk.id.clone(), factor)
            })
        })
        .collect())
}
