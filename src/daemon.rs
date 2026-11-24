//! Local Unix-domain-socket daemon.

use std::fs;
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use crate::engine::Engine;
use crate::error::{Error, IoContext, Result};
use crate::protocol::{self, PathRequest, PlanRequest, QueryRequest, RequestEnvelope, RequestType};
use crate::service_state;
use crate::store::Store;

/// Today's idle grace period; the principle is that unused daemons release their resources.
pub const IDLE_EXIT_AFTER: Duration = Duration::from_secs(30);

/// Run until shutdown, idle expiry or a fatal listener error.
pub fn run(engine: Arc<Engine>) -> Result<()> {
    run_with_idle_timeout(engine, IDLE_EXIT_AFTER)
}

fn run_with_idle_timeout(engine: Arc<Engine>, idle_timeout: Duration) -> Result<()> {
    let state = service_state::read(engine.project_root())?;
    if state.locked {
        return Err(Error::LockedOff(state.reason));
    }
    let socket = engine.config().socket_path(engine.project_root());
    // Keep a persistent inode: unlinking a lock while held allows another process
    // to acquire a replacement inode and detach a live listener's socket.
    let owner_path = socket.with_extension("sock.owner");
    if let Some(parent) = socket.parent() {
        fs::create_dir_all(parent).at(parent)?;
    }
    if fs::symlink_metadata(&owner_path).is_ok_and(|m| m.file_type().is_symlink() || !m.is_file()) {
        return Err(Error::Protocol("unsafe daemon ownership lock".into()));
    }
    use std::os::unix::fs::OpenOptionsExt;
    let owner = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(&owner_path)
        .at(&owner_path)?;
    fs2::FileExt::try_lock_exclusive(&owner).map_err(|_| Error::MutationBusy)?;
    prepare_socket(&socket)?;
    let listener = crate::transport::bind(&socket).at(&socket)?;
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o600)).at(&socket)?;
    listener.set_nonblocking(true).at(&socket)?;
    let shutdown = Arc::new(AtomicBool::new(false));
    let active = Arc::new(AtomicUsize::new(0));
    let worker_limit = engine.config().daemon.worker_threads;
    let mut idle_since: Option<Instant> = None;

    while !shutdown.load(Ordering::Acquire) {
        match listener.accept() {
            Ok((stream, _)) => {
                idle_since = None;
                if active.load(Ordering::Relaxed) >= worker_limit {
                    reject_busy(stream, engine.config().daemon.max_frame_bytes);
                    continue;
                }
                active.fetch_add(1, Ordering::AcqRel);
                let engine = Arc::clone(&engine);
                let shutdown = Arc::clone(&shutdown);
                let active = Arc::clone(&active);
                thread::spawn(move || {
                    let _guard = ActiveGuard(active);
                    if let Err(error) = serve_client(&engine, &shutdown, stream) {
                        tracing::warn!(error = %error, "client request failed");
                    }
                });
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                if active.load(Ordering::Acquire) == 0 && engine.active_job_receipt()?.is_none() {
                    let since = idle_since.get_or_insert_with(Instant::now);
                    if since.elapsed() >= idle_timeout {
                        tracing::info!(
                            reason = "no_clients_or_work",
                            idle_timeout_ms = idle_timeout.as_millis() as u64,
                            "daemon exiting after idle period"
                        );
                        break;
                    }
                } else {
                    // Count a full grace period after the last client/work completes.
                    idle_since = None;
                }
                thread::sleep(Duration::from_millis(20));
            }
            Err(source) => {
                return Err(Error::Io {
                    path: socket.clone(),
                    source,
                })
            }
        }
    }
    // A graceful stop cancels owned work and waits for its invocation guards to
    // reap children before main can exit.
    if let Some(job) = engine.active_job_receipt()? {
        let _ = engine.cancel_job(&job.job_id);
    }
    while active.load(Ordering::Acquire) != 0 {
        thread::sleep(Duration::from_millis(10));
    }
    drop(listener);
    if socket.exists() {
        fs::remove_file(&socket).at(&socket)?;
    }
    Ok(())
}

fn serve_client(engine: &Engine, shutdown: &AtomicBool, mut stream: UnixStream) -> Result<()> {
    let timeout = Duration::from_secs(engine.config().daemon.client_timeout_seconds);
    stream
        .set_read_timeout(Some(timeout))
        .map_err(|error| Error::Protocol(error.to_string()))?;
    stream
        .set_write_timeout(Some(timeout))
        .map_err(|error| Error::Protocol(error.to_string()))?;
    let maximum = engine.config().daemon.max_frame_bytes;
    let request: RequestEnvelope = protocol::read_frame(&mut stream, maximum)?;
    let response = match dispatch(engine, shutdown, request) {
        Ok(value) => value,
        Err(error) => protocol::error(&error)?,
    };
    protocol::write_frame(&mut stream, &response, maximum)
}

fn dispatch(
    engine: &Engine,
    shutdown: &AtomicBool,
    request: RequestEnvelope,
) -> Result<protocol::ResponseEnvelope> {
    if request.request_type != RequestType::Shutdown {
        let state = service_state::read(engine.project_root())?;
        if state.locked {
            return Err(Error::LockedOff(state.reason));
        }
    }
    match request.request_type {
        RequestType::ActiveJob => {
            let _: protocol::ActiveJobRequest = protocol::decode_payload(&request.payload)?;
            protocol::ok(&engine.active_job_receipt()?)
        }
        RequestType::JobStatus => {
            let request: protocol::JobStatusRequest = protocol::decode_payload(&request.payload)?;
            protocol::ok(&engine.job_receipt(&request.job_id)?)
        }
        RequestType::CancelJob => {
            let request: protocol::CancelJobRequest = protocol::decode_payload(&request.payload)?;
            protocol::ok(&engine.cancel_job(&request.job_id)?)
        }
        RequestType::PlanPrune => {
            let m = &engine.config().maintenance;
            protocol::ok(&Store::new(engine.project_root()).plan_prune(
                m.retain_generations,
                m.retain_younger_than_seconds,
                &m.protect_generations,
                m.include_invalid_generations,
            )?)
        }
        RequestType::ApplyPrune => {
            let request: protocol::ApplyPruneRequest = protocol::decode_payload(&request.payload)?;
            let m = &engine.config().maintenance;
            protocol::ok(&Store::new(engine.project_root()).apply_prune(
                &request.plan,
                m.retain_generations,
                m.retain_younger_than_seconds,
                &m.protect_generations,
                m.include_invalid_generations,
            )?)
        }
        RequestType::Query | RequestType::PromptAugment => {
            let request: QueryRequest = protocol::decode_payload(&request.payload)?;
            protocol::ok(&engine.query_unattributed(&request.query, request.options)?)
        }
        RequestType::RefineQuery => {
            let mut request: QueryRequest = protocol::decode_payload(&request.payload)?;
            request.options.limit = request.options.limit.max(10);
            protocol::ok(&engine.query_unattributed(&request.query, request.options)?)
        }
        RequestType::IndexDelta => {
            let request: PathRequest = protocol::decode_payload(&request.payload)?;
            protocol::ok(&engine.index_path(Path::new(&request.path))?)
        }
        RequestType::Sync | RequestType::Reindex => protocol::ok(&engine.sync()?),
        RequestType::Status => protocol::ok(&engine.status()?),
        RequestType::ListIndexed => protocol::ok(&engine.list_indexed()?),
        RequestType::Health => protocol::ok(&engine.health()?),
        RequestType::GenerationInfo => protocol::ok(&engine.generation_info()?),
        RequestType::Shutdown => {
            shutdown.store(true, Ordering::Release);
            protocol::ok(&serde_json::json!({"shutting_down": true}))
        }
        RequestType::Reembed => protocol::ok(&engine.reembed()?),
        RequestType::PruneGenerations => protocol::ok(&engine.prune_generations()?),
        RequestType::Plan => {
            let request: PlanRequest = protocol::decode_payload(&request.payload)?;
            let plan = match request.operation.as_str() {
                "sync" | "reindex" => engine.plan_sync()?,
                "index" | "index_delta" => {
                    let path = request
                        .path
                        .ok_or_else(|| Error::InvalidInput("plan index requires path".into()))?;
                    engine.plan_index(Path::new(&path))?
                }
                other => {
                    return Err(Error::InvalidInput(format!(
                        "unsupported plan operation `{other}`"
                    )))
                }
            };
            protocol::ok(&plan)
        }
    }
}

fn prepare_socket(socket: &Path) -> Result<()> {
    if let Some(parent) = socket.parent() {
        fs::create_dir_all(parent).at(parent)?;
        fs::set_permissions(parent, fs::Permissions::from_mode(0o700)).at(parent)?;
    }
    if socket.exists() {
        let metadata = fs::symlink_metadata(socket).at(socket)?;
        if !metadata.file_type().is_socket() {
            return Err(Error::Protocol(format!(
                "refusing to replace non-socket path {}",
                socket.display()
            )));
        }
        fs::remove_file(socket).at(socket)?;
    }
    Ok(())
}

fn reject_busy(mut stream: UnixStream, maximum: u64) {
    // The accept loop must not block forever on a saturated peer.
    let _ = stream.set_write_timeout(Some(Duration::from_millis(100)));
    let response = protocol::error(&Error::MutationBusy);
    if let Ok(response) = response {
        let _ = protocol::write_frame(&mut stream, &response, maximum);
    }
}

struct ActiveGuard(Arc<AtomicUsize>);

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

#[cfg(test)]
#[path = "../tests/T07/framed_cancellation.rs"]
mod t07_framed_cancellation;
#[cfg(test)]
#[path = "../tests/T07/framed_jobs.rs"]
mod t07_framed_jobs;

#[cfg(test)]
#[path = "../tests/L03/daemon_idle.rs"]
mod idle_tests;
