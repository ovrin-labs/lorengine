//! The only module that talks to the engine: typed wrappers over the CLI's own call path.
use super::super::{adapter, ensure_up, semantic_notice, Empty};
use super::app::{DaemonState, Observation};
use lorengine::{
    client::{self, DaemonObservation},
    config::Config,
    protocol::{self, PathRequest, PlanRequest, QueryRequest, RequestType},
    service_state::{self, LockState},
    types::{ContextPack, HealthInfo, JobReceipt, QueryOptions, StatusInfo, WorkPlan},
    Error,
};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    DaemonAbsent,
    SocketStale,
    LockedOff,
    NotQueryable,
    Busy,
    EmbeddingFailed,
    Invalid,
    Timeout,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiError {
    pub class: String,
    pub text: String,
    pub kind: ErrorKind,
}

impl UiError {
    pub fn invalid(text: impl Into<String>) -> Self {
        Self {
            class: "invalid_input".into(),
            text: text.into(),
            kind: ErrorKind::Invalid,
        }
    }
}

fn socket_params(root: &Path, config: &Config) -> (PathBuf, u64, Duration) {
    (
        config.socket_path(root),
        config.daemon.max_frame_bytes,
        Duration::from_secs(config.daemon.client_timeout_seconds),
    )
}

fn empty_status() -> StatusInfo {
    StatusInfo {
        generation_id: None,
        file_count: 0,
        chunk_count: 0,
        embedding_count: 0,
        storage_bytes: 0,
        queryable: false,
        pipeline_status: "empty".into(),
        build: None,
        last_indexed_at_unix_ms: 0,
        active_job: None,
    }
}

/// Map an engine error to a state-aware class (TECH.md §5).
pub fn classify(error: &Error) -> UiError {
    let (class, message) = adapter::error_parts(error);
    let (kind, text) = match error {
        Error::Io { source, .. } if source.kind() == std::io::ErrorKind::NotFound => {
            (ErrorKind::DaemonAbsent, message)
        }
        Error::Io { source, .. }
            if matches!(
                source.kind(),
                std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::NotConnected
            ) || matches!(source.raw_os_error(), Some(20 | 88)) =>
        {
            (ErrorKind::SocketStale, message)
        }
        Error::LockedOff(reason) => (ErrorKind::LockedOff, reason.clone()),
        Error::NotQueryable => (ErrorKind::NotQueryable, message),
        Error::MutationBusy => (ErrorKind::Busy, message),
        Error::Embedding(inner) => (ErrorKind::EmbeddingFailed, inner.clone()),
        Error::InvalidInput(inner) => (ErrorKind::Invalid, inner.clone()),
        Error::Protocol(raw) if is_timeout(raw) => (ErrorKind::Timeout, message),
        _ => (
            match class.as_str() {
                "locked_off" => ErrorKind::LockedOff,
                "not_queryable" => ErrorKind::NotQueryable,
                "mutation_busy" => ErrorKind::Busy,
                "embedding_failed" => ErrorKind::EmbeddingFailed,
                "invalid_input" => ErrorKind::Invalid,
                _ => ErrorKind::Other,
            },
            message,
        ),
    };
    UiError { class, text, kind }
}

fn is_timeout(raw: &str) -> bool {
    raw.contains("timed out")
        || raw.contains("would block")
        || raw.contains("Resource temporarily unavailable")
}

/// Disk-only observation: lock, socket metadata and store. Never connects.
pub fn inspect(root: &Path, config: &Config) -> Observation {
    match client::inspect(root, config) {
        Ok(seen) => Observation {
            daemon: match seen.daemon {
                DaemonObservation::Absent => DaemonState::Absent,
                DaemonObservation::IntentionallyOff => DaemonState::IntentionallyOff,
                DaemonObservation::SocketPresent => DaemonState::SocketPresent,
            },
            lock: seen.lock,
            corpus: seen.corpus,
            endpoint: seen.endpoint,
            protocol_version: seen.protocol_version,
            freshness: seen.freshness,
            error: None,
        },
        Err(error) => Observation {
            daemon: DaemonState::Degraded,
            lock: LockState {
                locked: false,
                reason: String::new(),
                source: "default".into(),
            },
            corpus: empty_status(),
            endpoint: config.socket_path(root),
            protocol_version: protocol::PROTOCOL_VERSION,
            freshness: "unknown".into(),
            error: Some(classify(&error)),
        },
    }
}

fn refuse_locked(root: &Path) -> Result<(), UiError> {
    let lock = service_state::read(root).map_err(|e| classify(&e))?;
    if lock.locked {
        return Err(classify(&Error::LockedOff(lock.reason)));
    }
    Ok(())
}

pub fn query(
    root: &Path,
    config: &Config,
    text: &str,
    options: &QueryOptions,
    refine: bool,
) -> Result<ContextPack, UiError> {
    refuse_locked(root)?;
    adapter::validate_query(text, options.limit, options.code_only, options.docs_only)
        .map_err(|e| classify(&e))?;
    let (socket, max, timeout) = socket_params(root, config);
    call(
        &socket,
        max,
        timeout,
        if refine {
            RequestType::RefineQuery
        } else {
            RequestType::Query
        },
        &QueryRequest {
            query: text.trim().into(),
            options: options.clone(),
        },
    )
    .map_err(|e| classify(&e))
}

pub fn plan(root: &Path, config: &Config, path: &str) -> Result<WorkPlan, UiError> {
    let (socket, max, timeout) = socket_params(root, config);
    call(
        &socket,
        max,
        timeout,
        RequestType::Plan,
        &PlanRequest {
            operation: "index".into(),
            path: Some(path.into()),
        },
    )
    .map_err(|e| classify(&e))
}

/// Run one owned index request. The request waits for the daemon's terminal response,
/// so joining it cannot leave remote index work behind after a client-side timeout.
pub fn spawn_index_delta(
    root: &Path,
    config: &Config,
    path: &str,
) -> (
    Receiver<Result<Value, UiError>>,
    std::thread::JoinHandle<()>,
) {
    let (socket, max, timeout) = socket_params(root, config);
    let (sender, receiver) = mpsc::channel();
    let path = path.to_string();
    let worker = std::thread::spawn(move || {
        let result = call::<_, Value>(
            &socket,
            max,
            timeout,
            RequestType::IndexDelta,
            &PathRequest { path },
        )
        .map_err(|e| classify(&e));
        let _ = sender.send(result);
    });
    (receiver, worker)
}

/// Thin framing adapter for owned reads: no client timeout detaches remote work.
/// Writes retain their bounded timeout. Remote handlers retain their own operation budgets.
pub(crate) fn call<T: serde::Serialize, R: serde::de::DeserializeOwned>(
    socket: &Path,
    max: u64,
    timeout: Duration,
    request_type: RequestType,
    payload: &T,
) -> lorengine::Result<R> {
    use lorengine::error::IoContext;
    let mut stream = lorengine::transport::connect(socket).at(socket)?;
    stream.set_write_timeout(Some(timeout)).at(socket)?;
    let request = protocol::request(request_type, payload)?;
    protocol::write_frame(&mut stream, &request, max)?;
    let response: protocol::ResponseEnvelope = protocol::read_frame(&mut stream, max)?;
    match response.status.as_str() {
        "ok" => protocol::decode_payload(&response.payload),
        "error" => {
            let error: protocol::ErrorResponse = protocol::decode_payload(&response.payload)?;
            Err(Error::Protocol(format!(
                "{}: {}",
                error.class, error.message
            )))
        }
        _ => Err(Error::Protocol("unknown response status".into())),
    }
}

/// The engine's own degraded-semantics notice (same text as the CLI).
pub fn degraded(pack: &ContextPack) -> Option<String> {
    semantic_notice(pack)
}

pub fn health_status(root: &Path, config: &Config) -> Result<(HealthInfo, StatusInfo), UiError> {
    let (socket, max, timeout) = socket_params(root, config);
    let health: HealthInfo =
        call(&socket, max, timeout, RequestType::Health, &Empty {}).map_err(|e| classify(&e))?;
    let status: StatusInfo =
        call(&socket, max, timeout, RequestType::Status, &Empty {}).map_err(|e| classify(&e))?;
    Ok((health, status))
}

pub fn active_job(root: &Path, config: &Config) -> Result<Option<JobReceipt>, UiError> {
    adapter::active_job(root, config).map_err(|e| classify(&e))
}

pub fn job_status(root: &Path, config: &Config, id: &str) -> Result<JobReceipt, UiError> {
    adapter::job_status(root, config, id).map_err(|e| classify(&e))
}

pub fn cancel(root: &Path, config: &Config, id: &str) -> Result<JobReceipt, UiError> {
    adapter::cancel_observed(root, config, id).map_err(|e| classify(&e))
}

/// Start the daemon through the CLI's own `ensure_up`. That function prints to stdout,
/// so callers must set `needs_clear` afterwards.
pub fn start(root: &Path, config: &Config, config_source: Option<&Path>) -> Result<(), UiError> {
    if config.indexing.auto_index {
        return Err(UiError {
            class: "invalid_input".into(),
            text: "auto_index = true".into(),
            kind: ErrorKind::Invalid,
        });
    }
    let (socket, max, timeout) = socket_params(root, config);
    ensure_up(root, &socket, max, timeout, config_source).map_err(|e| classify(&e))
}

pub fn stop(root: &Path, config: &Config) -> Result<(), UiError> {
    let (socket, max, timeout) = socket_params(root, config);
    call::<_, Value>(&socket, max, timeout, RequestType::Shutdown, &Empty {})
        .map(|_| ())
        .map_err(|e| classify(&e))
}

/// Persist the operator lock and ask a present daemon to shut down (its result is ignored).
pub fn lock_off(root: &Path, config: &Config) -> Result<(), UiError> {
    service_state::lock(root, "TUI operator lock").map_err(|e| classify(&e))?;
    let (socket, max, timeout) = socket_params(root, config);
    if socket.exists() {
        let _ = call::<_, Value>(&socket, max, timeout, RequestType::Shutdown, &Empty {});
    }
    Ok(())
}

pub fn unlock(root: &Path) -> Result<(), UiError> {
    service_state::unlock(root).map_err(|e| classify(&e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;

    fn io_error(kind: io::ErrorKind) -> Error {
        Error::Io {
            path: PathBuf::from("/x/.lorengine/lorengd.sock"),
            source: io::Error::from(kind),
        }
    }

    #[test]
    fn classifies_socket_and_lock_failures() {
        assert_eq!(
            classify(&io_error(io::ErrorKind::NotFound)).kind,
            ErrorKind::DaemonAbsent
        );
        assert_eq!(
            classify(&io_error(io::ErrorKind::ConnectionRefused)).kind,
            ErrorKind::SocketStale
        );
        let locked = classify(&Error::LockedOff("maintenance".into()));
        assert_eq!(
            (locked.kind, locked.text.as_str()),
            (ErrorKind::LockedOff, "maintenance")
        );
    }

    #[test]
    fn classifies_remote_classes_and_timeouts() {
        let remote = |raw: &str| classify(&Error::Protocol(raw.into()));
        assert_eq!(
            remote("not_queryable: no generation").kind,
            ErrorKind::NotQueryable
        );
        assert_eq!(remote("mutation_busy: another job").kind, ErrorKind::Busy);
        assert_eq!(
            remote("embedding_failed: model gone").kind,
            ErrorKind::EmbeddingFailed
        );
        assert_eq!(remote("locked_off: operator").kind, ErrorKind::LockedOff);
        let invalid = remote("invalid_input: limit must be positive");
        assert_eq!(
            (invalid.kind, invalid.text.as_str()),
            (ErrorKind::Invalid, "limit must be positive")
        );
        assert_eq!(
            remote("Resource temporarily unavailable (os error 11)").kind,
            ErrorKind::Timeout
        );
        assert_eq!(
            remote("could not read frame header: timed out").kind,
            ErrorKind::Timeout
        );
        assert_eq!(remote("storage_error: disk").kind, ErrorKind::Other);
    }

    #[test]
    fn local_input_errors_carry_the_inner_message() {
        let e = classify(&Error::InvalidInput(
            "query is required and must be non-empty".into(),
        ));
        assert_eq!(e.kind, ErrorKind::Invalid);
        assert_eq!(e.text, "query is required and must be non-empty");
    }
    #[test]
    fn l04_owned_index_waits_for_remote_completion_past_client_timeout() {
        use std::sync::{
            atomic::{AtomicBool, Ordering},
            Arc,
        };
        let dir = tempfile::tempdir().unwrap();
        let mut config = Config::default();
        config.daemon.socket = ".lorengine/quit.sock".into();
        config.daemon.client_timeout_seconds = 1;
        let socket = config.socket_path(dir.path());
        std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
        let listener = lorengine::transport::bind(&socket).unwrap();
        let finished = Arc::new(AtomicBool::new(false));
        let done = finished.clone();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let request: protocol::RequestEnvelope =
                protocol::read_frame(&mut stream, 16777216).unwrap();
            assert_eq!(request.request_type, RequestType::IndexDelta);
            std::thread::sleep(Duration::from_millis(1100));
            done.store(true, Ordering::SeqCst);
            protocol::write_frame(
                &mut stream,
                &protocol::ok(&serde_json::json!({"generation_id":"finished"})).unwrap(),
                16777216,
            )
            .unwrap();
        });
        let (receiver, worker) = spawn_index_delta(dir.path(), &config, ".");
        let admission = super::super::app::Admission {
            receiver,
            worker: Some(worker),
            started: std::time::Instant::now(),
            scope: dir.path().into(),
        };
        drop(admission);
        assert!(finished.load(Ordering::SeqCst));
        server.join().unwrap();
    }
}
