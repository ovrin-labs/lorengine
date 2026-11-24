//! Stable data contracts for indexing and retrieval.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Logical source corpus. Code and conversation records remain separate
/// citizens even when queried together.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CorpusKind {
    /// Source code and project documentation.
    Project,
    /// Approved local conversation/session material.
    Conversation,
}

/// Broad content class.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChunkType {
    Code,
    Document,
    Voice,
    Conversation,
}

/// Language classification used by chunking and filtering.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Language {
    Zig,
    Rust,
    Python,
    TypeScript,
    JavaScript,
    Svelte,
    Css,
    Shell,
    Elixir,
    Kotlin,
    C,
    Cpp,
    Markdown,
    Yaml,
    Toml,
    Json,
    Other(String),
}

/// A content-addressed unit of searchable source material.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Chunk {
    pub id: String,
    pub content_hash: String,
    pub file_path: String,
    pub corpus: CorpusKind,
    pub chunk_type: ChunkType,
    pub language: Option<Language>,
    pub symbol: Option<String>,
    pub section_headers: Vec<String>,
    pub content: String,
    pub line_start: u32,
    pub line_end: u32,
    pub modified_at_unix_ms: i64,
    pub indexed_at_unix_ms: i64,
    pub session_id: Option<String>,
    pub turn_start: Option<u32>,
    pub turn_end: Option<u32>,
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
}

/// Indexed file evidence retained in each immutable generation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileRecord {
    pub path: String,
    pub size_bytes: u64,
    pub modified_at_unix_ms: i64,
    pub content_hash: String,
    pub chunk_ids: Vec<String>,
    pub corpus: CorpusKind,
}

/// A candidate score from one retrieval plane.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlaneHit {
    pub chunk_id: String,
    pub score: f32,
    #[serde(default)]
    pub reason: Option<String>,
}

/// User intent family used to allocate retrieval effort.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueryIntent {
    SymbolPath,
    Governance,
    Exploratory,
    ChangeLocal,
    Relationship,
}

/// Lexical field constraint inferred by the planner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LexicalField {
    Body,
    Path,
    Symbol,
    Heading,
}

/// Complete plan for one query.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QueryPlan {
    pub intent: QueryIntent,
    pub semantic_budget: usize,
    pub lexical_budget: usize,
    pub structural_budget: usize,
    pub require_structural_traversal: bool,
    pub require_authority_anchors: bool,
    pub search_staging_first: bool,
    pub lexical_field: Option<LexicalField>,
    pub authority_guarantee_paths: Vec<String>,
    pub context_aggressiveness: f32,
    pub classification_rule: String,
}

/// Query filters and follow-up controls.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct QueryOptions {
    pub limit: usize,
    pub code_only: bool,
    pub docs_only: bool,
    pub exclude_chunk_ids: Vec<String>,
    pub exclude_paths: Vec<String>,
    pub boost_paths: Vec<String>,
    pub token_budget: Option<u32>,
    pub intent_hint: Option<QueryIntent>,
}

/// Provenance for a ranked item.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Provenance {
    pub planes: Vec<String>,
    pub scores: Vec<f32>,
    pub reason: String,
}

/// Context snippet emitted to clients.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextSnippet {
    pub content: String,
    pub line_start: u32,
    pub line_end: u32,
    pub is_truncated: bool,
}

/// Primary or authority anchor.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContextAnchor {
    pub chunk_id: String,
    pub file_path: String,
    pub snippet: ContextSnippet,
    pub score: f32,
    pub provenance: Provenance,
    pub is_authority_anchor: bool,
    pub is_conversation: bool,
    pub session_id: Option<String>,
    pub turn_start: Option<u32>,
    pub turn_end: Option<u32>,
}

/// Supporting or structural evidence.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContextEvidence {
    pub chunk_id: String,
    pub file_path: String,
    pub snippet: ContextSnippet,
    pub score: f32,
    pub provenance: Provenance,
    pub relation_to_anchor: Option<String>,
    pub is_conversation: bool,
    pub session_id: Option<String>,
    pub turn_start: Option<u32>,
    pub turn_end: Option<u32>,
}

/// Candidate omitted during context compilation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContextOmission {
    pub chunk_id: String,
    pub file_path: String,
    pub score: f32,
    pub reason: String,
}

/// Canonical query response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContextPack {
    pub primary_anchors: Vec<ContextAnchor>,
    pub authority_anchors: Vec<ContextAnchor>,
    pub supporting_evidence: Vec<ContextEvidence>,
    pub structural_neighbors: Vec<ContextEvidence>,
    pub omissions: Vec<ContextOmission>,
    pub total_tokens_used: u32,
    pub token_budget: u32,
    pub candidates_considered: u32,
    pub candidates_included: u32,
}

/// Dry-run estimate for mutating work.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkPlan {
    pub operation: String,
    pub scope: PathBuf,
    pub files_considered: u64,
    pub files_indexable: u64,
    pub files_skipped: u64,
    pub bytes_indexable: u64,
    pub existing_generation: Option<String>,
    pub will_write: bool,
    pub blocked: bool,
    pub reasons: Vec<String>,
}

/// Runtime health is deliberately distinct from corpus status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthInfo {
    pub daemon_identity: String,
    pub endpoint: String,
    pub uptime_seconds: u64,
    pub query_count: u64,
    pub error_count: u64,
    pub pipeline_status: String,
    pub embedding_backend: String,
}

/// Corpus status for the active generation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusInfo {
    pub generation_id: Option<String>,
    pub file_count: u64,
    pub chunk_count: u64,
    pub embedding_count: u64,
    pub storage_bytes: u64,
    pub queryable: bool,
    pub pipeline_status: String,
    pub last_indexed_at_unix_ms: i64,
    pub active_job: Option<String>,
}
