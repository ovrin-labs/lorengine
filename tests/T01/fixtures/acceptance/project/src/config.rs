//! Configuration discovery, parsing, and validation.

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{Error, IoContext, Result};

/// Embedding model tier retained for CLI and configuration compatibility.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ModelTier {
    Lite,
    #[default]
    Standard,
    Pro,
}

/// User-assigned authority tier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthorityTier {
    Critical,
    High,
    Standard,
    Low,
}

impl AuthorityTier {
    /// Multiplicative ranking weight.
    #[must_use]
    pub const fn multiplier(self) -> f32 {
        match self {
            Self::Critical => 1.35,
            Self::High => 1.18,
            Self::Standard => 1.0,
            Self::Low => 0.72,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct EngineConfig {
    pub model_tier: ModelTier,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            model_tier: ModelTier::Standard,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CorpusConfig {
    pub roots: Vec<PathBuf>,
    pub chat_paths: Vec<PathBuf>,
}

impl Default for CorpusConfig {
    fn default() -> Self {
        Self {
            roots: vec![PathBuf::from(".")],
            chat_paths: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AuthorityConfig {
    pub boost: BTreeMap<String, AuthorityTier>,
    pub suppress: BTreeMap<String, AuthorityTier>,
    /// Paths that must be represented for matching governance queries.
    pub guarantees: BTreeMap<String, Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct IndexingConfig {
    /// Daemon startup remains cheap unless the operator explicitly opts in.
    pub auto_index: bool,
    pub ignore: Vec<String>,
    pub pollution_paths: Vec<String>,
    pub skip_extensions: Vec<String>,
    pub extensions: Vec<String>,
    #[serde(deserialize_with = "deserialize_byte_size")]
    pub max_file_size: u64,
    pub follow_symlinks: bool,
    pub max_files_per_job: u64,
    #[serde(deserialize_with = "deserialize_byte_size")]
    pub max_bytes_per_job: u64,
}

impl Default for IndexingConfig {
    fn default() -> Self {
        Self {
            auto_index: false,
            ignore: Vec::new(),
            pollution_paths: Vec::new(),
            skip_extensions: Vec::new(),
            extensions: Vec::new(),
            max_file_size: 10 * 1024 * 1024,
            follow_symlinks: false,
            max_files_per_job: 250_000,
            max_bytes_per_job: 64 * 1024 * 1024 * 1024,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DaemonConfig {
    pub socket: PathBuf,
    pub worker_threads: usize,
    pub client_timeout_seconds: u64,
    pub max_frame_bytes: u64,
}

impl Default for DaemonConfig {
    fn default() -> Self {
        Self {
            socket: PathBuf::from(".lorengine/lorengd.sock"),
            worker_threads: 4,
            client_timeout_seconds: 30,
            max_frame_bytes: 16 * 1024 * 1024,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MaintenanceConfig {
    pub retain_generations: usize,
    pub retain_younger_than_seconds: u64,
    pub protect_generations: Vec<String>,
    pub include_invalid_generations: bool,
    #[serde(deserialize_with = "deserialize_byte_size")]
    pub max_apply_bytes: u64,
}

impl Default for MaintenanceConfig {
    fn default() -> Self {
        Self {
            retain_generations: 8,
            retain_younger_than_seconds: 0,
            protect_generations: Vec::new(),
            include_invalid_generations: false,
            max_apply_bytes: 0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EmbeddingBackendKind {
    Hashing,
    Command,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct EmbeddingConfig {
    pub backend: EmbeddingBackendKind,
    pub dimensions: usize,
    pub model_id: String,
    pub command: Vec<String>,
    pub model_path: Option<PathBuf>,
    pub model_blake3: Option<String>,
    pub batch_size: usize,
}

impl Default for EmbeddingConfig {
    fn default() -> Self {
        Self {
            backend: EmbeddingBackendKind::Hashing,
            dimensions: 384,
            model_id: "lorengine-hashing-v1".to_owned(),
            command: Vec::new(),
            model_path: None,
            model_blake3: None,
            batch_size: 64,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RetrievalConfig {
    pub token_budget: u32,
    pub max_candidates: usize,
    pub max_per_file: usize,
    pub max_per_directory: usize,
    pub conversation_share: f32,
    pub code_recency_half_life_hours: f64,
    pub conversation_recency_half_life_hours: f64,
}

impl Default for RetrievalConfig {
    fn default() -> Self {
        Self {
            token_budget: 4_000,
            max_candidates: 200,
            max_per_file: 3,
            max_per_directory: 8,
            conversation_share: 0.30,
            code_recency_half_life_hours: 24.0 * 14.0,
            conversation_recency_half_life_hours: 24.0 * 7.0,
        }
    }
}

/// Complete configuration. The first discovered file wins; files are not merged.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub engine: EngineConfig,
    pub corpus: CorpusConfig,
    pub authority: AuthorityConfig,
    pub indexing: IndexingConfig,
    pub daemon: DaemonConfig,
    pub maintenance: MaintenanceConfig,
    pub embedding: EmbeddingConfig,
    pub retrieval: RetrievalConfig,
}

/// Loaded configuration plus its provenance.
#[derive(Debug, Clone)]
pub struct LoadedConfig {
    pub config: Config,
    pub source: Option<PathBuf>,
}

impl Config {
    /// Parse and validate a TOML string.
    pub fn from_toml(input: &str) -> Result<Self> {
        let config: Self = toml::from_str(input)?;
        config.validate()?;
        Ok(config)
    }

    /// Validate values with operational consequences.
    pub fn validate(&self) -> Result<()> {
        if self.daemon.worker_threads == 0 {
            return Err(Error::Config(
                "daemon.worker_threads must be positive".into(),
            ));
        }
        if self.daemon.socket.as_os_str().is_empty()
            || self.daemon.socket.is_absolute()
            || self.daemon.socket.components().any(|component| {
                matches!(
                    component,
                    Component::ParentDir | Component::RootDir | Component::Prefix(_)
                )
            })
        {
            return Err(Error::Config(
                "daemon.socket must be a non-empty project-relative path without parent traversal"
                    .into(),
            ));
        }
        if self.daemon.max_frame_bytes == 0 || self.daemon.max_frame_bytes > 64 * 1024 * 1024 {
            return Err(Error::Config(
                "daemon.max_frame_bytes must be between 1 and 67108864".into(),
            ));
        }
        if self.indexing.max_file_size == 0 {
            return Err(Error::Config(
                "indexing.max_file_size must be positive".into(),
            ));
        }
        if self.indexing.follow_symlinks {
            return Err(Error::Config(
                "indexing.follow_symlinks is not supported by this foundation; keep it false"
                    .into(),
            ));
        }
        if self.embedding.dimensions < 32 || self.embedding.dimensions > 65_536 {
            return Err(Error::Config(
                "embedding.dimensions must be between 32 and 65536".into(),
            ));
        }
        if self
            .embedding
            .model_path
            .as_ref()
            .is_some_and(|path| !path.is_absolute())
        {
            return Err(Error::Config(
                "embedding.model_path must be absolute for reproducible daemon startup".into(),
            ));
        }
        if matches!(self.embedding.backend, EmbeddingBackendKind::Command)
            && self.embedding.command.is_empty()
        {
            return Err(Error::Config(
                "embedding.command is required for the command backend".into(),
            ));
        }
        if !(0.0..=1.0).contains(&self.retrieval.conversation_share) {
            return Err(Error::Config(
                "retrieval.conversation_share must be between 0 and 1".into(),
            ));
        }
        if self.maintenance.max_apply_bytes != 0 {
            return Err(Error::Config(
                "maintenance.max_apply_bytes is reserved for an apply surface not implemented in this rewrite; keep it 0"
                    .into(),
            ));
        }
        for extension in self
            .indexing
            .extensions
            .iter()
            .chain(self.indexing.skip_extensions.iter())
        {
            validate_extension(extension)?;
        }
        Ok(())
    }

    /// Resolve a relative daemon socket against the project root.
    #[must_use]
    pub fn socket_path(&self, project_root: &Path) -> PathBuf {
        if self.daemon.socket.is_absolute() {
            self.daemon.socket.clone()
        } else {
            project_root.join(&self.daemon.socket)
        }
    }
}

/// Discover configuration using the documented first-file-wins order.
pub fn load(project_root: &Path) -> Result<LoadedConfig> {
    let candidates = [
        env::var_os("LORENGINE_CONFIG").map(PathBuf::from),
        Some(project_root.join(".lorengine.toml")),
        home_dir().map(|home| home.join(".lorengine/config.toml")),
    ];

    for candidate in candidates.into_iter().flatten() {
        if candidate.is_file() {
            let text = fs::read_to_string(&candidate).at(&candidate)?;
            return Ok(LoadedConfig {
                config: Config::from_toml(&text)?,
                source: Some(candidate),
            });
        }
    }

    let config = Config::default();
    config.validate()?;
    Ok(LoadedConfig {
        config,
        source: None,
    })
}

fn home_dir() -> Option<PathBuf> {
    env::var_os("HOME").map(PathBuf::from)
}

fn validate_extension(value: &str) -> Result<()> {
    if value.len() < 2
        || !value.starts_with('.')
        || value[1..]
            .chars()
            .any(|character| !(character.is_ascii_alphanumeric() || character == '_'))
    {
        return Err(Error::Config(format!(
            "invalid file extension `{value}`; expected a leading dot and ASCII word characters"
        )));
    }
    Ok(())
}

fn deserialize_byte_size<'de, D>(deserializer: D) -> std::result::Result<u64, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Value {
        Integer(u64),
        Text(String),
    }

    match Value::deserialize(deserializer)? {
        Value::Integer(value) => Ok(value),
        Value::Text(value) => parse_byte_size(&value).map_err(serde::de::Error::custom),
    }
}

/// Parse an integer byte count or a human-readable binary size.
pub fn parse_byte_size(value: &str) -> std::result::Result<u64, String> {
    let trimmed = value.trim();
    if let Ok(bytes) = trimmed.parse::<u64>() {
        return Ok(bytes);
    }

    let split_at = trimmed
        .find(|character: char| !character.is_ascii_digit() && character != '.')
        .ok_or_else(|| format!("invalid byte size `{trimmed}`"))?;
    let number: f64 = trimmed[..split_at]
        .parse()
        .map_err(|_| format!("invalid byte size `{trimmed}`"))?;
    let unit = trimmed[split_at..].trim().to_ascii_uppercase();
    let multiplier = match unit.as_str() {
        "B" => 1_f64,
        "KB" | "KIB" => 1024_f64,
        "MB" | "MIB" => 1024_f64.powi(2),
        "GB" | "GIB" => 1024_f64.powi(3),
        "TB" | "TIB" => 1024_f64.powi(4),
        _ => return Err(format!("unsupported byte-size unit `{unit}`")),
    };
    let bytes = number * multiplier;
    if !bytes.is_finite() || bytes < 0.0 || bytes > u64::MAX as f64 {
        return Err(format!("byte size out of range `{trimmed}`"));
    }
    Ok(bytes.round() as u64)
}
