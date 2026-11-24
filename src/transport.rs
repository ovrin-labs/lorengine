//! Filesystem Unix sockets, including deeply nested Linux project roots.
//!
//! Linux limits the spelling passed to bind/connect, not the inode location.
//! A held directory descriptor provides a short, process-local spelling without
//! moving sockets outside their project or changing configuration authority.

use std::io;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;

fn with_socket_path<T>(
    path: &Path,
    operation: impl FnOnce(&Path) -> io::Result<T>,
) -> io::Result<T> {
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        use std::os::unix::ffi::OsStrExt;
        if path.as_os_str().as_bytes().len() >= 108 {
            let parent = path.parent().ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "socket has no parent")
            })?;
            let name = path.file_name().ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "socket has no file name")
            })?;
            let directory = std::fs::File::open(parent)?;
            if !directory.metadata()?.is_dir() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "socket parent is not a directory",
                ));
            }
            let short =
                std::path::PathBuf::from(format!("/proc/self/fd/{}", directory.as_raw_fd()))
                    .join(name);
            // Keep the descriptor alive through the syscall. Each connecting
            // process resolves its own descriptor to the same project directory.
            let result = operation(&short);
            drop(directory);
            return result;
        }
    }
    operation(path)
}

pub fn bind(path: &Path) -> io::Result<UnixListener> {
    with_socket_path(path, |short| UnixListener::bind(short))
}

pub fn connect(path: &Path) -> io::Result<UnixStream> {
    with_socket_path(path, |short| UnixStream::connect(short))
}
