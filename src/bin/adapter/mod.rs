//! Adapter validation and presentation over the frozen engine contract.
pub mod fronts;
pub mod stores;
use lorengine::{Error, Result};

pub fn validate_query(text: &str, limit: usize, code: bool, docs: bool) -> Result<()> {
    if text.trim().is_empty() {
        return Err(Error::InvalidInput(
            "query is required and must be non-empty".into(),
        ));
    }
    if limit == 0 {
        return Err(Error::InvalidInput(
            "limit must be a positive integer".into(),
        ));
    }
    if code && docs {
        return Err(Error::InvalidInput(
            "code and docs scopes are mutually exclusive".into(),
        ));
    }
    Ok(())
}

// protocol::call freezes remote errors as `class: message`. Recover only known classes.
pub fn error_parts(error: &Error) -> (String, String) {
    if let Error::Protocol(value) = error {
        if let Some((class, message)) = value.split_once(": ") {
            if [
                "invalid_config",
                "invalid_path",
                "invalid_input",
                "embedding_failed",
                "not_queryable",
                "locked_off",
                "mutation_busy",
                "job_cancelled",
                "unsupported_capability",
                "storage_error",
                "protocol_error",
                "internal_error",
            ]
            .contains(&class)
            {
                return (class.into(), message.into());
            }
        }
    }
    (error.public_class().into(), error.to_string())
}

pub fn load(
    root: &std::path::Path,
    explicit: Option<&std::path::Path>,
    socket: Option<&std::path::Path>,
) -> Result<lorengine::config::LoadedConfig> {
    let mut loaded = if let Some(path) = explicit {
        let path = std::fs::canonicalize(path).map_err(|source| Error::Io {
            path: path.into(),
            source,
        })?;
        let raw = std::fs::read_to_string(&path).map_err(|source| Error::Io {
            path: path.clone(),
            source,
        })?;
        lorengine::config::LoadedConfig {
            config: lorengine::config::Config::from_toml(&raw)?,
            source: Some(path),
        }
    } else {
        lorengine::config::load(root)?
    };
    if let Some(socket) = socket {
        loaded.config.daemon.socket = socket.into();
        loaded.config.validate()?;
    }
    Ok(loaded)
}

pub fn inspect(
    root: &std::path::Path,
    loaded: &lorengine::config::LoadedConfig,
) -> Result<serde_json::Value> {
    let observation = lorengine::client::inspect(root, &loaded.config);
    let (observation, error) = match observation {
        Ok(value) => (serde_json::to_value(value)?, serde_json::Value::Null),
        Err(error) => {
            let (code, message) = error_parts(&error);
            (
                serde_json::Value::Null,
                serde_json::json!({"code":code,"message":message}),
            )
        }
    };
    Ok(serde_json::json!({
        "project_root":root, "configuration":loaded.source,
        "socket":loaded.config.socket_path(root), "data_root":root.join(".lorengine/index"),
        "effective_config_blake3":blake3::hash(&serde_json::to_vec(&loaded.config)?).to_hex().to_string(),
        "configuration_raw_blake3":loaded.source.as_ref().map(|p| std::fs::read(p).map(|b| blake3::hash(&b).to_hex().to_string())).transpose().map_err(|e| Error::Protocol(e.to_string()))?,
        "effective_config":loaded.config, "freshness":"unknown", "observation":observation,
        "observation_error":error, "serving_process":"unverified; socket metadata is not process identity"
    }))
}

pub fn status(
    root: &std::path::Path,
    loaded: &lorengine::config::LoadedConfig,
) -> Result<serde_json::Value> {
    let binding = inspect(root, loaded)?;
    let local = binding
        .pointer("/observation/corpus")
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    let socket = loaded.config.socket_path(root);
    let mut value = if !socket.exists() || lorengine::service_state::read(root)?.locked {
        local
    } else {
        lorengine::protocol::call::<_, serde_json::Value>(
            &socket,
            lorengine::protocol::RequestType::Status,
            &serde_json::json!({}),
            loaded.config.daemon.max_frame_bytes,
            std::time::Duration::from_secs(loaded.config.daemon.client_timeout_seconds),
        )
        .unwrap_or_else(|error| {
            let (code, message) = error_parts(&error);
            serde_json::json!({"error":{"code":code,"message":message}})
        })
    };
    if !value.is_object() {
        value = serde_json::json!({});
    }
    value["binding"] = binding;
    Ok(value)
}

fn remote_job_call<T: serde::Serialize, R: serde::de::DeserializeOwned>(
    root: &std::path::Path,
    config: &lorengine::config::Config,
    kind: lorengine::protocol::RequestType,
    request: &T,
) -> Result<R> {
    let lock = lorengine::service_state::read(root)?;
    if lock.locked {
        return Err(Error::LockedOff(lock.reason));
    }
    lorengine::protocol::call(
        &config.socket_path(root),
        kind,
        request,
        config.daemon.max_frame_bytes,
        std::time::Duration::from_secs(config.daemon.client_timeout_seconds),
    )
}

pub fn active_job(
    root: &std::path::Path,
    config: &lorengine::config::Config,
) -> Result<Option<lorengine::types::JobReceipt>> {
    remote_job_call(
        root,
        config,
        lorengine::protocol::RequestType::ActiveJob,
        &lorengine::protocol::ActiveJobRequest {},
    )
}

pub fn job_status(
    root: &std::path::Path,
    config: &lorengine::config::Config,
    id: &str,
) -> Result<lorengine::types::JobReceipt> {
    remote_job_call(
        root,
        config,
        lorengine::protocol::RequestType::JobStatus,
        &lorengine::protocol::JobStatusRequest { job_id: id.into() },
    )
}

pub fn cancel_observed(
    root: &std::path::Path,
    config: &lorengine::config::Config,
    id: &str,
) -> Result<lorengine::types::JobReceipt> {
    let active = active_job(root, config)?;
    if !active.as_ref().is_some_and(|receipt| {
        receipt.job_id == id && receipt.state == lorengine::types::JobState::Running
    }) {
        return Err(Error::InvalidInput("no matching active unique job ID; cancellation not requested; use job-status to resolve completed/evicted/restart races".into()));
    }
    // Observation is not a lease: the daemon owns publication-gate/completed refusal.
    remote_job_call(
        root,
        config,
        lorengine::protocol::RequestType::CancelJob,
        &lorengine::protocol::CancelJobRequest { job_id: id.into() },
    )
}
