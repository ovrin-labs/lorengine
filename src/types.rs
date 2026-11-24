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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_reference: Option<SourceReference>,
}

/// A source refused during bounded corpus preparation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceOmission {
    pub path: String,
    pub code: OmissionCode,
    pub detail: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OmissionCode {
    Empty,
    NoMicrophoneSegments,
    LocatorCollision,
    NonUtf8,
    NulByte,
    ChangedDuringRead,
    NoSearchableMessages,
    UnsupportedContent,
}

/// Compatibility of stored document vectors, independently of source identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmbeddingReuseIdentity {
    pub model_id: String,
    pub command_blake3: Option<String>,
    pub model_blake3: Option<String>,
    pub preprocessing_identity: Option<String>,
    #[serde(default)]
    pub configured_preprocessing_identity: Option<String>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_reference: Option<SourceReference>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_reference: Option<SourceReference>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt: Option<ContextReceipt>,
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
    #[serde(default)]
    pub embed_chunks: u64,
    #[serde(default)]
    pub sample_chunks: u64,
    #[serde(default)]
    pub sample_chunks_per_second: u64,
    #[serde(default)]
    pub estimate_threads: u32,
    #[serde(default)]
    pub estimated_milliseconds: u64,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_status: Option<ModelStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rerank_status: Option<RerankStatus>,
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
    /// A light-store full build that has committed checkpoints but not its final publication.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build: Option<BuildProgress>,
}

/// Files committed so far by an unfinished light-store full build, of the files it planned.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildProgress {
    pub committed_files: u64,
    pub planned_files: u64,
}

/// Version of the additive standalone source and context contracts.
pub const STANDALONE_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    Project,
    Document,
    NativeChat,
    Voxtype,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceStanding {
    Original,
    Derived,
    Unknown,
}

/// Intent authority is separate from retrieval relevance and observed reliability.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthorityStanding {
    Unknown,
    Operator,
    Governance,
    Agent,
    Research,
    Observation,
}

/// One-based inclusive lines; native identifiers and milliseconds remain exact.
/// Missing values mean unknown, never inferred native lineage.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceLocator {
    pub line_start: Option<u32>,
    pub line_end: Option<u32>,
    pub session_id: Option<String>,
    pub turn_id: Option<String>,
    pub segment_id: Option<u32>,
    pub start_ms: Option<u64>,
    pub end_ms: Option<u64>,
}

/// Admission evidence. Hashes name complete raw files, not snippets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceReference {
    pub schema_version: u32,
    pub source_id: String,
    pub source_kind: SourceKind,
    pub admitted_path: String,
    pub admitted_blake3: String,
    pub original_path: Option<String>,
    pub original_blake3: Option<String>,
    pub locator: SourceLocator,
    pub standing: SourceStanding,
    pub authority: AuthorityStanding,
    pub supersedes: Vec<String>,
    pub annotations: BTreeMap<String, String>,
}

impl SourceReference {
    /// Validate the common envelope without claiming that an original was verified.
    pub fn validate(&self) -> crate::Result<()> {
        use crate::Error;
        if self.schema_version != STANDALONE_SCHEMA_VERSION {
            return Err(Error::InvalidInput(
                "unsupported source-reference schema version".into(),
            ));
        }
        let digest = |s: &str| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit());
        if self.source_id.is_empty()
            || self.admitted_path.is_empty()
            || !digest(&self.admitted_blake3)
            || self.original_blake3.as_deref().is_some_and(|s| !digest(s))
        {
            return Err(Error::InvalidInput(
                "invalid source-reference identity or digest".into(),
            ));
        }
        let l = &self.locator;
        if l.line_start == Some(0)
            || l.line_end == Some(0)
            || matches!((l.line_start, l.line_end), (Some(a), Some(b)) if a > b)
            || matches!((l.start_ms, l.end_ms), (Some(a), Some(b)) if a > b)
        {
            return Err(Error::InvalidInput(
                "invalid source-reference locator range".into(),
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelState {
    Bootstrap,
    Unverified,
    Ready,
    Blocked,
}

/// Observation, not a model launch or a semantic quality certificate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelStatus {
    pub schema_version: u32,
    pub backend: String,
    pub identity: String,
    pub dimensions: usize,
    pub state: ModelState,
    pub model_path: Option<PathBuf>,
    pub model_blake3: Option<String>,
    pub tool_path: Option<PathBuf>,
    pub tool_blake3: Option<String>,
    pub tokenizer_identity: Option<String>,
    pub preprocessing_identity: Option<String>,
    pub reasons: Vec<String>,
}

/// Bound to the generation loaded for this query, never a later current pointer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContextReceipt {
    pub schema_version: u32,
    pub generation_id: String,
    pub source_digest: String,
    pub model_identity: String,
    pub embedding_dimensions: usize,
    pub config_blake3: String,
    pub query_blake3: String,
    pub query_options: QueryOptions,
    pub plan: QueryPlan,
    pub model_status: ModelStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rerank: Option<RerankStatus>,
    pub warnings: Vec<String>,
}

/// State of the optional rerank stage. `off` is the default; a configured but failing
/// stage reports `degraded` for that query and the fused order is returned unchanged.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RerankState {
    Off,
    Unverified,
    Active,
    Degraded,
    Blocked,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RerankStatus {
    pub state: RerankState,
    pub model_id: String,
    pub depth: usize,
    pub model_path: Option<PathBuf>,
    pub model_blake3: Option<String>,
    pub tool_blake3: Option<String>,
    /// Candidates actually scored by this query (0 in health/status observations).
    pub scored: usize,
    pub reasons: Vec<String>,
}

/// Reserved lifecycle contracts; foundation handlers explicitly refuse these.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    Queued,
    Running,
    Completed,
    Cancelled,
    Interrupted,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobReceipt {
    #[serde(default)]
    pub omissions: Vec<SourceOmission>,
    #[serde(default)]
    pub embedded: u64,
    #[serde(default)]
    pub reused: u64,
    pub schema_version: u32,
    pub job_id: String,
    pub operation: String,
    pub state: JobState,
    pub generation_id: Option<String>,
    pub reasons: Vec<String>,
}

/// A preview bound to an active-generation observation and exact candidate identities.
/// T05 must revalidate this plan at apply; possession is not an authority grant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GenerationPrunePlan {
    pub schema_version: u32,
    pub plan_id: String,
    pub active_generation_id: Option<String>,
    pub candidates: Vec<String>,
    pub protected_generations: Vec<String>,
    pub candidate_digest: String,
    pub will_write: bool,
    pub blocked: bool,
    pub reasons: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GenerationPruneReceipt {
    pub schema_version: u32,
    pub plan_id: String,
    pub deleted_generations: Vec<String>,
    pub retained_generations: Vec<String>,
    pub completed: bool,
    pub reasons: Vec<String>,
}

impl WorkPlan {
    /// Today's limit is two hours on two CPU threads; a refused plan starts no write.
    pub fn apply_embedding_estimate(&mut self, chunks: u64, sample: u64, rate: f64) {
        self.embed_chunks = chunks;
        self.sample_chunks = sample;
        self.sample_chunks_per_second = rate.round().clamp(0.0, u64::MAX as f64) as u64;
        self.estimate_threads = 2;
        self.estimated_milliseconds = if chunks == 0 {
            0
        } else if rate.is_finite() && rate > 0.0 && sample > 0 {
            (chunks as f64 / rate / 2.0 * 1000.0)
                .ceil()
                .min(u64::MAX as f64) as u64
        } else {
            u64::MAX
        };
        if self.estimated_milliseconds > 7_200_000 {
            self.blocked = true;
            self.will_write = false;
            self.reasons
                .push("selected corpus exceeds the two-hour build limit on two CPU threads".into());
        }
    }
}
