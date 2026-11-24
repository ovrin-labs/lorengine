//! Operator-controlled daemon lock-off state.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{IoContext, Result};

const LEGACY_LOCK: &str = "/tmp/lorengine-off.lock";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockState {
    pub locked: bool,
    pub reason: String,
    pub source: String,
}

fn state_path(project_root: &Path) -> PathBuf {
    project_root.join(".lorengine/service-state.json")
}

/// Read the project state first, then the legacy global lock for compatibility.
pub fn read(project_root: &Path) -> Result<LockState> {
    let path = state_path(project_root);
    if path.is_file() {
        let text = fs::read_to_string(&path).at(&path)?;
        let state: LockState = serde_json::from_str(&text)?;
        return Ok(state);
    }

    let legacy = Path::new(LEGACY_LOCK);
    if legacy.is_file() {
        let reason = fs::read_to_string(legacy)
            .unwrap_or_else(|_| "legacy operator lock".to_owned())
            .trim()
            .to_owned();
        return Ok(LockState {
            locked: true,
            reason,
            source: "legacy".to_owned(),
        });
    }

    Ok(LockState {
        locked: false,
        reason: String::new(),
        source: "default".to_owned(),
    })
}

/// Persist an operator lock atomically.
pub fn lock(project_root: &Path, reason: &str) -> Result<()> {
    let state = LockState {
        locked: true,
        reason: reason.trim().to_owned(),
        source: "project".to_owned(),
    };
    write(project_root, &state)
}

/// Persist the unlocked state instead of silently deleting evidence.
pub fn unlock(project_root: &Path) -> Result<()> {
    let state = LockState {
        locked: false,
        reason: String::new(),
        source: "project".to_owned(),
    };
    write(project_root, &state)
}

fn write(project_root: &Path, state: &LockState) -> Result<()> {
    let path = state_path(project_root);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).at(parent)?;
        fs::set_permissions(parent, fs::Permissions::from_mode(0o700)).at(parent)?;
    }
    let temporary = path.with_extension("json.tmp");
    let body = serde_json::to_vec_pretty(state)?;
    fs::write(&temporary, body).at(&temporary)?;
    fs::set_permissions(&temporary, fs::Permissions::from_mode(0o600)).at(&temporary)?;
    fs::rename(&temporary, &path).at(&path)?;
    Ok(())
}
