//! Error taxonomy shared across Lorengine surfaces.

use std::path::PathBuf;

/// Crate-wide result type.
pub type Result<T> = std::result::Result<T, Error>;

/// Errors are intentionally typed internally and coarsened at the IPC boundary.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid configuration: {0}")]
    Config(String),
    #[error("invalid path: {0:?}")]
    InvalidPath(PathBuf),
    #[error("path escapes project root: {0:?}")]
    PathOutsideRoot(PathBuf),
    #[error("file exceeds configured size limit: {0:?}")]
    FileTooLarge(PathBuf),
    #[error("unsupported or malformed input: {0}")]
    InvalidInput(String),
    #[error("embedding backend failed: {0}")]
    Embedding(String),
    #[error("index is not queryable")]
    NotQueryable,
    #[error("daemon is locked off: {0}")]
    LockedOff(String),
    #[error("another mutating index job is active")]
    MutationBusy,
    #[error("job cancelled before publication: {0}")]
    JobCancelled(String),
    #[error("unsupported capability: {0}")]
    UnsupportedCapability(String),
    #[error("protocol error: {0}")]
    Protocol(String),
    #[error("storage error: {0}")]
    Storage(String),
    #[error("I/O error at {path:?}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    TomlDe(#[from] toml::de::Error),
    #[error(transparent)]
    TomlSer(#[from] toml::ser::Error),
    #[error(transparent)]
    MessagePackEncode(#[from] rmp_serde::encode::Error),
    #[error(transparent)]
    MessagePackDecode(#[from] rmp_serde::decode::Error),
}

impl Error {
    /// Stable, non-sensitive error class exposed to local clients.
    #[must_use]
    pub fn public_class(&self) -> &'static str {
        match self {
            Self::Config(_) => "invalid_config",
            Self::InvalidPath(_) | Self::PathOutsideRoot(_) => "invalid_path",
            Self::FileTooLarge(_) | Self::InvalidInput(_) => "invalid_input",
            Self::Embedding(_) => "embedding_failed",
            Self::NotQueryable => "not_queryable",
            Self::LockedOff(_) => "locked_off",
            Self::MutationBusy => "mutation_busy",
            Self::JobCancelled(_) => "job_cancelled",
            Self::UnsupportedCapability(_) => "unsupported_capability",
            Self::Protocol(_) | Self::MessagePackEncode(_) | Self::MessagePackDecode(_) => {
                "protocol_error"
            }
            Self::Storage(_) => "storage_error",
            Self::Io { .. } | Self::Json(_) | Self::TomlDe(_) | Self::TomlSer(_) => {
                "internal_error"
            }
        }
    }
}

/// Attach path context to I/O results without leaking it over IPC.
pub trait IoContext<T> {
    /// Convert a standard I/O error into Lorengine's path-aware error.
    fn at(self, path: impl Into<PathBuf>) -> Result<T>;
}

impl<T> IoContext<T> for std::io::Result<T> {
    fn at(self, path: impl Into<PathBuf>) -> Result<T> {
        let path = path.into();
        self.map_err(|source| Error::Io { path, source })
    }
}
