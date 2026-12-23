use std::fs::TryLockError;
use std::fs::{self, File};
use std::io;
use std::os::unix::net::UnixStream;
use std::path::Path;

pub struct Instance {
    _lock: File,
    listener: async_net::unix::UnixListener,
}

impl Instance {
    pub fn acquire(dir: &Path) -> io::Result<Option<Self>> {
        fs::create_dir_all(dir)?;
        let lock = File::create(dir.join("gpui.lock"))?;
        let socket = dir.join("gpui.sock");
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                // The first launch may still be binding its socket.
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
        // Only the lock owner can replace a socket left by an earlier run.
        match fs::remove_file(&socket) {
            Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(err),
            _ => {}
        }
        let listener = async_net::unix::UnixListener::bind(socket)?;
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
