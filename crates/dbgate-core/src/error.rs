use serde::Serialize;

pub const MAX_PREVIEW_ROWS: usize = 500;
pub const MAX_PREVIEW_BYTES: usize = 4 * 1024 * 1024;
pub const CONNECT_TIMEOUT_SECS: u64 = 20;
pub const QUERY_TIMEOUT_SECS: u64 = 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    Validation,
    Auth,
    TlsCertificate,
    TlsConnection,
    ConnectionClosed,
    Timeout,
    Sql,
    Connection,
    SshAuth,
    SshHostKey,
    SshConnection,
    RedisCommand,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandError {
    pub kind: ErrorKind,
    pub code: Option<String>,
    pub message: String,
    pub disconnected: bool,
}

impl CommandError {
    pub fn validation(message: impl Into<String>, disconnected: bool) -> Self {
        Self {
            kind: ErrorKind::Validation,
            code: None,
            message: message.into(),
            disconnected,
        }
    }

    pub fn auth(code: Option<String>, message: impl Into<String>, disconnected: bool) -> Self {
        Self {
            kind: ErrorKind::Auth,
            code,
            message: message.into(),
            disconnected,
        }
    }

    pub fn tls_certificate(message: impl Into<String>) -> Self {
        Self {
            kind: ErrorKind::TlsCertificate,
            code: None,
            message: message.into(),
            disconnected: true,
        }
    }

    pub fn tls_connection(message: impl Into<String>) -> Self {
        Self {
            kind: ErrorKind::TlsConnection,
            code: None,
            message: message.into(),
            disconnected: true,
        }
    }

    pub fn connection_closed(code: Option<String>, message: impl Into<String>) -> Self {
        Self {
            kind: ErrorKind::ConnectionClosed,
            code,
            message: message.into(),
            disconnected: true,
        }
    }

    pub fn timeout(message: impl Into<String>) -> Self {
        Self {
            kind: ErrorKind::Timeout,
            code: None,
            message: message.into(),
            disconnected: true,
        }
    }

    pub fn sql(code: Option<String>, message: impl Into<String>) -> Self {
        Self {
            kind: ErrorKind::Sql,
            code,
            message: message.into(),
            disconnected: false,
        }
    }

    pub fn connection(code: Option<String>, message: impl Into<String>) -> Self {
        Self {
            kind: ErrorKind::Connection,
            code,
            message: message.into(),
            disconnected: true,
        }
    }

    pub fn ssh_auth(message: impl Into<String>) -> Self {
        Self {
            kind: ErrorKind::SshAuth,
            code: None,
            message: message.into(),
            disconnected: true,
        }
    }

    pub fn ssh_host_key(message: impl Into<String>) -> Self {
        Self {
            kind: ErrorKind::SshHostKey,
            code: None,
            message: message.into(),
            disconnected: true,
        }
    }

    pub fn ssh_connection(message: impl Into<String>) -> Self {
        Self {
            kind: ErrorKind::SshConnection,
            code: None,
            message: message.into(),
            disconnected: true,
        }
    }

    pub fn redis_command(code: Option<String>, message: impl Into<String>) -> Self {
        Self {
            kind: ErrorKind::RedisCommand,
            code,
            message: message.into(),
            disconnected: false,
        }
    }

    pub fn not_connected() -> Self {
        Self::connection_closed(None, "연결되어 있지 않습니다. 먼저 데이터베이스 서버에 연결하세요.")
    }
}

impl std::fmt::Display for CommandError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for CommandError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TruncationReason {
    Rows,
    Bytes,
}

#[cfg(test)]
pub mod test_env {
    use std::sync::{Mutex, MutexGuard};

    static SSL_CERT_LOCK: Mutex<()> = Mutex::new(());

    pub struct EnvVarGuard {
        key: &'static str,
        previous: Option<String>,
        _lock: MutexGuard<'static, ()>,
    }

    impl EnvVarGuard {
        pub fn remove(key: &'static str) -> Self {
            let lock = SSL_CERT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let previous = std::env::var(key).ok();
            // SAFETY: Test-only env mutations are serialized via `SSL_CERT_LOCK`.
            unsafe {
                std::env::remove_var(key);
            }
            Self {
                key,
                previous,
                _lock: lock,
            }
        }

        pub fn set(key: &'static str, value: &str) -> Self {
            let lock = SSL_CERT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let previous = std::env::var(key).ok();
            // SAFETY: Test-only env mutations are serialized via `SSL_CERT_LOCK`.
            unsafe {
                std::env::set_var(key, value);
            }
            Self {
                key,
                previous,
                _lock: lock,
            }
        }
    }

    impl Drop for EnvVarGuard {
        fn drop(&mut self) {
            // SAFETY: `self._lock` is still held while `drop` executes.
            unsafe {
                if let Some(ref val) = self.previous {
                    std::env::set_var(self.key, val);
                } else {
                    std::env::remove_var(self.key);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_error_kinds_serialize_to_canonical_snake_case() {
        let cases = [
            (ErrorKind::Validation, "validation"),
            (ErrorKind::Auth, "auth"),
            (ErrorKind::TlsCertificate, "tls_certificate"),
            (ErrorKind::TlsConnection, "tls_connection"),
            (ErrorKind::ConnectionClosed, "connection_closed"),
            (ErrorKind::Timeout, "timeout"),
            (ErrorKind::Sql, "sql"),
            (ErrorKind::Connection, "connection"),
            (ErrorKind::SshAuth, "ssh_auth"),
            (ErrorKind::SshHostKey, "ssh_host_key"),
            (ErrorKind::SshConnection, "ssh_connection"),
            (ErrorKind::RedisCommand, "redis_command"),
        ];
        for (kind, expected) in cases {
            assert_eq!(serde_json::to_value(kind).unwrap(), expected);
        }
    }
}
