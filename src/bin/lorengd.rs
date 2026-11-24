use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use fs2::FileExt;

use clap::Parser;
use lorengine::{config, daemon, engine::Engine, service_state, Error, Result};

#[derive(Debug, Parser)]
#[command(name = "lorengd", version, about = "Lorengine local retrieval daemon")]
struct Args {
    /// Project root. Defaults to the current project discovered from CWD.
    #[arg(long)]
    project: Option<PathBuf>,
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("lorengine=info")),
        )
        .with_target(false)
        .init();
    if let Err(error) = run() {
        eprintln!("lorengd: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let args = Args::parse();
    let _user_owner = PidGuard::for_user()?;
    let root = discover_project(args.project.as_deref())?;
    let state = service_state::read(&root)?;
    if state.locked {
        return Err(Error::LockedOff(state.reason));
    }
    let loaded = config::load(&root)?;
    let _pid = PidGuard::create(&root)?;
    let engine = Arc::new(Engine::open(&root, loaded.config)?);
    daemon::run(engine)
}

struct PidGuard {
    file: fs::File,
}

impl PidGuard {
    // This is an OS-user identity, independent of project and caller-supplied XDG paths.
    // Acquired before configuration, project state, or the embedding engine is opened.
    fn for_user() -> Result<Self> {
        use std::os::unix::fs::MetadataExt;
        let identity = Path::new("/proc/self");
        let uid = fs::metadata(identity)
            .map_err(|source| Error::Io {
                path: identity.into(),
                source,
            })?
            .uid();
        let directory = PathBuf::from(format!("/run/user/{uid}"));
        let metadata = fs::symlink_metadata(&directory).map_err(|source| Error::Io {
            path: directory.clone(),
            source,
        })?;
        if !metadata.is_dir()
            || metadata.file_type().is_symlink()
            || metadata.uid() != uid
            || metadata.permissions().mode() & 0o077 != 0
        {
            return Err(Error::Protocol(
                "unsafe per-user daemon runtime directory".into(),
            ));
        }
        Self::acquire(
            directory.join("lorengine-daemon.owner"),
            "another lorengd instance already owns this user; no second daemon started",
        )
    }

    fn create(root: &Path) -> Result<Self> {
        let directory = root.join(".lorengine");
        fs::create_dir_all(&directory).map_err(|source| Error::Io {
            path: directory.clone(),
            source,
        })?;
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).map_err(|source| {
            Error::Io {
                path: directory.clone(),
                source,
            }
        })?;
        Self::acquire(
            directory.join("lorengd.pid"),
            "another lorengd instance holds the project lock",
        )
    }

    fn acquire(path: PathBuf, busy: &str) -> Result<Self> {
        if fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink() || !m.is_file()) {
            return Err(Error::Protocol("unsafe daemon ownership file".into()));
        }
        use std::os::unix::fs::OpenOptionsExt;
        let mut file = fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .mode(0o600)
            .open(&path)
            .map_err(|source| Error::Io {
                path: path.clone(),
                source,
            })?;
        file.try_lock_exclusive()
            .map_err(|_| Error::Protocol(busy.into()))?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).map_err(|source| {
            Error::Io {
                path: path.clone(),
                source,
            }
        })?;
        use std::io::{Seek, SeekFrom, Write};
        file.set_len(0).map_err(|source| Error::Io {
            path: path.clone(),
            source,
        })?;
        file.seek(SeekFrom::Start(0)).map_err(|source| Error::Io {
            path: path.clone(),
            source,
        })?;
        writeln!(file, "{}", std::process::id()).map_err(|source| Error::Io {
            path: path.clone(),
            source,
        })?;
        Ok(Self { file })
    }
}

impl Drop for PidGuard {
    fn drop(&mut self) {
        // Keep both lock inodes. Unlinking after unlock would let contenders own
        // different inodes and split ownership; dropping the descriptor releases it.
        let _ = FileExt::unlock(&self.file);
    }
}

fn discover_project(explicit: Option<&Path>) -> Result<PathBuf> {
    if let Some(path) = explicit {
        return fs::canonicalize(path).map_err(|source| Error::Io {
            path: path.to_path_buf(),
            source,
        });
    }
    let mut current = std::env::current_dir().map_err(|source| Error::Io {
        path: PathBuf::from("."),
        source,
    })?;
    loop {
        if current.join(".lorengine.toml").is_file()
            || current.join(".git").exists()
            || current.join("Cargo.toml").is_file()
            || current.join("build.zig").is_file()
        {
            return Ok(current);
        }
        if !current.pop() {
            return std::env::current_dir().map_err(|source| Error::Io {
                path: PathBuf::from("."),
                source,
            });
        }
    }
}
