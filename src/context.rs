//! Budgeted context compilation and evidence labelling.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use crate::config::RetrievalConfig;
use crate::fusion::RankedCandidate;
use crate::types::{
    ContextAnchor, ContextEvidence, ContextOmission, ContextPack, ContextSnippet, CorpusKind,
    QueryPlan,
};

/// Compile ranked candidates into a bounded, diverse context pack.
#[must_use]
pub fn compile(
    candidates: &[RankedCandidate],
    plan: &QueryPlan,
    config: &RetrievalConfig,
    requested_budget: Option<u32>,
    limit: usize,
) -> ContextPack {
    let superseded = crate::planes::authority::superseded_ids(
        &candidates
            .iter()
            .map(|c| c.chunk.clone())
            .collect::<Vec<_>>(),
    );
    compile_with_supersession(
        candidates,
        plan,
        config,
        requested_budget,
        limit,
        &superseded,
    )
}

/// Compile using standing resolved against the admitted generation, including
/// sources excluded from this refinement. Exclusion cannot revive old authority.
#[must_use]
pub fn compile_with_supersession(
    candidates: &[RankedCandidate],
    plan: &QueryPlan,
    config: &RetrievalConfig,
    requested_budget: Option<u32>,
    limit: usize,
    superseded: &HashSet<String>,
) -> ContextPack {
    let configured_budget = requested_budget.unwrap_or(config.token_budget);
    let token_budget = if requested_budget.is_some() {
        configured_budget
    } else {
        (configured_budget as f32 * plan.context_aggressiveness).round() as u32
    };
    let max_items = limit.max(1);
    let conversation_budget = (token_budget as f32 * config.conversation_share) as u32;
    let mut total_tokens = 0_u32;
    // Required intent authority uses the global budget, never the ordinary
    // conversation allowance. Divide that allowance among eligible source files
    // so a long history record cannot starve another admitted conversation.
    let ordinary_conversation_budget = if candidates
        .iter()
        .any(|c| c.chunk.corpus == CorpusKind::Project)
    {
        conversation_budget
    } else {
        token_budget
    };
    let conversation_sources = candidates
        .iter()
        .filter(|c| {
            c.chunk.corpus == CorpusKind::Conversation
                && !c.is_authority
                && !crate::planes::authority::has_intent_authority(&c.chunk)
        })
        .map(|c| c.chunk.session_id.as_deref().unwrap_or(&c.chunk.file_path))
        .collect::<HashSet<_>>()
        .len();
    let per_source_budget = ordinary_conversation_budget
        / u32::try_from(conversation_sources.max(1)).unwrap_or(u32::MAX);
    let per_source_budget = per_source_budget.max(128).min(ordinary_conversation_budget);
    let mut conversation_tokens = 0_u32;
    let mut conversation_per_source: HashMap<&str, u32> = HashMap::new();
    let mut per_file: HashMap<&str, usize> = HashMap::new();
    let mut per_directory: HashMap<String, usize> = HashMap::new();
    let mut included = HashSet::new();
    let mut primary_anchors = Vec::new();
    let mut authority_anchors = Vec::new();
    let mut supporting_evidence = Vec::new();
    let mut structural_neighbors = Vec::new();
    let mut omissions = Vec::new();
    let mut scheduled = HashSet::new();
    let mut ordered = Vec::with_capacity(candidates.len());
    for path in &plan.authority_guarantee_paths {
        if let Some(candidate) = candidates.iter().find(|candidate| {
            !superseded.contains(&candidate.chunk.id)
                && path_matches_scope(&candidate.chunk.file_path, path)
                && scheduled.insert(candidate.chunk.id.clone())
        }) {
            ordered.push(candidate);
        }
    }
    // Current source-declared authority precedes ordinary relevance, regardless
    // of semantic attraction. Superseded material is retained as evidence only.
    for candidate in candidates.iter().filter(|c| {
        crate::planes::authority::has_intent_authority(&c.chunk)
            && !superseded.contains(&c.chunk.id)
    }) {
        if scheduled.insert(candidate.chunk.id.clone()) {
            ordered.push(candidate);
        }
    }
    // The configured conversation share must have a chance to contribute before
    // ordinary documents consume the complete item/token window. Preserve one
    // best native lexical source, beneath explicit controlling authority.
    if ordinary_conversation_budget > 0 {
        if let Some(candidate) = candidates
            .iter()
            .filter(|c| {
                c.chunk.corpus == CorpusKind::Conversation && !superseded.contains(&c.chunk.id)
            })
            .filter_map(|c| {
                c.chunk
                    .metadata
                    .get("_query_native_rank")
                    .and_then(|n| n.parse::<usize>().ok())
                    .map(|rank| (rank, c))
            })
            .min_by(|(ar, a), (br, b)| ar.cmp(br).then_with(|| b.score.total_cmp(&a.score)))
            .map(|(_, c)| c)
        {
            if scheduled.insert(candidate.chunk.id.clone()) {
                ordered.push(candidate);
            }
        }
    }
    if plan.require_authority_anchors {
        for candidate in candidates
            .iter()
            .filter(|c| c.is_authority && !superseded.contains(&c.chunk.id))
        {
            if scheduled.insert(candidate.chunk.id.clone()) {
                ordered.push(candidate);
            }
        }
    }
    // Direct structural matches precede weaker same-directory neighbors.
    if plan.require_structural_traversal {
        for candidate in candidates
            .iter()
            .filter(|c| c.structural_score >= 0.99 && !superseded.contains(&c.chunk.id))
        {
            if scheduled.insert(candidate.chunk.id.clone()) {
                ordered.push(candidate);
            }
        }
    }
    // The remaining window is filled by score across sections, so a lower-scored
    // structural neighbour never displaces higher-scored supporting evidence.
    let mut remainder = candidates
        .iter()
        .filter(|candidate| scheduled.insert(candidate.chunk.id.clone()))
        .collect::<Vec<_>>();
    remainder.sort_by(|a, b| b.score.total_cmp(&a.score));
    ordered.extend(remainder);

    for candidate in ordered {
        if primary_anchors.len()
            + authority_anchors.len()
            + supporting_evidence.len()
            + structural_neighbors.len()
            >= max_items
        {
            omit(&mut omissions, candidate, "result limit");
            continue;
        }
        let file_count = *per_file
            .get(candidate.chunk.file_path.as_str())
            .unwrap_or(&0);
        if file_count >= config.max_per_file {
            omit(&mut omissions, candidate, "per-file diversity limit");
            continue;
        }
        let directory = Path::new(&candidate.chunk.file_path)
            .parent()
            .map(|path| path.to_string_lossy().to_string())
            .unwrap_or_default();
        if *per_directory.get(&directory).unwrap_or(&0) >= config.max_per_directory {
            omit(&mut omissions, candidate, "per-directory diversity limit");
            continue;
        }

        let remaining = token_budget.saturating_sub(total_tokens);
        if remaining == 0 {
            omit(&mut omissions, candidate, "token budget exhausted");
            continue;
        }
        let is_conversation = candidate.chunk.corpus == CorpusKind::Conversation;
        let ordinary_conversation = is_conversation
            && !crate::planes::authority::has_intent_authority(&candidate.chunk)
            && !candidate.is_authority;
        let allowance = if ordinary_conversation {
            let source_used = conversation_per_source
                .get(
                    candidate
                        .chunk
                        .session_id
                        .as_deref()
                        .unwrap_or(&candidate.chunk.file_path),
                )
                .copied()
                .unwrap_or_default();
            remaining
                .min(ordinary_conversation_budget.saturating_sub(conversation_tokens))
                .min(per_source_budget.saturating_sub(source_used))
        } else {
            remaining
        };
        if allowance == 0 {
            omit(
                &mut omissions,
                candidate,
                "ordinary conversation source share exhausted",
            );
            continue;
        }
        if ordinary_conversation
            && remaining >= 24
            && allowance < estimate_tokens(&candidate.chunk.content).min(24)
        {
            omit(
                &mut omissions,
                candidate,
                "ordinary conversation source share too small for useful snippet",
            );
            continue;
        }

        let (snippet, used) = snippet(&candidate.chunk.content, allowance);
        if used == 0 {
            omit(&mut omissions, candidate, "empty candidate");
            continue;
        }
        total_tokens += used;
        if ordinary_conversation {
            conversation_tokens += used;
            *conversation_per_source
                .entry(
                    candidate
                        .chunk
                        .session_id
                        .as_deref()
                        .unwrap_or(&candidate.chunk.file_path),
                )
                .or_default() += used;
        }
        included.insert(candidate.chunk.id.clone());
        *per_file
            .entry(
                candidate
                    .chunk
                    .session_id
                    .as_deref()
                    .unwrap_or(&candidate.chunk.file_path),
            )
            .or_default() += 1;
        *per_directory.entry(directory).or_default() += 1;

        let snippet = ContextSnippet {
            content: snippet,
            line_start: candidate.chunk.line_start,
            line_end: candidate.chunk.line_end,
            is_truncated: used < estimate_tokens(&candidate.chunk.content),
        };
        let is_superseded = superseded.contains(&candidate.chunk.id);
        let authority = !is_superseded
            && (candidate.is_authority
                || (plan.require_authority_anchors
                    && crate::planes::authority::has_intent_authority(&candidate.chunk)));
        let mut provenance = candidate.provenance.clone();
        if is_superseded {
            provenance
                .reason
                .push_str(" | superseded: historical evidence, not controlling intent");
        }
        if authority {
            authority_anchors.push(ContextAnchor {
                source_reference: candidate.chunk.source_reference.clone(),
                chunk_id: candidate.chunk.id.clone(),
                file_path: candidate.chunk.file_path.clone(),
                snippet,
                score: candidate.score,
                provenance: provenance.clone(),
                is_authority_anchor: true,
                is_conversation,
                session_id: candidate.chunk.session_id.clone(),
                turn_start: candidate.chunk.turn_start,
                turn_end: candidate.chunk.turn_end,
            });
        } else if !is_superseded && primary_anchors.len() < 3 {
            primary_anchors.push(ContextAnchor {
                source_reference: candidate.chunk.source_reference.clone(),
                chunk_id: candidate.chunk.id.clone(),
                file_path: candidate.chunk.file_path.clone(),
                snippet,
                score: candidate.score,
                provenance: provenance.clone(),
                is_authority_anchor: false,
                is_conversation,
                session_id: candidate.chunk.session_id.clone(),
                turn_start: candidate.chunk.turn_start,
                turn_end: candidate.chunk.turn_end,
            });
        } else {
            let evidence = ContextEvidence {
                source_reference: candidate.chunk.source_reference.clone(),
                chunk_id: candidate.chunk.id.clone(),
                file_path: candidate.chunk.file_path.clone(),
                snippet,
                score: candidate.score,
                provenance: provenance.clone(),
                relation_to_anchor: (candidate.structural_score > 0.0)
                    .then(|| "structural neighbor".to_owned()),
                is_conversation,
                session_id: candidate.chunk.session_id.clone(),
                turn_start: candidate.chunk.turn_start,
                turn_end: candidate.chunk.turn_end,
            };
            if candidate.structural_score >= 0.45 && plan.require_structural_traversal {
                structural_neighbors.push(evidence);
            } else {
                supporting_evidence.push(evidence);
            }
        }
    }

    ContextPack {
        receipt: None,
        primary_anchors,
        authority_anchors,
        supporting_evidence,
        structural_neighbors,
        omissions,
        total_tokens_used: total_tokens,
        token_budget,
        candidates_considered: candidates.len().try_into().unwrap_or(u32::MAX),
        candidates_included: included.len().try_into().unwrap_or(u32::MAX),
    }
}

fn path_matches_scope(path: &str, scope: &str) -> bool {
    let normalized = scope.trim_start_matches("./").trim_end_matches('/');
    normalized.is_empty()
        || path == normalized
        || path
            .strip_prefix(normalized)
            .is_some_and(|rest| rest.starts_with('/'))
}

fn snippet(content: &str, remaining_tokens: u32) -> (String, u32) {
    let total = estimate_tokens(content);
    if total <= remaining_tokens {
        return (content.to_owned(), total);
    }
    let max_chars = usize::try_from(remaining_tokens.saturating_mul(4)).unwrap_or(usize::MAX);
    let mut end = content
        .char_indices()
        .nth(max_chars)
        .map_or(content.len(), |(index, _)| index);
    if let Some(newline) = content[..end].rfind('\n') {
        if newline > end / 2 {
            end = newline;
        }
    }
    let value = content[..end].trim_end().to_owned();
    let used = estimate_tokens(&value);
    (value, used)
}

fn estimate_tokens(content: &str) -> u32 {
    let chars = content.chars().count();
    u32::try_from(chars.div_ceil(4)).unwrap_or(u32::MAX)
}

fn omit(omissions: &mut Vec<ContextOmission>, candidate: &RankedCandidate, reason: &str) {
    {
        omissions.push(ContextOmission {
            chunk_id: candidate.chunk.id.clone(),
            file_path: candidate.chunk.file_path.clone(),
            score: candidate.score,
            reason: reason.to_owned(),
        });
    }
}
