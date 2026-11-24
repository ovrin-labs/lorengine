//! Observational terminal-client entry point. Never connects, spawns or writes.

use std::os::unix::fs::FileTypeExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::Config;
use crate::service_state::{self, LockState};
use crate::store::Store;
use crate::types::StatusInfo;
use crate::{Error, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DaemonObservation {
    IntentionallyOff,
    Absent,
    SocketPresent,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientObservation {
    pub protocol_version: u32,
    pub endpoint: PathBuf,
    pub daemon: DaemonObservation,
    pub lock: LockState,
    pub corpus: StatusInfo,
    /// The current store has no source-change observation; never claim fresh from counts.
    pub freshness: String,
}

/// Inspect local lock, socket type and immutable generation without activating anything.
pub fn inspect(project_root: &Path, config: &Config) -> Result<ClientObservation> {
    config.validate()?;
    let endpoint = config.socket_path(project_root);
    let lock = service_state::read(project_root)?;
    let daemon = if lock.locked {
        DaemonObservation::IntentionallyOff
    } else {
        match std::fs::symlink_metadata(&endpoint) {
            Ok(metadata) if metadata.file_type().is_socket() => DaemonObservation::SocketPresent,
            Ok(_) => {
                return Err(Error::Protocol(
                    "daemon endpoint is not a native socket".into(),
                ))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => DaemonObservation::Absent,
            Err(source) => {
                return Err(Error::Io {
                    path: endpoint,
                    source,
                })
            }
        }
    };
    Ok(ClientObservation {
        protocol_version: crate::protocol::PROTOCOL_VERSION,
        endpoint,
        daemon,
        lock,
        corpus: Store::new(project_root).status()?,
        freshness: "unknown".into(),
    })
}
