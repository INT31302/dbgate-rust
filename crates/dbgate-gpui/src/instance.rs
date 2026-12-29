use std::fs::{self, File, OpenOptions, TryLockError};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};

/// macOS `sockaddr_un.sun_path` is 104 bytes including the trailing NUL byte (max 103 bytes).
const MAX_UNIX_SOCKET_PATH_BYTES: usize = 103;

pub struct Instance {
    _lock: File,
    listener: async_net::unix::UnixListener,
}

fn resolve_socket_path(dir: &Path) -> PathBuf {
    let direct = dir.join("gpui.sock");
    if direct.as_os_str().as_bytes().len() <= MAX_UNIX_SOCKET_PATH_BYTES {
        return direct;
    }
    // Derive a deterministic short per-user socket path under /tmp when the data directory path
    // exceeds macOS's 104-byte sockaddr_un.sun_path limit.
    let mut hash: u64 = 0xcbf29ce484222325;
    for &b in dir.as_os_str().as_bytes() {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    PathBuf::from(format!("/tmp/dbgate-gpui-{hash:016x}.sock"))
}

impl Instance {
    pub fn acquire(dir: &Path) -> io::Result<Option<Self>> {
        fs::create_dir_all(dir)?;
        if let Ok(meta) = fs::symlink_metadata(dir)
            && meta.file_type().is_dir()
            && meta.permissions().mode() & 0o077 != 0
        {
            let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
        }
        let lock = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .open(dir.join("gpui.lock"))?;
        let socket = resolve_socket_path(dir);
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                for _ in 0..10 {
                    if UnixStream::connect(&socket).is_ok() {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                return Ok(None);
            }
            Err(TryLockError::Error(err)) => return Err(err),
        }
        match fs::symlink_metadata(&socket) {
            Ok(meta) if meta.file_type().is_socket() => {
                if let Err(err) = fs::remove_file(&socket)
                    && err.kind() != io::ErrorKind::NotFound
                {
                    return Err(err);
                }
            }
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "IPC socket path exists and is not a Unix socket",
                ));
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
        let listener = async_net::unix::UnixListener::bind(&socket)?;
        let _ = fs::set_permissions(&socket, fs::Permissions::from_mode(0o600));
        Ok(Some(Self {
            _lock: lock,
            listener,
        }))
    }

    pub async fn listen(self, cx: &mut gpui::AsyncApp) {
        while let Ok(_) = self.listener.accept().await {
            cx.update(super::show_window);
        }
    }
}

#[test]
fn duplicate_notifies_owner_and_restart_reclaims_socket() {
    let path = std::env::temp_dir().join(format!("dbgate-{}", std::process::id()));
    let first = Instance::acquire(&path).unwrap().unwrap();
    assert!(Instance::acquire(&path).unwrap().is_none());
    drop(first);
    assert!(Instance::acquire(&path).unwrap().is_some());
    fs::remove_dir_all(path).unwrap();
}

#[test]
fn long_data_dir_falls_back_to_short_socket_path_without_failing() {
    let long_name = "a".repeat(120);
    let path = std::env::temp_dir()
        .join(format!("dbgate-long-{}", std::process::id()))
        .join(long_name);
    let sock = resolve_socket_path(&path);
    assert!(sock.as_os_str().as_bytes().len() <= MAX_UNIX_SOCKET_PATH_BYTES);
    let owner = Instance::acquire(&path).unwrap().unwrap();
    assert!(Instance::acquire(&path).unwrap().is_none());
    drop(owner);
    let _ = fs::remove_file(&sock);
    let _ = fs::remove_dir_all(path.parent().unwrap());
}
