//! Deterministic query intent classification and budget allocation.

use std::collections::BTreeSet;

use crate::config::Config;
use crate::types::{LexicalField, QueryIntent, QueryOptions, QueryPlan};

/// Build a transparent query plan. Explicit hints override heuristics.
#[must_use]
pub fn plan(query: &str, options: &QueryOptions, config: &Config) -> QueryPlan {
    let lower = query.to_ascii_lowercase();
    let (intent, rule) = options
        .intent_hint
        .map(|intent| (intent, "explicit intent hint".to_owned()))
        .unwrap_or_else(|| classify(&lower));

    let authority_guarantee_paths = guarantees(&lower, config);
    let (semantic_budget, lexical_budget, structural_budget) = match intent {
        QueryIntent::SymbolPath => (40, 100, 60),
        QueryIntent::Governance => (70, 80, 50),
        QueryIntent::Exploratory => (110, 70, 60),
        QueryIntent::ChangeLocal => (60, 70, 100),
        QueryIntent::Relationship => (80, 60, 110),
    };
    QueryPlan {
        intent,
        semantic_budget,
        lexical_budget,
        structural_budget,
        require_structural_traversal: matches!(
            intent,
            QueryIntent::ChangeLocal | QueryIntent::Relationship | QueryIntent::SymbolPath
        ),
        require_authority_anchors: intent == QueryIntent::Governance
            || !authority_guarantee_paths.is_empty(),
        search_staging_first: matches!(intent, QueryIntent::ChangeLocal),
        lexical_field: lexical_field(query, intent),
        authority_guarantee_paths,
        context_aggressiveness: match intent {
            QueryIntent::SymbolPath => 0.55,
            QueryIntent::Governance => 0.75,
            QueryIntent::Exploratory => 1.0,
            QueryIntent::ChangeLocal => 0.8,
            QueryIntent::Relationship => 0.9,
        },
        classification_rule: rule,
    }
}

fn classify(query: &str) -> (QueryIntent, String) {
    if contains_any(
        query,
        &[
            "policy",
            "authority",
            "canonical",
            "governance",
            "constitution",
            "source of truth",
            "must",
            "rule",
        ],
    ) {
        return (QueryIntent::Governance, "governance vocabulary".into());
    }
    // Whole-word match: comparative wording ("difference", "differ") must not
    // match the `diff` stem.
    if contains_any_word(
        query,
        &[
            "changed",
            "recent",
            "recently",
            "latest",
            "since",
            "modified",
            "updated",
            "edit",
            "edits",
            "edited",
            "diff",
            "diffs",
            "today",
            "yesterday",
        ],
    ) || contains_any(
        query,
        &["working on", "current task", "what's new", "what is new"],
    ) {
        return (QueryIntent::ChangeLocal, "change-local vocabulary".into());
    }
    if contains_any(
        query,
        &[
            "related",
            "relationship",
            "depends on",
            "calls",
            "imports",
            "used by",
            "connected",
        ],
    ) {
        return (QueryIntent::Relationship, "relationship vocabulary".into());
    }
    if query.contains("::")
        || query.contains('/')
        || query.contains(".rs")
        || query.contains(".zig")
        || contains_any(
            query,
            &[
                "function",
                "struct",
                "class",
                "symbol",
                "definition",
                "path",
            ],
        )
    {
        return (QueryIntent::SymbolPath, "symbol-or-path vocabulary".into());
    }
    (QueryIntent::Exploratory, "exploratory default".into())
}

fn lexical_field(query: &str, intent: QueryIntent) -> Option<LexicalField> {
    if query.contains('/') || query.contains('\\') {
        return Some(LexicalField::Path);
    }
    if query.contains("::") || matches!(intent, QueryIntent::SymbolPath) {
        return Some(LexicalField::Symbol);
    }
    if query.trim_start().starts_with('#') {
        return Some(LexicalField::Heading);
    }
    None
}

fn guarantees(query: &str, config: &Config) -> Vec<String> {
    let mut paths = BTreeSet::new();
    for (trigger, guaranteed) in &config.authority.guarantees {
        if query.contains(&trigger.to_ascii_lowercase()) {
            paths.extend(guaranteed.iter().cloned());
        }
    }
    paths.into_iter().collect()
}

fn contains_any_word(value: &str, needles: &[&str]) -> bool {
    value
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|word| needles.contains(&word))
}

fn contains_any(value: &str, needles: &[&str]) -> bool {
    needles.iter().any(|needle| value.contains(needle))
}

#[cfg(test)]
mod comparative_trigger_tests {
    use super::*;

    #[test]
    fn comparative_wording_is_not_change_local() {
        for q in [
            "what is the only difference between qream and herdr",
            "how do qream and herdr differ",
            "qream versus herdr",
        ] {
            assert_ne!(classify(q).0, QueryIntent::ChangeLocal, "{q}");
        }
        for q in [
            "what changed recently in the reports",
            "diff of the planner",
            "updated since monday",
        ] {
            assert_eq!(classify(q).0, QueryIntent::ChangeLocal, "{q}");
        }
    }
}
