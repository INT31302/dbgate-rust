use crate::error::CommandError;
use russh::client::{self, AuthResult, KeyboardInteractiveAuthResponse};
use russh::keys::{self, PrivateKey, PrivateKeyWithHashAlg, PublicKey, PublicKeyOrCertificate};
use russh::ChannelOpenFailure;
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;
#[cfg(test)]
use tokio::io::copy_bidirectional;
use tokio::io::copy_bidirectional_with_sizes;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::{timeout_at, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SshAuthMode {
    Password,
    KeyFile,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SshTunnelConfig {
    pub host: String,
    #[serde(default)]
    pub port: Option<u16>,
    pub user: String,
    pub auth_mode: SshAuthMode,
    #[serde(default)]
    pub password: Option<String>,
    #[serde(default)]
    pub private_key_path: Option<String>,
    #[serde(default)]
    pub passphrase: Option<String>,
    #[serde(default)]
    pub strict_host_key_check: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SshTunnelInfo {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub auth_mode: SshAuthMode,
}

#[derive(Debug, Clone)]
enum HostKeyRejection {
    Mismatch { line: usize },
    Revoked { line: usize },
    UnknownStrict,
}

struct SshClientHandler {
    host: String,
    port: u16,
    strict_host_key_check: bool,
    known_hosts_path: Option<PathBuf>,
    rejection: Arc<StdMutex<Option<HostKeyRejection>>>,
}

impl client::Handler for SshClientHandler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        server_public_key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let presented = server_public_key.public_key().clone();
        let path = self
            .known_hosts_path
            .clone()
            .or_else(default_known_hosts_path);
        let host = self.host.clone();
        let port = self.port;
        let strict = self.strict_host_key_check;

        let verdict = tokio::task::spawn_blocking(move || {
            verify_host_key(&host, port, &presented, path.as_deref(), strict)
        })
        .await
        .unwrap_or(HostKeyVerdict::UnknownStrict);

        match verdict {
            HostKeyVerdict::Accept => Ok(true),
            HostKeyVerdict::Mismatch { line } => {
                if let Ok(mut guard) = self.rejection.lock() {
                    *guard = Some(HostKeyRejection::Mismatch { line });
                }
                Ok(false)
            }
            HostKeyVerdict::Revoked { line } => {
                if let Ok(mut guard) = self.rejection.lock() {
                    *guard = Some(HostKeyRejection::Revoked { line });
                }
                Ok(false)
            }
            HostKeyVerdict::UnknownStrict => {
                if let Ok(mut guard) = self.rejection.lock() {
                    *guard = Some(HostKeyRejection::UnknownStrict);
                }
                Ok(false)
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum HostKeyVerdict {
    Accept,
    Mismatch { line: usize },
    Revoked { line: usize },
    UnknownStrict,
}

fn default_known_hosts_path() -> Option<PathBuf> {
    home_dir().map(|dir| dir.join(".ssh").join("known_hosts"))
}

pub(crate) fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|val| !val.is_empty())
        .map(PathBuf::from)
}

pub fn default_ssh_key_dir() -> Option<PathBuf> {
    let home = home_dir();
    resolve_ssh_key_dir(home.as_deref())
}

fn resolve_ssh_key_dir(home: Option<&Path>) -> Option<PathBuf> {
    let home = home?;
    let ssh_dir = home.join(".ssh");
    if ssh_dir.is_dir() {
        Some(ssh_dir)
    } else if home.is_dir() {
        Some(home.to_path_buf())
    } else {
        None
    }
}

pub fn expand_tilde(path: &str) -> PathBuf {
    let trimmed = path.trim();
    if trimmed == "~" {
        if let Some(home) = home_dir() {
            return home;
        }
    } else if let Some(rest) = trimmed.strip_prefix("~/") {
        if let Some(home) = home_dir() {
            return home.join(rest);
        }
    }
    PathBuf::from(trimmed)
}

fn verify_host_key(
    host: &str,
    port: u16,
    presented: &PublicKey,
    known_hosts_path: Option<&Path>,
    strict: bool,
) -> HostKeyVerdict {
    let Some(path) = known_hosts_path else {
        return if strict {
            HostKeyVerdict::UnknownStrict
        } else {
            HostKeyVerdict::Accept
        };
    };

    let Ok(file) = File::open(path) else {
        return if strict {
            HostKeyVerdict::UnknownStrict
        } else {
            HostKeyVerdict::Accept
        };
    };

    let host_port = if port == 22 {
        host.to_owned()
    } else {
        format!("[{host}]:{port}")
    };

    let mut matched_accept = false;
    let mut first_mismatch_line: Option<usize> = None;
    let reader = BufReader::new(file);
    for (idx, line_res) in reader.lines().enumerate() {
        let line_no = idx + 1;
        let Ok(raw_line) = line_res else {
            continue;
        };
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(first) = parts.next() else {
            continue;
        };
        let (is_revoked, hosts_field) = if first.starts_with('@') {
            if first == "@revoked" {
                let Some(hosts) = parts.next() else {
                    continue;
                };
                (true, hosts)
            } else {
                // Unsupported markers such as @cert-authority are skipped.
                continue;
            }
        } else {
            (false, first)
        };
        let (Some(_key_type), Some(key_b64)) = (parts.next(), parts.next()) else {
            continue;
        };

        if !known_hosts_entry_matches(&host_port, hosts_field) {
            continue;
        }

        if let Ok(recorded) = keys::parse_public_key_base64(key_b64) {
            if is_revoked {
                if recorded == *presented {
                    return HostKeyVerdict::Revoked { line: line_no };
                }
            } else if recorded == *presented {
                matched_accept = true;
            } else {
                first_mismatch_line.get_or_insert(line_no);
            }
        }
    }

    if matched_accept {
        HostKeyVerdict::Accept
    } else if let Some(first_line) = first_mismatch_line {
        HostKeyVerdict::Mismatch { line: first_line }
    } else if strict {
        HostKeyVerdict::UnknownStrict
    } else {
        HostKeyVerdict::Accept
    }
}

fn known_hosts_entry_matches(host_port: &str, hosts_field: &str) -> bool {
    let mut positive_match = false;
    for raw_pattern in hosts_field.split(',') {
        let pattern = raw_pattern.trim();
        if pattern.is_empty() {
            continue;
        }
        if let Some(negated) = pattern.strip_prefix('!') {
            if !negated.is_empty() && known_host_pattern_matches(host_port, negated) {
                return false;
            }
        } else if known_host_pattern_matches(host_port, pattern) {
            positive_match = true;
        }
    }
    positive_match
}

fn known_host_pattern_matches(host_port: &str, pattern: &str) -> bool {
    if pattern.starts_with("|1|") {
        match_hashed_known_host(host_port, pattern)
    } else if pattern.contains('*') || pattern.contains('?') {
        wildcard_match(pattern, host_port)
    } else {
        pattern == host_port
    }
}

fn wildcard_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_idx: Option<usize> = None;
    let mut match_idx = 0usize;
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_idx = Some(pi);
            match_idx = ti;
            pi += 1;
        } else if let Some(si) = star_idx {
            pi = si + 1;
            match_idx += 1;
            ti = match_idx;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn match_hashed_known_host(host_port: &str, pattern: &str) -> bool {
    let mut parts = pattern.split('|').skip(2);
    let (Some(salt_b64), Some(hash_b64)) = (parts.next(), parts.next()) else {
        return false;
    };
    let Ok(salt) = openssl::base64::decode_block(salt_b64) else {
        return false;
    };
    let Ok(expected) = openssl::base64::decode_block(hash_b64) else {
        return false;
    };
    let Ok(pkey) = openssl::pkey::PKey::hmac(&salt) else {
        return false;
    };
    let Ok(mut signer) = openssl::sign::Signer::new(openssl::hash::MessageDigest::sha1(), &pkey)
    else {
        return false;
    };
    if signer.update(host_port.as_bytes()).is_err() {
        return false;
    }
    let Ok(actual) = signer.sign_to_vec() else {
        return false;
    };
    actual == expected
}

enum ValidatedAuth {
    Password(String),
    KeyFile(Box<PrivateKey>),
}

struct ValidatedSshSpec {
    host: String,
    port: u16,
    user: String,
    auth_mode: SshAuthMode,
    auth: ValidatedAuth,
    strict_host_key_check: bool,
}

fn validate_config(cfg: &SshTunnelConfig) -> Result<ValidatedSshSpec, CommandError> {
    let host = cfg.host.trim();
    let user = cfg.user.trim();
    let port = cfg.port.unwrap_or(22);

    if host.is_empty() || user.is_empty() {
        return Err(CommandError::validation(
            "SSH 터널을 사용하려면 SSH 호스트와 사용자 이름을 입력해야 합니다.",
            true,
        ));
    }
    if port == 0 {
        return Err(CommandError::validation(
            "SSH 포트는 1에서 65535 사이여야 합니다.",
            true,
        ));
    }

    let auth = match cfg.auth_mode {
        SshAuthMode::Password => {
            let password = cfg.password.as_deref().unwrap_or("");
            if password.is_empty() {
                return Err(CommandError::validation(
                    "비밀번호 인증을 사용하려면 SSH 비밀번호를 입력해야 합니다.",
                    true,
                ));
            }
            ValidatedAuth::Password(password.to_owned())
        }
        SshAuthMode::KeyFile => {
            let raw_path = cfg.private_key_path.as_deref().unwrap_or("").trim();
            if raw_path.is_empty() {
                return Err(CommandError::validation(
                    "개인 키 인증을 사용하려면 SSH 개인 키 경로를 입력해야 합니다.",
                    true,
                ));
            }
            let expanded = expand_tilde(raw_path);
            let passphrase = cfg
                .passphrase
                .as_deref()
                .filter(|pass| !pass.is_empty());
            let key = load_private_key(&expanded, passphrase)?;
            ValidatedAuth::KeyFile(Box::new(key))
        }
    };

    Ok(ValidatedSshSpec {
        host: host.to_owned(),
        port,
        user: user.to_owned(),
        auth_mode: cfg.auth_mode,
        auth,
        strict_host_key_check: cfg.strict_host_key_check.unwrap_or(false),
    })
}

fn load_private_key(path: &Path, passphrase: Option<&str>) -> Result<PrivateKey, CommandError> {
    match keys::load_secret_key(path, passphrase) {
        Ok(key) => Ok(key),
        Err(keys::Error::IO(io_err)) => {
            let detail = match io_err.kind() {
                std::io::ErrorKind::NotFound => "파일을 찾을 수 없음",
                std::io::ErrorKind::PermissionDenied => "접근 권한 없음",
                _ => "파일을 읽을 수 없음",
            };
            Err(CommandError::ssh_auth(format!(
                "SSH 개인 키를 불러오지 못했습니다({detail}). 키 파일 경로와 권한을 확인하세요."
            )))
        }
        Err(keys::Error::KeyIsEncrypted) => Err(CommandError::ssh_auth(
            "암호화된 SSH 개인 키입니다. 키 암호(passphrase)를 입력하세요.",
        )),
        Err(_) => {
            if passphrase.is_some() {
                Err(CommandError::ssh_auth(
                    "SSH 개인 키를 복호화하지 못했습니다. 키 암호(passphrase)와 키 형식을 확인하세요.",
                ))
            } else {
                Err(CommandError::ssh_auth(
                    "SSH 개인 키를 해석하지 못했습니다. 키 형식을 확인하거나 암호화된 키인 경우 암호(passphrase)를 입력하세요.",
                ))
            }
        }
    }
}

pub struct SshTunnel {
    local_port: u16,
    info: SshTunnelInfo,
    handle: Arc<client::Handle<SshClientHandler>>,
    forwarder_task: JoinHandle<()>,
    shutdown_tx: watch::Sender<bool>,
    last_forward_error: Arc<StdMutex<Option<CommandError>>>,
}

impl Drop for SshTunnel {
    fn drop(&mut self) {
        let _ = self.shutdown_tx.send(true);
        self.forwarder_task.abort();
    }
}

impl SshTunnel {
    pub async fn open(
        cfg: &SshTunnelConfig,
        target_host: &str,
        target_port: u16,
        deadline: Instant,
    ) -> Result<Self, CommandError> {
        Self::open_with_known_hosts(cfg, target_host, target_port, deadline, None).await
    }

    pub(crate) async fn open_with_known_hosts(
        cfg: &SshTunnelConfig,
        target_host: &str,
        target_port: u16,
        deadline: Instant,
        known_hosts_override: Option<PathBuf>,
    ) -> Result<Self, CommandError> {
        let cfg_owned = cfg.clone();
        let spec = tokio::task::spawn_blocking(move || validate_config(&cfg_owned))
            .await
            .map_err(|_| CommandError::ssh_auth("SSH 설정을 확인하지 못했습니다."))??;
        let rejection = Arc::new(StdMutex::new(None));

        let handler = SshClientHandler {
            host: spec.host.clone(),
            port: spec.port,
            strict_host_key_check: spec.strict_host_key_check,
            known_hosts_path: known_hosts_override,
            rejection: Arc::clone(&rejection),
        };

        let ssh_config = Arc::new(client::Config {
            inactivity_timeout: None,
            keepalive_interval: Some(Duration::from_secs(15)),
            keepalive_max: 3,
            nodelay: true,
            window_size: 4 * 1024 * 1024,
            channel_buffer_size: 256,
            ..Default::default()
        });

        let mut session = timeout_at(
            deadline,
            client::connect(ssh_config, (spec.host.as_str(), spec.port), handler),
        )
        .await
        .map_err(|_| {
            CommandError::timeout(
                "SSH 터널 연결 시간이 초과되었습니다. SSH 호스트, 포트 및 네트워크 상태를 확인하세요.",
            )
        })?
        .map_err(|err| classify_ssh_connect_error(&err, &rejection))?;

        match spec.auth {
            ValidatedAuth::Password(password) => {
                authenticate_password_or_kbd(&mut session, &spec.user, &password, deadline).await?;
            }
            ValidatedAuth::KeyFile(key) => {
                authenticate_key(&mut session, &spec.user, *key, deadline).await?;
            }
        }

        let listener = TcpListener::bind("127.0.0.1:0").await.map_err(|_| {
            CommandError::ssh_connection(
                "SSH 터널용 로컬 루프백 포트를 열지 못했습니다.",
            )
        })?;
        let local_port = listener
            .local_addr()
            .map_err(|_| {
                CommandError::ssh_connection("로컬 SSH 터널 포트를 확인하지 못했습니다.")
            })?
            .port();

        let handle = Arc::new(session);
        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
        let last_forward_error = Arc::new(StdMutex::new(None));

        let forward_handle = Arc::clone(&handle);
        let forward_error = Arc::clone(&last_forward_error);
        let target_host = target_host.to_owned();
        let target_port_u32 = u32::from(target_port);

        let forwarder_task = tokio::spawn(async move {
            loop {
                let accepted = tokio::select! {
                    changed = shutdown_rx.changed() => {
                        if changed.is_err() || *shutdown_rx.borrow() {
                            break;
                        }
                        continue;
                    }
                    accept_res = listener.accept() => accept_res,
                };

                let (mut local_stream, peer_addr) = match accepted {
                    Ok(pair) => pair,
                    Err(_) => break,
                };
                let _ = local_stream.set_nodelay(true);

                let channel_handle = Arc::clone(&forward_handle);
                let err_slot = Arc::clone(&forward_error);
                let host = target_host.clone();
                let mut conn_shutdown = shutdown_rx.clone();

                tokio::spawn(async move {
                    let channel = match channel_handle
                        .channel_open_direct_tcpip(
                            host,
                            target_port_u32,
                            peer_addr.ip().to_string(),
                            u32::from(peer_addr.port()),
                        )
                        .await
                    {
                        Ok(channel) => channel,
                        Err(err) => {
                            if let Ok(mut guard) = err_slot.lock() {
                                *guard = Some(classify_forward_error(&err));
                            }
                            return;
                        }
                    };

                    let mut ssh_stream = channel.into_stream();
                    tokio::select! {
                        _ = copy_bidirectional_with_sizes(&mut local_stream, &mut ssh_stream, 65_536, 65_536) => {}
                        _ = conn_shutdown.changed() => {}
                    }
                });
            }
        });

        Ok(Self {
            local_port,
            info: SshTunnelInfo {
                host: spec.host,
                port: spec.port,
                user: spec.user,
                auth_mode: spec.auth_mode,
            },
            handle,
            forwarder_task,
            shutdown_tx,
            last_forward_error,
        })
    }

    pub fn local_port(&self) -> u16 {
        self.local_port
    }

    pub fn info(&self) -> &SshTunnelInfo {
        &self.info
    }

    pub fn is_closed(&self) -> bool {
        self.handle.is_closed()
    }

    pub fn take_last_forward_error(&self) -> Option<CommandError> {
        self.last_forward_error
            .lock()
            .ok()
            .and_then(|mut guard| guard.take())
    }
}

async fn authenticate_password_or_kbd(
    session: &mut client::Handle<SshClientHandler>,
    user: &str,
    password: &str,
    deadline: Instant,
) -> Result<(), CommandError> {
    let pw_res = timeout_at(deadline, session.authenticate_password(user, password))
        .await
        .map_err(|_| CommandError::timeout("SSH 인증 시간이 초과되었습니다."))?
        .map_err(|err| classify_ssh_auth_transport_error(&err))?;

    if matches!(pw_res, AuthResult::Success) {
        return Ok(());
    }

    let kbd_start = timeout_at(
        deadline,
        session.authenticate_keyboard_interactive_start(user, None::<String>),
    )
    .await
    .map_err(|_| CommandError::timeout("SSH 인증 시간이 초과되었습니다."))?;

    if let Ok(mut response) = kbd_start {
        for _ in 0..5 {
            match response {
                KeyboardInteractiveAuthResponse::Success => return Ok(()),
                KeyboardInteractiveAuthResponse::Failure { .. } => break,
                KeyboardInteractiveAuthResponse::InfoRequest { prompts, .. } => {
                    let answers = vec![password.to_owned(); prompts.len()];
                    response = timeout_at(
                        deadline,
                        session.authenticate_keyboard_interactive_respond(answers),
                    )
                    .await
                    .map_err(|_| CommandError::timeout("SSH 인증 시간이 초과되었습니다."))?
                    .map_err(|err| classify_ssh_auth_transport_error(&err))?;
                }
            }
        }
    }

    Err(CommandError::ssh_auth(
        "SSH 인증에 실패했습니다. SSH 사용자 이름과 비밀번호를 확인하세요.",
    ))
}

async fn authenticate_key(
    session: &mut client::Handle<SshClientHandler>,
    user: &str,
    key: PrivateKey,
    deadline: Instant,
) -> Result<(), CommandError> {
    let rsa_hash = if key.algorithm().is_rsa() {
        timeout_at(deadline, session.best_supported_rsa_hash())
            .await
            .ok()
            .and_then(Result::ok)
            .flatten()
            .flatten()
            .or(Some(keys::HashAlg::Sha256))
    } else {
        None
    };

    let key_with_hash = PrivateKeyWithHashAlg::new(Arc::new(key), rsa_hash);
    let auth_res = timeout_at(deadline, session.authenticate_publickey(user, key_with_hash))
        .await
        .map_err(|_| CommandError::timeout("SSH 개인 키 인증 시간이 초과되었습니다."))?
        .map_err(|err| classify_ssh_auth_transport_error(&err))?;

    if matches!(auth_res, AuthResult::Success) {
        return Ok(());
    }

    Err(CommandError::ssh_auth(
        "SSH 공개 키 인증에 실패했습니다. SSH 사용자 이름과 등록된 키를 확인하세요.",
    ))
}

fn classify_ssh_connect_error(
    err: &russh::Error,
    rejection: &StdMutex<Option<HostKeyRejection>>,
) -> CommandError {
    if let Ok(guard) = rejection.lock() {
        match guard.as_ref() {
            Some(HostKeyRejection::Mismatch { line }) => {
                return CommandError::ssh_host_key(format!(
                    "SSH 호스트 키가 ~/.ssh/known_hosts({line}번째 줄)와 일치하지 않습니다. 보안을 위해 연결을 중단했습니다."
                ));
            }
            Some(HostKeyRejection::Revoked { line }) => {
                return CommandError::ssh_host_key(format!(
                    "SSH 호스트 키가 ~/.ssh/known_hosts({line}번째 줄)에서 폐기(@revoked)된 키로 등록되어 있습니다. 보안을 위해 연결을 중단했습니다."
                ));
            }
            Some(HostKeyRejection::UnknownStrict) => {
                return CommandError::ssh_host_key(
                    "~/.ssh/known_hosts에 등록되지 않은 SSH 호스트 키입니다(엄격한 호스트 키 검증 사용 중).",
                );
            }
            None => {}
        }
    }

    match err {
        russh::Error::UnknownKey => CommandError::ssh_host_key(
            "SSH 호스트 키 검증에 실패했습니다. ~/.ssh/known_hosts를 확인하세요.",
        ),
        russh::Error::IO(io_err) => match io_err.kind() {
            std::io::ErrorKind::TimedOut => CommandError::timeout(
                "SSH 터널 연결 시간이 초과되었습니다. SSH 호스트와 포트를 확인하세요.",
            ),
            std::io::ErrorKind::ConnectionRefused => CommandError::ssh_connection(
                "SSH 서버에 연결할 수 없습니다(연결 거부됨). SSH 호스트와 포트를 확인하세요.",
            ),
            _ => CommandError::ssh_connection(
                "SSH 서버에 연결할 수 없습니다. SSH 호스트, 포트 및 네트워크 상태를 확인하세요.",
            ),
        },
        russh::Error::InactivityTimeout | russh::Error::KeepaliveTimeout => {
            CommandError::timeout("SSH 터널 연결 시간이 초과되었습니다.")
        }
        _ => CommandError::ssh_connection(
            "SSH 터널 핸드셰이크에 실패했습니다. SSH 서버 설정, 호스트 및 포트를 확인하세요.",
        ),
    }
}

fn classify_ssh_auth_transport_error(err: &russh::Error) -> CommandError {
    match err {
        russh::Error::Disconnect | russh::Error::SendError | russh::Error::RecvError => {
            CommandError::ssh_auth(
                "인증 중 SSH 서버가 연결을 종료했습니다. SSH 자격 증명과 서버 설정을 확인하세요.",
            )
        }
        russh::Error::IO(io_err) if io_err.kind() == std::io::ErrorKind::TimedOut => {
            CommandError::timeout("SSH 인증 시간이 초과되었습니다.")
        }
        _ => CommandError::ssh_connection(
            "SSH 인증 중 연결에 실패했습니다. SSH 서버 로그와 네트워크를 확인하세요.",
        ),
    }
}

fn classify_forward_error(err: &russh::Error) -> CommandError {
    match err {
        russh::Error::ChannelOpenFailure(ChannelOpenFailure::AdministrativelyProhibited) => {
            CommandError::ssh_connection(
                "SSH 서버가 TCP 포트 포워딩을 거부했습니다(관리 정책 제한).",
            )
        }
        russh::Error::ChannelOpenFailure(ChannelOpenFailure::ConnectFailed) => {
            CommandError::ssh_connection(
                "SSH 터널에는 연결되었지만 SSH 서버에서 대상 데이터베이스 호스트 및 포트에 연결하지 못했습니다.",
            )
        }
        russh::Error::Disconnect | russh::Error::SendError | russh::Error::RecvError => {
            CommandError::ssh_connection("포트 포워딩이 완료되기 전에 SSH 터널 연결이 종료되었습니다.")
        }
        _ => CommandError::ssh_connection(
            "대상 데이터베이스 서버로의 SSH 포트 포워딩에 실패했습니다.",
        ),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::error::ErrorKind;
    use russh::keys::ssh_key::Algorithm;
    use russh::server::{self, Auth, ChannelOpenHandle, Msg, Server as _, Session, VerifiedPublicKey};
    use russh::{Channel, ChannelId};
    use std::io::Write;
    use tokio::net::TcpStream;

    #[derive(Clone)]
    struct TestSshServer {
        expected_user: String,
        expected_password: String,
        authorized_pubkey: Option<PublicKey>,
        allow_forwarding: bool,
        forward_override: Option<(String, u16)>,
    }

    impl server::Server for TestSshServer {
        type Handler = Self;
        fn new_client(&mut self, _: Option<std::net::SocketAddr>) -> Self {
            self.clone()
        }
    }

    impl server::Handler for TestSshServer {
        type Error = russh::Error;

        async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
            if user == self.expected_user && password == self.expected_password {
                Ok(Auth::Accept)
            } else {
                Ok(Auth::reject())
            }
        }

        async fn auth_publickey(
            &mut self,
            user: &str,
            key: VerifiedPublicKey<'_>,
        ) -> Result<Auth, Self::Error> {
            if user == self.expected_user
                && self
                    .authorized_pubkey
                    .as_ref()
                    .is_some_and(|k| k == key.public_key)
            {
                Ok(Auth::Accept)
            } else {
                Ok(Auth::reject())
            }
        }

        async fn channel_open_direct_tcpip(
            &mut self,
            channel: Channel<Msg>,
            host_to_connect: &str,
            port_to_connect: u32,
            _originator_address: &str,
            _originator_port: u32,
            reply: ChannelOpenHandle,
            _session: &mut Session,
        ) -> Result<(), Self::Error> {
            if !self.allow_forwarding {
                reply
                    .reject(ChannelOpenFailure::AdministrativelyProhibited)
                    .await;
                return Ok(());
            }
            let target = match &self.forward_override {
                Some((h, p)) => (h.clone(), *p),
                None => (host_to_connect.to_owned(), port_to_connect as u16),
            };
            let Ok(mut upstream) = TcpStream::connect((target.0.as_str(), target.1)).await else {
                reply.reject(ChannelOpenFailure::ConnectFailed).await;
                return Ok(());
            };
            reply.accept().await;
            let mut ssh_stream = channel.into_stream();
            tokio::spawn(async move {
                let _ = copy_bidirectional(&mut ssh_stream, &mut upstream).await;
            });
            Ok(())
        }

        async fn channel_close(
            &mut self,
            _channel: ChannelId,
            _session: &mut Session,
        ) -> Result<(), Self::Error> {
            Ok(())
        }
    }

    async fn start_test_ssh_server(
        server_impl: TestSshServer,
    ) -> (u16, PublicKey, JoinHandle<()>) {
        let host_key = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap();
        let host_pub = host_key.public_key().clone();
        let mut config = server::Config {
            auth_rejection_time: Duration::from_millis(10),
            ..Default::default()
        };
        config.keys.push(host_key);
        let config = Arc::new(config);

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let task = tokio::spawn(async move {
            let mut srv = server_impl;
            let _ = srv.run_on_socket(config, &listener).await;
        });
        (port, host_pub, task)
    }

    pub(crate) async fn test_forwarder(
        target: Option<(String, u16)>,
        allow_forwarding: bool,
    ) -> (SshTunnelConfig, JoinHandle<()>) {
        let (port, _, task) = start_test_ssh_server(TestSshServer {
            expected_user: "tester".into(),
            expected_password: "test-password".into(),
            authorized_pubkey: None,
            allow_forwarding,
            forward_override: target,
        })
        .await;
        (
            SshTunnelConfig {
                host: "127.0.0.1".into(),
                port: Some(port),
                user: "tester".into(),
                auth_mode: SshAuthMode::Password,
                password: Some("test-password".into()),
                private_key_path: None,
                passphrase: None,
                strict_host_key_check: Some(false),
            },
            task,
        )
    }

    #[test]
    fn validation_hides_ssh_secrets_and_expands_tilde() {
        let missing_pw = validate_config(&SshTunnelConfig {
            host: "bastion.example.com".into(),
            port: Some(22),
            user: "ops".into(),
            auth_mode: SshAuthMode::Password,
            password: Some("".into()),
            private_key_path: None,
            passphrase: Some("SuperSecretPassphrase".into()),
            strict_host_key_check: None,
        })
        .err()
        .unwrap();
        assert_eq!(missing_pw.kind, ErrorKind::Validation);
        assert!(!missing_pw.message.contains("SuperSecretPassphrase"));

        let missing_key = validate_config(&SshTunnelConfig {
            host: "bastion.example.com".into(),
            port: Some(22),
            user: "ops".into(),
            auth_mode: SshAuthMode::KeyFile,
            password: None,
            private_key_path: Some("/nonexistent/path/id_ed25519".into()),
            passphrase: Some("SuperSecretPassphrase".into()),
            strict_host_key_check: None,
        })
        .err()
        .unwrap();
        assert_eq!(missing_key.kind, ErrorKind::SshAuth);
        assert!(!missing_key.message.contains("SuperSecretPassphrase"));

        if let Some(home) = home_dir() {
            assert_eq!(expand_tilde("~/.ssh/id_ed25519"), home.join(".ssh/id_ed25519"));
        }
    }

    #[test]
    fn default_ssh_key_dir_prefers_dot_ssh_and_falls_back_to_home() {
        assert_eq!(resolve_ssh_key_dir(None), None);

        let base = std::env::temp_dir().join(format!(
            "dbgate-ssh-dir-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();

        assert_eq!(resolve_ssh_key_dir(Some(&base)), Some(base.clone()));

        let dot_ssh = base.join(".ssh");
        std::fs::create_dir_all(&dot_ssh).unwrap();
        assert_eq!(resolve_ssh_key_dir(Some(&base)), Some(dot_ssh));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn known_hosts_verification_accepts_unknown_by_default_and_rejects_mismatch_or_strict() {
        let key_a = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519)
            .unwrap()
            .public_key()
            .clone();
        let key_b = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519)
            .unwrap()
            .public_key()
            .clone();

        let tmp_path = std::env::temp_dir().join(format!(
            "dbgate-known-hosts-test-{}.txt",
            std::process::id()
        ));
        {
            let mut f = File::create(&tmp_path).unwrap();
            writeln!(f, "[127.0.0.1]:52222 {}", key_a.to_openssh().unwrap()).unwrap();
        }

        assert_eq!(
            verify_host_key("127.0.0.1", 52222, &key_a, Some(&tmp_path), false),
            HostKeyVerdict::Accept
        );
        assert_eq!(
            verify_host_key("127.0.0.1", 52222, &key_b, Some(&tmp_path), false),
            HostKeyVerdict::Mismatch { line: 1 }
        );
        assert_eq!(
            verify_host_key("127.0.0.1", 59999, &key_b, Some(&tmp_path), false),
            HostKeyVerdict::Accept
        );
        assert_eq!(
            verify_host_key("127.0.0.1", 59999, &key_b, Some(&tmp_path), true),
            HostKeyVerdict::UnknownStrict
        );

        let _ = std::fs::remove_file(&tmp_path);
    }

    #[test]
    fn in_process_ssh_server_supports_password_key_auth_and_error_classification() {
        crate::block_on(async {
            let client_key = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap();
            let client_pub = client_key.public_key().clone();
            let key_path = std::env::temp_dir().join(format!(
                "dbgate-ssh-test-key-{}.pem",
                std::process::id()
            ));
            std::fs::write(
                &key_path,
                client_key
                    .to_openssh(russh::keys::ssh_key::LineEnding::LF)
                    .unwrap()
                    .as_str(),
            )
            .unwrap();

            let echo_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let echo_port = echo_listener.local_addr().unwrap().port();
            let echo_task = tokio::spawn(async move {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                if let Ok((mut s, _)) = echo_listener.accept().await {
                    let mut buf = [0u8; 4];
                    if s.read_exact(&mut buf).await.is_ok() {
                        let _ = s.write_all(&buf).await;
                    }
                }
            });

            let (ssh_port, host_pub, ssh_task) = start_test_ssh_server(TestSshServer {
                expected_user: "tester".into(),
                expected_password: "GoodSshPassword!".into(),
                authorized_pubkey: Some(client_pub),
                allow_forwarding: true,
                forward_override: None,
            })
            .await;

            let bad_pw_err = SshTunnel::open_with_known_hosts(
                &SshTunnelConfig {
                    host: "127.0.0.1".into(),
                    port: Some(ssh_port),
                    user: "tester".into(),
                    auth_mode: SshAuthMode::Password,
                    password: Some("WrongSshSecret!".into()),
                    private_key_path: None,
                    passphrase: None,
                    strict_host_key_check: Some(false),
                },
                "127.0.0.1",
                echo_port,
                Instant::now() + Duration::from_secs(5),
                None,
            )
            .await
            .err()
            .unwrap();
            assert_eq!(bad_pw_err.kind, ErrorKind::SshAuth);
            assert!(bad_pw_err.disconnected);
            assert!(!bad_pw_err.message.contains("WrongSshSecret!"));

            let wrong_host_key = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519)
                .unwrap()
                .public_key()
                .clone();
            assert_ne!(wrong_host_key, host_pub);
            let kh_path = std::env::temp_dir().join(format!(
                "dbgate-ssh-test-kh-{}.txt",
                std::process::id()
            ));
            std::fs::write(
                &kh_path,
                format!(
                    "[127.0.0.1]:{ssh_port} {}\n",
                    wrong_host_key.to_openssh().unwrap()
                ),
            )
            .unwrap();
            let hk_err = SshTunnel::open_with_known_hosts(
                &SshTunnelConfig {
                    host: "127.0.0.1".into(),
                    port: Some(ssh_port),
                    user: "tester".into(),
                    auth_mode: SshAuthMode::Password,
                    password: Some("GoodSshPassword!".into()),
                    private_key_path: None,
                    passphrase: None,
                    strict_host_key_check: Some(false),
                },
                "127.0.0.1",
                echo_port,
                Instant::now() + Duration::from_secs(5),
                Some(kh_path.clone()),
            )
            .await
            .err()
            .unwrap();
            assert_eq!(hk_err.kind, ErrorKind::SshHostKey);
            assert!(hk_err.disconnected);

            let tunnel = SshTunnel::open_with_known_hosts(
                &SshTunnelConfig {
                    host: "127.0.0.1".into(),
                    port: Some(ssh_port),
                    user: "tester".into(),
                    auth_mode: SshAuthMode::KeyFile,
                    password: None,
                    private_key_path: Some(key_path.to_string_lossy().into_owned()),
                    passphrase: None,
                    strict_host_key_check: Some(false),
                },
                "127.0.0.1",
                echo_port,
                Instant::now() + Duration::from_secs(5),
                None,
            )
            .await
            .expect("key-file SSH tunnel should succeed");

            let local_port = tunnel.local_port();
            {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                let mut client = TcpStream::connect(("127.0.0.1", local_port)).await.unwrap();
                client.write_all(b"ping").await.unwrap();
                let mut reply = [0u8; 4];
                client.read_exact(&mut reply).await.unwrap();
                assert_eq!(&reply, b"ping");
            }

            drop(tunnel);
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert!(
                TcpStream::connect(("127.0.0.1", local_port)).await.is_err(),
                "local forwarded port should close after SshTunnel drop"
            );

            echo_task.abort();
            ssh_task.abort();
            let _ = std::fs::remove_file(&key_path);
            let _ = std::fs::remove_file(&kh_path);
        });
    }

    #[test]
    fn hashed_known_hosts_entries_match_target_host_and_reject_mismatches() {
        let key_a = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519)
            .unwrap()
            .public_key()
            .clone();
        let key_b = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519)
            .unwrap()
            .public_key()
            .clone();

        let salt = b"0123456789abcdef0123";
        let host_entry = "[db.internal.example]:2222";
        let pkey = openssl::pkey::PKey::hmac(salt).unwrap();
        let mut signer =
            openssl::sign::Signer::new(openssl::hash::MessageDigest::sha1(), &pkey).unwrap();
        signer.update(host_entry.as_bytes()).unwrap();
        let digest = signer.sign_to_vec().unwrap();
        let hashed_host = format!(
            "|1|{}|{}",
            openssl::base64::encode_block(salt),
            openssl::base64::encode_block(&digest)
        );

        let tmp_path = std::env::temp_dir().join(format!(
            "dbgate-hashed-known-hosts-test-{}.txt",
            std::process::id()
        ));
        {
            let mut f = File::create(&tmp_path).unwrap();
            writeln!(f, "{hashed_host} {}", key_a.to_openssh().unwrap()).unwrap();
            writeln!(f, "|1|bad-base64|!!! {}", key_a.to_openssh().unwrap()).unwrap();
        }

        assert_eq!(
            verify_host_key("db.internal.example", 2222, &key_a, Some(&tmp_path), true),
            HostKeyVerdict::Accept
        );
        assert_eq!(
            verify_host_key("db.internal.example", 2222, &key_b, Some(&tmp_path), false),
            HostKeyVerdict::Mismatch { line: 1 }
        );
        assert_eq!(
            verify_host_key("other.internal.example", 2222, &key_a, Some(&tmp_path), true),
            HostKeyVerdict::UnknownStrict
        );
        assert!(!match_hashed_known_host(host_entry, "|1|only-salt"));

        let _ = std::fs::remove_file(&tmp_path);
    }

    #[test]
    fn known_hosts_honors_revoked_marker_wildcards_and_negation() {
        let key_revoked = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519)
            .unwrap()
            .public_key()
            .clone();
        let key_good = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519)
            .unwrap()
            .public_key()
            .clone();

        let tmp_path = std::env::temp_dir().join(format!(
            "dbgate-revoked-known-hosts-test-{}.txt",
            std::process::id()
        ));
        {
            let mut f = File::create(&tmp_path).unwrap();
            // Even when a normal entry appears BEFORE @revoked, @revoked MUST win.
            writeln!(f, "bastion.example.com {}", key_revoked.to_openssh().unwrap()).unwrap();
            writeln!(
                f,
                "@revoked *.example.com {}",
                key_revoked.to_openssh().unwrap()
            )
            .unwrap();
            writeln!(
                f,
                "*.internal.test,!blocked.internal.test {}",
                key_good.to_openssh().unwrap()
            )
            .unwrap();
        }

        assert_eq!(
            verify_host_key("bastion.example.com", 22, &key_revoked, Some(&tmp_path), false),
            HostKeyVerdict::Revoked { line: 2 }
        );
        assert_eq!(
            verify_host_key("app.internal.test", 22, &key_good, Some(&tmp_path), true),
            HostKeyVerdict::Accept
        );
        assert_eq!(
            verify_host_key("blocked.internal.test", 22, &key_good, Some(&tmp_path), true),
            HostKeyVerdict::UnknownStrict
        );

        let _ = std::fs::remove_file(&tmp_path);
    }
}
