use crate::error::{
    CommandError, ErrorKind, TruncationReason, CONNECT_TIMEOUT_SECS, MAX_PREVIEW_BYTES,
    MAX_PREVIEW_ROWS, QUERY_TIMEOUT_SECS,
};
use crate::ssh::{SshTunnel, SshTunnelConfig, SshTunnelInfo};
use crate::ssl::{
    load_ssl_certs, normalize_ssl_certs, LoadedSslCerts, NormalizedSslCerts, SslCertConfig,
    SslCertSummary,
};
use redis::aio::MultiplexedConnection;
use redis::io::tcp::TcpSettings;
use redis::{
    AsyncConnectionConfig, Client, ClientTlsConfig, ConnectionAddr, ErrorKind as RedisErrKind,
    IntoConnectionInfo, RedisConnectionInfo as DriverRedisInfo, RedisError, TlsCertificates, Value,
};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::error::Error as StdError;
use std::io;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Once};
use std::time::Duration;
use tokio::time::{timeout, timeout_at, Instant};
use url::Url;
use zeroize::Zeroize;

const MAX_STRING_PREVIEW_BYTES: usize = 256 * 1024;
const MAX_SCAN_ROUNDTRIPS: usize = 20;
const DEFAULT_SCAN_COUNT: usize = 200;
const DEFAULT_REDIS_DATABASES: i64 = 16;
const MAX_REDIS_DATABASES: i64 = 64;

pub const REDIS_LIST_ITEM_CHANGED_CODE: &str = "REDIS_LIST_ITEM_CHANGED";

const REDIS_LIST_SET_CAS_SCRIPT: &str = "\
local t = redis.call('TYPE', KEYS[1])\n\
if type(t) == 'table' then t = t.ok end\n\
if t ~= 'list' then return 0 end\n\
local cur = redis.call('LINDEX', KEYS[1], ARGV[1])\n\
if cur == false or cur ~= ARGV[2] then return 0 end\n\
redis.call('LSET', KEYS[1], ARGV[1], ARGV[3])\n\
return 1";

fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize)]
#[serde(tag = "mode", rename_all = "camelCase")]
pub enum RedisConnectInput {
    #[serde(rename_all = "camelCase")]
    Uri {
        uri: String,
        #[serde(default)]
        tls_verify: Option<bool>,
        #[serde(default)]
        ssl_certs: Option<SslCertConfig>,
        #[serde(default)]
        ssh_tunnel: Option<SshTunnelConfig>,
    },
    #[serde(rename_all = "camelCase")]
    Params {
        host: String,
        #[serde(default)]
        port: Option<u16>,
        #[serde(default)]
        db: Option<i64>,
        #[serde(default)]
        username: Option<String>,
        #[serde(default)]
        password: Option<String>,
        #[serde(default)]
        tls: Option<bool>,
        #[serde(default)]
        tls_verify: Option<bool>,
        #[serde(default)]
        ssl_certs: Option<SslCertConfig>,
        #[serde(default)]
        ssh_tunnel: Option<SshTunnelConfig>,
    },
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RedisConnectionInfo {
    pub host: String,
    pub port: u16,
    pub db: i64,
    pub username: Option<String>,
    pub tls_active: bool,
    pub tls_verified: bool,
    pub server_version: String,
    pub db_size: u64,
    #[serde(default = "default_true")]
    pub db_size_known: bool,
    pub ssh_tunnel: Option<SshTunnelInfo>,
    pub ssl_certs: Option<SslCertSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RedisKeyEntry {
    pub key: String,
    pub key_type: String,
    pub ttl_seconds: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RedisScanResponse {
    pub keys: Vec<RedisKeyEntry>,
    pub cursor: u64,
    pub has_more: bool,
    pub db_size: u64,
    #[serde(default = "default_true")]
    pub db_size_known: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RedisKeyPreview {
    pub key: String,
    pub exists: bool,
    pub key_type: String,
    pub ttl_seconds: Option<i64>,
    pub total_length: u64,
    pub truncated: bool,
    pub truncation_reason: Option<TruncationReason>,
    pub string_value: Option<String>,
    pub is_binary: bool,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

/// Result of a Redis key mutation that distinguishes write success from a follow-up reload error.
///
/// When the server-side write succeeds and the follow-up key read succeeds, `preview` is `Some`
/// and `reload_error` is `None`. When the write succeeds but the follow-up read fails (for example
/// due to ACL restrictions or a post-write disconnect), `preview` is `None` and `reload_error` is
/// `Some(err)`. Write failures themselves are returned as `Err(CommandError)`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RedisMutationOutcome {
    pub preview: Option<RedisKeyPreview>,
    pub reload_error: Option<CommandError>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RedisListPushPosition {
    Head,
    Tail,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum RedisKeyMutationInput {
    #[serde(rename_all = "camelCase")]
    StringSet {
        key: String,
        value: String,
        #[serde(default)]
        ttl_seconds: Option<i64>,
    },
    #[serde(rename_all = "camelCase")]
    SetTtl {
        key: String,
        ttl_seconds: i64,
    },
    #[serde(rename_all = "camelCase")]
    HashSet {
        key: String,
        field: String,
        value: String,
        #[serde(default)]
        original_field: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    HashDelete {
        key: String,
        field: String,
    },
    #[serde(rename_all = "camelCase")]
    ListSet {
        key: String,
        index: i64,
        value: String,
        #[serde(default)]
        expected_value: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    ListPush {
        key: String,
        value: String,
        #[serde(default)]
        position: Option<RedisListPushPosition>,
    },
    #[serde(rename_all = "camelCase")]
    SetAdd {
        key: String,
        member: String,
    },
    #[serde(rename_all = "camelCase")]
    SetRemove {
        key: String,
        member: String,
    },
    #[serde(rename_all = "camelCase")]
    ZsetAdd {
        key: String,
        member: String,
        score: f64,
    },
    #[serde(rename_all = "camelCase")]
    ZsetRemove {
        key: String,
        member: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RedisValueKind {
    Nil,
    Simple,
    Integer,
    Bulk,
    Array,
    Map,
    Set,
    Bool,
    Double,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RedisCommandResult {
    pub kind: RedisValueKind,
    pub formatted: String,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Option<String>>>,
    pub count: u64,
    pub truncated: bool,
    pub truncation_reason: Option<TruncationReason>,
    pub command_count: usize,
    pub current_db: i64,
}

#[derive(Clone)]
struct RedisSpec {
    host: String,
    port: u16,
    db: i64,
    username: Option<String>,
    password: Option<String>,
    tls: bool,
    tls_verified: bool,
    ssl_certs: Option<LoadedSslCerts>,
}

impl Drop for RedisSpec {
    fn drop(&mut self) {
        if let Some(ref mut pw) = self.password {
            pw.zeroize();
        }
    }
}

pub struct RedisSession {
    conn: MultiplexedConnection,
    conn_tx_lock: tokio::sync::RwLock<()>,
    ssh_tunnel: Option<Arc<SshTunnel>>,
    info: RedisConnectionInfo,
    configured_db_count: Option<i64>,
    db_size: AtomicU64,
    db_size_known: AtomicBool,
    closed: Arc<AtomicBool>,
    query_timeout: Duration,
}

struct WatchTxAbortGuard {
    closed: Arc<AtomicBool>,
    armed: bool,
}

impl Drop for WatchTxAbortGuard {
    fn drop(&mut self) {
        if self.armed {
            self.closed.store(true, Ordering::Release);
        }
    }
}

fn is_redis_ok(val: &Value) -> bool {
    matches!(val, Value::Okay)
        || matches!(val, Value::SimpleString(s) if s.eq_ignore_ascii_case("OK"))
}

fn percent_decode_str(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

impl RedisConnectInput {
    pub fn ssh_tunnel(&self) -> Option<&SshTunnelConfig> {
        match self {
            Self::Uri { ssh_tunnel, .. } | Self::Params { ssh_tunnel, .. } => ssh_tunnel.as_ref(),
        }
    }
}

pub(crate) struct ExtractedRedisProfile {
    pub host: String,
    pub port: u16,
    pub db: i64,
    pub username: Option<String>,
    pub password: Option<String>,
    pub tls: bool,
    pub tls_verify: bool,
    pub ssl_certs: Option<SslCertSummary>,
    pub client_key_password: Option<String>,
}

pub(crate) fn extract_profile_parts(
    input: &RedisConnectInput,
) -> Result<ExtractedRedisProfile, CommandError> {
    let (mut spec, normalized_ssl) = build_spec(input)?;
    let (ssl_certs, client_key_password) = match normalized_ssl {
        Some(norm) => (Some(norm.summary), norm.client_key_password),
        None => (None, None),
    };
    Ok(ExtractedRedisProfile {
        host: std::mem::take(&mut spec.host),
        port: spec.port,
        db: spec.db,
        username: spec.username.take(),
        password: spec.password.take(),
        tls: spec.tls,
        tls_verify: spec.tls_verified,
        ssl_certs,
        client_key_password,
    })
}

fn build_spec(
    input: &RedisConnectInput,
) -> Result<(RedisSpec, Option<NormalizedSslCerts>), CommandError> {
    let (spec, raw_ssl_certs) = match input {
        RedisConnectInput::Uri {
            uri,
            tls_verify,
            ssl_certs,
            ..
        } => (
            parse_redis_uri(uri.trim(), *tls_verify)?,
            ssl_certs.as_ref(),
        ),
        RedisConnectInput::Params {
            host,
            port,
            db,
            username,
            password,
            tls,
            tls_verify,
            ssl_certs,
            ..
        } => {
            let host = host.trim();
            if host.is_empty() {
                return Err(CommandError::validation("호스트를 입력하세요.", true));
            }
            let port = port.unwrap_or(6379);
            if port == 0 {
                return Err(CommandError::validation(
                    "포트는 1에서 65535 사이여야 합니다.",
                    true,
                ));
            }
            let db = db.unwrap_or(0);
            if db < 0 {
                return Err(CommandError::validation(
                    "Redis 데이터베이스 인덱스는 0 이상이어야 합니다.",
                    true,
                ));
            }
            let tls = tls.unwrap_or(false);
            let tls_verified = if tls {
                tls_verify.unwrap_or(true)
            } else {
                false
            };
            let username = username
                .as_deref()
                .map(str::trim)
                .filter(|u| !u.is_empty())
                .map(str::to_owned);
            let password = password
                .as_deref()
                .filter(|p| !p.is_empty())
                .map(str::to_owned);

            (
                RedisSpec {
                    host: host.to_owned(),
                    port,
                    db,
                    username,
                    password,
                    tls,
                    tls_verified,
                    ssl_certs: None,
                },
                ssl_certs.as_ref(),
            )
        }
    };

    let normalized_ssl = if spec.tls {
        normalize_ssl_certs(raw_ssl_certs)?
    } else {
        None
    };

    Ok((spec, normalized_ssl))
}

fn parse_redis_uri(uri: &str, tls_verify_override: Option<bool>) -> Result<RedisSpec, CommandError> {
    let invalid = "호스트가 포함된 올바른 Redis 연결 문자열(redis:// 또는 rediss://)을 입력하세요.";
    let url = Url::parse(uri).map_err(|_| CommandError::validation(invalid, true))?;
    let tls = match url.scheme() {
        "redis" => false,
        "rediss" => true,
        _ => return Err(CommandError::validation(invalid, true)),
    };
    let host = match url.host_str() {
        Some(h) if !h.is_empty() => h.to_owned(),
        _ => return Err(CommandError::validation(invalid, true)),
    };
    let port = url.port().unwrap_or(6379);
    if port == 0 {
        return Err(CommandError::validation(
            "포트는 1에서 65535 사이여야 합니다.",
            true,
        ));
    }

    let db_segment = url.path().trim_matches('/');
    let db = if db_segment.is_empty() {
        0i64
    } else {
        let parsed = db_segment.parse::<i64>().map_err(|_| {
            CommandError::validation(
                "연결 문자열의 Redis 데이터베이스 인덱스가 올바르지 않습니다. 0 이상의 정수를 입력하세요.",
                true,
            )
        })?;
        if parsed < 0 {
            return Err(CommandError::validation(
                "Redis 데이터베이스 인덱스는 0 이상이어야 합니다.",
                true,
            ));
        }
        parsed
    };

    let mut fragment_insecure = false;
    if let Some(fragment) = url.fragment() {
        if fragment.eq_ignore_ascii_case("insecure") {
            fragment_insecure = true;
        } else if !fragment.is_empty() {
            return Err(CommandError::validation(
                "지원하지 않는 Redis URI 프래그먼트입니다. #insecure만 지원합니다.",
                true,
            ));
        }
    }

    let mut query_insecure = false;
    for (k, v) in url.query_pairs() {
        match k.as_ref() {
            "insecure" => {
                query_insecure = matches!(v.as_ref(), "1" | "true" | "yes");
            }
            unsupported => {
                return Err(CommandError::validation(
                    format!("지원하지 않는 Redis URL 옵션 '{unsupported}'입니다."),
                    true,
                ));
            }
        }
    }

    let tls_verified = if !tls {
        false
    } else if let Some(explicit) = tls_verify_override {
        explicit
    } else {
        !(fragment_insecure || query_insecure)
    };

    let raw_user = url.username();
    let username = if raw_user.is_empty() {
        None
    } else {
        Some(percent_decode_str(raw_user))
    };
    let password = url
        .password()
        .filter(|p| !p.is_empty())
        .map(percent_decode_str);

    Ok(RedisSpec {
        host,
        port,
        db,
        username,
        password,
        tls,
        tls_verified,
        ssl_certs: None,
    })
}

static RUSTLS_PROVIDER_INIT: Once = Once::new();

pub fn ensure_rustls_crypto_provider() {
    RUSTLS_PROVIDER_INIT.call_once(|| {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    });
}

fn build_redis_client(spec: &RedisSpec) -> Result<Client, CommandError> {
    if spec.tls {
        ensure_rustls_crypto_provider();
    }
    let addr = if spec.tls {
        ConnectionAddr::TcpTls {
            host: spec.host.clone(),
            port: spec.port,
            insecure: !spec.tls_verified,
            tls_params: None,
        }
    } else {
        ConnectionAddr::Tcp(spec.host.clone(), spec.port)
    };

    let mut redis_settings = DriverRedisInfo::default().set_db(spec.db);
    if let Some(ref user) = spec.username {
        redis_settings = redis_settings.set_username(user);
    }
    if let Some(ref pass) = spec.password {
        redis_settings = redis_settings.set_password(pass);
    }

    let conn_info = addr
        .into_connection_info()
        .map_err(|_| CommandError::validation("Redis 연결 매개변수가 올바르지 않습니다.", true))?
        .set_tcp_settings(TcpSettings::default().set_nodelay(true))
        .set_redis_settings(redis_settings);

    if spec.tls {
        let root_cert = if spec.tls_verified {
            if let Some(ca_pem) = spec
                .ssl_certs
                .as_ref()
                .and_then(|certs| certs.ca_certs_pem.as_ref())
            {
                Some(ca_pem.clone())
            } else if let Some(cert_path) = std::env::var_os("SSL_CERT_FILE").filter(|v| !v.is_empty())
            {
                let pem = std::fs::read(&cert_path).map_err(|_| {
                    CommandError::tls_connection(
                        "SSL_CERT_FILE에서 CA 인증서 파일을 읽을 수 없습니다.",
                    )
                })?;
                Some(pem)
            } else {
                None
            }
        } else {
            None
        };

        let client_tls = spec
            .ssl_certs
            .as_ref()
            .and_then(|certs| certs.client_tls.as_ref())
            .map(|ct| ClientTlsConfig {
                client_cert: ct.cert_chain_pem.clone(),
                client_key: ct.private_key_pkcs8_pem.clone(),
            });

        if root_cert.is_some() || client_tls.is_some() {
            return Client::build_with_tls(
                conn_info,
                TlsCertificates {
                    client_tls,
                    root_cert,
                },
            )
            .map_err(|_| {
                CommandError::tls_certificate(
                    "Redis TLS 인증서 또는 클라이언트 키 구성을 적용할 수 없습니다. 인증서 및 키 파일을 확인하세요.",
                )
            });
        }
    }

    Client::open(conn_info)
        .map_err(|_| CommandError::validation("Redis 연결 매개변수가 올바르지 않습니다.", true))
}

#[derive(Debug, PartialEq, Eq)]
enum RustlsFailure {
    Certificate(String),
    Handshake,
}

fn inspect_rustls_chain(err: &(dyn StdError + 'static)) -> Option<RustlsFailure> {
    let mut current: Option<&(dyn StdError + 'static)> = Some(err);
    while let Some(src) = current {
        if let Some(tls_err) = src.downcast_ref::<rustls::Error>() {
            return Some(classify_rustls_error(tls_err));
        }
        if let Some(io_err) = src.downcast_ref::<io::Error>() {
            if let Some(inner) = io_err.get_ref() {
                if let Some(tls_err) = inner.downcast_ref::<rustls::Error>() {
                    return Some(classify_rustls_error(tls_err));
                }
                if let Some(found) = inspect_rustls_chain(inner) {
                    return Some(found);
                }
            }
        }
        let text = src.to_string().to_ascii_lowercase();
        if text.contains("invalid peer certificate")
            || text.contains("unknownissuer")
            || text.contains("unknown issuer")
            || text.contains("notvalidforname")
            || text.contains("hostname mismatch")
            || text.contains("certificate verify failed")
            || text.contains("self-signed")
            || text.contains("self signed")
            || text.contains("expired")
        {
            return Some(RustlsFailure::Certificate(
                "인증서를 신뢰할 수 없거나 만료되었거나 호스트 이름이 일치하지 않음".into(),
            ));
        }
        if text.contains("tls")
            || text.contains("ssl")
            || text.contains("handshake")
            || text.contains("corruptmessage")
            || text.contains("unexpected message")
        {
            return Some(RustlsFailure::Handshake);
        }
        current = src.source();
    }
    None
}

fn classify_rustls_error(err: &rustls::Error) -> RustlsFailure {
    match err {
        rustls::Error::InvalidCertificate(cert_err) => {
            let detail = match cert_err {
                rustls::CertificateError::UnknownIssuer => "신뢰할 수 없는 인증 기관(CA)",
                rustls::CertificateError::NotValidForName
                | rustls::CertificateError::NotValidForNameContext { .. } => "호스트 이름 불일치",
                rustls::CertificateError::Expired | rustls::CertificateError::ExpiredContext { .. } => {
                    "인증서 만료"
                }
                rustls::CertificateError::NotValidYet
                | rustls::CertificateError::NotValidYetContext { .. } => {
                    "인증서 유효 기간 전"
                }
                rustls::CertificateError::Revoked => "폐기된 인증서",
                _ => "유효하지 않은 서버 인증서",
            };
            RustlsFailure::Certificate(detail.into())
        }
        rustls::Error::AlertReceived(alert) => match alert {
            rustls::AlertDescription::CertificateRequired => {
                RustlsFailure::Certificate("서버가 클라이언트 인증서를 요구합니다".into())
            }
            rustls::AlertDescription::BadCertificate
            | rustls::AlertDescription::UnsupportedCertificate
            | rustls::AlertDescription::CertificateUnknown => {
                RustlsFailure::Certificate("서버가 클라이언트 인증서를 거부했습니다".into())
            }
            rustls::AlertDescription::UnknownCA => {
                RustlsFailure::Certificate("신뢰할 수 없는 인증 기관(CA)".into())
            }
            rustls::AlertDescription::CertificateExpired => {
                RustlsFailure::Certificate("인증서 만료".into())
            }
            rustls::AlertDescription::CertificateRevoked => {
                RustlsFailure::Certificate("폐기된 인증서".into())
            }
            _ => RustlsFailure::Handshake,
        },
        _ => RustlsFailure::Handshake,
    }
}

fn classify_redis_error(
    err: &RedisError,
    tls: bool,
    is_connect: bool,
    redact_command_args: bool,
) -> CommandError {
    let code = err.code().map(str::to_owned);
    let code_upper = code.as_deref().unwrap_or("").to_ascii_uppercase();

    if err.kind() == RedisErrKind::AuthenticationFailed
        || matches!(code_upper.as_str(), "WRONGPASS" | "NOAUTH")
    {
        let auth_code = if code_upper.is_empty() {
            Some("WRONGPASS".into())
        } else {
            code
        };
        let msg = if code_upper == "NOAUTH" {
            "Redis 인증이 필요합니다. 유효한 비밀번호 또는 ACL 자격 증명을 입력하세요."
        } else {
            "Redis 인증에 실패했습니다. 사용자 이름과 비밀번호를 확인하세요."
        };
        return CommandError::auth(auth_code, msg, is_connect);
    }

    if err.is_timeout() {
        return CommandError::timeout(if is_connect {
            "Redis 서버 연결 시간이 초과되었습니다."
        } else {
            "Redis 명령 실행 시간이 초과되어 세션 연결을 종료했습니다. 다시 연결한 뒤 실행하세요."
        });
    }

    if err.is_connection_refusal() {
        return CommandError::connection(
            None,
            "Redis에 연결할 수 없습니다(연결 거부됨). 호스트와 포트를 확인하세요.",
        );
    }

    if tls {
        if let Some(tls_failure) = inspect_rustls_chain(err) {
            return match tls_failure {
                RustlsFailure::Certificate(detail) => CommandError::tls_certificate(format!(
                    "Redis TLS 인증서 검증에 실패했습니다({detail}). 서버 인증서, 신뢰할 수 있는 CA 및 호스트 이름을 확인하세요."
                )),
                RustlsFailure::Handshake => CommandError::tls_connection(
                    "Redis TLS 핸드셰이크에 실패했습니다. 서버가 해당 포트에서 TLS 연결을 허용하는지 확인하세요.",
                ),
            };
        }
    }

    if err.is_connection_dropped() || err.is_io_error() {
        if is_connect {
            if tls {
                return CommandError::tls_connection(
                    "Redis TLS 연결을 수립할 수 없습니다. 호스트, 포트 및 서버 TLS 설정을 확인하세요.",
                );
            }
            return CommandError::connection(
                None,
                "Redis에 연결할 수 없습니다. 호스트, 포트 및 네트워크 상태를 확인하세요.",
            );
        }
        return CommandError::connection_closed(
            None,
            "Redis 연결이 종료되었습니다. 다시 연결해 주세요.",
        );
    }

    match err.kind() {
        RedisErrKind::Server(_) | RedisErrKind::Extension => {
            if redact_command_args {
                return CommandError::redis_command(
                    code.or_else(|| Some("ERR".into())),
                    "Redis 명령 실행에 실패했습니다.",
                );
            }
            let detail = err
                .detail()
                .map(str::trim)
                .filter(|d| !d.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| err.category().to_owned());
            CommandError::redis_command(code.or_else(|| Some("ERR".into())), detail)
        }
        RedisErrKind::InvalidClientConfig => {
            CommandError::validation("Redis 연결 설정이 올바르지 않습니다.", is_connect)
        }
        _ if is_connect => CommandError::connection(
            None,
            "Redis 연결에 실패했습니다. 호스트, 포트, 자격 증명 및 TLS 설정을 확인하세요.",
        ),
        _ => CommandError::redis_command(code, "Redis 명령 실행에 실패했습니다."),
    }
}

fn parse_redis_version(info_output: &str) -> String {
    for line in info_output.lines() {
        let trimmed = line.trim();
        if let Some(ver) = trimmed.strip_prefix("redis_version:") {
            return ver.trim().to_owned();
        }
    }
    "unknown".into()
}

fn build_redis_database_list(configured_count: Option<i64>, current_db: i64) -> Vec<i64> {
    let count = configured_count
        .filter(|&n| n > 0)
        .unwrap_or(DEFAULT_REDIS_DATABASES)
        .min(MAX_REDIS_DATABASES);
    let mut dbs: Vec<i64> = (0..count).collect();
    if current_db >= 0 && !dbs.contains(&current_db) {
        dbs.push(current_db);
        dbs.sort_unstable();
    }
    dbs
}

async fn query_redis_database_count(
    conn: &mut MultiplexedConnection,
    deadline: Instant,
) -> Option<i64> {
    let cap = deadline.min(Instant::now() + Duration::from_secs(2));
    let res: Result<Result<Vec<String>, RedisError>, _> = timeout_at(
        cap,
        redis::cmd("CONFIG")
            .arg("GET")
            .arg("databases")
            .query_async(conn),
    )
    .await;
    match res {
        Ok(Ok(items)) => items.get(1).and_then(|s| s.parse::<i64>().ok()),
        _ => None,
    }
}

// Only the TCP endpoint changes. Redis still uses the original host for TLS
// SNI and certificate checks, and the SSH server resolves the target name.
struct TunnelResolver(u16);

impl redis::io::AsyncDNSResolver for TunnelResolver {
    fn resolve<'a, 'b: 'a>(
        &'a self,
        _host: &'b str,
        _port: u16,
    ) -> redis::RedisFuture<'a, Box<dyn Iterator<Item = SocketAddr> + Send + 'a>> {
        let addr = SocketAddr::from(([127, 0, 0, 1], self.0));
        Box::pin(async move { Ok(Box::new(std::iter::once(addr)) as _) })
    }
}

async fn open_with_spec(
    spec: RedisSpec,
    ssh_tunnel: Option<Arc<SshTunnel>>,
    deadline: Instant,
    is_connect: bool,
    probe_only: bool,
) -> Result<(RedisSession, Option<RedisScanResponse>), CommandError> {
    let spec_for_client = spec.clone();
    let client = tokio::task::spawn_blocking(move || build_redis_client(&spec_for_client))
        .await
        .map_err(|_| CommandError::connection(None, "Redis 클라이언트를 초기화하지 못했습니다."))??;
    let mut cfg = AsyncConnectionConfig::new()
        .set_connection_timeout(Some(Duration::from_secs(CONNECT_TIMEOUT_SECS)))
        .set_response_timeout(Some(Duration::from_secs(QUERY_TIMEOUT_SECS)));

    if let Some(tunnel) = &ssh_tunnel {
        cfg = cfg.set_dns_resolver(TunnelResolver(tunnel.local_port()));
    }
    let connect_error = |err: &RedisError| {
        if let Some(tunnel) = &ssh_tunnel {
            if let Some(error) = tunnel.take_last_forward_error() {
                return error;
            }
            if tunnel.is_closed() {
                return CommandError::ssh_connection(
                    "Redis에 연결하는 동안 SSH 터널이 종료되었습니다.",
                );
            }
        }
        classify_redis_error(err, spec.tls, is_connect, is_connect)
    };

    let mut conn = timeout_at(
        deadline,
        client.get_multiplexed_async_connection_with_config(&cfg),
    )
    .await
    .map_err(|_| {
        CommandError::timeout(format!(
            "{CONNECT_TIMEOUT_SECS}초 내에 연결하지 못했습니다. Redis 호스트, 포트 및 네트워크 상태를 확인하세요."
        ))
    })?
    .map_err(|err| connect_error(&err))?;

    let (info_text, configured_db_count) = if probe_only {
        // Test-connection fast path: single RTT (`INFO server` with `PING` fallback on ACL NOPERM).
        let info_text: String = match timeout_at(
            deadline,
            redis::cmd("INFO").arg("server").query_async(&mut conn),
        )
        .await
        {
            Ok(Ok(val)) => val,
            Ok(Err(err)) => {
                if err.code().is_some_and(|c| c.eq_ignore_ascii_case("NOPERM")) {
                    let _: String =
                        timeout_at(deadline, redis::cmd("PING").query_async(&mut conn))
                            .await
                            .map_err(|_| {
                                CommandError::timeout("Redis 핸드셰이크 시간이 초과되었습니다.")
                            })?
                            .map_err(|e| connect_error(&e))?;
                    String::new()
                } else {
                    return Err(connect_error(&err));
                }
            }
            Err(_) => {
                return Err(CommandError::timeout(
                    "Redis 핸드셰이크 시간이 초과되었습니다.",
                ))
            }
        };
        (info_text, None)
    } else {
        // Pipeline `INFO server` and `CONFIG GET databases` concurrently on the multiplexed
        // connection in ONE round-trip (`DBSIZE` is fetched inside the subsequent `scan` pipeline,
        // eliminating the redundant duplicate `DBSIZE`).
        let mut conn_info = conn.clone();
        let mut conn_cfg = conn.clone();
        let mut info_cmd = redis::cmd("INFO");
        info_cmd.arg("server");
        let (info_res, cfg_db_count) = tokio::join!(
            timeout_at(deadline, info_cmd.query_async::<String>(&mut conn_info)),
            query_redis_database_count(&mut conn_cfg, deadline),
        );
        let info_text: String = match info_res {
            Ok(Ok(val)) => val,
            Ok(Err(err)) => {
                // Fall back to PING if INFO is restricted by ACL (NOPERM).
                if err.code().is_some_and(|c| c.eq_ignore_ascii_case("NOPERM")) {
                    let _: String =
                        timeout_at(deadline, redis::cmd("PING").query_async(&mut conn))
                            .await
                            .map_err(|_| {
                                CommandError::timeout("Redis 핸드셰이크 시간이 초과되었습니다.")
                            })?
                            .map_err(|e| connect_error(&e))?;
                    String::new()
                } else {
                    return Err(connect_error(&err));
                }
            }
            Err(_) => {
                return Err(CommandError::timeout(
                    "Redis 핸드셰이크 시간이 초과되었습니다.",
                ))
            }
        };
        (info_text, cfg_db_count)
    };

    let server_version = parse_redis_version(&info_text);

    let info = RedisConnectionInfo {
        ssh_tunnel: ssh_tunnel.as_ref().map(|t| t.info().clone()),
        host: spec.host.clone(),
        port: spec.port,
        db: spec.db,
        username: spec.username.clone(),
        tls_active: spec.tls,
        tls_verified: spec.tls_verified,
        server_version,
        db_size: 0,
        db_size_known: false,
        ssl_certs: if spec.tls {
            spec.ssl_certs.as_ref().map(|c| c.summary.clone())
        } else {
            None
        },
    };

    let session = RedisSession {
        conn,
        conn_tx_lock: tokio::sync::RwLock::new(()),
        ssh_tunnel,
        info,
        configured_db_count,
        db_size: AtomicU64::new(0),
        db_size_known: AtomicBool::new(false),
        closed: Arc::new(AtomicBool::new(false)),
        query_timeout: Duration::from_secs(QUERY_TIMEOUT_SECS),
    };
    drop(spec);

    if probe_only {
        return Ok((session, None));
    }

    let scan = session
        .scan(None, Some(0), Some(DEFAULT_SCAN_COUNT))
        .await?;
    Ok((session, Some(scan)))
}

async fn prepare_spec_and_tunnel(
    input: &RedisConnectInput,
) -> Result<(RedisSpec, Option<Arc<SshTunnel>>, Instant), CommandError> {
    let (mut spec, normalized_ssl) = build_spec(input)?;
    let loaded_ssl = tokio::task::spawn_blocking(move || {
        let loaded = load_ssl_certs(normalized_ssl.as_ref())?;
        drop(normalized_ssl);
        Ok::<_, CommandError>(loaded)
    })
    .await
    .map_err(|_| CommandError::tls_connection("Redis TLS 인증서를 불러오지 못했습니다."))??;
    spec.ssl_certs = loaded_ssl;
    let deadline = Instant::now() + Duration::from_secs(CONNECT_TIMEOUT_SECS);
    let tunnel = match input.ssh_tunnel() {
        Some(cfg) => Some(Arc::new(
            SshTunnel::open(cfg, &spec.host, spec.port, deadline).await?,
        )),
        None => None,
    };
    Ok((spec, tunnel, deadline))
}

pub async fn open(
    input: &RedisConnectInput,
) -> Result<(RedisSession, RedisScanResponse), CommandError> {
    let (spec, tunnel, deadline) = prepare_spec_and_tunnel(input).await?;
    let (session, scan) = open_with_spec(spec, tunnel, deadline, true, false).await?;
    Ok((
        session,
        scan.expect("non-probe Redis open always returns an initial scan"),
    ))
}

/// Lightweight connection test probe: establishes TCP/TLS/SSH + auth and verifies
/// server liveness (`INFO server` / `PING`), skipping `CONFIG GET`, `DBSIZE`, and `SCAN`.
pub async fn open_probe(input: &RedisConnectInput) -> Result<RedisConnectionInfo, CommandError> {
    let (spec, tunnel, deadline) = prepare_spec_and_tunnel(input).await?;
    let (session, _) = open_with_spec(spec, tunnel, deadline, true, true).await?;
    Ok(session.info())
}

impl RedisSession {
    pub fn info(&self) -> RedisConnectionInfo {
        let mut info = self.info.clone();
        info.db_size = self.db_size.load(Ordering::Relaxed);
        info.db_size_known = self.db_size_known.load(Ordering::Relaxed);
        info
    }

    fn set_active_db(&mut self, db: i64) {
        if self.info.db != db {
            self.info.db = db;
            self.db_size.store(0, Ordering::Relaxed);
            self.db_size_known.store(false, Ordering::Relaxed);
        }
    }

    pub fn databases(&self) -> Vec<i64> {
        build_redis_database_list(self.configured_db_count, self.info.db)
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
            || self.ssh_tunnel.as_deref().is_some_and(SshTunnel::is_closed)
    }

    pub async fn switch_database(
        &mut self,
        database: &str,
    ) -> Result<RedisScanResponse, CommandError> {
        if self.is_closed() {
            return Err(CommandError::connection_closed(
                None,
                "Redis 연결이 종료되었습니다. 다시 연결해 주세요.",
            ));
        }

        let trimmed = database.trim();
        let target_db = trimmed.parse::<i64>().map_err(|_| {
            CommandError::validation(
                "Redis 데이터베이스 인덱스는 0 이상의 정수여야 합니다.",
                false,
            )
        })?;
        if target_db < 0 {
            return Err(CommandError::validation(
                "Redis 데이터베이스 인덱스는 0 이상이어야 합니다.",
                false,
            ));
        }

        if target_db == self.info.db {
            return self.scan(None, Some(0), Some(DEFAULT_SCAN_COUNT)).await;
        }

        // Fast path: switch DB in-place with `SELECT` (1 RTT) instead of rebuilding TCP/TLS/SSH/AUTH.
        let mut conn = self.conn.clone();
        let _: Value = self
            .run_bounded(false, async move {
                redis::cmd("SELECT")
                    .arg(target_db)
                    .query_async(&mut conn)
                    .await
            })
            .await?;

        self.info.db = target_db;
        self.db_size.store(0, Ordering::Relaxed);
        self.db_size_known.store(false, Ordering::Relaxed);
        self.scan(None, Some(0), Some(DEFAULT_SCAN_COUNT)).await
    }

    #[cfg(test)]
    fn set_query_timeout(&mut self, duration: Duration) {
        self.query_timeout = duration;
    }

    async fn run_bounded<T>(
        &self,
        redact_args: bool,
        fut: impl std::future::Future<Output = Result<T, RedisError>>,
    ) -> Result<T, CommandError> {
        let _read_guard = self.conn_tx_lock.read().await;
        self.run_bounded_unlocked(redact_args, fut).await
    }

    async fn run_bounded_unlocked<T>(
        &self,
        redact_args: bool,
        fut: impl std::future::Future<Output = Result<T, RedisError>>,
    ) -> Result<T, CommandError> {
        if self.is_closed() {
            return Err(CommandError::connection_closed(
                None,
                "Redis 연결이 종료되었습니다. 다시 연결해 주세요.",
            ));
        }

        match timeout(self.query_timeout, fut).await {
            Ok(Ok(val)) => Ok(val),
            Ok(Err(err)) => {
                let cmd_err =
                    classify_redis_error(&err, self.info.tls_active, false, redact_args);
                if cmd_err.disconnected {
                    self.closed.store(true, Ordering::Release);
                }
                Err(cmd_err)
            }
            Err(_) => {
                self.closed.store(true, Ordering::Release);
                Err(CommandError::timeout(format!(
                    "Redis 명령이 {}초를 초과하여 세션 연결을 종료했습니다. 다시 연결한 뒤 실행하세요. 이전 명령은 자동으로 재실행되지 않습니다.",
                    self.query_timeout.as_secs()
                )))
            }
        }
    }

    pub async fn scan(
        &self,
        pattern: Option<&str>,
        cursor: Option<u64>,
        count: Option<usize>,
    ) -> Result<RedisScanResponse, CommandError> {
        let pattern = pattern
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .unwrap_or("*")
            .to_owned();
        let is_wildcard = pattern == "*";
        let start_cursor = cursor.unwrap_or(0);
        let mut cur = start_cursor;
        let limit = count
            .unwrap_or(DEFAULT_SCAN_COUNT)
            .clamp(1, MAX_PREVIEW_ROWS);

        let mut conn = self.conn.clone();
        let (raw_keys, next_cursor) = self
            .run_bounded(false, async move {
                let mut seen = HashSet::new();
                let mut collected: Vec<String> = Vec::with_capacity(limit.min(256));
                let mut batch_hint = limit;

                for _ in 0..MAX_SCAN_ROUNDTRIPS {
                    let ask_count = if is_wildcard {
                        limit.saturating_sub(collected.len()).max(1)
                    } else {
                        batch_hint
                    };
                    let (next_cur, batch): (u64, Vec<String>) = redis::cmd("SCAN")
                        .arg(cur)
                        .arg("MATCH")
                        .arg(&pattern)
                        .arg("COUNT")
                        .arg(ask_count)
                        .query_async(&mut conn)
                        .await?;
                    cur = next_cur;
                    let batch_matched = batch.len();
                    // Keep every key returned by this SCAN step: Redis already advanced `cur`
                    // past the entire bucket batch, so dropping trailing keys would skip them
                    // across cursor-paginated `redis_scan` calls.
                    for key in batch {
                        if seen.insert(key.clone()) {
                            collected.push(key);
                        }
                    }
                    if cur == 0 || collected.len() >= limit {
                        break;
                    }
                    // Adaptively widen SCAN COUNT on sparse pattern searches (e.g. searching 1M keys).
                    if !is_wildcard && batch_matched < 16 {
                        batch_hint = batch_hint.saturating_mul(2).clamp(100, 5000);
                    }
                }

                Ok((collected, cur))
            })
            .await?;

        if raw_keys.is_empty() {
            let mut conn = self.conn.clone();
            let (db_size, db_size_known): (u64, bool) = self
                .run_bounded(false, async move {
                    Ok(match redis::cmd("DBSIZE").query_async::<u64>(&mut conn).await {
                        Ok(n) => (n, true),
                        Err(_) => (0, false),
                    })
                })
                .await?;
            let (db_size, db_size_known) = if db_size_known {
                self.db_size.store(db_size, Ordering::Relaxed);
                self.db_size_known.store(true, Ordering::Relaxed);
                (db_size, true)
            } else if is_wildcard && start_cursor == 0 && next_cursor == 0 {
                self.db_size.store(0, Ordering::Relaxed);
                self.db_size_known.store(true, Ordering::Relaxed);
                (0, true)
            } else {
                (db_size, false)
            };
            return Ok(RedisScanResponse {
                keys: Vec::new(),
                cursor: next_cursor,
                has_more: next_cursor != 0,
                db_size,
                db_size_known,
            });
        }

        // Pipeline TYPE + TTL for all keys together with DBSIZE in a single RTT (no raw_keys clone).
        let mut pipe = redis::pipe();
        for k in &raw_keys {
            pipe.cmd("TYPE").arg(k);
            pipe.cmd("TTL").arg(k);
        }
        let mut conn_pipe = self.conn.clone();
        let mut conn_size = self.conn.clone();
        let fallback_size = raw_keys.len() as u64;
        let (pipe_values, db_size, db_size_known): (Vec<Value>, u64, bool) = self
            .run_bounded(false, async move {
                let dbsize_cmd = redis::cmd("DBSIZE");
                let (pipe_res, size_res): (Result<Vec<Value>, RedisError>, Result<u64, RedisError>) =
                    tokio::join!(
                        pipe.query_async(&mut conn_pipe),
                        dbsize_cmd.query_async(&mut conn_size),
                    );
                let (db_size, db_size_known) = match size_res {
                    Ok(n) => (n, true),
                    Err(_) => (fallback_size, false),
                };
                Ok((pipe_res?, db_size, db_size_known))
            })
            .await?;

        let mut entries = Vec::with_capacity(raw_keys.len());
        for (idx, key) in raw_keys.into_iter().enumerate() {
            let key_type = pipe_values
                .get(idx * 2)
                .map(value_to_plain_string)
                .unwrap_or_else(|| "unknown".into());
            let ttl_raw = pipe_values.get(idx * 2 + 1).and_then(|v| match v {
                Value::Int(n) => Some(*n),
                _ => None,
            });
            if key_type == "none" || ttl_raw == Some(-2) {
                continue;
            }
            let ttl_seconds = ttl_raw.filter(|n| *n >= 0);
            entries.push(RedisKeyEntry {
                key,
                key_type,
                ttl_seconds,
            });
        }
        entries.sort_by(|a, b| a.key.cmp(&b.key));

        let (db_size, db_size_known) = if db_size_known {
            self.db_size.store(db_size, Ordering::Relaxed);
            self.db_size_known.store(true, Ordering::Relaxed);
            (db_size, true)
        } else if is_wildcard && start_cursor == 0 && next_cursor == 0 {
            let exact_len = entries.len() as u64;
            self.db_size.store(exact_len, Ordering::Relaxed);
            self.db_size_known.store(true, Ordering::Relaxed);
            (exact_len, true)
        } else {
            (db_size, false)
        };

        Ok(RedisScanResponse {
            keys: entries,
            cursor: next_cursor,
            has_more: next_cursor != 0,
            db_size,
            db_size_known,
        })
    }

    pub async fn get_key(&self, key: &str) -> Result<RedisKeyPreview, CommandError> {
        if key.is_empty() {
            return Err(CommandError::validation("키 이름을 입력하세요.", false));
        }

        let key_owned = key.to_owned();
        let mut conn = self.conn.clone();
        let (key_type, ttl_raw): (String, i64) = self
            .run_bounded(false, async move {
                let mut pipe = redis::pipe();
                pipe.cmd("TYPE").arg(&key_owned);
                pipe.cmd("TTL").arg(&key_owned);
                let (kt, ttl): (String, i64) = pipe.query_async(&mut conn).await?;
                Ok((kt, ttl))
            })
            .await?;

        if key_type == "none" || ttl_raw == -2 {
            return Ok(missing_redis_key_preview(key));
        }
        let ttl_seconds = if ttl_raw >= 0 { Some(ttl_raw) } else { None };

        match key_type.as_str() {
            "string" => self.preview_string(key, ttl_seconds).await,
            "hash" => self.preview_hash(key, ttl_seconds).await,
            "list" => self.preview_list(key, ttl_seconds).await,
            "set" => self.preview_set(key, ttl_seconds).await,
            "zset" => self.preview_zset(key, ttl_seconds).await,
            "stream" => self.preview_stream(key, ttl_seconds).await,
            _ => Ok(RedisKeyPreview {
                key: key.to_owned(),
                exists: true,
                key_type: key_type.clone(),
                ttl_seconds,
                total_length: 0,
                truncated: false,
                truncation_reason: None,
                string_value: Some(format!("'{key_type}' 타입의 Redis 키는 미리보기를 지원하지 않습니다.")),
                is_binary: false,
                columns: Vec::new(),
                rows: Vec::new(),
            }),
        }
    }

    async fn preview_string(
        &self,
        key: &str,
        ttl_seconds: Option<i64>,
    ) -> Result<RedisKeyPreview, CommandError> {
        let key_owned = key.to_owned();
        let mut conn = self.conn.clone();
        let (total_len, raw_bytes): (u64, Vec<u8>) = self
            .run_bounded(false, async move {
                let mut pipe = redis::pipe();
                pipe.cmd("STRLEN").arg(&key_owned);
                pipe.cmd("GETRANGE")
                    .arg(&key_owned)
                    .arg(0)
                    .arg((MAX_STRING_PREVIEW_BYTES - 1) as i64);
                pipe.query_async(&mut conn).await
            })
            .await?;

        let truncated = total_len > MAX_STRING_PREVIEW_BYTES as u64;
        let truncation_reason = if truncated {
            Some(TruncationReason::Bytes)
        } else {
            None
        };
        let (text, is_binary) = decode_redis_bytes(&raw_bytes, truncated);

        Ok(RedisKeyPreview {
            key: key.to_owned(),
            exists: true,
            key_type: "string".into(),
            ttl_seconds,
            total_length: total_len,
            truncated,
            truncation_reason,
            string_value: Some(text),
            is_binary,
            columns: Vec::new(),
            rows: Vec::new(),
        })
    }

    async fn preview_hash(
        &self,
        key: &str,
        ttl_seconds: Option<i64>,
    ) -> Result<RedisKeyPreview, CommandError> {
        type RawHashPairs = Vec<(Vec<u8>, Vec<u8>)>;
        let key_owned = key.to_owned();
        let mut conn = self.conn.clone();
        let (total_len, pairs): (u64, RawHashPairs) = self
            .run_bounded(false, async move {
                let scan_count = MAX_PREVIEW_ROWS + 50;
                let mut pipe = redis::pipe();
                pipe.cmd("HLEN").arg(&key_owned);
                pipe.cmd("HSCAN")
                    .arg(&key_owned)
                    .arg(0u64)
                    .arg("COUNT")
                    .arg(scan_count);
                let (total_len, (mut cur, first_flat)): (u64, (u64, Vec<Vec<u8>>)) =
                    pipe.query_async(&mut conn).await?;

                let mut collected: Vec<(Vec<u8>, Vec<u8>)> =
                    Vec::with_capacity((first_flat.len() / 2).min(MAX_PREVIEW_ROWS + 1));
                let mut iter = first_flat.into_iter();
                while let (Some(f), Some(v)) = (iter.next(), iter.next()) {
                    collected.push((f, v));
                    if collected.len() > MAX_PREVIEW_ROWS {
                        break;
                    }
                }

                for _ in 1..MAX_SCAN_ROUNDTRIPS {
                    if cur == 0 || collected.len() > MAX_PREVIEW_ROWS {
                        break;
                    }
                    let (next_cur, flat): (u64, Vec<Vec<u8>>) = redis::cmd("HSCAN")
                        .arg(&key_owned)
                        .arg(cur)
                        .arg("COUNT")
                        .arg(scan_count)
                        .query_async(&mut conn)
                        .await?;
                    cur = next_cur;
                    let mut iter = flat.into_iter();
                    while let (Some(f), Some(v)) = (iter.next(), iter.next()) {
                        collected.push((f, v));
                        if collected.len() > MAX_PREVIEW_ROWS {
                            break;
                        }
                    }
                }
                Ok((total_len, collected))
            })
            .await?;

        let mut rows = Vec::with_capacity(pairs.len().min(MAX_PREVIEW_ROWS));
        let mut remaining = MAX_PREVIEW_BYTES;
        let mut truncated = false;
        let mut truncation_reason = None;

        for (field_b, val_b) in pairs {
            let field = decode_redis_bytes(&field_b, false).0;
            let val = decode_redis_bytes(&val_b, false).0;
            let size = 16 + field.len() + val.len();
            if !push_bounded_string_row(
                &mut rows,
                &mut remaining,
                &mut truncated,
                &mut truncation_reason,
                vec![field, val],
                size,
            ) {
                break;
            }
        }
        if !truncated && total_len > rows.len() as u64 {
            truncated = true;
            truncation_reason = Some(TruncationReason::Rows);
        }

        Ok(RedisKeyPreview {
            key: key.to_owned(),
            exists: true,
            key_type: "hash".into(),
            ttl_seconds,
            total_length: total_len,
            truncated,
            truncation_reason,
            string_value: None,
            is_binary: false,
            columns: vec!["field".into(), "value".into()],
            rows,
        })
    }

    async fn preview_list(
        &self,
        key: &str,
        ttl_seconds: Option<i64>,
    ) -> Result<RedisKeyPreview, CommandError> {
        let key_owned = key.to_owned();
        let mut conn = self.conn.clone();
        let (total_len, items): (u64, Vec<Vec<u8>>) = self
            .run_bounded(false, async move {
                let mut pipe = redis::pipe();
                pipe.cmd("LLEN").arg(&key_owned);
                pipe.cmd("LRANGE")
                    .arg(&key_owned)
                    .arg(0)
                    .arg(MAX_PREVIEW_ROWS as i64);
                pipe.query_async(&mut conn).await
            })
            .await?;

        let mut rows = Vec::with_capacity(items.len().min(MAX_PREVIEW_ROWS));
        let mut remaining = MAX_PREVIEW_BYTES;
        let mut truncated = false;
        let mut truncation_reason = None;

        for (idx, item_b) in items.into_iter().enumerate() {
            let idx_str = idx.to_string();
            let val = decode_redis_bytes(&item_b, false).0;
            let size = 16 + idx_str.len() + val.len();
            if !push_bounded_string_row(
                &mut rows,
                &mut remaining,
                &mut truncated,
                &mut truncation_reason,
                vec![idx_str, val],
                size,
            ) {
                break;
            }
        }
        if !truncated && total_len > rows.len() as u64 {
            truncated = true;
            truncation_reason = Some(TruncationReason::Rows);
        }

        Ok(RedisKeyPreview {
            key: key.to_owned(),
            exists: true,
            key_type: "list".into(),
            ttl_seconds,
            total_length: total_len,
            truncated,
            truncation_reason,
            string_value: None,
            is_binary: false,
            columns: vec!["index".into(), "value".into()],
            rows,
        })
    }

    async fn preview_set(
        &self,
        key: &str,
        ttl_seconds: Option<i64>,
    ) -> Result<RedisKeyPreview, CommandError> {
        let key_owned = key.to_owned();
        let mut conn = self.conn.clone();
        let (total_len, members): (u64, Vec<Vec<u8>>) = self
            .run_bounded(false, async move {
                let scan_count = MAX_PREVIEW_ROWS + 50;
                let mut pipe = redis::pipe();
                pipe.cmd("SCARD").arg(&key_owned);
                pipe.cmd("SSCAN")
                    .arg(&key_owned)
                    .arg(0u64)
                    .arg("COUNT")
                    .arg(scan_count);
                let (total_len, (mut cur, first_batch)): (u64, (u64, Vec<Vec<u8>>)) =
                    pipe.query_async(&mut conn).await?;

                let mut collected: Vec<Vec<u8>> =
                    Vec::with_capacity(first_batch.len().min(MAX_PREVIEW_ROWS + 1));
                for m in first_batch {
                    collected.push(m);
                    if collected.len() > MAX_PREVIEW_ROWS {
                        break;
                    }
                }

                for _ in 1..MAX_SCAN_ROUNDTRIPS {
                    if cur == 0 || collected.len() > MAX_PREVIEW_ROWS {
                        break;
                    }
                    let (next_cur, batch): (u64, Vec<Vec<u8>>) = redis::cmd("SSCAN")
                        .arg(&key_owned)
                        .arg(cur)
                        .arg("COUNT")
                        .arg(scan_count)
                        .query_async(&mut conn)
                        .await?;
                    cur = next_cur;
                    for m in batch {
                        collected.push(m);
                        if collected.len() > MAX_PREVIEW_ROWS {
                            break;
                        }
                    }
                }
                Ok((total_len, collected))
            })
            .await?;

        let mut rows = Vec::with_capacity(members.len().min(MAX_PREVIEW_ROWS));
        let mut remaining = MAX_PREVIEW_BYTES;
        let mut truncated = false;
        let mut truncation_reason = None;

        for member_b in members {
            let member = decode_redis_bytes(&member_b, false).0;
            let size = 8 + member.len();
            if !push_bounded_string_row(
                &mut rows,
                &mut remaining,
                &mut truncated,
                &mut truncation_reason,
                vec![member],
                size,
            ) {
                break;
            }
        }
        if !truncated && total_len > rows.len() as u64 {
            truncated = true;
            truncation_reason = Some(TruncationReason::Rows);
        }

        Ok(RedisKeyPreview {
            key: key.to_owned(),
            exists: true,
            key_type: "set".into(),
            ttl_seconds,
            total_length: total_len,
            truncated,
            truncation_reason,
            string_value: None,
            is_binary: false,
            columns: vec!["member".into()],
            rows,
        })
    }

    async fn preview_zset(
        &self,
        key: &str,
        ttl_seconds: Option<i64>,
    ) -> Result<RedisKeyPreview, CommandError> {
        let key_owned = key.to_owned();
        let mut conn = self.conn.clone();
        let (total_len, pairs): (u64, Vec<(Vec<u8>, String)>) = self
            .run_bounded(false, async move {
                let mut pipe = redis::pipe();
                pipe.cmd("ZCARD").arg(&key_owned);
                pipe.cmd("ZRANGE")
                    .arg(&key_owned)
                    .arg(0)
                    .arg(MAX_PREVIEW_ROWS as i64)
                    .arg("WITHSCORES");
                pipe.query_async(&mut conn).await
            })
            .await?;

        let mut rows = Vec::with_capacity(pairs.len().min(MAX_PREVIEW_ROWS));
        let mut remaining = MAX_PREVIEW_BYTES;
        let mut truncated = false;
        let mut truncation_reason = None;

        for (member_b, score) in pairs {
            let member = decode_redis_bytes(&member_b, false).0;
            let size = 16 + member.len() + score.len();
            if !push_bounded_string_row(
                &mut rows,
                &mut remaining,
                &mut truncated,
                &mut truncation_reason,
                vec![member, score],
                size,
            ) {
                break;
            }
        }
        if !truncated && total_len > rows.len() as u64 {
            truncated = true;
            truncation_reason = Some(TruncationReason::Rows);
        }

        Ok(RedisKeyPreview {
            key: key.to_owned(),
            exists: true,
            key_type: "zset".into(),
            ttl_seconds,
            total_length: total_len,
            truncated,
            truncation_reason,
            string_value: None,
            is_binary: false,
            columns: vec!["member".into(), "score".into()],
            rows,
        })
    }

    async fn preview_stream(
        &self,
        key: &str,
        ttl_seconds: Option<i64>,
    ) -> Result<RedisKeyPreview, CommandError> {
        let key_owned = key.to_owned();
        let mut conn = self.conn.clone();
        let (total_len, raw_val): (u64, Value) = self
            .run_bounded(false, async move {
                let mut pipe = redis::pipe();
                pipe.cmd("XLEN").arg(&key_owned);
                pipe.cmd("XRANGE")
                    .arg(&key_owned)
                    .arg("-")
                    .arg("+")
                    .arg("COUNT")
                    .arg(MAX_PREVIEW_ROWS + 1);
                pipe.query_async(&mut conn).await
            })
            .await?;

        let mut rows = Vec::new();
        let mut remaining = MAX_PREVIEW_BYTES;
        let mut truncated = false;
        let mut truncation_reason = None;

        if let Value::Array(entries) = raw_val {
            for entry in entries {
                if let Value::Array(mut parts) = entry {
                    if parts.len() >= 2 {
                        let fields_val = parts.remove(1);
                        let id = value_to_plain_string(&parts[0]);
                        let fields_str = format_stream_fields(&fields_val);
                        let size = 16 + id.len() + fields_str.len();
                        if !push_bounded_string_row(
                            &mut rows,
                            &mut remaining,
                            &mut truncated,
                            &mut truncation_reason,
                            vec![id, fields_str],
                            size,
                        ) {
                            break;
                        }
                    }
                }
            }
        }
        if !truncated && total_len > rows.len() as u64 {
            truncated = true;
            truncation_reason = Some(TruncationReason::Rows);
        }

        Ok(RedisKeyPreview {
            key: key.to_owned(),
            exists: true,
            key_type: "stream".into(),
            ttl_seconds,
            total_length: total_len,
            truncated,
            truncation_reason,
            string_value: None,
            is_binary: false,
            columns: vec!["id".into(), "fields".into()],
            rows,
        })
    }

    pub async fn mutate_key(
        &self,
        input: &RedisKeyMutationInput,
    ) -> Result<RedisKeyPreview, CommandError> {
        let outcome = self.mutate_key_with_outcome(input).await?;
        if let Some(preview) = outcome.preview {
            Ok(preview)
        } else if let Some(err) = outcome.reload_error {
            Err(err)
        } else {
            Err(CommandError::redis_command(
                None,
                "키 변경 후 최신 값을 불러오지 못했습니다.",
            ))
        }
    }

    pub async fn mutate_key_with_outcome(
        &self,
        input: &RedisKeyMutationInput,
    ) -> Result<RedisMutationOutcome, CommandError> {
        if self.is_closed() {
            return Err(CommandError::connection_closed(
                None,
                "Redis 연결이 종료되었습니다. 다시 연결해 주세요.",
            ));
        }

        let key = match input {
            RedisKeyMutationInput::StringSet { key, .. }
            | RedisKeyMutationInput::SetTtl { key, .. }
            | RedisKeyMutationInput::HashSet { key, .. }
            | RedisKeyMutationInput::HashDelete { key, .. }
            | RedisKeyMutationInput::ListSet { key, .. }
            | RedisKeyMutationInput::ListPush { key, .. }
            | RedisKeyMutationInput::SetAdd { key, .. }
            | RedisKeyMutationInput::SetRemove { key, .. }
            | RedisKeyMutationInput::ZsetAdd { key, .. }
            | RedisKeyMutationInput::ZsetRemove { key, .. } => key.as_str(),
        };
        if key.is_empty() {
            return Err(CommandError::validation("키 이름을 입력하세요.", false));
        }

        match input {
            RedisKeyMutationInput::StringSet {
                key,
                value,
                ttl_seconds,
            } => {
                if let Some(ttl) = *ttl_seconds {
                    if ttl != -1 && ttl < 1 {
                        return Err(CommandError::validation(
                            "TTL은 -1(만료 없음) 또는 1 이상의 정수(초)여야 합니다.",
                            false,
                        ));
                    }
                }

                let key_owned = key.clone();
                let mut conn = self.conn.clone();
                let key_type: String = self
                    .run_bounded(false, async move {
                        redis::cmd("TYPE")
                            .arg(&key_owned)
                            .query_async(&mut conn)
                            .await
                    })
                    .await?;
                if key_type != "string" && key_type != "none" {
                    return Err(CommandError::redis_command(
                        Some("WRONGTYPE".into()),
                        format!("'{key_type}' 타입 키에는 문자열 값을 덮어쓸 수 없습니다."),
                    ));
                }

                let key_owned = key.clone();
                let val_owned = value.clone();
                let ttl_opt = *ttl_seconds;
                let mut conn = self.conn.clone();
                let _: Value = self
                    .run_bounded(false, async move {
                        let mut cmd = redis::cmd("SET");
                        cmd.arg(&key_owned).arg(&val_owned);
                        match ttl_opt {
                            None => {
                                cmd.arg("KEEPTTL");
                            }
                            Some(-1) => {}
                            Some(ttl) => {
                                cmd.arg("EX").arg(ttl);
                            }
                        }
                        cmd.query_async(&mut conn).await
                    })
                    .await?;

                let key_owned = key.clone();
                let mut conn = self.conn.clone();
                let ttl_raw: i64 = match self
                    .run_bounded(false, async move {
                        redis::cmd("TTL")
                            .arg(&key_owned)
                            .query_async(&mut conn)
                            .await
                    })
                    .await
                {
                    Ok(ttl_raw) => ttl_raw,
                    Err(err) => {
                        return Ok(RedisMutationOutcome {
                            preview: None,
                            reload_error: Some(err),
                        });
                    }
                };

                return Ok(RedisMutationOutcome {
                    preview: Some(build_string_set_preview(key, value, ttl_raw)),
                    reload_error: None,
                });
            }
            RedisKeyMutationInput::SetTtl { key, ttl_seconds } => {
                if *ttl_seconds != -1 && *ttl_seconds < 1 {
                    return Err(CommandError::validation(
                        "TTL은 -1(만료 없음) 또는 1 이상의 정수(초)여야 합니다.",
                        false,
                    ));
                }
                let key_owned = key.clone();
                let ttl = *ttl_seconds;
                let mut conn = self.conn.clone();
                let _: i64 = self
                    .run_bounded(false, async move {
                        if ttl == -1 {
                            redis::cmd("PERSIST")
                                .arg(&key_owned)
                                .query_async(&mut conn)
                                .await
                        } else {
                            redis::cmd("EXPIRE")
                                .arg(&key_owned)
                                .arg(ttl)
                                .query_async(&mut conn)
                                .await
                        }
                    })
                    .await?;
            }
            RedisKeyMutationInput::HashSet {
                key,
                field,
                value,
                original_field,
            } => {
                if field.is_empty() {
                    return Err(CommandError::validation(
                        "해시 필드 이름을 입력하세요.",
                        false,
                    ));
                }
                let rename_from = original_field
                    .as_deref()
                    .filter(|orig| *orig != field.as_str())
                    .map(str::to_owned);

                if let Some(orig) = rename_from {
                    let key_owned = key.clone();
                    let field_owned = field.clone();
                    let mut conn = self.conn.clone();
                    let exists: bool = self
                        .run_bounded(false, async move {
                            redis::cmd("HEXISTS")
                                .arg(&key_owned)
                                .arg(&field_owned)
                                .query_async(&mut conn)
                                .await
                        })
                        .await?;
                    if exists {
                        return Err(CommandError::validation(
                            format!(
                                "해시 필드 '{field}'이(가) 이미 존재합니다. 다른 필드 이름을 입력하세요."
                            ),
                            false,
                        ));
                    }

                    let key_owned = key.clone();
                    let field_owned = field.clone();
                    let val_owned = value.clone();
                    let mut conn = self.conn.clone();
                    let _: Value = self
                        .run_bounded(false, async move {
                            let mut pipe = redis::pipe();
                            pipe.atomic()
                                .cmd("HSET")
                                .arg(&key_owned)
                                .arg(&field_owned)
                                .arg(&val_owned)
                                .cmd("HDEL")
                                .arg(&key_owned)
                                .arg(&orig);
                            pipe.query_async(&mut conn).await
                        })
                        .await?;
                } else {
                    let key_owned = key.clone();
                    let field_owned = field.clone();
                    let val_owned = value.clone();
                    let mut conn = self.conn.clone();
                    let _: i64 = self
                        .run_bounded(false, async move {
                            redis::cmd("HSET")
                                .arg(&key_owned)
                                .arg(&field_owned)
                                .arg(&val_owned)
                                .query_async(&mut conn)
                                .await
                        })
                        .await?;
                }
            }
            RedisKeyMutationInput::HashDelete { key, field } => {
                let key_owned = key.clone();
                let field_owned = field.clone();
                let mut conn = self.conn.clone();
                let _: i64 = self
                    .run_bounded(false, async move {
                        redis::cmd("HDEL")
                            .arg(&key_owned)
                            .arg(&field_owned)
                            .query_async(&mut conn)
                            .await
                    })
                    .await?;
            }
            RedisKeyMutationInput::ListSet {
                key,
                index,
                value,
                expected_value,
            } => {
                if *index < 0 {
                    return Err(CommandError::validation(
                        "리스트 인덱스는 0 이상의 정수여야 합니다.",
                        false,
                    ));
                }
                if let Some(expected) = expected_value.as_deref() {
                    let updated = self.list_set_cas(key, *index, expected, value).await?;
                    if !updated {
                        return Err(CommandError {
                            kind: ErrorKind::Validation,
                            code: Some(REDIS_LIST_ITEM_CHANGED_CODE.to_owned()),
                            message: "편집 중이던 List 항목의 원본 값이 변경되었거나 이동되어 저장을 취소했습니다. 최신 목록을 확인한 뒤 다시 반영하세요.".to_owned(),
                            disconnected: false,
                        });
                    }
                } else {
                    let key_owned = key.clone();
                    let idx = *index;
                    let val_owned = value.clone();
                    let mut conn = self.conn.clone();
                    let _: Value = self
                        .run_bounded(false, async move {
                            redis::cmd("LSET")
                                .arg(&key_owned)
                                .arg(idx)
                                .arg(&val_owned)
                                .query_async(&mut conn)
                                .await
                        })
                        .await?;
                }
            }
            RedisKeyMutationInput::ListPush {
                key,
                value,
                position,
            } => {
                let cmd_name = match position.unwrap_or(RedisListPushPosition::Tail) {
                    RedisListPushPosition::Head => "LPUSH",
                    RedisListPushPosition::Tail => "RPUSH",
                };
                let key_owned = key.clone();
                let val_owned = value.clone();
                let mut conn = self.conn.clone();
                let _: i64 = self
                    .run_bounded(false, async move {
                        redis::cmd(cmd_name)
                            .arg(&key_owned)
                            .arg(&val_owned)
                            .query_async(&mut conn)
                            .await
                    })
                    .await?;
            }
            RedisKeyMutationInput::SetAdd { key, member } => {
                let key_owned = key.clone();
                let member_owned = member.clone();
                let mut conn = self.conn.clone();
                let _: i64 = self
                    .run_bounded(false, async move {
                        redis::cmd("SADD")
                            .arg(&key_owned)
                            .arg(&member_owned)
                            .query_async(&mut conn)
                            .await
                    })
                    .await?;
            }
            RedisKeyMutationInput::SetRemove { key, member } => {
                let key_owned = key.clone();
                let member_owned = member.clone();
                let mut conn = self.conn.clone();
                let _: i64 = self
                    .run_bounded(false, async move {
                        redis::cmd("SREM")
                            .arg(&key_owned)
                            .arg(&member_owned)
                            .query_async(&mut conn)
                            .await
                    })
                    .await?;
            }
            RedisKeyMutationInput::ZsetAdd { key, member, score } => {
                if !score.is_finite() {
                    return Err(CommandError::validation(
                        "정렬 집합(zset) 점수는 유한한 숫자여야 합니다.",
                        false,
                    ));
                }
                let key_owned = key.clone();
                let member_owned = member.clone();
                let sc = *score;
                let mut conn = self.conn.clone();
                let _: i64 = self
                    .run_bounded(false, async move {
                        redis::cmd("ZADD")
                            .arg(&key_owned)
                            .arg(sc)
                            .arg(&member_owned)
                            .query_async(&mut conn)
                            .await
                    })
                    .await?;
            }
            RedisKeyMutationInput::ZsetRemove { key, member } => {
                let key_owned = key.clone();
                let member_owned = member.clone();
                let mut conn = self.conn.clone();
                let _: i64 = self
                    .run_bounded(false, async move {
                        redis::cmd("ZREM")
                            .arg(&key_owned)
                            .arg(&member_owned)
                            .query_async(&mut conn)
                            .await
                    })
                    .await?;
            }
        }

        match self.get_key(key).await {
            Ok(preview) => Ok(RedisMutationOutcome {
                preview: Some(preview),
                reload_error: None,
            }),
            Err(err) => Ok(RedisMutationOutcome {
                preview: None,
                reload_error: Some(err),
            }),
        }
    }

    async fn best_effort_unwatch_unlocked(&self) -> bool {
        if self.is_closed() {
            return false;
        }
        let mut conn = self.conn.clone();
        match self
            .run_bounded_unlocked(false, async move {
                redis::cmd("UNWATCH").query_async::<Value>(&mut conn).await
            })
            .await
        {
            Ok(Value::Okay) => true,
            Ok(Value::SimpleString(s)) if s.eq_ignore_ascii_case("OK") => true,
            _ => {
                self.closed.store(true, Ordering::Release);
                false
            }
        }
    }

    async fn list_set_cas(
        &self,
        key: &str,
        index: i64,
        expected: &str,
        value: &str,
    ) -> Result<bool, CommandError> {
        let key_owned = key.to_owned();
        let expected_owned = expected.to_owned();
        let val_owned = value.to_owned();
        let mut conn = self.conn.clone();
        let eval_res: Result<i64, CommandError> = self
            .run_bounded(false, async move {
                redis::cmd("EVAL")
                    .arg(REDIS_LIST_SET_CAS_SCRIPT)
                    .arg(1)
                    .arg(&key_owned)
                    .arg(index)
                    .arg(&expected_owned)
                    .arg(&val_owned)
                    .query_async(&mut conn)
                    .await
            })
            .await;

        match eval_res {
            Ok(updated) => Ok(updated != 0),
            Err(err) if is_eval_disallowed_error(&err) => {
                self.list_set_cas_watch(key, index, expected, value).await
            }
            Err(err) => Err(err),
        }
    }

    async fn list_set_cas_watch(
        &self,
        key: &str,
        index: i64,
        expected: &str,
        value: &str,
    ) -> Result<bool, CommandError> {
        // Exclusive lock over the shared MultiplexedConnection so concurrent requests cannot
        // interleave into WATCH/MULTI/EXEC or cancel our watch via UNWATCH.
        // Declared before `abort_guard` so on cancellation/return, `abort_guard` marks `closed`
        // while `_tx_guard` is still held, preventing waiting tasks from seeing a poisoned conn.
        let _tx_guard = self.conn_tx_lock.write().await;
        if self.is_closed() {
            return Err(CommandError::connection_closed(
                None,
                "Redis 연결이 종료되었습니다. 다시 연결해 주세요.",
            ));
        }

        let mut abort_guard = WatchTxAbortGuard {
            closed: Arc::clone(&self.closed),
            armed: true,
        };

        let key_owned = key.to_owned();
        let mut conn = self.conn.clone();
        match self
            .run_bounded_unlocked(false, async move {
                redis::cmd("WATCH")
                    .arg(&key_owned)
                    .query_async::<Value>(&mut conn)
                    .await
            })
            .await
        {
            Ok(Value::ServerError(se)) => {
                abort_guard.armed = false;
                return Err(CommandError::redis_command(
                    Some(se.code().to_owned()),
                    se.details()
                        .map(str::to_owned)
                        .unwrap_or_else(|| se.to_string()),
                ));
            }
            Ok(_) => {}
            Err(err) => {
                if !err.disconnected {
                    abort_guard.armed = false;
                }
                return Err(err);
            }
        }

        let key_owned = key.to_owned();
        let mut conn = self.conn.clone();
        let key_type = match self
            .run_bounded_unlocked(false, async move {
                redis::cmd("TYPE")
                    .arg(&key_owned)
                    .query_async::<String>(&mut conn)
                    .await
            })
            .await
        {
            Ok(kt) => kt,
            Err(mut err) => {
                if !err.disconnected {
                    if self.best_effort_unwatch_unlocked().await {
                        abort_guard.armed = false;
                    } else {
                        err.disconnected = true;
                    }
                }
                return Err(err);
            }
        };

        if key_type != "list" {
            if !self.best_effort_unwatch_unlocked().await {
                return Err(CommandError::connection_closed(
                    None,
                    "Redis 연결 상태를 정리하지 못해 연결을 종료했습니다. 다시 연결해 주세요.",
                ));
            }
            abort_guard.armed = false;
            return Ok(false);
        }

        let key_owned = key.to_owned();
        let mut conn = self.conn.clone();
        let lindex_val = match self
            .run_bounded_unlocked(false, async move {
                redis::cmd("LINDEX")
                    .arg(&key_owned)
                    .arg(index)
                    .query_async::<Value>(&mut conn)
                    .await
            })
            .await
        {
            Ok(val) => val,
            Err(mut err) => {
                if !err.disconnected {
                    if self.best_effort_unwatch_unlocked().await {
                        abort_guard.armed = false;
                    } else {
                        err.disconnected = true;
                    }
                }
                if !err.disconnected && err.code.as_deref() == Some("WRONGTYPE") {
                    return Ok(false);
                }
                return Err(err);
            }
        };

        if !redis_value_matches_expected(&lindex_val, expected) {
            if !self.best_effort_unwatch_unlocked().await {
                return Err(CommandError::connection_closed(
                    None,
                    "Redis 연결 상태를 정리하지 못해 연결을 종료했습니다. 다시 연결해 주세요.",
                ));
            }
            abort_guard.armed = false;
            return Ok(false);
        }

        let mut conn = self.conn.clone();
        match self
            .run_bounded_unlocked(false, async move {
                redis::cmd("MULTI").query_async::<Value>(&mut conn).await
            })
            .await
        {
            Ok(Value::ServerError(se)) => {
                let mut err = CommandError::redis_command(
                    Some(se.code().to_owned()),
                    se.details()
                        .map(str::to_owned)
                        .unwrap_or_else(|| se.to_string()),
                );
                if self.best_effort_unwatch_unlocked().await {
                    abort_guard.armed = false;
                } else {
                    err.disconnected = true;
                }
                return Err(err);
            }
            Ok(_) => {}
            Err(mut err) => {
                if !err.disconnected {
                    if self.best_effort_unwatch_unlocked().await {
                        abort_guard.armed = false;
                    } else {
                        err.disconnected = true;
                    }
                }
                return Err(err);
            }
        }

        let key_owned = key.to_owned();
        let val_owned = value.to_owned();
        let mut conn = self.conn.clone();
        match self
            .run_bounded_unlocked(false, async move {
                redis::cmd("LSET")
                    .arg(&key_owned)
                    .arg(index)
                    .arg(&val_owned)
                    .query_async::<Value>(&mut conn)
                    .await
            })
            .await
        {
            Ok(Value::ServerError(se)) => {
                let mut err = CommandError::redis_command(
                    Some(se.code().to_owned()),
                    se.details()
                        .map(str::to_owned)
                        .unwrap_or_else(|| se.to_string()),
                );
                if !self.is_closed() {
                    let mut conn = self.conn.clone();
                    match self
                        .run_bounded_unlocked(false, async move {
                            redis::cmd("DISCARD").query_async::<Value>(&mut conn).await
                        })
                        .await
                    {
                        Ok(Value::Okay) => {
                            abort_guard.armed = false;
                        }
                        Ok(Value::SimpleString(s)) if s.eq_ignore_ascii_case("OK") => {
                            abort_guard.armed = false;
                        }
                        _ => {
                            self.closed.store(true, Ordering::Release);
                            err.disconnected = true;
                        }
                    }
                }
                return Err(err);
            }
            Ok(_) => {}
            Err(mut err) => {
                if !err.disconnected && !self.is_closed() {
                    let mut conn = self.conn.clone();
                    match self
                        .run_bounded_unlocked(false, async move {
                            redis::cmd("DISCARD").query_async::<Value>(&mut conn).await
                        })
                        .await
                    {
                        Ok(Value::Okay) => {
                            abort_guard.armed = false;
                        }
                        Ok(Value::SimpleString(s)) if s.eq_ignore_ascii_case("OK") => {
                            abort_guard.armed = false;
                        }
                        _ => {
                            self.closed.store(true, Ordering::Release);
                            err.disconnected = true;
                        }
                    }
                }
                return Err(err);
            }
        }

        let mut conn = self.conn.clone();
        let exec_val = match self
            .run_bounded_unlocked(false, async move {
                redis::cmd("EXEC").query_async::<Value>(&mut conn).await
            })
            .await
        {
            Ok(Value::ServerError(se)) => {
                let mut err = CommandError::redis_command(
                    Some(se.code().to_owned()),
                    se.details()
                        .map(str::to_owned)
                        .unwrap_or_else(|| se.to_string()),
                );
                if self.best_effort_unwatch_unlocked().await {
                    abort_guard.armed = false;
                } else {
                    err.disconnected = true;
                }
                return Err(err);
            }
            Ok(val) => {
                abort_guard.armed = false;
                val
            }
            Err(mut err) => {
                if !err.disconnected {
                    if self.best_effort_unwatch_unlocked().await {
                        abort_guard.armed = false;
                    } else {
                        err.disconnected = true;
                    }
                }
                return Err(err);
            }
        };

        match exec_val {
            Value::Nil => Ok(false),
            Value::Array(replies) => match replies.into_iter().next() {
                Some(Value::ServerError(se)) => Err(CommandError::redis_command(
                    Some(se.code().to_owned()),
                    se.details()
                        .map(str::to_owned)
                        .unwrap_or_else(|| se.to_string()),
                )),
                Some(_) => Ok(true),
                None => Ok(false),
            },
            _ => Ok(true),
        }
    }

    async fn unwatch_open_watch(&self) -> bool {
        if self.is_closed() {
            return false;
        }
        let mut conn = self.conn.clone();
        match self
            .run_bounded(false, async move {
                redis::cmd("UNWATCH").query_async::<Value>(&mut conn).await
            })
            .await
        {
            Ok(val) if is_redis_ok(&val) => true,
            _ => {
                self.closed.store(true, Ordering::Release);
                false
            }
        }
    }

    async fn discard_open_multi(&mut self) -> Result<(), CommandError> {
        let mut conn = self.conn.clone();
        let val: Value = self
            .run_bounded(false, async move {
                redis::cmd("DISCARD").query_async(&mut conn).await
            })
            .await?;
        if is_redis_ok(&val) {
            Ok(())
        } else {
            Err(CommandError::connection_closed(
                None,
                "Redis 트랜잭션 상태를 정리하지 못해 연결을 종료했습니다. 다시 연결해 주세요.",
            ))
        }
    }

    async fn resync_current_db(&mut self) -> Result<i64, CommandError> {
        let mut conn = self.conn.clone();
        let info_text: String = match self
            .run_bounded(false, async move {
                redis::cmd("CLIENT")
                    .arg("INFO")
                    .query_async(&mut conn)
                    .await
            })
            .await
        {
            Ok(text) => text,
            Err(mut err) => {
                self.closed.store(true, Ordering::Release);
                err.disconnected = true;
                return Err(err);
            }
        };

        if let Some(db) = parse_redis_client_info_db(&info_text) {
            self.set_active_db(db);
            Ok(db)
        } else {
            self.closed.store(true, Ordering::Release);
            Err(CommandError::connection_closed(
                None,
                "트랜잭션 실행 후 Redis 현재 데이터베이스 상태를 확인할 수 없어 세션 연결을 종료했습니다. 다시 연결해 주세요.",
            ))
        }
    }

    pub async fn execute(&mut self, script: &str) -> Result<RedisCommandResult, CommandError> {
        if self.is_closed() {
            return Err(CommandError::connection_closed(
                None,
                "Redis 연결이 종료되었습니다. 다시 연결해 주세요.",
            ));
        }

        let commands = parse_redis_commands(script)?;
        if commands.is_empty() {
            return Err(CommandError::validation(
                "실행할 Redis 명령을 입력하세요.",
                false,
            ));
        }
        validate_redis_transaction_balance(&commands)?;

        let command_count = commands.len();
        let mut last_value = Value::Nil;
        let mut in_multi = false;
        let mut has_active_watch = false;
        let mut abort_guard = WatchTxAbortGuard {
            closed: Arc::clone(&self.closed),
            armed: false,
        };
        let mut queued_cmd_idx = 0usize;
        let mut queued_db_changes: Vec<(usize, i64)> = Vec::new();
        let mut queued_uncertain_db = false;

        for tokens in commands {
            let cmd_name = tokens[0].to_ascii_uppercase();
            let redact = matches!(cmd_name.as_str(), "AUTH" | "HELLO");
            let maybe_select_db = if cmd_name == "SELECT" && tokens.len() == 2 {
                tokens[1].parse::<i64>().ok().filter(|&n| n >= 0)
            } else {
                None
            };
            let is_reset = cmd_name == "RESET" && tokens.len() == 1;

            if matches!(cmd_name.as_str(), "WATCH" | "MULTI") {
                abort_guard.armed = true;
            }

            let mut conn = self.conn.clone();
            let step_res: Result<Value, CommandError> = self
                .run_bounded(redact, async move {
                    let mut cmd = redis::cmd(&tokens[0]);
                    for arg in &tokens[1..] {
                        cmd.arg(arg);
                    }
                    cmd.query_async(&mut conn).await
                })
                .await;

            let val = match step_res {
                Ok(val) => val,
                Err(mut err) => {
                    if !err.disconnected && !self.is_closed() {
                        if in_multi {
                            let had_db_change =
                                !queued_db_changes.is_empty() || queued_uncertain_db;
                            if cmd_name == "EXEC" {
                                let (exec_cleaned, resync_needed) = if err
                                    .code
                                    .as_deref()
                                    .is_some_and(|c| c.eq_ignore_ascii_case("EXECABORT"))
                                {
                                    (true, had_db_change)
                                } else {
                                    let mut conn = self.conn.clone();
                                    match self
                                        .run_bounded(false, async move {
                                            redis::cmd("UNWATCH")
                                                .query_async::<Value>(&mut conn)
                                                .await
                                        })
                                        .await
                                    {
                                        Ok(v) if is_redis_ok(&v) => (true, had_db_change),
                                        Ok(Value::SimpleString(s))
                                            if s.eq_ignore_ascii_case("QUEUED") =>
                                        {
                                            (self.discard_open_multi().await.is_ok(), false)
                                        }
                                        _ => (false, false),
                                    }
                                };

                                if !exec_cleaned {
                                    self.closed.store(true, Ordering::Release);
                                    err.disconnected = true;
                                } else if resync_needed {
                                    if let Err(resync_err) = self.resync_current_db().await {
                                        err.disconnected = true;
                                        if err.message.is_empty() {
                                            return Err(resync_err);
                                        }
                                    } else {
                                        abort_guard.armed = false;
                                    }
                                } else {
                                    abort_guard.armed = false;
                                }
                            } else if cmd_name == "DISCARD"
                                || self.discard_open_multi().await.is_err()
                            {
                                self.closed.store(true, Ordering::Release);
                                err.disconnected = true;
                            } else {
                                abort_guard.armed = false;
                            }
                        } else if has_active_watch {
                            if cmd_name == "UNWATCH" || !self.unwatch_open_watch().await {
                                self.closed.store(true, Ordering::Release);
                                err.disconnected = true;
                            } else {
                                abort_guard.armed = false;
                            }
                        } else {
                            abort_guard.armed = false;
                        }
                    }
                    return Err(err);
                }
            };

            if matches!(val, Value::ServerError(_)) {
                let cleanup_ok = if in_multi {
                    if cmd_name == "EXEC" {
                        let mut conn = self.conn.clone();
                        match self
                            .run_bounded(false, async move {
                                redis::cmd("UNWATCH")
                                    .query_async::<Value>(&mut conn)
                                    .await
                            })
                            .await
                        {
                            Ok(v) if is_redis_ok(&v) => true,
                            Ok(Value::SimpleString(s)) if s.eq_ignore_ascii_case("QUEUED") => {
                                self.discard_open_multi().await.is_ok()
                            }
                            _ => false,
                        }
                    } else {
                        cmd_name != "DISCARD" && self.discard_open_multi().await.is_ok()
                    }
                } else if has_active_watch {
                    cmd_name != "UNWATCH" && self.unwatch_open_watch().await
                } else {
                    true
                };

                if !cleanup_ok {
                    self.closed.store(true, Ordering::Release);
                    return Err(CommandError::connection_closed(
                        None,
                        "Redis 트랜잭션 또는 WATCH 상태를 정리하지 못해 연결을 종료했습니다. 다시 연결해 주세요.",
                    ));
                }
                abort_guard.armed = false;
                return format_redis_value(val, command_count, self.info.db);
            }

            if cmd_name == "WATCH" && !in_multi && is_redis_ok(&val) {
                has_active_watch = true;
            } else if cmd_name == "UNWATCH" && !in_multi && is_redis_ok(&val) {
                has_active_watch = false;
            } else if cmd_name == "MULTI" && is_redis_ok(&val) {
                in_multi = true;
                queued_cmd_idx = 0;
                queued_db_changes.clear();
                queued_uncertain_db = false;
            } else if cmd_name == "DISCARD" && is_redis_ok(&val) {
                in_multi = false;
                has_active_watch = false;
                queued_cmd_idx = 0;
                queued_db_changes.clear();
                queued_uncertain_db = false;
            } else if cmd_name == "EXEC" {
                let had_db_change = !queued_db_changes.is_empty() || queued_uncertain_db;
                let mut needs_resync = false;
                match &val {
                    Value::Array(replies) => {
                        if queued_uncertain_db {
                            needs_resync = true;
                        } else {
                            for &(q_idx, db_num) in &queued_db_changes {
                                match replies.get(q_idx) {
                                    Some(Value::ServerError(_)) => {}
                                    Some(_) => {
                                        self.set_active_db(db_num);
                                    }
                                    None => {
                                        needs_resync = true;
                                        break;
                                    }
                                }
                            }
                        }
                    }
                    Value::Nil => {}
                    _ => {
                        if had_db_change {
                            needs_resync = true;
                        }
                    }
                }
                in_multi = false;
                has_active_watch = false;
                queued_cmd_idx = 0;
                queued_db_changes.clear();
                queued_uncertain_db = false;

                if needs_resync {
                    self.resync_current_db().await?;
                }
            } else if in_multi {
                if matches!(&val, Value::SimpleString(s) if s.eq_ignore_ascii_case("QUEUED")) {
                    if let Some(db_num) = maybe_select_db {
                        queued_db_changes.push((queued_cmd_idx, db_num));
                    } else if is_reset {
                        queued_db_changes.push((queued_cmd_idx, 0));
                    } else if cmd_name == "SELECT" || cmd_name == "RESET" {
                        queued_uncertain_db = true;
                    }
                    queued_cmd_idx += 1;
                } else if is_reset {
                    in_multi = false;
                    has_active_watch = false;
                    queued_cmd_idx = 0;
                    queued_db_changes.clear();
                    queued_uncertain_db = false;
                    self.set_active_db(0);
                }
            } else if is_reset {
                has_active_watch = false;
                self.set_active_db(0);
            } else if let Some(db_num) = maybe_select_db {
                if is_redis_ok(&val) {
                    self.set_active_db(db_num);
                }
            } else if cmd_name == "SELECT" && is_redis_ok(&val) {
                self.resync_current_db().await?;
            }

            abort_guard.armed = in_multi || has_active_watch;
            last_value = val;
        }

        if in_multi || has_active_watch {
            self.closed.store(true, Ordering::Release);
            return Err(CommandError::connection_closed(
                None,
                "Redis 트랜잭션 또는 WATCH 상태를 정리하지 못해 연결을 종료했습니다. 다시 연결해 주세요.",
            ));
        }

        format_redis_value(last_value, command_count, self.info.db)
    }
}

fn is_eval_disallowed_error(err: &CommandError) -> bool {
    if err.disconnected || err.kind != ErrorKind::RedisCommand {
        return false;
    }
    let msg_lower = err.message.to_ascii_lowercase();
    if msg_lower.contains("user_script") || msg_lower.contains("error running script") {
        return false;
    }
    let mentions_eval = msg_lower.contains("eval")
        || msg_lower.contains("lua")
        || msg_lower.contains("scripting");
    if !mentions_eval {
        return false;
    }
    let code_upper = err.code.as_deref().unwrap_or("").to_ascii_uppercase();
    code_upper == "NOPERM"
        || msg_lower.contains("unknown command")
        || msg_lower.contains("disabled")
        || msg_lower.contains("not allowed")
        || msg_lower.contains("not permitted")
        || msg_lower.contains("no permissions")
}

fn redis_value_matches_expected(val: &Value, expected: &str) -> bool {
    match val {
        Value::Attribute { data, .. } => redis_value_matches_expected(data, expected),
        Value::BulkString(bytes) => bytes.as_slice() == expected.as_bytes(),
        Value::SimpleString(s) => s.as_str() == expected,
        Value::Nil => false,
        _ => false,
    }
}

fn push_bounded_string_row(
    rows: &mut Vec<Vec<String>>,
    remaining_bytes: &mut usize,
    truncated: &mut bool,
    truncation_reason: &mut Option<TruncationReason>,
    row: Vec<String>,
    byte_size: usize,
) -> bool {
    if *truncated {
        return false;
    }
    if rows.len() >= MAX_PREVIEW_ROWS {
        *truncated = true;
        *truncation_reason = Some(TruncationReason::Rows);
        return false;
    }
    if byte_size > *remaining_bytes {
        *truncated = true;
        *truncation_reason = Some(TruncationReason::Bytes);
        return false;
    }
    *remaining_bytes -= byte_size;
    rows.push(row);
    true
}

fn push_bounded_opt_row(
    rows: &mut Vec<Vec<Option<String>>>,
    remaining_bytes: &mut usize,
    truncated: &mut bool,
    truncation_reason: &mut Option<TruncationReason>,
    row: Vec<Option<String>>,
    byte_size: usize,
) -> bool {
    if *truncated {
        return false;
    }
    if rows.len() >= MAX_PREVIEW_ROWS {
        *truncated = true;
        *truncation_reason = Some(TruncationReason::Rows);
        return false;
    }
    if byte_size > *remaining_bytes {
        *truncated = true;
        *truncation_reason = Some(TruncationReason::Bytes);
        return false;
    }
    *remaining_bytes -= byte_size;
    rows.push(row);
    true
}

fn decode_redis_bytes(bytes: &[u8], sliced_at_cap: bool) -> (String, bool) {
    match std::str::from_utf8(bytes) {
        Ok(s) => (s.to_owned(), false),
        Err(err) => {
            // If GETRANGE cut a valid UTF-8 sequence in half at the 256 KiB cap, trim the partial trailing bytes.
            if sliced_at_cap && err.error_len().is_none() {
                if let Ok(valid) = std::str::from_utf8(&bytes[..err.valid_up_to()]) {
                    return (valid.to_owned(), false);
                }
            }
            // Single-allocation hex formatting (avoids 4,098 heap allocations per binary value).
            const HEX: &[u8; 16] = b"0123456789abcdef";
            let shown = &bytes[..bytes.len().min(4096)];
            let mut out = String::with_capacity(32 + shown.len() * 3);
            use std::fmt::Write as _;
            let _ = write!(out, "<binary {} bytes>", bytes.len());
            if !shown.is_empty() {
                out.push(' ');
                for (i, &b) in shown.iter().enumerate() {
                    if i > 0 {
                        out.push(' ');
                    }
                    out.push(HEX[(b >> 4) as usize] as char);
                    out.push(HEX[(b & 0x0f) as usize] as char);
                }
            }
            if bytes.len() > 4096 {
                out.push_str(" …");
            }
            (out, true)
        }
    }
}

fn format_stream_fields(val: &Value) -> String {
    if let Value::Array(items) = val {
        let mut pairs = Vec::new();
        let mut iter = items.iter();
        while let (Some(k), Some(v)) = (iter.next(), iter.next()) {
            pairs.push(format!(
                "{}={}",
                value_to_plain_string(k),
                value_to_plain_string(v)
            ));
        }
        pairs.join(", ")
    } else {
        value_to_plain_string(val)
    }
}

fn value_to_plain_string(val: &Value) -> String {
    match val {
        Value::Nil => "(nil)".into(),
        Value::Int(n) => n.to_string(),
        Value::Double(f) => f.to_string(),
        Value::Boolean(b) => b.to_string(),
        Value::Okay => "OK".into(),
        Value::SimpleString(s) => s.clone(),
        Value::BulkString(b) => decode_redis_bytes(b, false).0,
        Value::VerbatimString { text, .. } => text.clone(),
        Value::BigNumber(bn) => format!("{bn:?}"),
        Value::Array(items) => {
            let inner: Vec<String> = items.iter().take(20).map(value_to_plain_string).collect();
            let suffix = if items.len() > 20 { ", …" } else { "" };
            format!("[{}{suffix}]", inner.join(", "))
        }
        Value::Set(items) => {
            let inner: Vec<String> = items.iter().take(20).map(value_to_plain_string).collect();
            let suffix = if items.len() > 20 { ", …" } else { "" };
            format!("{{{}{suffix}}}", inner.join(", "))
        }
        Value::Map(entries) => {
            let inner: Vec<String> = entries
                .iter()
                .take(20)
                .map(|(k, v)| format!("{}: {}", value_to_plain_string(k), value_to_plain_string(v)))
                .collect();
            let suffix = if entries.len() > 20 { ", …" } else { "" };
            format!("{{{}{suffix}}}", inner.join(", "))
        }
        Value::Attribute { data, .. } => value_to_plain_string(data),
        Value::Push { data, .. } => {
            let inner: Vec<String> = data.iter().take(20).map(value_to_plain_string).collect();
            format!("[{}]", inner.join(", "))
        }
        Value::ServerError(se) => se.to_string(),
        _ => String::new(),
    }
}

fn truncate_formatted_text(text: String) -> (String, bool, Option<TruncationReason>) {
    if text.len() <= MAX_PREVIEW_BYTES {
        return (text, false, None);
    }
    let mut end = MAX_PREVIEW_BYTES;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    (text[..end].to_owned(), true, Some(TruncationReason::Bytes))
}

fn format_redis_value(
    val: Value,
    command_count: usize,
    current_db: i64,
) -> Result<RedisCommandResult, CommandError> {
    match val {
        Value::Attribute { data, .. } => format_redis_value(*data, command_count, current_db),
        Value::ServerError(se) => Err(CommandError::redis_command(
            Some(se.code().to_owned()),
            se.details()
                .map(str::to_owned)
                .unwrap_or_else(|| se.to_string()),
        )),
        Value::Nil => Ok(RedisCommandResult {
            kind: RedisValueKind::Nil,
            formatted: "(nil)".into(),
            columns: Vec::new(),
            rows: Vec::new(),
            count: 0,
            truncated: false,
            truncation_reason: None,
            command_count,
            current_db,
        }),
        Value::Okay => Ok(RedisCommandResult {
            kind: RedisValueKind::Simple,
            formatted: "OK".into(),
            columns: Vec::new(),
            rows: Vec::new(),
            count: 1,
            truncated: false,
            truncation_reason: None,
            command_count,
            current_db,
        }),
        Value::SimpleString(s) => {
            let (formatted, truncated, truncation_reason) = truncate_formatted_text(s);
            Ok(RedisCommandResult {
                kind: RedisValueKind::Simple,
                formatted,
                columns: Vec::new(),
                rows: Vec::new(),
                count: 1,
                truncated,
                truncation_reason,
                command_count,
                current_db,
            })
        }
        Value::Int(n) => Ok(RedisCommandResult {
            kind: RedisValueKind::Integer,
            formatted: n.to_string(),
            columns: Vec::new(),
            rows: Vec::new(),
            count: 1,
            truncated: false,
            truncation_reason: None,
            command_count,
            current_db,
        }),
        Value::Double(f) => Ok(RedisCommandResult {
            kind: RedisValueKind::Double,
            formatted: f.to_string(),
            columns: Vec::new(),
            rows: Vec::new(),
            count: 1,
            truncated: false,
            truncation_reason: None,
            command_count,
            current_db,
        }),
        Value::Boolean(b) => Ok(RedisCommandResult {
            kind: RedisValueKind::Bool,
            formatted: b.to_string(),
            columns: Vec::new(),
            rows: Vec::new(),
            count: 1,
            truncated: false,
            truncation_reason: None,
            command_count,
            current_db,
        }),
        Value::BulkString(bytes) => {
            // Avoid copying multi-megabyte BulkString payloads twice before truncating to MAX_PREVIEW_BYTES.
            let (formatted, truncated, truncation_reason) = if bytes.len() > MAX_PREVIEW_BYTES {
                let prefix = &bytes[..MAX_PREVIEW_BYTES];
                match std::str::from_utf8(prefix) {
                    Ok(s) => (s.to_owned(), true, Some(TruncationReason::Bytes)),
                    Err(err) if err.error_len().is_none() => {
                        let valid = std::str::from_utf8(&prefix[..err.valid_up_to()]).unwrap_or("");
                        (valid.to_owned(), true, Some(TruncationReason::Bytes))
                    }
                    Err(_) => {
                        let (raw, _) = decode_redis_bytes(&bytes, false);
                        truncate_formatted_text(raw)
                    }
                }
            } else {
                let (raw, _) = decode_redis_bytes(&bytes, false);
                truncate_formatted_text(raw)
            };
            Ok(RedisCommandResult {
                kind: RedisValueKind::Bulk,
                formatted,
                columns: Vec::new(),
                rows: Vec::new(),
                count: 1,
                truncated,
                truncation_reason,
                command_count,
                current_db,
            })
        }
        Value::VerbatimString { text, .. } => {
            let (formatted, truncated, truncation_reason) = truncate_formatted_text(text);
            Ok(RedisCommandResult {
                kind: RedisValueKind::Bulk,
                formatted,
                columns: Vec::new(),
                rows: Vec::new(),
                count: 1,
                truncated,
                truncation_reason,
                command_count,
                current_db,
            })
        }
        Value::BigNumber(bn) => Ok(RedisCommandResult {
            kind: RedisValueKind::Integer,
            formatted: format!("{bn:?}"),
            columns: Vec::new(),
            rows: Vec::new(),
            count: 1,
            truncated: false,
            truncation_reason: None,
            command_count,
            current_db,
        }),
        Value::Array(items) => {
            let total = items.len() as u64;
            let mut rows = Vec::new();
            let mut remaining = MAX_PREVIEW_BYTES;
            let mut truncated = false;
            let mut truncation_reason = None;

            for (idx, item) in items.into_iter().enumerate() {
                let idx_s = idx.to_string();
                let cell = match item {
                    Value::Nil => None,
                    other => Some(value_to_plain_string(&other)),
                };
                let size = 16 + idx_s.len() + cell.as_deref().map_or(0, str::len);
                if !push_bounded_opt_row(
                    &mut rows,
                    &mut remaining,
                    &mut truncated,
                    &mut truncation_reason,
                    vec![Some(idx_s), cell],
                    size,
                ) {
                    break;
                }
            }
            Ok(RedisCommandResult {
                kind: RedisValueKind::Array,
                formatted: format!("{total} item(s)"),
                columns: vec!["index".into(), "value".into()],
                rows,
                count: total,
                truncated,
                truncation_reason,
                command_count,
                current_db,
            })
        }
        Value::Set(items) => {
            let total = items.len() as u64;
            let mut rows = Vec::new();
            let mut remaining = MAX_PREVIEW_BYTES;
            let mut truncated = false;
            let mut truncation_reason = None;

            for item in items {
                let cell = match item {
                    Value::Nil => None,
                    other => Some(value_to_plain_string(&other)),
                };
                let size = 8 + cell.as_deref().map_or(0, str::len);
                if !push_bounded_opt_row(
                    &mut rows,
                    &mut remaining,
                    &mut truncated,
                    &mut truncation_reason,
                    vec![cell],
                    size,
                ) {
                    break;
                }
            }
            Ok(RedisCommandResult {
                kind: RedisValueKind::Set,
                formatted: format!("{total} member(s)"),
                columns: vec!["member".into()],
                rows,
                count: total,
                truncated,
                truncation_reason,
                command_count,
                current_db,
            })
        }
        Value::Map(entries) => {
            let total = entries.len() as u64;
            let mut rows = Vec::new();
            let mut remaining = MAX_PREVIEW_BYTES;
            let mut truncated = false;
            let mut truncation_reason = None;

            for (k, v) in entries {
                let k_str = value_to_plain_string(&k);
                let v_cell = match v {
                    Value::Nil => None,
                    other => Some(value_to_plain_string(&other)),
                };
                let size = 16 + k_str.len() + v_cell.as_deref().map_or(0, str::len);
                if !push_bounded_opt_row(
                    &mut rows,
                    &mut remaining,
                    &mut truncated,
                    &mut truncation_reason,
                    vec![Some(k_str), v_cell],
                    size,
                ) {
                    break;
                }
            }
            Ok(RedisCommandResult {
                kind: RedisValueKind::Map,
                formatted: format!("{total} field(s)"),
                columns: vec!["field".into(), "value".into()],
                rows,
                count: total,
                truncated,
                truncation_reason,
                command_count,
                current_db,
            })
        }
        other => Ok(RedisCommandResult {
            kind: RedisValueKind::Simple,
            formatted: value_to_plain_string(&other),
            columns: Vec::new(),
            rows: Vec::new(),
            count: 1,
            truncated: false,
            truncation_reason: None,
            command_count,
            current_db,
        }),
    }
}

fn missing_redis_key_preview(key: &str) -> RedisKeyPreview {
    RedisKeyPreview {
        key: key.to_owned(),
        exists: false,
        key_type: "none".into(),
        ttl_seconds: None,
        total_length: 0,
        truncated: false,
        truncation_reason: None,
        string_value: None,
        is_binary: false,
        columns: Vec::new(),
        rows: Vec::new(),
    }
}

fn build_string_set_preview(key: &str, value: &str, ttl_raw: i64) -> RedisKeyPreview {
    if ttl_raw == -2 {
        return missing_redis_key_preview(key);
    }
    let total_length = value.len() as u64;
    let truncated = value.len() > MAX_STRING_PREVIEW_BYTES;
    let (preview_text, truncation_reason) = if truncated {
        let mut end = MAX_STRING_PREVIEW_BYTES;
        while end > 0 && !value.is_char_boundary(end) {
            end -= 1;
        }
        (value[..end].to_owned(), Some(TruncationReason::Bytes))
    } else {
        (value.to_owned(), None)
    };
    RedisKeyPreview {
        key: key.to_owned(),
        exists: true,
        key_type: "string".into(),
        ttl_seconds: if ttl_raw >= 0 { Some(ttl_raw) } else { None },
        total_length,
        truncated,
        truncation_reason,
        string_value: Some(preview_text),
        is_binary: false,
        columns: Vec::new(),
        rows: Vec::new(),
    }
}

fn parse_redis_client_info_db(info: &str) -> Option<i64> {
    for token in info.split_whitespace() {
        if let Some(raw_db) = token.strip_prefix("db=") {
            if let Ok(db) = raw_db.parse::<i64>() {
                if db >= 0 {
                    return Some(db);
                }
            }
        }
    }
    None
}

fn validate_redis_transaction_balance(commands: &[Vec<String>]) -> Result<(), CommandError> {
    let mut in_multi = false;
    let mut has_watch = false;
    for tokens in commands {
        let cmd = tokens[0].to_ascii_uppercase();
        match cmd.as_str() {
            "WATCH" => {
                if in_multi {
                    return Err(CommandError::validation(
                        "WATCH 명령은 MULTI 트랜잭션 블록 안에서 실행할 수 없습니다.",
                        false,
                    ));
                }
                has_watch = true;
            }
            "UNWATCH" if !in_multi => {
                has_watch = false;
            }
            "MULTI" => {
                if in_multi {
                    return Err(CommandError::validation(
                        "MULTI 트랜잭션은 중첩할 수 없습니다. 기존 MULTI를 EXEC 또는 DISCARD로 먼저 종료하세요.",
                        false,
                    ));
                }
                in_multi = true;
            }
            "EXEC" => {
                if !in_multi {
                    return Err(CommandError::validation(
                        "EXEC 명령은 같은 스크립트 내의 MULTI 이후에만 실행할 수 있습니다.",
                        false,
                    ));
                }
                in_multi = false;
                has_watch = false;
            }
            "DISCARD" => {
                if !in_multi {
                    return Err(CommandError::validation(
                        "DISCARD 명령은 같은 스크립트 내의 MULTI 이후에만 실행할 수 있습니다.",
                        false,
                    ));
                }
                in_multi = false;
                has_watch = false;
            }
            "RESET" if !in_multi && tokens.len() == 1 => {
                has_watch = false;
            }
            _ => {}
        }
    }
    if in_multi {
        return Err(CommandError::validation(
            "MULTI 트랜잭션이 스크립트 끝에서 닫히지 않았습니다. 같은 스크립트 내에서 EXEC 또는 DISCARD로 종료하세요.",
            false,
        ));
    }
    if has_watch {
        return Err(CommandError::validation(
            "WATCH 상태는 스크립트 끝에서 유지할 수 없습니다. 같은 스크립트 내에서 MULTI/EXEC, DISCARD 또는 UNWATCH로 종료하세요.",
            false,
        ));
    }
    Ok(())
}

fn is_redis_script_comment_or_blank(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with("//")
}

/// Parses a Redis console script into tokenized commands, ignoring blank lines and `#` / `//`
/// comment lines using the same classification as history sanitization and DB-change detection.
pub fn parse_redis_commands(script: &str) -> Result<Vec<Vec<String>>, CommandError> {
    let mut commands = Vec::new();
    for raw_line in script.lines() {
        if is_redis_script_comment_or_blank(raw_line) {
            continue;
        }
        let tokens = parse_redis_command_line(raw_line.trim())?;
        if !tokens.is_empty() {
            commands.push(tokens);
        }
    }
    Ok(commands)
}

pub fn parse_redis_command_line(line: &str) -> Result<Vec<String>, CommandError> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_token = false;
    let mut quote: Option<char> = None;
    let mut chars = line.chars().peekable();

    while let Some(ch) = chars.next() {
        match quote {
            Some(q) => {
                if ch == q {
                    quote = None;
                } else if q == '"' && ch == '\\' {
                    if let Some(escaped) = chars.next() {
                        match escaped {
                            'n' => current.push('\n'),
                            'r' => current.push('\r'),
                            't' => current.push('\t'),
                            '"' => current.push('"'),
                            '\\' => current.push('\\'),
                            other => {
                                current.push('\\');
                                current.push(other);
                            }
                        }
                    } else {
                        return Err(CommandError::validation(
                            "Redis 명령의 이스케이프 시퀀스가 올바르게 닫히지 않았습니다.",
                            false,
                        ));
                    }
                } else {
                    current.push(ch);
                }
            }
            None => {
                if ch == '"' || ch == '\'' {
                    quote = Some(ch);
                    in_token = true;
                } else if ch.is_whitespace() {
                    if in_token {
                        tokens.push(std::mem::take(&mut current));
                        in_token = false;
                    }
                } else if ch == '\\' {
                    in_token = true;
                    if let Some(escaped) = chars.next() {
                        current.push(escaped);
                    }
                } else {
                    in_token = true;
                    current.push(ch);
                }
            }
        }
    }

    if quote.is_some() {
        return Err(CommandError::validation(
            "Redis 명령의 따옴표가 닫히지 않았습니다.",
            false,
        ));
    }

    if in_token {
        tokens.push(current);
    }

    Ok(tokens)
}

fn format_redis_token(token: &str) -> String {
    if token.is_empty() {
        return "\"\"".to_owned();
    }
    let needs_quote = token
        .chars()
        .any(|ch| ch.is_whitespace() || matches!(ch, '"' | '\'' | '\\') || ch.is_control());
    if !needs_quote {
        return token.to_owned();
    }
    let mut out = String::with_capacity(token.len() + 2);
    out.push('"');
    for ch in token.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

fn format_redis_command_tokens(tokens: &[String]) -> String {
    tokens
        .iter()
        .map(|t| format_redis_token(t))
        .collect::<Vec<_>>()
        .join(" ")
}

const REDACTED_INVALID_SYNTAX: &str = "<redacted: invalid command syntax>";

/// Sanitizes credentials in single-line and multi-line Redis console scripts using the exact
/// execution tokenizer (`parse_redis_command_line`).
///
/// - Comment (`#`, `//`) and blank lines pass through unchanged.
/// - `AUTH ...` replaces every argument after `AUTH` with `***`.
/// - `HELLO ... AUTH <user> <pass> ...` replaces the credentials following `AUTH` with `***`.
/// - Unparseable lines (e.g. unclosed quotes) fail closed as `<redacted: invalid command syntax>`.
pub fn sanitize_redis_script_for_history(script: &str) -> String {
    if script.is_empty() {
        return String::new();
    }

    let mut sanitized_lines = Vec::new();
    for raw_line in script.lines() {
        if is_redis_script_comment_or_blank(raw_line) {
            sanitized_lines.push(raw_line.to_owned());
            continue;
        }

        let mut tokens = match parse_redis_command_line(raw_line.trim()) {
            Ok(tokens) => tokens,
            Err(_) => {
                sanitized_lines.push(REDACTED_INVALID_SYNTAX.to_owned());
                continue;
            }
        };

        if tokens.is_empty() {
            sanitized_lines.push(raw_line.to_owned());
            continue;
        }

        if tokens[0].eq_ignore_ascii_case("AUTH") {
            if tokens.len() > 1 {
                for arg in &mut tokens[1..] {
                    *arg = "***".to_owned();
                }
                sanitized_lines.push(format_redis_command_tokens(&tokens));
            } else {
                sanitized_lines.push(raw_line.to_owned());
            }
        } else if tokens[0].eq_ignore_ascii_case("HELLO") {
            let mut redacted = false;
            let mut idx = 1;
            while idx < tokens.len() {
                if tokens[idx].eq_ignore_ascii_case("AUTH") {
                    if idx + 1 < tokens.len() {
                        tokens[idx + 1] = "***".to_owned();
                        redacted = true;
                    }
                    if idx + 2 < tokens.len() {
                        tokens[idx + 2] = "***".to_owned();
                        redacted = true;
                    }
                    idx += 3;
                } else if tokens[idx].eq_ignore_ascii_case("SETNAME") {
                    idx += 2;
                } else {
                    idx += 1;
                }
            }
            if redacted {
                sanitized_lines.push(format_redis_command_tokens(&tokens));
            } else {
                sanitized_lines.push(raw_line.to_owned());
            }
        } else {
            sanitized_lines.push(raw_line.to_owned());
        }
    }

    sanitized_lines.join("\n")
}

/// Detects the final target Redis DB index if `script` changes the active DB via `SELECT <db>`
/// or `RESET`, respecting `MULTI`/`EXEC`/`DISCARD` blocks and using `parse_redis_command_line`.
pub fn detect_redis_db_change_in_script(script: &str) -> Option<i64> {
    let mut commands = Vec::new();
    for raw_line in script.lines() {
        if is_redis_script_comment_or_blank(raw_line) {
            continue;
        }
        let tokens = parse_redis_command_line(raw_line.trim()).ok()?;
        if !tokens.is_empty() {
            commands.push(tokens);
        }
    }

    if validate_redis_transaction_balance(&commands).is_err() {
        return None;
    }

    let mut detected_db: Option<i64> = None;
    let mut in_multi = false;
    let mut queued_db: Option<i64> = None;

    for tokens in commands {
        let cmd = tokens[0].to_ascii_uppercase();
        match cmd.as_str() {
            "MULTI" => {
                in_multi = true;
                queued_db = None;
            }
            "DISCARD" => {
                in_multi = false;
                queued_db = None;
            }
            "EXEC" => {
                if let Some(db) = queued_db.take() {
                    detected_db = Some(db);
                }
                in_multi = false;
            }
            "SELECT" if tokens.len() == 2 => {
                if let Ok(db) = tokens[1].parse::<i64>() {
                    if db >= 0 {
                        if in_multi {
                            queued_db = Some(db);
                        } else {
                            detected_db = Some(db);
                        }
                    }
                }
            }
            "RESET" if tokens.len() == 1 => {
                if in_multi {
                    queued_db = Some(0);
                } else {
                    detected_db = Some(0);
                }
            }
            _ => {}
        }
    }

    detected_db
}

/// Returns `true` if `script` contains any `SELECT` or `RESET` command that may change
/// the active Redis database index, parsed with `parse_redis_command_line`.
pub fn script_may_change_redis_db(script: &str) -> bool {
    for raw_line in script.lines() {
        if is_redis_script_comment_or_blank(raw_line) {
            continue;
        }
        if let Ok(tokens) = parse_redis_command_line(raw_line.trim()) {
            if let Some(cmd) = tokens.first() {
                if cmd.eq_ignore_ascii_case("SELECT") || cmd.eq_ignore_ascii_case("RESET") {
                    return true;
                }
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::test_env::EnvVarGuard;

    #[test]
    fn redis_uri_and_params_parsing_hide_secrets() {
        let plain = parse_redis_uri("redis://:s3cr3t%21@127.0.0.1:56379/2", None).unwrap();
        assert_eq!(plain.host, "127.0.0.1");
        assert_eq!(plain.port, 56379);
        assert_eq!(plain.db, 2);

        let no_db = parse_redis_uri("redis://:s3cr3t%21@127.0.0.1:56379", None).unwrap();
        assert_eq!(no_db.db, 0);
        let slash_only = parse_redis_uri("redis://:s3cr3t%21@127.0.0.1:56379/", None).unwrap();
        assert_eq!(slash_only.db, 0);

        assert_eq!(build_redis_database_list(Some(16), 0), (0..16).collect::<Vec<_>>());
        assert_eq!(build_redis_database_list(None, 0), (0..16).collect::<Vec<_>>());
        assert_eq!(
            build_redis_database_list(Some(128), 0).len(),
            MAX_REDIS_DATABASES as usize
        );
        assert!(build_redis_database_list(Some(16), 20).contains(&20));
        assert_eq!(plain.username, None);
        assert_eq!(plain.password.as_deref(), Some("s3cr3t!"));
        assert!(!plain.tls);
        assert!(!plain.tls_verified);

        let tls_verified =
            parse_redis_uri("rediss://acl_user:p%40ss@redis.example.com:6380/0", None).unwrap();
        assert!(tls_verified.tls);
        assert!(tls_verified.tls_verified);
        assert_eq!(tls_verified.username.as_deref(), Some("acl_user"));
        assert_eq!(tls_verified.password.as_deref(), Some("p@ss"));

        let tls_insecure_frag =
            parse_redis_uri("rediss://:pw@localhost:56380/0#insecure", None).unwrap();
        assert!(tls_insecure_frag.tls);
        assert!(!tls_insecure_frag.tls_verified);

        // Explicit tls_verify overrides #insecure
        let tls_forced =
            parse_redis_uri("rediss://:pw@localhost:56380/0#insecure", Some(true)).unwrap();
        assert!(tls_forced.tls_verified);

        // Validation errors never expose password or raw URI
        let bad_cases = [
            "http://user:TopSecretRedis!@localhost:6379/0",
            "redis://user:TopSecretRedis!@localhost:6379/notanumber",
            "redis://user:TopSecretRedis!@localhost:6379/0?unknown=1",
            "not-a-uri-TopSecretRedis!",
        ];
        for raw in bad_cases {
            let err = parse_redis_uri(raw, None).err().unwrap();
            assert_eq!(err.kind, ErrorKind::Validation);
            assert!(err.disconnected);
            assert!(!err.message.contains("TopSecretRedis!"));
            assert!(!err.message.contains(raw));
        }
    }

    #[test]
    fn redis_command_tokenizer_handles_quotes_escapes_korean_and_multiline() {
        let cmds = parse_redis_commands(
            r#"
            # comment line
            SET "my key" "안녕하세요 \"Redis\""
            HSET user:1 'field name' '한글 값'
            GET "my key"
            "#,
        )
        .unwrap();
        assert_eq!(cmds.len(), 3);
        assert_eq!(cmds[0], vec!["SET", "my key", "안녕하세요 \"Redis\""]);
        assert_eq!(cmds[1], vec!["HSET", "user:1", "field name", "한글 값"]);
        assert_eq!(cmds[2], vec!["GET", "my key"]);

        let err = parse_redis_commands("SET \"unterminated").unwrap_err();
        assert_eq!(err.kind, ErrorKind::Validation);
        assert!(!err.disconnected);
    }

    #[test]
    fn sanitize_redis_script_for_history_uses_canonical_tokenizer_and_fails_closed() {
        assert_eq!(sanitize_redis_script_for_history(""), "");
        assert_eq!(
            sanitize_redis_script_for_history("AUTH s3cr3t"),
            "AUTH ***"
        );
        assert_eq!(
            sanitize_redis_script_for_history("auth default s3cr3t"),
            "auth *** ***"
        );
        // Concatenated quotes split the verb across quote boundaries
        assert_eq!(
            sanitize_redis_script_for_history(r#"AU"TH" default secret"#),
            "AUTH *** ***"
        );
        assert_eq!(
            sanitize_redis_script_for_history("'AU''TH' secret"),
            "AUTH ***"
        );
        assert_eq!(
            sanitize_redis_script_for_history(r#"AUTH "admin user" "my \"quoted\" pass""#),
            "AUTH *** ***"
        );
        // Backslash-escaped spaces stay inside a single token (zero trailing fragment leak)
        assert_eq!(
            sanitize_redis_script_for_history(r#"HELLO 3 AUTH default pass\ word"#),
            "HELLO 3 AUTH *** ***"
        );
        assert_eq!(
            sanitize_redis_script_for_history(
                r#"HELLO 3 AUTH default pass\ word SETNAME "my client""#
            ),
            r#"HELLO 3 AUTH *** *** SETNAME "my client""#
        );
        assert_eq!(
            sanitize_redis_script_for_history(
                r#"hello 3 SETNAME AUTH auth "alice" "p@ss word""#
            ),
            "hello 3 SETNAME AUTH auth *** ***"
        );
        assert_eq!(
            sanitize_redis_script_for_history("HELLO 3 AUTH onlyuser"),
            "HELLO 3 AUTH ***"
        );
        assert_eq!(sanitize_redis_script_for_history("HELLO 3"), "HELLO 3");
        assert_eq!(sanitize_redis_script_for_history("GET auth"), "GET auth");

        // Unicode whitespace (NBSP and ideographic space) matches execution tokenizer
        assert_eq!(
            sanitize_redis_script_for_history("AUTH\u{00A0}default\u{3000}topsecret"),
            "AUTH *** ***"
        );
        assert_eq!(
            sanitize_redis_script_for_history("HELLO\u{00A0}3\u{3000}AUTH\u{00A0}admin\u{3000}p@ss"),
            "HELLO 3 AUTH *** ***"
        );

        // Unclosed quotes / invalid escape syntax fail closed (never leak raw text)
        for invalid in [
            "AUTH \"unclosed topsecret",
            "AUTH 'unclosed topsecret",
            "AUTH \"secret\\",
            "AU\"TH default topsecret",
            "GET \"unclosed",
        ] {
            let redacted = sanitize_redis_script_for_history(invalid);
            assert_eq!(redacted, "<redacted: invalid command syntax>");
            assert!(!redacted.contains("topsecret"));
            assert!(!redacted.contains("secret"));
        }

        // Multi-line script preserves comments, blank lines, and non-auth commands verbatim
        let multi = [
            "# comment line",
            "// slash comment",
            "",
            r#"AU"TH" default supersecret"#,
            "SELECT 2",
            r#"HELLO 3 AUTH admin pass\ word SETNAME cli"#,
            "AUTH \"unclosed leaked_pw",
            "GET foo",
        ]
        .join("\n");
        let sanitized = sanitize_redis_script_for_history(&multi);
        assert!(!sanitized.contains("supersecret"));
        assert!(!sanitized.contains("pass"));
        assert!(!sanitized.contains("word"));
        assert!(!sanitized.contains("leaked_pw"));
        assert_eq!(
            sanitized,
            [
                "# comment line",
                "// slash comment",
                "",
                "AUTH *** ***",
                "SELECT 2",
                "HELLO 3 AUTH *** *** SETNAME cli",
                "<redacted: invalid command syntax>",
                "GET foo",
            ]
            .join("\n")
        );
    }

    #[test]
    fn detect_redis_db_change_and_script_may_change_handle_select_reset_quotes_and_multi() {
        assert_eq!(detect_redis_db_change_in_script("PING"), None);
        assert!(!script_may_change_redis_db("PING"));
        assert!(!script_may_change_redis_db("GET select\nSET reset 1"));
        assert!(!script_may_change_redis_db("# SELECT 3\n// RESET\nPING"));

        assert_eq!(detect_redis_db_change_in_script("SELECT 3"), Some(3));
        assert_eq!(detect_redis_db_change_in_script("select \"12\""), Some(12));
        assert_eq!(detect_redis_db_change_in_script(r#"SE"LE"CT 5"#), Some(5));
        assert_eq!(detect_redis_db_change_in_script("'SE''LE'CT 6"), Some(6));
        assert_eq!(
            detect_redis_db_change_in_script("SELECT\u{00A0}4\nSELECT\u{3000}8"),
            Some(8)
        );
        assert!(script_may_change_redis_db(r#"SE"LE"CT 5"#));
        assert!(script_may_change_redis_db("SELECT\u{3000}8"));

        assert_eq!(detect_redis_db_change_in_script("SELECT -1"), None);
        assert!(script_may_change_redis_db("SELECT -1"));

        assert_eq!(detect_redis_db_change_in_script("RESET"), Some(0));
        assert_eq!(detect_redis_db_change_in_script(r#"RE"SE"T"#), Some(0));
        assert!(script_may_change_redis_db(r#"RE"SE"T"#));
        assert_eq!(detect_redis_db_change_in_script("SELECT 3\nRESET"), Some(0));
        assert_eq!(detect_redis_db_change_in_script("RESET\nSELECT 4"), Some(4));

        assert_eq!(
            detect_redis_db_change_in_script("MULTI\nSELECT 2\nEXEC"),
            Some(2)
        );
        assert_eq!(
            detect_redis_db_change_in_script("MULTI\nSELECT 2\nDISCARD"),
            None
        );
        assert_eq!(
            detect_redis_db_change_in_script("SELECT 1\nMULTI\nSELECT 2\nDISCARD"),
            Some(1)
        );
        assert_eq!(
            detect_redis_db_change_in_script("MULTI\nSELECT 2"),
            None
        );
        assert_eq!(
            detect_redis_db_change_in_script("SELECT 1\nSET \"unclosed"),
            None
        );
    }

    #[test]
    fn redis_script_comment_handling_is_consistent_across_parser_sanitizer_and_detectors() {
        // Both `#` and `//` lines (including indented lines and lines containing quotes or
        // command keywords) are classified identically as comments across all four entry points.
        for prefix in ["#", "//", "   #", "\t//", "\u{3000}//"] {
            let commented_select = format!("{prefix} SELECT 3\n{prefix} RESET\nPING");
            assert_eq!(
                parse_redis_commands(&commented_select).unwrap(),
                vec![vec!["PING"]],
                "prefix: {prefix:?}"
            );
            assert_eq!(
                sanitize_redis_script_for_history(&commented_select),
                commented_select,
                "prefix: {prefix:?}"
            );
            assert_eq!(
                detect_redis_db_change_in_script(&commented_select),
                None,
                "prefix: {prefix:?}"
            );
            assert!(
                !script_may_change_redis_db(&commented_select),
                "prefix: {prefix:?}"
            );

            // Unclosed quotes inside comment lines do not trigger syntax errors or redaction.
            let commented_unclosed = format!("{prefix} \"unclosed note\nSELECT 2");
            assert_eq!(
                parse_redis_commands(&commented_unclosed).unwrap(),
                vec![vec!["SELECT", "2"]],
                "prefix: {prefix:?}"
            );
            assert_eq!(
                sanitize_redis_script_for_history(&commented_unclosed),
                commented_unclosed,
                "prefix: {prefix:?}"
            );
            assert_eq!(
                detect_redis_db_change_in_script(&commented_unclosed),
                Some(2),
                "prefix: {prefix:?}"
            );
            assert!(
                script_may_change_redis_db(&commented_unclosed),
                "prefix: {prefix:?}"
            );

            // Comment-only scripts yield zero commands and no DB changes.
            let comment_only = format!("{prefix} AUTH s3cr3t\n   \n");
            assert!(
                parse_redis_commands(&comment_only).unwrap().is_empty(),
                "prefix: {prefix:?}"
            );
            assert_eq!(
                detect_redis_db_change_in_script(&comment_only),
                None,
                "prefix: {prefix:?}"
            );
            assert!(
                !script_may_change_redis_db(&comment_only),
                "prefix: {prefix:?}"
            );
        }

        // Single `/` is NOT a comment line in any of the four functions.
        assert_eq!(
            parse_redis_commands("/ foo").unwrap(),
            vec![vec!["/", "foo"]]
        );
        assert!(parse_redis_commands("/ \"unclosed").is_err());
        assert_eq!(
            sanitize_redis_script_for_history("/ \"unclosed"),
            "<redacted: invalid command syntax>"
        );
        assert_eq!(
            detect_redis_db_change_in_script("/ \"unclosed\nSELECT 2"),
            None
        );
        assert!(!script_may_change_redis_db("/ SELECT 2"));
    }

    #[test]
    fn redis_transaction_balance_validation_and_client_info_db_parser() {
        for valid in [
            "PING",
            "UNWATCH",
            "MULTI\nSELECT 1\nEXEC",
            "MULTI\nSELECT 1\nDISCARD",
            "MULTI\nSELECT 1\nEXEC\nMULTI\nSELECT 2\nDISCARD",
            "WATCH k\nMULTI\nSET k 1\nEXEC",
            "WATCH k\nGET k\nUNWATCH",
            "WATCH k\nMULTI\nSET k 1\nDISCARD",
            "WATCH k\nRESET",
            "WATCH k\nMULTI\nUNWATCH\nEXEC",
        ] {
            let cmds = parse_redis_commands(valid).unwrap();
            assert!(
                validate_redis_transaction_balance(&cmds).is_ok(),
                "expected valid balance for:\n{valid}"
            );
        }

        for invalid in [
            "MULTI",
            "MULTI\nSELECT 1",
            "EXEC",
            "DISCARD",
            "PING\nEXEC",
            "MULTI\nMULTI\nEXEC",
            "MULTI\nSELECT 1\nEXEC\nEXEC",
            "MULTI\nSELECT 1\nEXEC\nMULTI\nSET a b",
            "WATCH k",
            "WATCH k\nGET k",
            "MULTI\nWATCH k\nEXEC",
            "MULTI\nWATCH k\nDISCARD",
            "WATCH k\nUNWATCH\nWATCH k2",
            "WATCH k\nRESET extra",
            "MULTI\nSET k 1\nEXEC\nWATCH k2",
        ] {
            let cmds = parse_redis_commands(invalid).unwrap();
            let err = validate_redis_transaction_balance(&cmds).unwrap_err();
            assert_eq!(err.kind, ErrorKind::Validation, "case:\n{invalid}");
            assert!(!err.disconnected, "case:\n{invalid}");
        }

        assert_eq!(
            parse_redis_client_info_db(
                "id=12 addr=127.0.0.1:54321 fd=9 name= db=0 sub=0 multi=-1 cmd=client|info"
            ),
            Some(0)
        );
        assert_eq!(
            parse_redis_client_info_db("id=12 flags=N db=12 cmd=client|info\r\n"),
            Some(12)
        );
        assert_eq!(parse_redis_client_info_db("id=12 flags=N cmd=client|info"), None);
        assert_eq!(parse_redis_client_info_db("id=12 db=-1"), None);
        assert_eq!(parse_redis_client_info_db("id=12 db=notanint"), None);
    }

    #[test]
    fn mock_redis_transaction_boundary_reset_and_client_info_resync() {
        use std::io::{BufRead, BufReader, Read, Write};
        use std::net::TcpListener;
        use std::sync::atomic::AtomicUsize;

        fn read_resp_command(reader: &mut BufReader<std::net::TcpStream>) -> Option<Vec<String>> {
            let mut header = String::new();
            let n = reader.read_line(&mut header).ok()?;
            if n == 0 {
                return None;
            }
            let count: usize = header.trim().strip_prefix('*')?.parse().ok()?;
            let mut args = Vec::with_capacity(count);
            for _ in 0..count {
                let mut len_line = String::new();
                reader.read_line(&mut len_line).ok()?;
                let len: usize = len_line.trim().strip_prefix('$')?.parse().ok()?;
                let mut buf = vec![0u8; len + 2];
                reader.read_exact(&mut buf).ok()?;
                args.push(String::from_utf8_lossy(&buf[..len]).into_owned());
            }
            Some(args)
        }

        #[derive(Clone, Copy)]
        enum MockScenario {
            ResyncSuccess,
            ResyncFailure,
        }

        fn spawn_mock_redis(
            scenario: MockScenario,
        ) -> (u16, Arc<AtomicUsize>, std::thread::JoinHandle<()>) {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let exec_cmd_count = Arc::new(AtomicUsize::new(0));
            let counter = Arc::clone(&exec_cmd_count);

            let handle = std::thread::spawn(move || {
                let Ok((stream, _)) = listener.accept() else {
                    return;
                };
                let mut writer = stream.try_clone().unwrap();
                let mut reader = BufReader::new(stream);
                let mut current_db: i64 = 0;
                let mut in_multi = false;
                let mut queued: Vec<Vec<String>> = Vec::new();

                while let Some(args) = read_resp_command(&mut reader) {
                    let cmd = args[0].to_ascii_uppercase();
                    match cmd.as_str() {
                        "INFO" => {
                            let body = "redis_version:7.4.0\r\n";
                            let _ = write!(writer, "${}\r\n{}\r\n", body.len(), body);
                        }
                        "CONFIG" => {
                            let _ = writer.write_all(b"*2\r\n$9\r\ndatabases\r\n$2\r\n16\r\n");
                        }
                        "SCAN" => {
                            let _ = writer.write_all(b"*2\r\n$1\r\n0\r\n*0\r\n");
                        }
                        "DBSIZE" => {
                            let _ = writer.write_all(b":0\r\n");
                        }
                        "CLIENT" => {
                            if args.get(1).is_some_and(|a| a.eq_ignore_ascii_case("INFO")) {
                                match scenario {
                                    MockScenario::ResyncSuccess => {
                                        let body = format!("id=1 db={current_db} flags=N\n");
                                        let _ = write!(writer, "${}\r\n{}\r\n", body.len(), body);
                                    }
                                    MockScenario::ResyncFailure => {
                                        let _ = writer.write_all(
                                            b"-NOPERM client info restricted\r\n",
                                        );
                                    }
                                }
                            } else {
                                let _ = writer.write_all(b"+OK\r\n");
                            }
                        }
                        "PING" => {
                            counter.fetch_add(1, Ordering::SeqCst);
                            if in_multi {
                                let _ = writer.write_all(b"+QUEUED\r\n");
                                queued.push(args);
                            } else {
                                let _ = writer.write_all(b"+PONG\r\n");
                            }
                        }
                        "SELECT" => {
                            counter.fetch_add(1, Ordering::SeqCst);
                            if in_multi {
                                let _ = writer.write_all(b"+QUEUED\r\n");
                                queued.push(args);
                            } else if let Some(db) = args.get(1).and_then(|s| s.parse::<i64>().ok())
                            {
                                current_db = db;
                                let _ = writer.write_all(b"+OK\r\n");
                            } else {
                                let _ = writer.write_all(b"-ERR invalid DB index\r\n");
                            }
                        }
                        "RESET" => {
                            counter.fetch_add(1, Ordering::SeqCst);
                            in_multi = false;
                            queued.clear();
                            current_db = 0;
                            let _ = writer.write_all(b"+RESET\r\n");
                        }
                        "MULTI" => {
                            counter.fetch_add(1, Ordering::SeqCst);
                            in_multi = true;
                            queued.clear();
                            let _ = writer.write_all(b"+OK\r\n");
                        }
                        "DISCARD" => {
                            counter.fetch_add(1, Ordering::SeqCst);
                            in_multi = false;
                            queued.clear();
                            let _ = writer.write_all(b"+OK\r\n");
                        }
                        "BADCMD" => {
                            counter.fetch_add(1, Ordering::SeqCst);
                            let _ = writer.write_all(b"-ERR unknown command 'BADCMD'\r\n");
                        }
                        "WEIRD_EXEC_MARKER" => {
                            counter.fetch_add(1, Ordering::SeqCst);
                            if in_multi {
                                let _ = writer.write_all(b"+QUEUED\r\n");
                                queued.push(args);
                            } else {
                                let _ = writer.write_all(b"+OK\r\n");
                            }
                        }
                        "ERR_EXEC_MARKER" => {
                            counter.fetch_add(1, Ordering::SeqCst);
                            if in_multi {
                                let _ = writer.write_all(b"+QUEUED\r\n");
                                queued.push(args);
                            } else {
                                let _ = writer.write_all(b"+OK\r\n");
                            }
                        }
                        "EXEC" => {
                            counter.fetch_add(1, Ordering::SeqCst);
                            let mut return_non_array = false;
                            let mut return_server_err = false;
                            for q in &queued {
                                if q[0].eq_ignore_ascii_case("SELECT") {
                                    if let Some(db) = q.get(1).and_then(|s| s.parse::<i64>().ok()) {
                                        current_db = db;
                                    }
                                } else if q[0].eq_ignore_ascii_case("WEIRD_EXEC_MARKER") {
                                    return_non_array = true;
                                } else if q[0].eq_ignore_ascii_case("ERR_EXEC_MARKER") {
                                    return_server_err = true;
                                }
                            }
                            in_multi = false;
                            queued.clear();
                            if return_non_array {
                                let _ = writer.write_all(b"+UNEXPECTED_NON_ARRAY\r\n");
                            } else if return_server_err {
                                let _ = writer.write_all(b"-ERR partial exec error\r\n");
                            } else {
                                let _ = writer.write_all(b"*1\r\n+OK\r\n");
                            }
                        }
                        _ => {
                            let _ = writer.write_all(b"+OK\r\n");
                        }
                    }
                    let _ = writer.flush();
                }
            });

            (port, exec_cmd_count, handle)
        }

        // Scenario 1: Unclosed MULTI rejection (zero wire cmds), RESET, queue-error DISCARD cleanup,
        // non-Array EXEC reply resync via CLIENT INFO, and server-error EXEC resync via CLIENT INFO.
        let (port1, wire_cmds1, server1) = spawn_mock_redis(MockScenario::ResyncSuccess);
        crate::block_on(async {
            let (mut session, _) = open(&RedisConnectInput::Params {
                host: "127.0.0.1".into(),
                port: Some(port1),
                db: Some(0),
                username: None,
                password: None,
                tls: Some(false),
                tls_verify: None,
                ssl_certs: None,
                ssh_tunnel: None,
            })
            .await
            .unwrap();
            assert_eq!(wire_cmds1.load(Ordering::SeqCst), 0);

            // Unclosed MULTI is rejected strictly before sending anything on the wire
            let unclosed = session.execute("MULTI\nSELECT 1").await.unwrap_err();
            assert_eq!(unclosed.kind, ErrorKind::Validation);
            assert!(!unclosed.disconnected);
            assert_eq!(wire_cmds1.load(Ordering::SeqCst), 0);
            assert_eq!(session.info().db, 0);

            // SELECT 1 then RESET resets session DB back to 0
            let sel = session.execute("SELECT 1").await.unwrap();
            assert_eq!(sel.current_db, 1);
            assert_eq!(session.info().db, 1);

            let reset = session.execute("RESET").await.unwrap();
            assert_eq!(reset.current_db, 0);
            assert_eq!(session.info().db, 0);

            // Queue-time error inside MULTI automatically runs DISCARD so session stays healthy
            let q_err = session
                .execute("MULTI\nSELECT 5\nBADCMD\nEXEC")
                .await
                .unwrap_err();
            assert_eq!(q_err.kind, ErrorKind::RedisCommand);
            assert!(!q_err.disconnected);
            assert_eq!(session.info().db, 0);
            let ping = session.execute("PING").await.unwrap();
            assert_eq!(ping.formatted, "PONG");
            assert_eq!(ping.current_db, 0);

            // Non-Array, non-Nil EXEC reply after queued SELECT triggers CLIENT INFO resync
            let weird = session
                .execute("MULTI\nSELECT 2\nWEIRD_EXEC_MARKER\nEXEC")
                .await
                .unwrap();
            assert_eq!(weird.current_db, 2);
            assert_eq!(session.info().db, 2);
            assert!(!session.is_closed());

            // Server error on EXEC after queued SELECT triggers CLIENT INFO resync without dropping
            let err_exec = session
                .execute("MULTI\nSELECT 3\nERR_EXEC_MARKER\nEXEC")
                .await
                .unwrap_err();
            assert_eq!(err_exec.kind, ErrorKind::RedisCommand);
            assert!(!err_exec.disconnected);
            assert_eq!(session.info().db, 3);
            assert!(!session.is_closed());

            drop(session);
        });
        let _ = server1.join();

        // Scenario 2: Uncertain EXEC reply where CLIENT INFO resync fails closes the session
        let (port2, _, server2) = spawn_mock_redis(MockScenario::ResyncFailure);
        crate::block_on(async {
            let (mut session, _) = open(&RedisConnectInput::Params {
                host: "127.0.0.1".into(),
                port: Some(port2),
                db: Some(0),
                username: None,
                password: None,
                tls: Some(false),
                tls_verify: None,
                ssl_certs: None,
                ssh_tunnel: None,
            })
            .await
            .unwrap();

            let resync_fail = session
                .execute("MULTI\nSELECT 4\nERR_EXEC_MARKER\nEXEC")
                .await
                .unwrap_err();
            assert!(
                resync_fail.disconnected,
                "failed CLIENT INFO resync after uncertain EXEC must disconnect session"
            );
            assert!(session.is_closed());

            drop(session);
        });
        let _ = server2.join();
    }

    #[test]
    fn mock_redis_mutate_key_with_outcome_distinguishes_write_success_from_reload_failure() {
        use std::io::{BufRead, BufReader, Read, Write};
        use std::net::TcpListener;

        fn read_resp_command(reader: &mut BufReader<std::net::TcpStream>) -> Option<Vec<String>> {
            let mut header = String::new();
            let n = reader.read_line(&mut header).ok()?;
            if n == 0 {
                return None;
            }
            let count: usize = header.trim().strip_prefix('*')?.parse().ok()?;
            let mut args = Vec::with_capacity(count);
            for _ in 0..count {
                let mut len_line = String::new();
                reader.read_line(&mut len_line).ok()?;
                let len: usize = len_line.trim().strip_prefix('$')?.parse().ok()?;
                let mut buf = vec![0u8; len + 2];
                reader.read_exact(&mut buf).ok()?;
                args.push(String::from_utf8_lossy(&buf[..len]).into_owned());
            }
            Some(args)
        }

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let Ok((stream, _)) = listener.accept() else {
                return;
            };
            let mut writer = stream.try_clone().unwrap();
            let mut reader = BufReader::new(stream);

            while let Some(args) = read_resp_command(&mut reader) {
                let cmd = args[0].to_ascii_uppercase();
                let key = args.get(1).map(String::as_str).unwrap_or("");
                match cmd.as_str() {
                    "INFO" => {
                        let body = "redis_version:7.4.0\r\n";
                        let _ = write!(writer, "${}\r\n{}\r\n", body.len(), body);
                    }
                    "CONFIG" => {
                        let _ = writer.write_all(b"*2\r\n$9\r\ndatabases\r\n$2\r\n16\r\n");
                    }
                    "SCAN" => {
                        let _ = writer.write_all(b"*2\r\n$1\r\n0\r\n*0\r\n");
                    }
                    "DBSIZE" => {
                        let _ = writer.write_all(b":0\r\n");
                    }
                    "LPUSH" => {
                        if key == "write_fail_key" {
                            let _ = writer.write_all(
                                b"-WRONGTYPE Operation against a key holding the wrong kind of value\r\n",
                            );
                        } else {
                            let _ = writer.write_all(b":2\r\n");
                        }
                    }
                    "TYPE" => {
                        if key == "noperm_type_list" {
                            let _ = writer.write_all(
                                b"-NOPERM User has no permissions to run the 'type' command\r\n",
                            );
                        } else if key == "noperm_lrange_list" || key == "ok_list" {
                            let _ = writer.write_all(b"+list\r\n");
                        } else if key == "noperm_ttl_str" {
                            let _ = writer.write_all(b"+string\r\n");
                        } else {
                            let _ = writer.write_all(b"+none\r\n");
                        }
                    }
                    "TTL" => {
                        if key == "noperm_ttl_str" {
                            let _ = writer.write_all(
                                b"-NOPERM User has no permissions to run the 'ttl' command\r\n",
                            );
                        } else {
                            let _ = writer.write_all(b":-1\r\n");
                        }
                    }
                    "SET" => {
                        let _ = writer.write_all(b"+OK\r\n");
                    }
                    "LLEN" => {
                        let _ = writer.write_all(b":2\r\n");
                    }
                    "LRANGE" => {
                        if key == "noperm_lrange_list" {
                            let _ = writer.write_all(
                                b"-NOPERM User has no permissions to run the 'lrange' command\r\n",
                            );
                        } else {
                            let _ = writer.write_all(b"*2\r\n$3\r\nnew\r\n$3\r\nold\r\n");
                        }
                    }
                    _ => {
                        let _ = writer.write_all(b"+OK\r\n");
                    }
                }
                let _ = writer.flush();
            }
        });

        crate::block_on(async {
            let (session, _) = open(&RedisConnectInput::Params {
                host: "127.0.0.1".into(),
                port: Some(port),
                db: Some(0),
                username: None,
                password: None,
                tls: Some(false),
                tls_verify: None,
                ssl_certs: None,
                ssh_tunnel: None,
            })
            .await
            .unwrap();

            // 1. LPUSH succeeds (:2), follow-up TYPE returns -NOPERM -> Ok(outcome) with reload_error
            let type_reload_err = session
                .mutate_key_with_outcome(&RedisKeyMutationInput::ListPush {
                    key: "noperm_type_list".into(),
                    value: "v".into(),
                    position: Some(RedisListPushPosition::Head),
                })
                .await
                .unwrap();
            assert!(type_reload_err.preview.is_none());
            let reload_err = type_reload_err
                .reload_error
                .expect("reload_error must be populated when TYPE fails after LPUSH");
            assert_eq!(reload_err.kind, ErrorKind::RedisCommand);
            assert_eq!(reload_err.code.as_deref(), Some("NOPERM"));
            assert!(!reload_err.disconnected);

            // 2. LPUSH succeeds (:2), follow-up LRANGE returns -NOPERM -> Ok(outcome) with reload_error
            let lrange_reload_err = session
                .mutate_key_with_outcome(&RedisKeyMutationInput::ListPush {
                    key: "noperm_lrange_list".into(),
                    value: "v".into(),
                    position: Some(RedisListPushPosition::Head),
                })
                .await
                .unwrap();
            assert!(lrange_reload_err.preview.is_none());
            let reload_err = lrange_reload_err
                .reload_error
                .expect("reload_error must be populated when LRANGE fails after LPUSH");
            assert_eq!(reload_err.kind, ErrorKind::RedisCommand);
            assert_eq!(reload_err.code.as_deref(), Some("NOPERM"));
            assert!(!reload_err.disconnected);

            // Backward-compatible mutate_key surfaces reload_error as Err
            let compat_err = session
                .mutate_key(&RedisKeyMutationInput::ListPush {
                    key: "noperm_lrange_list".into(),
                    value: "v".into(),
                    position: Some(RedisListPushPosition::Head),
                })
                .await
                .unwrap_err();
            assert_eq!(compat_err.code.as_deref(), Some("NOPERM"));

            // 3. String SET succeeds (+OK), follow-up TTL returns -NOPERM -> Ok(outcome) with reload_error
            let ttl_reload_err = session
                .mutate_key_with_outcome(&RedisKeyMutationInput::StringSet {
                    key: "noperm_ttl_str".into(),
                    value: "updated".into(),
                    ttl_seconds: None,
                })
                .await
                .unwrap();
            assert!(ttl_reload_err.preview.is_none());
            assert_eq!(
                ttl_reload_err
                    .reload_error
                    .as_ref()
                    .and_then(|e| e.code.as_deref()),
                Some("NOPERM")
            );

            // 4. Write failure itself (LPUSH -> -WRONGTYPE) returns Err
            let write_err = session
                .mutate_key_with_outcome(&RedisKeyMutationInput::ListPush {
                    key: "write_fail_key".into(),
                    value: "v".into(),
                    position: Some(RedisListPushPosition::Head),
                })
                .await
                .unwrap_err();
            assert_eq!(write_err.kind, ErrorKind::RedisCommand);
            assert_eq!(write_err.code.as_deref(), Some("WRONGTYPE"));

            // 5. Write + reload both succeed -> Ok(outcome) with preview and reload_error = None
            let ok_outcome = session
                .mutate_key_with_outcome(&RedisKeyMutationInput::ListPush {
                    key: "ok_list".into(),
                    value: "new".into(),
                    position: Some(RedisListPushPosition::Head),
                })
                .await
                .unwrap();
            assert!(ok_outcome.reload_error.is_none());
            let preview = ok_outcome.preview.expect("preview should be present");
            assert_eq!(preview.key_type, "list");
            assert_eq!(preview.rows, vec![vec!["0", "new"], vec!["1", "old"]]);
            assert!(!session.is_closed());

            drop(session);
        });
        let _ = server.join();
    }

    #[test]
    fn build_string_set_preview_maps_ttl_raw_values_and_truncation() {
        let missing = build_string_set_preview("ephemeral:key", "hello", -2);
        assert_eq!(missing.key, "ephemeral:key");
        assert!(!missing.exists);
        assert_eq!(missing.key_type, "none");
        assert_eq!(missing.ttl_seconds, None);
        assert_eq!(missing.total_length, 0);
        assert!(!missing.truncated);
        assert_eq!(missing.truncation_reason, None);
        assert_eq!(missing.string_value, None);
        assert!(!missing.is_binary);
        assert!(missing.columns.is_empty());
        assert!(missing.rows.is_empty());

        let persistent = build_string_set_preview("persist:key", "hello", -1);
        assert!(persistent.exists);
        assert_eq!(persistent.key_type, "string");
        assert_eq!(persistent.ttl_seconds, None);
        assert_eq!(persistent.total_length, 5);
        assert!(!persistent.truncated);
        assert_eq!(persistent.string_value.as_deref(), Some("hello"));

        let zero_ttl = build_string_set_preview("expiring:key", "now", 0);
        assert!(zero_ttl.exists);
        assert_eq!(zero_ttl.key_type, "string");
        assert_eq!(zero_ttl.ttl_seconds, Some(0));
        assert_eq!(zero_ttl.string_value.as_deref(), Some("now"));

        let positive_ttl = build_string_set_preview("ttl:key", "cached", 60);
        assert!(positive_ttl.exists);
        assert_eq!(positive_ttl.key_type, "string");
        assert_eq!(positive_ttl.ttl_seconds, Some(60));
        assert_eq!(positive_ttl.string_value.as_deref(), Some("cached"));

        let oversized = "x".repeat(MAX_STRING_PREVIEW_BYTES + 128);
        let truncated_missing = build_string_set_preview("huge:expired", &oversized, -2);
        assert!(!truncated_missing.exists);
        assert_eq!(truncated_missing.key_type, "none");
        assert_eq!(truncated_missing.ttl_seconds, None);
        assert_eq!(truncated_missing.total_length, 0);
        assert!(!truncated_missing.truncated);
        assert_eq!(truncated_missing.truncation_reason, None);
        assert_eq!(truncated_missing.string_value, None);

        let truncated_live = build_string_set_preview("huge:live", &oversized, 45);
        assert!(truncated_live.exists);
        assert!(truncated_live.truncated);
        assert_eq!(truncated_live.truncation_reason, Some(TruncationReason::Bytes));
        assert_eq!(truncated_live.total_length, oversized.len() as u64);
        assert_eq!(truncated_live.ttl_seconds, Some(45));
    }

    #[test]
    fn redis_ttl_minus_two_is_handled_consistently_across_string_set_get_key_and_scan() {
        use std::io::{BufRead, BufReader, Read, Write};
        use std::net::TcpListener;

        fn read_resp_command(reader: &mut BufReader<std::net::TcpStream>) -> Option<Vec<String>> {
            let mut header = String::new();
            if reader.read_line(&mut header).ok()? == 0 {
                return None;
            }
            let count: usize = header.trim().strip_prefix('*')?.parse().ok()?;
            let mut args = Vec::with_capacity(count);
            for _ in 0..count {
                let mut len_line = String::new();
                reader.read_line(&mut len_line).ok()?;
                let len: usize = len_line.trim().strip_prefix('$')?.parse().ok()?;
                let mut buf = vec![0u8; len + 2];
                reader.read_exact(&mut buf).ok()?;
                args.push(String::from_utf8_lossy(&buf[..len]).into_owned());
            }
            Some(args)
        }

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let Ok((stream, _)) = listener.accept() else {
                return;
            };
            let mut writer = stream.try_clone().unwrap();
            let mut reader = BufReader::new(stream);
            let mut scan_calls = 0usize;
            while let Some(args) = read_resp_command(&mut reader) {
                let cmd = args[0].to_ascii_uppercase();
                let key = args.get(1).map(String::as_str).unwrap_or("");
                match cmd.as_str() {
                    "INFO" => {
                        let body = "redis_version:7.4.0\r\n";
                        let _ = write!(writer, "${}\r\n{}\r\n", body.len(), body);
                    }
                    "CONFIG" => {
                        let _ = writer.write_all(b"*2\r\n$9\r\ndatabases\r\n$2\r\n16\r\n");
                    }
                    "SCAN" => {
                        scan_calls += 1;
                        if scan_calls == 1 {
                            let _ = writer.write_all(b"*2\r\n$1\r\n0\r\n*0\r\n");
                        } else {
                            let _ = writer.write_all(
                                b"*2\r\n$1\r\n0\r\n*2\r\n$4\r\nlive\r\n$7\r\nexpired\r\n",
                            );
                        }
                    }
                    "DBSIZE" => {
                        let _ = writer.write_all(b":2\r\n");
                    }
                    "TYPE" => {
                        let _ = writer.write_all(b"+string\r\n");
                    }
                    "SET" => {
                        let _ = writer.write_all(b"+OK\r\n");
                    }
                    "TTL" => {
                        if key == "expired" || key == "raced_string" {
                            let _ = writer.write_all(b":-2\r\n");
                        } else {
                            let _ = writer.write_all(b":30\r\n");
                        }
                    }
                    _ => {
                        let _ = writer.write_all(b"+OK\r\n");
                    }
                }
                let _ = writer.flush();
            }
        });

        crate::block_on(async {
            let (session, _) = open(&RedisConnectInput::Params {
                host: "127.0.0.1".into(),
                port: Some(port),
                db: Some(0),
                username: None,
                password: None,
                tls: Some(false),
                tls_verify: None,
                ssl_certs: None,
                ssh_tunnel: None,
            })
            .await
            .unwrap();

            // 1. StringSet followed by TTL = -2 reports missing key instead of permanent key
            let outcome = session
                .mutate_key_with_outcome(&RedisKeyMutationInput::StringSet {
                    key: "raced_string".into(),
                    value: "vanished".into(),
                    ttl_seconds: Some(1),
                })
                .await
                .unwrap();
            assert!(outcome.reload_error.is_none());
            let preview = outcome.preview.expect("preview must be present");
            assert!(!preview.exists);
            assert_eq!(preview.key_type, "none");
            assert_eq!(preview.ttl_seconds, None);
            assert_eq!(preview.string_value, None);

            // 2. get_key where TYPE returns string and pipelined TTL returns -2 reports missing key
            let got = session.get_key("expired").await.unwrap();
            assert!(!got.exists);
            assert_eq!(got.key_type, "none");
            assert_eq!(got.ttl_seconds, None);

            // 3. scan skips keys whose pipelined TTL returned -2
            let scanned = session.scan(Some("*"), Some(0), Some(50)).await.unwrap();
            assert_eq!(scanned.keys.len(), 1);
            assert_eq!(scanned.keys[0].key, "live");
            assert_eq!(scanned.keys[0].ttl_seconds, Some(30));
        });

        let _ = server.join();
    }

    #[test]
    fn redis_utf8_truncation_trims_partial_multibyte_char_without_marking_binary() {
        // "한" is 3 bytes (0xED 0x95 0x9C). Cutting after 4 bytes leaves 1 partial byte of the 2nd char.
        let sample = "한글".as_bytes();
        assert_eq!(sample.len(), 6);
        let sliced = &sample[..4];
        let (text, is_binary) = decode_redis_bytes(sliced, true);
        assert!(!is_binary);
        assert_eq!(text, "한");

        // Truly invalid binary data is marked binary
        let bin = &[0xFF, 0xFE, 0x00, 0x01];
        let (hex, is_bin) = decode_redis_bytes(bin, false);
        assert!(is_bin);
        assert!(hex.contains("<binary 4 bytes>"));
    }

    #[test]
    fn redis_array_formatting_truncates_at_500_rows() {
        let items: Vec<Value> = (0..505).map(Value::Int).collect();
        let res = format_redis_value(Value::Array(items), 1, 3).unwrap();
        assert_eq!(res.kind, RedisValueKind::Array);
        assert_eq!(res.count, 505);
        assert_eq!(res.rows.len(), MAX_PREVIEW_ROWS);
        assert!(res.truncated);
        assert_eq!(res.truncation_reason, Some(TruncationReason::Rows));
        assert_eq!(res.current_db, 3);
        let serialized = serde_json::to_value(&res).unwrap();
        assert_eq!(serialized["currentDb"], 3);
    }

    #[test]
    fn redis_error_classification_covers_auth_tls_cert_and_command_errors() {
        let cert_err = classify_rustls_error(&rustls::Error::InvalidCertificate(
            rustls::CertificateError::UnknownIssuer,
        ));
        assert!(matches!(cert_err, RustlsFailure::Certificate(_)));

        let hostname_err = classify_rustls_error(&rustls::Error::InvalidCertificate(
            rustls::CertificateError::NotValidForName,
        ));
        assert_eq!(
            hostname_err,
            RustlsFailure::Certificate("호스트 이름 불일치".into())
        );

        // Verify nested Value::Set >20 items places ", …" at the end (not before items).
        let set_items: Vec<Value> = (1..=22).map(Value::Int).collect();
        let set_preview = value_to_plain_string(&Value::Set(set_items));
        assert!(set_preview.starts_with("{1, 2, "));
        assert!(set_preview.ends_with(", …}"));

        let wrongtype = RedisError::from((
            RedisErrKind::Extension,
            "WRONGTYPE",
            "Operation against a key holding the wrong kind of value".into(),
        ));
        let cmd_err = classify_redis_error(&wrongtype, false, false, false);
        assert_eq!(cmd_err.kind, ErrorKind::RedisCommand);
        assert!(!cmd_err.disconnected);
    }

    #[test]
    fn real_redis_tls_handshake_rejects_untrusted_cert_and_honors_ssl_cert_file() {
        use openssl::asn1::Asn1Time;
        use openssl::bn::BigNum;
        use openssl::hash::MessageDigest;
        use openssl::pkey::PKey;
        use openssl::rsa::Rsa;
        use openssl::ssl::{SslAcceptor, SslMethod};
        use openssl::x509::extension::{BasicConstraints, SubjectAlternativeName};
        use openssl::x509::{X509Builder, X509NameBuilder};
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::sync::Arc;

        // Generate a CA + server cert for SAN IP:127.0.0.1 / DNS:localhost
        let ca_rsa = Rsa::generate(2048).unwrap();
        let ca_pkey = PKey::from_rsa(ca_rsa).unwrap();
        let mut ca_name = X509NameBuilder::new().unwrap();
        ca_name.append_entry_by_text("CN", "DbGate Redis Test CA").unwrap();
        let ca_name = ca_name.build();

        let mut ca_builder = X509Builder::new().unwrap();
        ca_builder.set_version(2).unwrap();
        ca_builder
            .set_serial_number(&BigNum::from_u32(1).unwrap().to_asn1_integer().unwrap())
            .unwrap();
        ca_builder.set_subject_name(&ca_name).unwrap();
        ca_builder.set_issuer_name(&ca_name).unwrap();
        ca_builder.set_pubkey(&ca_pkey).unwrap();
        ca_builder
            .set_not_before(&Asn1Time::days_from_now(0).unwrap())
            .unwrap();
        ca_builder
            .set_not_after(&Asn1Time::days_from_now(7).unwrap())
            .unwrap();
        ca_builder
            .append_extension(BasicConstraints::new().critical().ca().build().unwrap())
            .unwrap();
        ca_builder.sign(&ca_pkey, MessageDigest::sha256()).unwrap();
        let ca_cert = ca_builder.build();

        let srv_rsa = Rsa::generate(2048).unwrap();
        let srv_pkey = PKey::from_rsa(srv_rsa).unwrap();
        let mut srv_name = X509NameBuilder::new().unwrap();
        srv_name.append_entry_by_text("CN", "localhost").unwrap();
        let srv_name = srv_name.build();

        let mut srv_builder = X509Builder::new().unwrap();
        srv_builder.set_version(2).unwrap();
        srv_builder
            .set_serial_number(&BigNum::from_u32(2).unwrap().to_asn1_integer().unwrap())
            .unwrap();
        srv_builder.set_subject_name(&srv_name).unwrap();
        srv_builder.set_issuer_name(&ca_name).unwrap();
        srv_builder.set_pubkey(&srv_pkey).unwrap();
        srv_builder
            .set_not_before(&Asn1Time::days_from_now(0).unwrap())
            .unwrap();
        srv_builder
            .set_not_after(&Asn1Time::days_from_now(7).unwrap())
            .unwrap();
        let san = SubjectAlternativeName::new()
            .dns("localhost")
            .dns("cache.internal.test")
            .ip("127.0.0.1")
            .build(&srv_builder.x509v3_context(Some(&ca_cert), None))
            .unwrap();
        srv_builder.append_extension(san).unwrap();
        srv_builder.sign(&ca_pkey, MessageDigest::sha256()).unwrap();
        let srv_cert = srv_builder.build();

        let mut acceptor_builder = SslAcceptor::mozilla_intermediate_v5(SslMethod::tls()).unwrap();
        acceptor_builder.set_private_key(&srv_pkey).unwrap();
        acceptor_builder.set_certificate(&srv_cert).unwrap();
        let acceptor = Arc::new(acceptor_builder.build());

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let srv_acceptor = Arc::clone(&acceptor);
        let server = std::thread::spawn(move || {
            for _ in 0..4 {
                if let Ok((stream, _)) = listener.accept() {
                    if let Ok(mut tls_stream) = srv_acceptor.accept(stream) {
                        // Read Redis setup pipeline and reply with WRONGPASS to prove TLS handshake succeeded.
                        let mut buf = [0u8; 256];
                        let _ = tls_stream.read(&mut buf);
                        let _ = tls_stream
                            .write_all(b"-WRONGPASS mock auth reached\r\n+OK\r\n+OK\r\n");
                        let _ = tls_stream.flush();
                        let _ = tls_stream.shutdown();
                    }
                }
            }
        });

        let ca_path = std::env::temp_dir().join(format!(
            "dbgate-redis-tls-ca-{}.pem",
            std::process::id()
        ));
        std::fs::write(&ca_path, ca_cert.to_pem().unwrap()).unwrap();

        crate::block_on(async {
            // 1. Without SSL_CERT_FILE, untrusted CA fails with tls_certificate
            {
                let _guard = EnvVarGuard::remove("SSL_CERT_FILE");
                let err = open(&RedisConnectInput::Params {
                    ssh_tunnel: None,
                    host: "127.0.0.1".into(),
                    port: Some(port),
                    db: Some(0),
                    username: None,
                    password: Some("RedisTlsSecret!".into()),
                    tls: Some(true),
                    tls_verify: Some(true),
                    ssl_certs: None,
                })
                .await
                .err()
                .expect("untrusted Redis cert must fail");
                assert_eq!(
                    err.kind,
                    ErrorKind::TlsCertificate,
                    "expected tls_certificate, got {:?}",
                    err
                );
                assert!(err.disconnected);
                assert!(!err.message.contains("RedisTlsSecret!"));
            }

            // 2. With SSL_CERT_FILE pointing to our test CA, TLS handshake SUCCEEDS (and hits our mock -ERR)
            {
                let _guard = EnvVarGuard::set(
                    "SSL_CERT_FILE",
                    ca_path.to_string_lossy().as_ref(),
                );
                let err = open(&RedisConnectInput::Params {
                    ssh_tunnel: None,
                    host: "127.0.0.1".into(),
                    port: Some(port),
                    db: Some(0),
                    username: None,
                    password: Some("RedisTlsSecret!".into()),
                    tls: Some(true),
                    tls_verify: Some(true),
                    ssl_certs: None,
                })
                .await
                .err()
                .expect("mock server returns WRONGPASS after TLS succeeds");
                assert_eq!(
                    err.kind,
                    ErrorKind::Auth,
                    "SSL_CERT_FILE should pass TLS verification and reach Redis AUTH, got {:?}",
                    err
                );
            }

            // Only the SSH server can reach this host. The TLS name must remain
            // the requested Redis host even though TCP connects to loopback.
            let (ssh, task) =
                crate::ssh::tests::test_forwarder(Some(("127.0.0.1".into(), port)), true).await;
            for (host, expected) in [
                ("cache.internal.test", ErrorKind::Auth),
                ("unlisted.internal.test", ErrorKind::TlsCertificate),
            ] {
                let err = open(&RedisConnectInput::Uri {
                    ssh_tunnel: Some(ssh.clone()),
                    uri: format!("rediss://:mock@{host}:6380/0"),
                    tls_verify: Some(true),
                    ssl_certs: Some(SslCertConfig {
                        ca_cert_path: Some(ca_path.to_string_lossy().into_owned()),
                        ..Default::default()
                    }),
                })
                .await
                .err()
                .expect("mock only accepts TLS, not Redis authentication");
                assert_eq!(err.kind, expected, "{host}: {err:?}");
            }
            task.abort();
        });

        let _ = server.join();
        let _ = std::fs::remove_file(&ca_path);
    }

    #[test]
    fn real_redis_custom_ca_and_mtls_encrypted_key_handshake() {
        use openssl::asn1::Asn1Time;
        use openssl::bn::BigNum;
        use openssl::hash::MessageDigest;
        use openssl::pkey::PKey;
        use openssl::rsa::Rsa;
        use openssl::ssl::{SslAcceptor, SslMethod, SslVerifyMode};
        use openssl::symm::Cipher;
        use openssl::x509::extension::{BasicConstraints, ExtendedKeyUsage, SubjectAlternativeName};
        use openssl::x509::{X509Builder, X509NameBuilder};
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::sync::Arc;

        fn make_ca(cn: &str) -> (openssl::x509::X509, PKey<openssl::pkey::Private>) {
            let key = PKey::from_rsa(Rsa::generate(2048).unwrap()).unwrap();
            let mut name = X509NameBuilder::new().unwrap();
            name.append_entry_by_text("CN", cn).unwrap();
            let name = name.build();
            let mut b = X509Builder::new().unwrap();
            b.set_version(2).unwrap();
            b.set_serial_number(&BigNum::from_u32(1).unwrap().to_asn1_integer().unwrap())
                .unwrap();
            b.set_subject_name(&name).unwrap();
            b.set_issuer_name(&name).unwrap();
            b.set_pubkey(&key).unwrap();
            b.set_not_before(&Asn1Time::days_from_now(0).unwrap())
                .unwrap();
            b.set_not_after(&Asn1Time::days_from_now(7).unwrap())
                .unwrap();
            b.append_extension(BasicConstraints::new().critical().ca().build().unwrap())
                .unwrap();
            b.sign(&key, MessageDigest::sha256()).unwrap();
            (b.build(), key)
        }

        let (ca_cert, ca_key) = make_ca("DbGate Redis mTLS CA");
        let (other_ca_cert, _) = make_ca("Other Redis CA");

        let srv_key = PKey::from_rsa(Rsa::generate(2048).unwrap()).unwrap();
        let mut srv_name = X509NameBuilder::new().unwrap();
        srv_name.append_entry_by_text("CN", "localhost").unwrap();
        let srv_name = srv_name.build();
        let mut sb = X509Builder::new().unwrap();
        sb.set_version(2).unwrap();
        sb.set_serial_number(&BigNum::from_u32(2).unwrap().to_asn1_integer().unwrap())
            .unwrap();
        sb.set_subject_name(&srv_name).unwrap();
        sb.set_issuer_name(ca_cert.subject_name()).unwrap();
        sb.set_pubkey(&srv_key).unwrap();
        sb.set_not_before(&Asn1Time::days_from_now(0).unwrap())
            .unwrap();
        sb.set_not_after(&Asn1Time::days_from_now(7).unwrap())
            .unwrap();
        let san = SubjectAlternativeName::new()
            .dns("localhost")
            .ip("127.0.0.1")
            .build(&sb.x509v3_context(Some(&ca_cert), None))
            .unwrap();
        sb.append_extension(san).unwrap();
        sb.sign(&ca_key, MessageDigest::sha256()).unwrap();
        let srv_cert = sb.build();

        let cli_key = PKey::from_rsa(Rsa::generate(2048).unwrap()).unwrap();
        let other_cli_key = PKey::from_rsa(Rsa::generate(2048).unwrap()).unwrap();
        let mut cli_name = X509NameBuilder::new().unwrap();
        cli_name.append_entry_by_text("CN", "redis_client").unwrap();
        let cli_name = cli_name.build();
        let mut cb = X509Builder::new().unwrap();
        cb.set_version(2).unwrap();
        cb.set_serial_number(&BigNum::from_u32(3).unwrap().to_asn1_integer().unwrap())
            .unwrap();
        cb.set_subject_name(&cli_name).unwrap();
        cb.set_issuer_name(ca_cert.subject_name()).unwrap();
        cb.set_pubkey(&cli_key).unwrap();
        cb.set_not_before(&Asn1Time::days_from_now(0).unwrap())
            .unwrap();
        cb.set_not_after(&Asn1Time::days_from_now(7).unwrap())
            .unwrap();
        cb.append_extension(
            ExtendedKeyUsage::new()
                .client_auth()
                .build()
                .unwrap(),
        )
        .unwrap();
        cb.sign(&ca_key, MessageDigest::sha256()).unwrap();
        let cli_cert = cb.build();

        let dir = std::env::temp_dir().join(format!("dbgate-redis-mtls-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let ca_path = dir.join("ca.crt");
        let other_ca_path = dir.join("other_ca.crt");
        let cli_cert_path = dir.join("client.crt");
        let cli_enc_key_path = dir.join("client_enc.key");
        let cli_other_key_path = dir.join("unrelated.key");
        let key_pass = "RedisMtlsPass!2026";

        std::fs::write(&ca_path, ca_cert.to_pem().unwrap()).unwrap();
        std::fs::write(&other_ca_path, other_ca_cert.to_pem().unwrap()).unwrap();
        std::fs::write(&cli_cert_path, cli_cert.to_pem().unwrap()).unwrap();
        std::fs::write(
            &cli_enc_key_path,
            cli_key
                .private_key_to_pem_pkcs8_passphrase(Cipher::aes_256_cbc(), key_pass.as_bytes())
                .unwrap(),
        )
        .unwrap();
        std::fs::write(
            &cli_other_key_path,
            other_cli_key.private_key_to_pem_pkcs8().unwrap(),
        )
        .unwrap();

        // Acceptor enforces mTLS (client cert signed by ca_cert REQUIRED)
        let mut acc = SslAcceptor::mozilla_intermediate_v5(SslMethod::tls()).unwrap();
        acc.set_private_key(&srv_key).unwrap();
        acc.set_certificate(&srv_cert).unwrap();
        acc.cert_store_mut().add_cert(ca_cert.clone()).unwrap();
        acc.set_verify(SslVerifyMode::PEER | SslVerifyMode::FAIL_IF_NO_PEER_CERT);
        let acceptor = Arc::new(acc.build());

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let srv_acc = Arc::clone(&acceptor);
        let server = std::thread::spawn(move || {
            for _ in 0..4 {
                if let Ok((stream, _)) = listener.accept() {
                    if let Ok(mut tls_stream) = srv_acc.accept(stream) {
                        let mut buf = [0u8; 256];
                        let _ = tls_stream.read(&mut buf);
                        let _ = tls_stream
                            .write_all(b"-WRONGPASS mock mtls auth reached\r\n+OK\r\n+OK\r\n");
                        let _ = tls_stream.flush();
                        let _ = tls_stream.shutdown();
                    }
                }
            }
        });

        crate::block_on(async {
            // 1. Unpaired client cert -> validation error
            let unpaired = open(&RedisConnectInput::Params {
                ssh_tunnel: None,
                host: "127.0.0.1".into(),
                port: Some(port),
                db: Some(0),
                username: None,
                password: Some("RedisSecret!".into()),
                tls: Some(true),
                tls_verify: Some(true),
                ssl_certs: Some(SslCertConfig {
                    ca_cert_path: Some(ca_path.to_string_lossy().into_owned()),
                    client_cert_path: Some(cli_cert_path.to_string_lossy().into_owned()),
                    client_key_path: None,
                    client_key_password: None,
                }),
            })
            .await
            .err()
            .unwrap();
            assert_eq!(unpaired.kind, ErrorKind::Validation);

            // 2. Wrong client key passphrase -> immediate tls_certificate (zero leak)
            let wrong_pass = "WrongRedisKeyPass!999";
            let bad_pw = open(&RedisConnectInput::Params {
                ssh_tunnel: None,
                host: "127.0.0.1".into(),
                port: Some(port),
                db: Some(0),
                username: None,
                password: Some("RedisSecret!".into()),
                tls: Some(true),
                tls_verify: Some(true),
                ssl_certs: Some(SslCertConfig {
                    ca_cert_path: Some(ca_path.to_string_lossy().into_owned()),
                    client_cert_path: Some(cli_cert_path.to_string_lossy().into_owned()),
                    client_key_path: Some(cli_enc_key_path.to_string_lossy().into_owned()),
                    client_key_password: Some(wrong_pass.into()),
                }),
            })
            .await
            .err()
            .unwrap();
            assert_eq!(bad_pw.kind, ErrorKind::TlsCertificate);
            assert!(!bad_pw.message.contains(wrong_pass));

            // 3. Mismatched cert/key -> immediate tls_certificate before connecting
            let mismatch = open(&RedisConnectInput::Params {
                ssh_tunnel: None,
                host: "127.0.0.1".into(),
                port: Some(port),
                db: Some(0),
                username: None,
                password: Some("RedisSecret!".into()),
                tls: Some(true),
                tls_verify: Some(true),
                ssl_certs: Some(SslCertConfig {
                    ca_cert_path: Some(ca_path.to_string_lossy().into_owned()),
                    client_cert_path: Some(cli_cert_path.to_string_lossy().into_owned()),
                    client_key_path: Some(cli_other_key_path.to_string_lossy().into_owned()),
                    client_key_password: None,
                }),
            })
            .await
            .err()
            .unwrap();
            assert_eq!(mismatch.kind, ErrorKind::TlsCertificate);
            assert!(mismatch.message.contains("일치하지 않습니다"));

            // 4. Wrong custom CA (other_ca) -> fails server verification with tls_certificate
            {
                let _guard = EnvVarGuard::remove("SSL_CERT_FILE");
                let wrong_ca = open(&RedisConnectInput::Params {
                    ssh_tunnel: None,
                    host: "127.0.0.1".into(),
                    port: Some(port),
                    db: Some(0),
                    username: None,
                    password: Some("RedisSecret!".into()),
                    tls: Some(true),
                    tls_verify: Some(true),
                    ssl_certs: Some(SslCertConfig {
                        ca_cert_path: Some(other_ca_path.to_string_lossy().into_owned()),
                        client_cert_path: Some(cli_cert_path.to_string_lossy().into_owned()),
                        client_key_path: Some(cli_enc_key_path.to_string_lossy().into_owned()),
                        client_key_password: Some(key_pass.into()),
                    }),
                })
                .await
                .err()
                .unwrap();
                assert_eq!(wrong_ca.kind, ErrorKind::TlsCertificate);
            }

            // 5. Correct CA without client cert -> server rejects missing client cert
            {
                let _guard = EnvVarGuard::remove("SSL_CERT_FILE");
                let no_cli = open(&RedisConnectInput::Params {
                    ssh_tunnel: None,
                    host: "127.0.0.1".into(),
                    port: Some(port),
                    db: Some(0),
                    username: None,
                    password: Some("RedisSecret!".into()),
                    tls: Some(true),
                    tls_verify: Some(true),
                    ssl_certs: Some(SslCertConfig {
                        ca_cert_path: Some(ca_path.to_string_lossy().into_owned()),
                        ..Default::default()
                    }),
                })
                .await
                .err()
                .unwrap();
                assert!(
                    matches!(no_cli.kind, ErrorKind::TlsCertificate | ErrorKind::TlsConnection),
                    "expected TLS rejection when client cert is missing, got {:?}",
                    no_cli
                );
            }

            // 6. Explicit caCertPath + encrypted mTLS key succeeds WITHOUT SSL_CERT_FILE
            {
                let _guard = EnvVarGuard::remove("SSL_CERT_FILE");
                let ok_mtls = open(&RedisConnectInput::Params {
                    ssh_tunnel: None,
                    host: "127.0.0.1".into(),
                    port: Some(port),
                    db: Some(0),
                    username: None,
                    password: Some("RedisSecret!".into()),
                    tls: Some(true),
                    tls_verify: Some(true),
                    ssl_certs: Some(SslCertConfig {
                        ca_cert_path: Some(ca_path.to_string_lossy().into_owned()),
                        client_cert_path: Some(cli_cert_path.to_string_lossy().into_owned()),
                        client_key_path: Some(cli_enc_key_path.to_string_lossy().into_owned()),
                        client_key_password: Some(key_pass.into()),
                    }),
                })
                .await
                .err()
                .expect("mock server returns WRONGPASS after mTLS succeeds");
                assert_eq!(
                    ok_mtls.kind,
                    ErrorKind::Auth,
                    "custom CA + encrypted client key should pass mTLS and reach AUTH, got {:?}",
                    ok_mtls
                );
            }

            // 7. Explicit caCertPath takes precedence over a different SSL_CERT_FILE env var (URI mode too!)
            {
                let _guard = EnvVarGuard::set(
                    "SSL_CERT_FILE",
                    other_ca_path.to_string_lossy().as_ref(),
                );
                let ok_precedence = open(&RedisConnectInput::Uri {
                    ssh_tunnel: None,
                    uri: format!("rediss://:RedisSecret%21@127.0.0.1:{port}/0"),
                    tls_verify: Some(true),
                    ssl_certs: Some(SslCertConfig {
                        ca_cert_path: Some(ca_path.to_string_lossy().into_owned()),
                        client_cert_path: Some(cli_cert_path.to_string_lossy().into_owned()),
                        client_key_path: Some(cli_enc_key_path.to_string_lossy().into_owned()),
                        client_key_password: Some(key_pass.into()),
                    }),
                })
                .await
                .err()
                .expect("mock server returns WRONGPASS after URI mTLS succeeds");
                assert_eq!(
                    ok_precedence.kind,
                    ErrorKind::Auth,
                    "explicit caCertPath must take precedence over SSL_CERT_FILE, got {:?}",
                    ok_precedence
                );
            }
        });

        let _ = server.join();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn redis_reports_denied_ssh_forward_without_direct_fallback() {
        crate::block_on(async {
            let (ssh, task) = crate::ssh::tests::test_forwarder(None, false).await;
            let err = open(&RedisConnectInput::Uri {
                ssh_tunnel: Some(ssh),
                uri: "redis://cache.internal.test:6379/0".into(),
                tls_verify: None,
                ssl_certs: None,
            })
            .await
            .err()
            .expect("forward is disabled");
            assert_eq!(err.kind, ErrorKind::SshConnection, "{err:?}");
            task.abort();
        });
    }

    #[test]
    #[ignore = "requires DBGATE_REDIS_TEST_URL for a Redis server with databases 0 and 1"]
    fn live_redis_ssh() {
        crate::block_on(async {
            let uri = std::env::var("DBGATE_REDIS_TEST_URL").unwrap();
            let (ssh, task) = crate::ssh::tests::test_forwarder(None, true).await;
            let input = crate::ConnectInput::Redis(RedisConnectInput::Uri {
                ssh_tunnel: Some(ssh),
                uri,
                tls_verify: None,
                ssl_certs: None,
            });
            let test = crate::run_test_connection(&input).await.unwrap();
            assert!(test.ssh_active);
            let crate::ConnectInput::Redis(input) = input else {
                unreachable!()
            };
            let (mut session, _) = open(&input).await.unwrap();
            let tunnel = Arc::downgrade(session.ssh_tunnel.as_ref().unwrap());
            let original_info = session.info().clone();
            assert!(original_info.ssh_tunnel.is_some());
            assert_eq!(session.execute("PING").await.unwrap().formatted, "PONG");
            session.switch_database("1").await.unwrap();
            assert_eq!(session.info().db, 1);
            assert_eq!(session.info().ssh_tunnel, original_info.ssh_tunnel);
            assert!(tunnel.upgrade().is_some());
            assert_eq!(session.execute("PING").await.unwrap().formatted, "PONG");
            drop(session);
            assert!(tunnel.upgrade().is_none());
            task.abort();
        });
    }

    #[test]
    #[ignore = "requires DBGATE_REDIS_TEST_URL pointing to a live Redis server"]
    fn live_redis() {
        crate::block_on(async {
            let plain_url = std::env::var("DBGATE_REDIS_TEST_URL")
                .expect("Set DBGATE_REDIS_TEST_URL=redis://:pass@127.0.0.1:56379/0");

            // 1. Connect via URI (plain) + run_test_connection check
            let test_redis =
                crate::run_test_connection(&crate::ConnectInput::Redis(RedisConnectInput::Uri {
                    ssh_tunnel: None,
                    uri: plain_url.clone(),
                    tls_verify: None,
                    ssl_certs: None,
                },
            ))
            .await
            .expect("live test_connection for Redis should succeed");
            assert_eq!(test_redis.engine, crate::profiles::SavedEngine::Redis);
            assert!(!test_redis.tls_active);
            assert_eq!(test_redis.db, Some(0));
            assert!(!test_redis.server_version.is_empty());

            let (mut session, initial_scan) = open(&RedisConnectInput::Uri {
                ssh_tunnel: None,
                uri: plain_url.clone(),
                tls_verify: None,
                ssl_certs: None,
            })
            .await
            .expect("plain Redis URI connect should succeed");
            assert!(!session.info().tls_active);
            assert!(session.info().ssl_certs.is_none());
            assert!(!session.info().server_version.is_empty());
            assert!(!initial_scan.keys.is_empty());

            // 2. Wrong password -> kind=auth, never leaks password
            let parsed = Url::parse(&plain_url).unwrap();
            let wrong_pw = "WrongRedisSecret!999";
            let auth_err = open(&RedisConnectInput::Params {
                ssh_tunnel: None,
                host: parsed.host_str().unwrap().to_owned(),
                port: parsed.port(),
                db: Some(0),
                username: None,
                password: Some(wrong_pw.into()),
                tls: Some(false),
                tls_verify: None,
                ssl_certs: None,
            })
            .await
            .err()
            .expect("wrong Redis password must fail");
            assert_eq!(auth_err.kind, ErrorKind::Auth);
            assert!(auth_err.disconnected);
            assert!(!auth_err.message.contains(wrong_pw));

            // 3. Preview Korean string, large string (>256 KiB), hash, list (>500), set, zset
            let greeting = session.get_key("app:greeting").await.unwrap();
            assert!(greeting.exists);
            assert_eq!(greeting.key_type, "string");
            assert!(!greeting.is_binary);
            assert!(greeting.string_value.as_deref().unwrap().contains("안녕하세요"));

            let large = session.get_key("app:large_string").await.unwrap();
            assert!(large.exists);
            assert!(large.truncated);
            assert_eq!(large.truncation_reason, Some(TruncationReason::Bytes));
            assert!(!large.is_binary);

            let hash = session.get_key("user:1001").await.unwrap();
            assert_eq!(hash.key_type, "hash");
            assert_eq!(hash.columns, ["field", "value"]);
            assert!(hash.rows.iter().any(|r| r[0] == "name" && r[1] == "홍길동"));

            let big_list = session.get_key("queue:big_list").await.unwrap();
            assert_eq!(big_list.key_type, "list");
            assert_eq!(big_list.rows.len(), MAX_PREVIEW_ROWS);
            assert!(big_list.truncated);
            assert_eq!(big_list.truncation_reason, Some(TruncationReason::Rows));

            let zset = session.get_key("leaderboard:2026").await.unwrap();
            assert_eq!(zset.key_type, "zset");
            assert_eq!(zset.columns, ["member", "score"]);
            assert!(zset.rows.iter().any(|r| r[0] == "김철수"));

            // 4. WRONGTYPE command error -> kind=redis_command, disconnected=false, then PING recovers
            let wt_err = session.execute("HGETALL app:greeting").await.unwrap_err();
            assert_eq!(wt_err.kind, ErrorKind::RedisCommand);
            assert_eq!(wt_err.code.as_deref(), Some("WRONGTYPE"));
            assert!(!wt_err.disconnected);

            let ping = session.execute("PING").await.unwrap();
            assert_eq!(ping.formatted, "PONG");
            assert_eq!(ping.current_db, 0);

            // Console SELECT propagates authoritative post-command current_db
            let sel1 = session.execute("SELECT 1\nPING").await.unwrap();
            assert_eq!(sel1.formatted, "PONG");
            assert_eq!(sel1.current_db, 1);
            assert_eq!(session.info().db, 1);

            // Discarded transaction must not alter authoritative DB
            let discarded = session.execute("MULTI\nSELECT 2\nDISCARD").await.unwrap();
            assert_eq!(discarded.current_db, 1);
            assert_eq!(session.info().db, 1);

            let sel0 = session.execute("SELECT 0").await.unwrap();
            assert_eq!(sel0.formatted, "OK");
            assert_eq!(sel0.current_db, 0);
            assert_eq!(session.info().db, 0);

            // 4b. Omitted DB connect + switch_database (0 -> 1 -> invalid/out-of-range -> 0)
            let mut no_db_url = parsed.clone();
            no_db_url.set_path("");
            let (mut sw_session, sw_scan0) = open(&RedisConnectInput::Uri {
                ssh_tunnel: None,
                uri: no_db_url.to_string(),
                tls_verify: None,
                ssl_certs: None,
            })
            .await
            .expect("Redis URI without /db should connect to db 0");
            assert_eq!(sw_session.info().db, 0);
            assert!(sw_session.databases().contains(&0));
            assert!(sw_session.databases().contains(&1));
            assert!(sw_scan0.keys.iter().any(|k| k.key == "app:greeting"));

            let sw_scan1 = sw_session.switch_database("1").await.unwrap();
            assert_eq!(sw_session.info().db, 1);
            assert!(sw_scan1.keys.iter().any(|k| k.key == "db1:only_key"));

            // Invalid DB string -> validation, session preserved
            let bad_fmt = sw_session.switch_database("not-a-db").await.unwrap_err();
            assert_eq!(bad_fmt.kind, ErrorKind::Validation);
            assert!(!bad_fmt.disconnected);
            assert!(!sw_session.is_closed());

            // Out-of-range DB index -> redis_command, session preserved on DB 1
            let out_of_range = sw_session.switch_database("999").await.unwrap_err();
            assert_eq!(out_of_range.kind, ErrorKind::RedisCommand);
            assert!(!out_of_range.disconnected);
            assert!(!sw_session.is_closed());
            assert_eq!(sw_session.info().db, 1);
            assert_eq!(sw_session.execute("PING").await.unwrap().formatted, "PONG");

            // Switch back to DB 0
            let sw_back = sw_session.switch_database("0").await.unwrap();
            assert_eq!(sw_session.info().db, 0);
            assert!(sw_back.keys.iter().any(|k| k.key == "app:greeting"));
            drop(sw_session);

            // 5. Optional TLS test when DBGATE_REDIS_TLS_TEST_URL is set
            if let Ok(tls_url) = std::env::var("DBGATE_REDIS_TLS_TEST_URL") {
                // Untrusted self-signed cert under tlsVerify: true -> kind=tls_certificate
                {
                    let _guard = EnvVarGuard::remove("SSL_CERT_FILE");
                    let cert_err = open(&RedisConnectInput::Uri {
                        ssh_tunnel: None,
                        uri: tls_url.clone(),
                        tls_verify: Some(true),
                        ssl_certs: None,
                    })
                    .await
                    .err()
                    .expect("untrusted Redis TLS cert must fail");
                    assert_eq!(
                        cert_err.kind,
                        ErrorKind::TlsCertificate,
                        "expected tls_certificate, got {:?}",
                        cert_err
                    );
                    assert!(cert_err.disconnected);
                }

                // Trusted when SSL_CERT_FILE is set
                if std::env::var("SSL_CERT_FILE").is_ok() {
                    let (tls_session, _) = open(&RedisConnectInput::Uri {
                        ssh_tunnel: None,
                        uri: tls_url.clone(),
                        tls_verify: Some(true),
                        ssl_certs: None,
                    })
                    .await
                    .expect("trusted Redis TLS with SSL_CERT_FILE should succeed");
                    assert!(tls_session.info().tls_active);
                    assert!(tls_session.info().tls_verified);
                }

                // Custom caCertPath & mTLS WITHOUT SSL_CERT_FILE env var
                if let Ok(ca_cert_path) = std::env::var("DBGATE_TEST_CA_CERT") {
                    let _guard = EnvVarGuard::remove("SSL_CERT_FILE");

                    // URI + custom caCertPath + switch_database preserving ssl_certs
                    let (mut ca_session, _) = open(&RedisConnectInput::Uri {
                        ssh_tunnel: None,
                        uri: tls_url.clone(),
                        tls_verify: Some(true),
                        ssl_certs: Some(SslCertConfig {
                            ca_cert_path: Some(ca_cert_path.clone()),
                            ..Default::default()
                        }),
                    })
                    .await
                    .expect("Redis rediss:// with custom caCertPath (SSL_CERT_FILE unset) must succeed");
                    assert!(ca_session.info().tls_active);
                    assert!(ca_session.info().tls_verified);
                    assert_eq!(
                        ca_session
                            .info()
                            .ssl_certs
                            .as_ref()
                            .and_then(|s| s.ca_cert_path.as_deref()),
                        Some(ca_cert_path.as_str())
                    );
                    assert_eq!(ca_session.execute("PING").await.unwrap().formatted, "PONG");
                    let sw1 = ca_session.switch_database("1").await.unwrap();
                    assert_eq!(ca_session.info().db, 1);
                    assert!(sw1.keys.iter().any(|k| k.key == "db1:only_key"));
                    assert_eq!(
                        ca_session
                            .info()
                            .ssl_certs
                            .as_ref()
                            .and_then(|s| s.ca_cert_path.as_deref()),
                        Some(ca_cert_path.as_str())
                    );
                    drop(ca_session);

                    // mTLS with client cert + encrypted client key + passphrase
                    if let (Ok(client_cert_path), Ok(client_key_path)) = (
                        std::env::var("DBGATE_TEST_CLIENT_CERT"),
                        std::env::var("DBGATE_TEST_CLIENT_KEY"),
                    ) {
                        let key_pass = std::env::var("DBGATE_TEST_CLIENT_KEY_PASS").ok();
                        let tls_parsed = Url::parse(&tls_url).unwrap();
                        let tls_pass = tls_parsed.password().map(percent_decode_str);

                        if key_pass.is_some() {
                            let wrong_pw = "WrongLiveRedisKeyPass!999";
                            let bad_pw = open(&RedisConnectInput::Params {
                                ssh_tunnel: None,
                                host: tls_parsed.host_str().unwrap().to_owned(),
                                port: tls_parsed.port(),
                                db: Some(0),
                                username: None,
                                password: tls_pass.clone(),
                                tls: Some(true),
                                tls_verify: Some(true),
                                ssl_certs: Some(SslCertConfig {
                                    ca_cert_path: Some(ca_cert_path.clone()),
                                    client_cert_path: Some(client_cert_path.clone()),
                                    client_key_path: Some(client_key_path.clone()),
                                    client_key_password: Some(wrong_pw.into()),
                                }),
                            })
                            .await
                            .err()
                            .expect("wrong client key passphrase must fail");
                            assert_eq!(bad_pw.kind, ErrorKind::TlsCertificate);
                            assert!(!bad_pw.message.contains(wrong_pw));
                        }

                        let (mut mtls_session, _) = open(&RedisConnectInput::Params {
                            ssh_tunnel: None,
                            host: tls_parsed.host_str().unwrap().to_owned(),
                            port: tls_parsed.port(),
                            db: Some(0),
                            username: None,
                            password: tls_pass,
                            tls: Some(true),
                            tls_verify: Some(true),
                            ssl_certs: Some(SslCertConfig {
                                ca_cert_path: Some(ca_cert_path.clone()),
                                client_cert_path: Some(client_cert_path.clone()),
                                client_key_path: Some(client_key_path.clone()),
                                client_key_password: key_pass,
                            }),
                        })
                        .await
                        .expect("Redis TLS + mTLS with encrypted key must succeed");
                        assert!(mtls_session.info().tls_active);
                        assert!(mtls_session.info().tls_verified);
                        assert_eq!(
                            mtls_session.info().ssl_certs,
                            Some(SslCertSummary {
                                ca_cert_path: Some(ca_cert_path),
                                client_cert_path: Some(client_cert_path),
                                client_key_path: Some(client_key_path),
                            })
                        );
                        assert_eq!(mtls_session.execute("PING").await.unwrap().formatted, "PONG");
                        let _ = mtls_session.switch_database("1").await.unwrap();
                        assert_eq!(mtls_session.info().db, 1);
                        assert!(mtls_session.info().ssl_certs.is_some());
                        drop(mtls_session);
                    }
                }

                // Unverified TLS when tlsVerify: false
                let (insec_session, _) = open(&RedisConnectInput::Uri {
                    ssh_tunnel: None,
                    uri: tls_url,
                    tls_verify: Some(false),
                    ssl_certs: None,
                })
                .await
                .expect("unverified Redis TLS should succeed");
                assert!(insec_session.info().tls_active);
                assert!(!insec_session.info().tls_verified);
            }

            // 6. Query timeout test (non-intrusive BLPOP on nonexistent key with 1s timeout)
            session.set_query_timeout(Duration::from_secs(1));
            let to_err = session
                .execute("BLPOP __dbgate_timeout_nonexistent__ 5")
                .await
                .unwrap_err();
            assert_eq!(to_err.kind, ErrorKind::Timeout);
            assert!(to_err.disconnected);
            assert!(session.is_closed());
        });
    }

    #[test]
    #[ignore = "requires DBGATE_REDIS_TEST_URL pointing to a live Redis server"]
    fn live_redis_key_mutations() {
        crate::block_on(async {
            let plain_url = std::env::var("DBGATE_REDIS_TEST_URL")
                .expect("Set DBGATE_REDIS_TEST_URL=redis://:pass@127.0.0.1:56379/0");

            let (mut session, _) = open(&RedisConnectInput::Uri {
                ssh_tunnel: None,
                uri: plain_url,
                tls_verify: None,
                ssl_certs: None,
            })
            .await
            .expect("Redis connect for mutation tests should succeed");

            let prefix = format!("__dbgate_mut_{}", std::process::id());
            let k_str = format!("{prefix}:str");
            let k_hash = format!("{prefix}:hash");
            let k_list = format!("{prefix}:list");
            let k_set = format!("{prefix}:set");
            let k_zset = format!("{prefix}:zset");

            // 1. string_set (EX -> KEEPTTL -> PERSIST) + invalid TTL validation + set_ttl
            let p1 = session
                .mutate_key(&RedisKeyMutationInput::StringSet {
                    key: k_str.clone(),
                    value: "초기값".into(),
                    ttl_seconds: Some(120),
                })
                .await
                .unwrap();
            assert_eq!(p1.string_value.as_deref(), Some("초기값"));
            assert!(p1.ttl_seconds.is_some_and(|t| t > 0 && t <= 120));

            let p2 = session
                .mutate_key(&RedisKeyMutationInput::StringSet {
                    key: k_str.clone(),
                    value: "유지된TTL".into(),
                    ttl_seconds: None,
                })
                .await
                .unwrap();
            assert_eq!(p2.string_value.as_deref(), Some("유지된TTL"));
            assert!(p2.ttl_seconds.is_some_and(|t| t > 0));

            let p3 = session
                .mutate_key(&RedisKeyMutationInput::StringSet {
                    key: k_str.clone(),
                    value: "영구값".into(),
                    ttl_seconds: Some(-1),
                })
                .await
                .unwrap();
            assert_eq!(p3.string_value.as_deref(), Some("영구값"));
            assert_eq!(p3.ttl_seconds, None);

            let bad_ttl = session
                .mutate_key(&RedisKeyMutationInput::SetTtl {
                    key: k_str.clone(),
                    ttl_seconds: 0,
                })
                .await
                .unwrap_err();
            assert_eq!(bad_ttl.kind, ErrorKind::Validation);
            assert!(!bad_ttl.disconnected);

            let p4 = session
                .mutate_key(&RedisKeyMutationInput::SetTtl {
                    key: k_str.clone(),
                    ttl_seconds: 90,
                })
                .await
                .unwrap();
            assert!(p4.ttl_seconds.is_some_and(|t| t > 0 && t <= 90));

            let p5 = session
                .mutate_key(&RedisKeyMutationInput::SetTtl {
                    key: k_str.clone(),
                    ttl_seconds: -1,
                })
                .await
                .unwrap();
            assert_eq!(p5.ttl_seconds, None);

            // 2. hash_set (add, update, rename via MULTI/EXEC, duplicate rename guard, WRONGTYPE guard, hash_delete)
            let h1 = session
                .mutate_key(&RedisKeyMutationInput::HashSet {
                    key: k_hash.clone(),
                    field: "f1".into(),
                    value: "v1".into(),
                    original_field: None,
                })
                .await
                .unwrap();
            assert_eq!(h1.key_type, "hash");
            assert!(h1.rows.iter().any(|r| r[0] == "f1" && r[1] == "v1"));

            // string_set on a hash key MUST return WRONGTYPE instead of clobbering the hash!
            let wt = session
                .mutate_key(&RedisKeyMutationInput::StringSet {
                    key: k_hash.clone(),
                    value: "clobber".into(),
                    ttl_seconds: None,
                })
                .await
                .unwrap_err();
            assert_eq!(wt.kind, ErrorKind::RedisCommand);
            assert_eq!(wt.code.as_deref(), Some("WRONGTYPE"));

            let _ = session
                .mutate_key(&RedisKeyMutationInput::HashSet {
                    key: k_hash.clone(),
                    field: "f2".into(),
                    value: "v2".into(),
                    original_field: None,
                })
                .await
                .unwrap();
            // Rename onto existing field -> Validation error
            let dup_rename = session
                .mutate_key(&RedisKeyMutationInput::HashSet {
                    key: k_hash.clone(),
                    field: "f2".into(),
                    value: "v1_renamed".into(),
                    original_field: Some("f1".into()),
                })
                .await
                .unwrap_err();
            assert_eq!(dup_rename.kind, ErrorKind::Validation);

            // Rename f1 -> f1_new succeeds atomically
            let h2 = session
                .mutate_key(&RedisKeyMutationInput::HashSet {
                    key: k_hash.clone(),
                    field: "f1_new".into(),
                    value: "v1_updated".into(),
                    original_field: Some("f1".into()),
                })
                .await
                .unwrap();
            assert!(!h2.rows.iter().any(|r| r[0] == "f1"));
            assert!(h2.rows.iter().any(|r| r[0] == "f1_new" && r[1] == "v1_updated"));

            let h3 = session
                .mutate_key(&RedisKeyMutationInput::HashDelete {
                    key: k_hash.clone(),
                    field: "f2".into(),
                })
                .await
                .unwrap();
            assert!(!h3.rows.iter().any(|r| r[0] == "f2"));

            // 3. list_push (tail + head) & list_set (valid + negative index guard)
            let _ = session
                .mutate_key(&RedisKeyMutationInput::ListPush {
                    key: k_list.clone(),
                    value: "second".into(),
                    position: Some(RedisListPushPosition::Tail),
                })
                .await
                .unwrap();
            let l1 = session
                .mutate_key(&RedisKeyMutationInput::ListPush {
                    key: k_list.clone(),
                    value: "first".into(),
                    position: Some(RedisListPushPosition::Head),
                })
                .await
                .unwrap();
            assert_eq!(l1.rows, vec![vec!["0", "first"], vec!["1", "second"]]);

            let l2 = session
                .mutate_key(&RedisKeyMutationInput::ListSet {
                    key: k_list.clone(),
                    index: 1,
                    value: "두 번째".into(),
                    expected_value: None,
                })
                .await
                .unwrap();
            assert_eq!(l2.rows[1][1], "두 번째");

            let bad_idx = session
                .mutate_key(&RedisKeyMutationInput::ListSet {
                    key: k_list.clone(),
                    index: -1,
                    value: "x".into(),
                    expected_value: None,
                })
                .await
                .unwrap_err();
            assert_eq!(bad_idx.kind, ErrorKind::Validation);

            // 3b. Atomic List CAS (matching, concurrent LPOP shift, empty string, type replaced by String)
            let k_list_cas = format!("{prefix}:list_cas");
            let k_list_empty = format!("{prefix}:list_empty");
            let k_list_type = format!("{prefix}:list_type");

            let _ = session
                .execute(&format!("DEL {k_list_cas} {k_list_empty} {k_list_type}"))
                .await;
            let _ = session
                .mutate_key(&RedisKeyMutationInput::ListPush {
                    key: k_list_cas.clone(),
                    value: "A".into(),
                    position: Some(RedisListPushPosition::Tail),
                })
                .await
                .unwrap();
            let _ = session
                .mutate_key(&RedisKeyMutationInput::ListPush {
                    key: k_list_cas.clone(),
                    value: "B".into(),
                    position: Some(RedisListPushPosition::Tail),
                })
                .await
                .unwrap();

            // [A, B] -> expected "A" succeeds and updates index 0 to "A-edited"
            let cas_ok = session
                .mutate_key(&RedisKeyMutationInput::ListSet {
                    key: k_list_cas.clone(),
                    index: 0,
                    value: "A-edited".into(),
                    expected_value: Some("A".into()),
                })
                .await
                .unwrap();
            assert_eq!(cas_ok.rows, vec![vec!["0", "A-edited"], vec!["1", "B"]]);

            // Reset to [A, B], simulate concurrent LPOP -> [B], then CAS expecting "A" fails without touching "B"
            let _ = session
                .mutate_key(&RedisKeyMutationInput::ListSet {
                    key: k_list_cas.clone(),
                    index: 0,
                    value: "A".into(),
                    expected_value: Some("A-edited".into()),
                })
                .await
                .unwrap();
            let _ = session.execute(&format!("LPOP {k_list_cas}")).await.unwrap();

            let cas_shifted = session
                .mutate_key(&RedisKeyMutationInput::ListSet {
                    key: k_list_cas.clone(),
                    index: 0,
                    value: "A-edited".into(),
                    expected_value: Some("A".into()),
                })
                .await
                .unwrap_err();
            assert_eq!(cas_shifted.kind, ErrorKind::Validation);
            assert_eq!(
                cas_shifted.code.as_deref(),
                Some(REDIS_LIST_ITEM_CHANGED_CODE)
            );
            assert!(!cas_shifted.disconnected);
            let after_shift_preview = session.get_key(&k_list_cas).await.unwrap();
            assert_eq!(after_shift_preview.rows, vec![vec!["0", "B"]]);

            // Empty string element [""] -> mismatch fails, matching Some("") succeeds
            let _ = session
                .mutate_key(&RedisKeyMutationInput::ListPush {
                    key: k_list_empty.clone(),
                    value: "".into(),
                    position: Some(RedisListPushPosition::Tail),
                })
                .await
                .unwrap();
            let empty_mismatch = session
                .mutate_key(&RedisKeyMutationInput::ListSet {
                    key: k_list_empty.clone(),
                    index: 0,
                    value: "filled".into(),
                    expected_value: Some("other".into()),
                })
                .await
                .unwrap_err();
            assert_eq!(empty_mismatch.kind, ErrorKind::Validation);
            assert_eq!(
                empty_mismatch.code.as_deref(),
                Some(REDIS_LIST_ITEM_CHANGED_CODE)
            );
            let empty_ok = session
                .mutate_key(&RedisKeyMutationInput::ListSet {
                    key: k_list_empty.clone(),
                    index: 0,
                    value: "filled".into(),
                    expected_value: Some("".into()),
                })
                .await
                .unwrap();
            assert_eq!(empty_ok.rows, vec![vec!["0", "filled"]]);

            // Key replaced by String -> fails with REDIS_LIST_ITEM_CHANGED without modifying the String key
            let _ = session
                .mutate_key(&RedisKeyMutationInput::StringSet {
                    key: k_list_type.clone(),
                    value: "keep-string".into(),
                    ttl_seconds: None,
                })
                .await
                .unwrap();
            let type_changed = session
                .mutate_key(&RedisKeyMutationInput::ListSet {
                    key: k_list_type.clone(),
                    index: 0,
                    value: "overwrite".into(),
                    expected_value: Some("keep-string".into()),
                })
                .await
                .unwrap_err();
            assert_eq!(type_changed.kind, ErrorKind::Validation);
            assert_eq!(
                type_changed.code.as_deref(),
                Some(REDIS_LIST_ITEM_CHANGED_CODE)
            );
            let str_untouched = session.get_key(&k_list_type).await.unwrap();
            assert_eq!(str_untouched.key_type, "string");
            assert_eq!(str_untouched.string_value.as_deref(), Some("keep-string"));

            // Also exercise WATCH/MULTI/EXEC fallback directly against live Redis
            let watch_ok = session
                .list_set_cas_watch(&k_list_cas, 0, "B", "B-via-watch")
                .await
                .unwrap();
            assert!(watch_ok);
            let watch_mismatch = session
                .list_set_cas_watch(&k_list_cas, 0, "B", "B-stale")
                .await
                .unwrap();
            assert!(!watch_mismatch);
            let watch_after = session.get_key(&k_list_cas).await.unwrap();
            assert_eq!(watch_after.rows, vec![vec!["0", "B-via-watch"]]);

            // 4. set_add & set_remove
            let s1 = session
                .mutate_key(&RedisKeyMutationInput::SetAdd {
                    key: k_set.clone(),
                    member: "멤버A".into(),
                })
                .await
                .unwrap();
            assert!(s1.rows.iter().any(|r| r[0] == "멤버A"));

            let s2 = session
                .mutate_key(&RedisKeyMutationInput::SetRemove {
                    key: k_set.clone(),
                    member: "멤버A".into(),
                })
                .await
                .unwrap();
            assert!(!s2.exists);

            // 5. zset_add (add, update, non-finite guard) & zset_remove
            let bad_score = session
                .mutate_key(&RedisKeyMutationInput::ZsetAdd {
                    key: k_zset.clone(),
                    member: "m".into(),
                    score: f64::NAN,
                })
                .await
                .unwrap_err();
            assert_eq!(bad_score.kind, ErrorKind::Validation);

            let z1 = session
                .mutate_key(&RedisKeyMutationInput::ZsetAdd {
                    key: k_zset.clone(),
                    member: "박영희".into(),
                    score: 42.5,
                })
                .await
                .unwrap();
            assert!(z1.rows.iter().any(|r| r[0] == "박영희" && r[1] == "42.5"));

            let z2 = session
                .mutate_key(&RedisKeyMutationInput::ZsetAdd {
                    key: k_zset.clone(),
                    member: "박영희".into(),
                    score: 99.0,
                })
                .await
                .unwrap();
            assert!(z2.rows.iter().any(|r| r[0] == "박영희" && r[1] == "99"));

            let z3 = session
                .mutate_key(&RedisKeyMutationInput::ZsetRemove {
                    key: k_zset.clone(),
                    member: "박영희".into(),
                })
                .await
                .unwrap();
            assert!(!z3.exists);

            // Cleanup temporary keys
            let _ = session
                .execute(&format!(
                    "DEL {k_str} {k_hash} {k_list} {k_list_cas} {k_list_empty} {k_list_type} {k_set} {k_zset}"
                ))
                .await;
        });
    }

    #[test]
    fn redis_list_set_input_deserializes_expected_value_optionally() {
        let without_expected: RedisKeyMutationInput = serde_json::from_str(
            r#"{"op":"list_set","key":"jobs:q","index":0,"value":"updated"}"#,
        )
        .unwrap();
        match without_expected {
            RedisKeyMutationInput::ListSet {
                key,
                index,
                value,
                expected_value,
            } => {
                assert_eq!(key, "jobs:q");
                assert_eq!(index, 0);
                assert_eq!(value, "updated");
                assert_eq!(expected_value, None);
            }
            other => panic!("expected ListSet, got {other:?}"),
        }

        let with_expected: RedisKeyMutationInput = serde_json::from_str(
            r#"{"op":"list_set","key":"jobs:q","index":2,"value":"updated","expectedValue":"orig"}"#,
        )
        .unwrap();
        match with_expected {
            RedisKeyMutationInput::ListSet {
                key,
                index,
                value,
                expected_value,
            } => {
                assert_eq!(key, "jobs:q");
                assert_eq!(index, 2);
                assert_eq!(value, "updated");
                assert_eq!(expected_value.as_deref(), Some("orig"));
            }
            other => panic!("expected ListSet, got {other:?}"),
        }

        let with_empty_expected: RedisKeyMutationInput = serde_json::from_str(
            r#"{"op":"list_set","key":"jobs:q","index":0,"value":"filled","expectedValue":""}"#,
        )
        .unwrap();
        match with_empty_expected {
            RedisKeyMutationInput::ListSet { expected_value, .. } => {
                assert_eq!(expected_value.as_deref(), Some(""));
            }
            other => panic!("expected ListSet, got {other:?}"),
        }
    }

    #[test]
    fn redis_scan_response_serializes_db_size_known_and_defaults_true() {
        let resp = RedisScanResponse {
            keys: vec![RedisKeyEntry {
                key: "k1".into(),
                key_type: "string".into(),
                ttl_seconds: Some(30),
            }],
            cursor: 0,
            has_more: false,
            db_size: 12,
            db_size_known: false,
        };
        let serialized = serde_json::to_value(&resp).unwrap();
        assert_eq!(serialized["dbSize"], 12);
        assert_eq!(serialized["dbSizeKnown"], false);

        let without_field: RedisScanResponse = serde_json::from_str(
            r#"{"keys":[],"cursor":0,"hasMore":false,"dbSize":5}"#,
        )
        .unwrap();
        assert_eq!(without_field.db_size, 5);
        assert!(without_field.db_size_known);
    }

    #[test]
    fn is_eval_disallowed_error_matches_only_eval_disallowed_command_errors() {
        assert!(is_eval_disallowed_error(&CommandError::redis_command(
            Some("NOPERM".into()),
            "this user has no permissions to run the 'eval' command",
        )));
        assert!(is_eval_disallowed_error(&CommandError::redis_command(
            Some("ERR".into()),
            "unknown command 'EVAL', with args beginning with: 'local'",
        )));
        assert!(is_eval_disallowed_error(&CommandError::redis_command(
            Some("ERR".into()),
            "Lua scripting is disabled",
        )));
        assert!(is_eval_disallowed_error(&CommandError::redis_command(
            Some("ERR".into()),
            "command 'eval' is not allowed",
        )));

        // Non-EVAL command errors and connection/timeout errors must NOT trigger fallback
        assert!(!is_eval_disallowed_error(&CommandError::redis_command(
            Some("NOPERM".into()),
            "this user has no permissions to run the 'lset' command",
        )));
        assert!(!is_eval_disallowed_error(&CommandError::redis_command(
            Some("NOPERM".into()),
            "No permissions to access a key",
        )));
        assert!(!is_eval_disallowed_error(&CommandError::redis_command(
            Some("ERR".into()),
            "Error running script (call to f_123): @user_script:1: -NOPERM this user has no permissions to run the 'lset' command",
        )));
        assert!(!is_eval_disallowed_error(&CommandError::redis_command(
            Some("WRONGTYPE".into()),
            "Operation against a key holding the wrong kind of value",
        )));
        assert!(!is_eval_disallowed_error(&CommandError::timeout(
            "eval timed out",
        )));
        assert!(!is_eval_disallowed_error(&CommandError::connection_closed(
            None,
            "eval connection closed",
        )));
    }

    #[test]
    fn redis_list_set_cas_watch_fallback_and_scan_dbsize_known_handling() {
        use std::io::{BufRead, BufReader, Read, Write};
        use std::net::TcpListener;

        fn read_resp_command(reader: &mut BufReader<std::net::TcpStream>) -> Option<Vec<String>> {
            let mut line = String::new();
            if reader.read_line(&mut line).ok()? == 0 {
                return None;
            }
            let count: usize = line.trim().strip_prefix('*')?.parse().ok()?;
            let mut args = Vec::with_capacity(count);
            for _ in 0..count {
                line.clear();
                if reader.read_line(&mut line).ok()? == 0 {
                    return None;
                }
                let len: usize = line.trim().strip_prefix('$')?.parse().ok()?;
                let mut buf = vec![0u8; len + 2];
                reader.read_exact(&mut buf).ok()?;
                args.push(String::from_utf8_lossy(&buf[..len]).into_owned());
            }
            Some(args)
        }

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let Ok((stream, _)) = listener.accept() else {
                return;
            };
            let mut writer = stream.try_clone().unwrap();
            let mut reader = BufReader::new(stream);
            let mut watched_key = String::new();
            let mut in_multi = false;
            let mut scan_calls = 0usize;

            while let Some(args) = read_resp_command(&mut reader) {
                let cmd = args[0].to_ascii_uppercase();
                let key = args.get(1).map(String::as_str).unwrap_or("");
                match cmd.as_str() {
                    "INFO" => {
                        let body = "redis_version:7.4.0\r\n";
                        let _ = write!(writer, "${}\r\n{}\r\n", body.len(), body);
                    }
                    "CONFIG" => {
                        let _ = writer.write_all(b"*2\r\n$9\r\ndatabases\r\n$2\r\n16\r\n");
                    }
                    "SCAN" => {
                        scan_calls += 1;
                        if scan_calls <= 2 {
                            let _ = writer.write_all(b"*2\r\n$1\r\n0\r\n*1\r\n$5\r\nk:one\r\n");
                        } else {
                            let _ = writer.write_all(b"*2\r\n$1\r\n0\r\n*0\r\n");
                        }
                    }
                    "DBSIZE" => {
                        if scan_calls == 1 {
                            let _ = writer.write_all(b":42\r\n");
                        } else {
                            let _ = writer.write_all(
                                b"-NOPERM User has no permissions to run the 'dbsize' command\r\n",
                            );
                        }
                    }
                    "EVAL" => {
                        let _ = writer.write_all(
                            b"-NOPERM this user has no permissions to run the 'eval' command\r\n",
                        );
                    }
                    "WATCH" => {
                        watched_key = key.to_owned();
                        let _ = writer.write_all(b"+OK\r\n");
                    }
                    "UNWATCH" => {
                        watched_key.clear();
                        let _ = writer.write_all(b"+OK\r\n");
                    }
                    "TYPE" => {
                        if key == "str_key" {
                            let _ = writer.write_all(b"+string\r\n");
                        } else {
                            let _ = writer.write_all(b"+list\r\n");
                        }
                    }
                    "TTL" => {
                        let _ = writer.write_all(b":-1\r\n");
                    }
                    "LINDEX" => {
                        if key == "empty_list" {
                            let _ = writer.write_all(b"$0\r\n\r\n");
                        } else if key == "abort_list" || key == "ok_list" {
                            let _ = writer.write_all(b"$1\r\nA\r\n");
                        } else {
                            let _ = writer.write_all(b"$-1\r\n");
                        }
                    }
                    "MULTI" => {
                        in_multi = true;
                        let _ = writer.write_all(b"+OK\r\n");
                    }
                    "LSET" if in_multi => {
                        let _ = writer.write_all(b"+QUEUED\r\n");
                    }
                    "EXEC" => {
                        in_multi = false;
                        if watched_key == "abort_list" {
                            let _ = writer.write_all(b"$-1\r\n");
                        } else {
                            let _ = writer.write_all(b"*1\r\n+OK\r\n");
                        }
                        watched_key.clear();
                    }
                    "LLEN" => {
                        let _ = writer.write_all(b":1\r\n");
                    }
                    "LRANGE" => {
                        let _ = writer.write_all(b"*1\r\n$7\r\nupdated\r\n");
                    }
                    _ => {
                        let _ = writer.write_all(b"+OK\r\n");
                    }
                }
                let _ = writer.flush();
            }
        });

        crate::block_on(async {
            let (session, initial_scan) = open(&RedisConnectInput::Params {
                host: "127.0.0.1".into(),
                port: Some(port),
                db: Some(0),
                username: None,
                password: None,
                tls: Some(false),
                tls_verify: None,
                ssl_certs: None,
                ssh_tunnel: None,
            })
            .await
            .unwrap();
            assert_eq!(initial_scan.db_size, 42);
            assert!(initial_scan.db_size_known);
            assert_eq!(session.info().db_size, 42);

            // Second scan (non-empty keys) with DBSIZE NOPERM must NOT overwrite cached db_size 42
            let filtered_non_empty = session.scan(Some("k:*"), Some(0), Some(10)).await.unwrap();
            assert!(!filtered_non_empty.db_size_known);
            assert_eq!(filtered_non_empty.db_size, 1);
            assert_eq!(session.info().db_size, 42);

            // Third scan (empty keys) with DBSIZE NOPERM must NOT overwrite cached db_size 42
            let filtered_empty = session.scan(Some("none:*"), Some(0), Some(10)).await.unwrap();
            assert!(!filtered_empty.db_size_known);
            assert_eq!(filtered_empty.db_size, 0);
            assert_eq!(session.info().db_size, 42);

            // EVAL NOPERM falls back to WATCH/MULTI/EXEC and succeeds on matching value
            let ok_preview = session
                .mutate_key(&RedisKeyMutationInput::ListSet {
                    key: "ok_list".into(),
                    index: 0,
                    value: "updated".into(),
                    expected_value: Some("A".into()),
                })
                .await
                .unwrap();
            assert_eq!(ok_preview.rows, vec![vec!["0", "updated"]]);

            // Empty string element matches expected_value = Some("") via WATCH fallback
            let empty_ok = session
                .mutate_key(&RedisKeyMutationInput::ListSet {
                    key: "empty_list".into(),
                    index: 0,
                    value: "updated".into(),
                    expected_value: Some("".into()),
                })
                .await
                .unwrap();
            assert_eq!(empty_ok.rows, vec![vec!["0", "updated"]]);

            // Concurrent WATCH abort (EXEC returns Nil) maps to REDIS_LIST_ITEM_CHANGED
            let abort_err = session
                .mutate_key(&RedisKeyMutationInput::ListSet {
                    key: "abort_list".into(),
                    index: 0,
                    value: "updated".into(),
                    expected_value: Some("A".into()),
                })
                .await
                .unwrap_err();
            assert_eq!(abort_err.kind, ErrorKind::Validation);
            assert_eq!(abort_err.code.as_deref(), Some(REDIS_LIST_ITEM_CHANGED_CODE));

            // Type changed to string maps to REDIS_LIST_ITEM_CHANGED via UNWATCH
            let type_err = session
                .mutate_key(&RedisKeyMutationInput::ListSet {
                    key: "str_key".into(),
                    index: 0,
                    value: "updated".into(),
                    expected_value: Some("A".into()),
                })
                .await
                .unwrap_err();
            assert_eq!(type_err.kind, ErrorKind::Validation);
            assert_eq!(type_err.code.as_deref(), Some(REDIS_LIST_ITEM_CHANGED_CODE));

            drop(session);
        });
        let _ = server.join();
    }

    #[test]
    fn decode_redis_bytes_single_alloc_hex_and_large_bulk_truncation() {
        let bin = vec![0x00u8, 0x0a, 0xff, 0xde, 0xad, 0xbe, 0xef];
        let (text, is_bin) = decode_redis_bytes(&bin, false);
        assert!(is_bin);
        assert_eq!(text, "<binary 7 bytes> 00 0a ff de ad be ef");

        let large_bin: Vec<u8> = (0..5000).map(|i| (i % 256) as u8).collect();
        let (large_text, is_large_bin) = decode_redis_bytes(&large_bin, false);
        assert!(is_large_bin);
        assert!(large_text.starts_with("<binary 5000 bytes> 00 01 02 03"));
        assert!(large_text.ends_with(" …"));

        // Over-4 MiB BulkString UTF-8 payload truncates cleanly on a UTF-8 char boundary without full copy
        let mut huge_utf8 = "가".repeat((MAX_PREVIEW_BYTES / 3) + 100);
        let huge_bytes = huge_utf8.as_bytes().to_vec();
        huge_utf8.clear();
        let res = format_redis_value(Value::BulkString(huge_bytes), 1, 0).unwrap();
        assert!(res.truncated);
        assert_eq!(res.truncation_reason, Some(TruncationReason::Bytes));
        assert_eq!(res.current_db, 0);
        assert!(res.formatted.len() <= MAX_PREVIEW_BYTES);
        assert!(res.formatted.chars().all(|c| c == '가'));
    }

    fn read_mock_resp_command(
        reader: &mut std::io::BufReader<std::net::TcpStream>,
    ) -> Option<Vec<String>> {
        use std::io::{BufRead, Read};

        let mut line = String::new();
        if reader.read_line(&mut line).ok()? == 0 {
            return None;
        }
        let count: usize = line.trim().strip_prefix('*')?.parse().ok()?;
        let mut args = Vec::with_capacity(count);
        for _ in 0..count {
            line.clear();
            if reader.read_line(&mut line).ok()? == 0 {
                return None;
            }
            let len: usize = line.trim().strip_prefix('$')?.parse().ok()?;
            let mut buf = vec![0u8; len + 2];
            reader.read_exact(&mut buf).ok()?;
            args.push(String::from_utf8_lossy(&buf[..len]).into_owned());
        }
        Some(args)
    }

    #[test]
    fn redis_list_set_cas_watch_serializes_concurrent_session_requests() {
        use std::io::{BufReader, Write};
        use std::net::TcpListener;
        use std::sync::atomic::AtomicUsize;
        use std::sync::Mutex;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();

        let (lindex_a_tx_b, lindex_a_rx_b) = tokio::sync::oneshot::channel::<()>();
        let (lindex_a_tx_c, lindex_a_rx_c) = tokio::sync::oneshot::channel::<()>();
        let (peer_b_started_tx, peer_b_started_rx) = std::sync::mpsc::channel::<()>();
        let (peer_c_started_tx, peer_c_started_rx) = std::sync::mpsc::channel::<()>();

        let violations = Arc::new(Mutex::new(Vec::<String>::new()));
        let exec_count = Arc::new(AtomicUsize::new(0));
        let unwatch_count = Arc::new(AtomicUsize::new(0));
        let rpush_count = Arc::new(AtomicUsize::new(0));

        let violations_srv = Arc::clone(&violations);
        let exec_srv = Arc::clone(&exec_count);
        let unwatch_srv = Arc::clone(&unwatch_count);
        let rpush_srv = Arc::clone(&rpush_count);

        let server = std::thread::spawn(move || {
            let Ok((stream, _)) = listener.accept() else {
                return;
            };
            let mut writer = stream.try_clone().unwrap();
            let mut reader = BufReader::new(stream);
            let mut active_watch_key: Option<String> = None;
            let mut in_multi = false;
            let mut pending_lset: Option<(String, String)> = None;
            let mut list_a_val = "A".to_owned();
            let mut list_c_vals: Vec<String> = Vec::new();
            let mut lindex_a_tx_b = Some(lindex_a_tx_b);
            let mut lindex_a_tx_c = Some(lindex_a_tx_c);

            while let Some(args) = read_mock_resp_command(&mut reader) {
                let cmd = args[0].to_ascii_uppercase();
                let key = args.get(1).map(String::as_str).unwrap_or("");

                if let Some(ref wk) = active_watch_key {
                    let allowed = match cmd.as_str() {
                        "TYPE" | "LINDEX" | "LSET" => key == wk.as_str(),
                        "MULTI" | "EXEC" | "DISCARD" | "UNWATCH" => true,
                        _ => false,
                    };
                    if !allowed {
                        violations_srv.lock().unwrap().push(format!(
                            "interleaved command {args:?} while WATCH active on {wk}"
                        ));
                    }
                }

                match cmd.as_str() {
                    "INFO" => {
                        let body = "redis_version:7.4.0\r\n";
                        let _ = write!(writer, "${}\r\n{}\r\n", body.len(), body);
                    }
                    "CONFIG" => {
                        let _ = writer.write_all(b"*2\r\n$9\r\ndatabases\r\n$2\r\n16\r\n");
                    }
                    "SCAN" => {
                        let _ = writer.write_all(b"*2\r\n$1\r\n0\r\n*0\r\n");
                    }
                    "DBSIZE" => {
                        let _ = writer.write_all(b":3\r\n");
                    }
                    "EVAL" => {
                        let _ = writer.write_all(
                            b"-NOPERM this user has no permissions to run the 'eval' command\r\n",
                        );
                    }
                    "WATCH" => {
                        active_watch_key = Some(key.to_owned());
                        let _ = writer.write_all(b"+OK\r\n");
                    }
                    "UNWATCH" => {
                        unwatch_srv.fetch_add(1, Ordering::SeqCst);
                        active_watch_key = None;
                        in_multi = false;
                        pending_lset = None;
                        let _ = writer.write_all(b"+OK\r\n");
                    }
                    "DISCARD" => {
                        active_watch_key = None;
                        in_multi = false;
                        pending_lset = None;
                        let _ = writer.write_all(b"+OK\r\n");
                    }
                    "TYPE" => {
                        let _ = writer.write_all(b"+list\r\n");
                    }
                    "TTL" => {
                        let _ = writer.write_all(b":-1\r\n");
                    }
                    "LINDEX" => {
                        if key == "listA" {
                            if let Some(tx) = lindex_a_tx_b.take() {
                                let _ = tx.send(());
                            }
                            if let Some(tx) = lindex_a_tx_c.take() {
                                let _ = tx.send(());
                            }
                            let _ = peer_b_started_rx.recv_timeout(Duration::from_secs(2));
                            let _ = peer_c_started_rx.recv_timeout(Duration::from_secs(2));
                            // Hold listA's WATCH transaction open briefly so concurrent tasks
                            // definitely queue against conn_tx_lock (and would interleave if unlocked).
                            std::thread::sleep(Duration::from_millis(60));
                            let _ = write!(writer, "${}\r\n{}\r\n", list_a_val.len(), list_a_val);
                        } else if key == "listB" {
                            let val = "B-changed";
                            let _ = write!(writer, "${}\r\n{}\r\n", val.len(), val);
                        } else {
                            let _ = writer.write_all(b"$-1\r\n");
                        }
                    }
                    "MULTI" => {
                        in_multi = true;
                        let _ = writer.write_all(b"+OK\r\n");
                    }
                    "LSET" if in_multi => {
                        let new_val = args.get(3).cloned().unwrap_or_default();
                        pending_lset = Some((key.to_owned(), new_val));
                        let _ = writer.write_all(b"+QUEUED\r\n");
                    }
                    "EXEC" => {
                        exec_srv.fetch_add(1, Ordering::SeqCst);
                        if let Some((k, v)) = pending_lset.take() {
                            if k == "listA" {
                                list_a_val = v;
                            }
                        }
                        in_multi = false;
                        active_watch_key = None;
                        let _ = writer.write_all(b"*1\r\n+OK\r\n");
                    }
                    "RPUSH" => {
                        rpush_srv.fetch_add(1, Ordering::SeqCst);
                        if key == "listC" {
                            list_c_vals.push(args.get(2).cloned().unwrap_or_default());
                        }
                        let _ = write!(writer, ":{}\r\n", list_c_vals.len());
                    }
                    "LLEN" => {
                        let len = if key == "listC" {
                            list_c_vals.len()
                        } else {
                            1
                        };
                        let _ = write!(writer, ":{len}\r\n");
                    }
                    "LRANGE" => {
                        if key == "listA" {
                            let _ = write!(
                                writer,
                                "*1\r\n${}\r\n{}\r\n",
                                list_a_val.len(),
                                list_a_val
                            );
                        } else if key == "listC" {
                            let _ = write!(writer, "*{}\r\n", list_c_vals.len());
                            for item in &list_c_vals {
                                let _ = write!(writer, "${}\r\n{}\r\n", item.len(), item);
                            }
                        } else {
                            let _ = writer.write_all(b"*0\r\n");
                        }
                    }
                    _ => {
                        let _ = writer.write_all(b"+OK\r\n");
                    }
                }
                let _ = writer.flush();
            }
        });

        crate::block_on(async {
            let (session, _) = open(&RedisConnectInput::Params {
                host: "127.0.0.1".into(),
                port: Some(port),
                db: Some(0),
                username: None,
                password: None,
                tls: Some(false),
                tls_verify: None,
                ssl_certs: None,
                ssh_tunnel: None,
            })
            .await
            .unwrap();
            let session = Arc::new(session);

            let input_a = RedisKeyMutationInput::ListSet {
                key: "listA".into(),
                index: 0,
                value: "A-edited".into(),
                expected_value: Some("A".into()),
            };
            let input_b = RedisKeyMutationInput::ListSet {
                key: "listB".into(),
                index: 0,
                value: "B-edited".into(),
                expected_value: Some("B".into()),
            };
            let input_c = RedisKeyMutationInput::ListPush {
                key: "listC".into(),
                value: "x".into(),
                position: Some(RedisListPushPosition::Tail),
            };

            let s_a = Arc::clone(&session);
            let s_b = Arc::clone(&session);
            let s_c = Arc::clone(&session);

            let (res_a, res_b, res_c) = tokio::join!(
                async move { s_a.mutate_key(&input_a).await },
                async move {
                    let _ = lindex_a_rx_b.await;
                    let _ = peer_b_started_tx.send(());
                    s_b.mutate_key(&input_b).await
                },
                async move {
                    let _ = lindex_a_rx_c.await;
                    let _ = peer_c_started_tx.send(());
                    s_c.mutate_key(&input_c).await
                },
            );

            let preview_a = res_a.expect("listA CAS should succeed cleanly");
            assert_eq!(preview_a.rows, vec![vec!["0", "A-edited"]]);

            let err_b = res_b.expect_err("listB CAS mismatch should fail with conflict");
            assert_eq!(err_b.kind, ErrorKind::Validation);
            assert_eq!(err_b.code.as_deref(), Some(REDIS_LIST_ITEM_CHANGED_CODE));
            assert!(!err_b.disconnected);

            let preview_c = res_c.expect("listC RPUSH should succeed cleanly");
            assert_eq!(preview_c.rows, vec![vec!["0", "x"]]);
            assert!(!session.is_closed());

            drop(session);
        });
        let _ = server.join();

        let recorded_violations = violations.lock().unwrap();
        assert!(
            recorded_violations.is_empty(),
            "expected zero interleaved commands during WATCH..EXEC, got: {recorded_violations:?}"
        );
        assert_eq!(exec_count.load(Ordering::SeqCst), 1);
        assert_eq!(unwatch_count.load(Ordering::SeqCst), 1);
        assert_eq!(rpush_count.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn redis_list_set_cas_watch_drop_marks_session_closed_and_blocks_subsequent_commands() {
        use std::io::{BufReader, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (lindex_tx, lindex_rx) = tokio::sync::oneshot::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();

        let server = std::thread::spawn(move || {
            let Ok((stream, _)) = listener.accept() else {
                return;
            };
            let mut writer = stream.try_clone().unwrap();
            let mut reader = BufReader::new(stream);
            let mut lindex_tx = Some(lindex_tx);

            while let Some(args) = read_mock_resp_command(&mut reader) {
                let cmd = args[0].to_ascii_uppercase();
                match cmd.as_str() {
                    "INFO" => {
                        let body = "redis_version:7.4.0\r\n";
                        let _ = write!(writer, "${}\r\n{}\r\n", body.len(), body);
                    }
                    "CONFIG" => {
                        let _ = writer.write_all(b"*2\r\n$9\r\ndatabases\r\n$2\r\n16\r\n");
                    }
                    "SCAN" => {
                        let _ = writer.write_all(b"*2\r\n$1\r\n0\r\n*0\r\n");
                    }
                    "DBSIZE" => {
                        let _ = writer.write_all(b":1\r\n");
                    }
                    "EVAL" => {
                        let _ = writer.write_all(
                            b"-NOPERM this user has no permissions to run the 'eval' command\r\n",
                        );
                    }
                    "WATCH" => {
                        let _ = writer.write_all(b"+OK\r\n");
                    }
                    "TYPE" => {
                        let _ = writer.write_all(b"+list\r\n");
                    }
                    "LINDEX" => {
                        if let Some(tx) = lindex_tx.take() {
                            let _ = tx.send(());
                        }
                        let _ = release_rx.recv_timeout(Duration::from_secs(5));
                        let _ = writer.write_all(b"$1\r\nA\r\n");
                    }
                    _ => {
                        let _ = writer.write_all(b"+OK\r\n");
                    }
                }
                let _ = writer.flush();
            }
        });

        crate::block_on(async {
            let (session, _) = open(&RedisConnectInput::Params {
                host: "127.0.0.1".into(),
                port: Some(port),
                db: Some(0),
                username: None,
                password: None,
                tls: Some(false),
                tls_verify: None,
                ssl_certs: None,
                ssh_tunnel: None,
            })
            .await
            .unwrap();
            let session = Arc::new(session);

            let task_session = Arc::clone(&session);
            let handle = tokio::spawn(async move {
                task_session
                    .mutate_key(&RedisKeyMutationInput::ListSet {
                        key: "cancel_list".into(),
                        index: 0,
                        value: "updated".into(),
                        expected_value: Some("A".into()),
                    })
                    .await
            });

            // Wait until WATCH succeeded and LINDEX is in-flight before aborting the task.
            lindex_rx.await.unwrap();
            handle.abort();
            let join_err = handle.await.unwrap_err();
            assert!(join_err.is_cancelled());

            assert!(session.is_closed());
            let get_err = session.get_key("cancel_list").await.unwrap_err();
            assert_eq!(get_err.kind, ErrorKind::ConnectionClosed);
            assert!(get_err.disconnected);

            let scan_err = session.scan(None, Some(0), Some(10)).await.unwrap_err();
            assert_eq!(scan_err.kind, ErrorKind::ConnectionClosed);
            assert!(scan_err.disconnected);

            let _ = release_tx.send(());
            drop(session);
        });
        let _ = server.join();
    }

    #[test]
    fn redis_list_set_cas_watch_unwatch_error_marks_session_closed() {
        use std::io::{BufReader, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();

        let server = std::thread::spawn(move || {
            let Ok((stream, _)) = listener.accept() else {
                return;
            };
            let mut writer = stream.try_clone().unwrap();
            let mut reader = BufReader::new(stream);

            while let Some(args) = read_mock_resp_command(&mut reader) {
                let cmd = args[0].to_ascii_uppercase();
                match cmd.as_str() {
                    "INFO" => {
                        let body = "redis_version:7.4.0\r\n";
                        let _ = write!(writer, "${}\r\n{}\r\n", body.len(), body);
                    }
                    "CONFIG" => {
                        let _ = writer.write_all(b"*2\r\n$9\r\ndatabases\r\n$2\r\n16\r\n");
                    }
                    "SCAN" => {
                        let _ = writer.write_all(b"*2\r\n$1\r\n0\r\n*0\r\n");
                    }
                    "DBSIZE" => {
                        let _ = writer.write_all(b":0\r\n");
                    }
                    "EVAL" => {
                        let _ = writer.write_all(
                            b"-NOPERM this user has no permissions to run the 'eval' command\r\n",
                        );
                    }
                    "WATCH" => {
                        let _ = writer.write_all(b"+OK\r\n");
                    }
                    "TYPE" => {
                        let _ = writer.write_all(b"+string\r\n");
                    }
                    "UNWATCH" => {
                        let _ = writer.write_all(
                            b"-NOPERM this user has no permissions to run the 'unwatch' command\r\n",
                        );
                    }
                    _ => {
                        let _ = writer.write_all(b"+OK\r\n");
                    }
                }
                let _ = writer.flush();
            }
        });

        crate::block_on(async {
            let (session, _) = open(&RedisConnectInput::Params {
                host: "127.0.0.1".into(),
                port: Some(port),
                db: Some(0),
                username: None,
                password: None,
                tls: Some(false),
                tls_verify: None,
                ssl_certs: None,
                ssh_tunnel: None,
            })
            .await
            .unwrap();

            let err = session
                .list_set_cas_watch("str_key", 0, "A", "B")
                .await
                .unwrap_err();
            assert_eq!(err.kind, ErrorKind::ConnectionClosed);
            assert!(err.disconnected);
            assert!(session.is_closed());

            let next_err = session.get_key("str_key").await.unwrap_err();
            assert_eq!(next_err.kind, ErrorKind::ConnectionClosed);
            assert!(next_err.disconnected);
            drop(session);
        });
        let _ = server.join();
    }

    #[test]
    fn redis_db_size_known_tracks_dbsize_noperm_on_connect_and_switch_database() {
        use std::io::{BufReader, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();

        let server = std::thread::spawn(move || {
            let Ok((stream, _)) = listener.accept() else {
                return;
            };
            let mut writer = stream.try_clone().unwrap();
            let mut reader = BufReader::new(stream);
            let mut current_db = 0i64;
            let mut db0_scan_calls = 0usize;

            while let Some(args) = read_mock_resp_command(&mut reader) {
                let cmd = args[0].to_ascii_uppercase();
                let key = args.get(1).map(String::as_str).unwrap_or("");
                match cmd.as_str() {
                    "INFO" => {
                        let body = "redis_version:7.4.0\r\n";
                        let _ = write!(writer, "${}\r\n{}\r\n", body.len(), body);
                    }
                    "CONFIG" => {
                        let _ = writer.write_all(b"*2\r\n$9\r\ndatabases\r\n$2\r\n16\r\n");
                    }
                    "SELECT" => {
                        current_db = key.parse::<i64>().unwrap_or(0);
                        let _ = writer.write_all(b"+OK\r\n");
                    }
                    "DBSIZE" => {
                        let _ = writer.write_all(
                            b"-NOPERM User has no permissions to run the 'dbsize' command\r\n",
                        );
                    }
                    "SCAN" => {
                        let pattern = args.get(3).map(String::as_str).unwrap_or("*");
                        match current_db {
                            0 => {
                                db0_scan_calls += 1;
                                if db0_scan_calls <= MAX_SCAN_ROUNDTRIPS {
                                    // Non-zero cursor across the first scan page (`has_more = true`).
                                    let _ = writer
                                        .write_all(b"*2\r\n$1\r\n7\r\n*1\r\n$2\r\nk0\r\n");
                                } else {
                                    let _ = writer
                                        .write_all(b"*2\r\n$1\r\n0\r\n*1\r\n$2\r\nk1\r\n");
                                }
                            }
                            1 => {
                                // Complete unfiltered page 0 (`cursor == 0`) with 2 live + 1 expired key.
                                let _ = writer.write_all(
                                    b"*2\r\n$1\r\n0\r\n*3\r\n$6\r\nlive:1\r\n$9\r\nexpired:1\r\n$6\r\nlive:2\r\n",
                                );
                            }
                            2 => {
                                if pattern == "*" {
                                    let _ = writer
                                        .write_all(b"*2\r\n$2\r\n11\r\n*1\r\n$2\r\nk2\r\n");
                                } else {
                                    // Filtered scan returning cursor 0 must still leave db_size_known false.
                                    let _ = writer
                                        .write_all(b"*2\r\n$1\r\n0\r\n*1\r\n$2\r\nk2\r\n");
                                }
                            }
                            3 => {
                                // Complete empty DB scan (`cursor == 0`, 0 keys).
                                let _ = writer.write_all(b"*2\r\n$1\r\n0\r\n*0\r\n");
                            }
                            _ => {
                                let _ = writer.write_all(b"*2\r\n$1\r\n0\r\n*0\r\n");
                            }
                        }
                    }
                    "TYPE" => {
                        if key == "expired:1" {
                            let _ = writer.write_all(b"+none\r\n");
                        } else {
                            let _ = writer.write_all(b"+string\r\n");
                        }
                    }
                    "TTL" => {
                        if key == "expired:1" {
                            let _ = writer.write_all(b":-2\r\n");
                        } else {
                            let _ = writer.write_all(b":-1\r\n");
                        }
                    }
                    _ => {
                        let _ = writer.write_all(b"+OK\r\n");
                    }
                }
                let _ = writer.flush();
            }
        });

        crate::block_on(async {
            let (mut session, initial_scan) = open(&RedisConnectInput::Params {
                host: "127.0.0.1".into(),
                port: Some(port),
                db: Some(0),
                username: None,
                password: None,
                tls: Some(false),
                tls_verify: None,
                ssl_certs: None,
                ssh_tunnel: None,
            })
            .await
            .unwrap();

            // Initial connect on DB 0: DBSIZE NOPERM + cursor != 0 -> unknown total
            assert!(initial_scan.has_more);
            assert!(!initial_scan.db_size_known);
            assert!(!session.info().db_size_known);
            assert_eq!(session.info().db_size, 0);
            let info_json = serde_json::to_value(session.info()).unwrap();
            assert_eq!(info_json["dbSizeKnown"], false);

            // Second page (start_cursor = 7, next_cursor = 0) with DBSIZE NOPERM -> still unknown
            let page2 = session.scan(None, Some(7), Some(10)).await.unwrap();
            assert!(!page2.has_more);
            assert!(!page2.db_size_known);
            assert!(!session.info().db_size_known);

            // switch_database to DB 1: unfiltered cursor 0 -> 0 enumerates all 2 live keys
            let db1_scan = session.switch_database("1").await.unwrap();
            assert!(!db1_scan.has_more);
            assert_eq!(db1_scan.keys.len(), 2);
            assert!(db1_scan.db_size_known);
            assert_eq!(db1_scan.db_size, 2);
            assert!(session.info().db_size_known);
            assert_eq!(session.info().db_size, 2);

            // switch_database to DB 2: DBSIZE NOPERM + has_more = true resets db_size_known to false
            let db2_scan = session.switch_database("2").await.unwrap();
            assert!(db2_scan.has_more);
            assert!(!db2_scan.db_size_known);
            assert!(!session.info().db_size_known);
            assert_eq!(session.info().db_size, 0);

            // Filtered scan on DB 2 with cursor 0 must not mark db_size_known true
            let db2_filtered = session.scan(Some("k2*"), Some(0), Some(10)).await.unwrap();
            assert!(!db2_filtered.has_more);
            assert!(!db2_filtered.db_size_known);
            assert!(!session.info().db_size_known);

            // switch_database to DB 3: empty DB complete scan sets db_size_known = true, db_size = 0
            let db3_scan = session.switch_database("3").await.unwrap();
            assert!(!db3_scan.has_more);
            assert!(db3_scan.keys.is_empty());
            assert!(db3_scan.db_size_known);
            assert_eq!(db3_scan.db_size, 0);
            assert!(session.info().db_size_known);
            assert_eq!(session.info().db_size, 0);

            drop(session);
        });
        let _ = server.join();
    }

    #[test]
    fn redis_execute_watch_cleanup_on_mid_script_error_and_followup_cas() {
        use std::io::{BufReader, Write};
        use std::net::TcpListener;
        use std::sync::atomic::AtomicUsize;
        use std::sync::Mutex;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let watch_calls = Arc::new(AtomicUsize::new(0));
        let unwatch_calls = Arc::new(AtomicUsize::new(0));
        let discard_calls = Arc::new(AtomicUsize::new(0));
        let stale_watch_detected = Arc::new(Mutex::new(Vec::<String>::new()));

        let watch_srv = Arc::clone(&watch_calls);
        let unwatch_srv = Arc::clone(&unwatch_calls);
        let discard_srv = Arc::clone(&discard_calls);
        let stale_srv = Arc::clone(&stale_watch_detected);

        let server = std::thread::spawn(move || {
            let Ok((stream, _)) = listener.accept() else {
                return;
            };
            let mut writer = stream.try_clone().unwrap();
            let mut reader = BufReader::new(stream);
            let mut watched_keys: Vec<String> = Vec::new();
            let mut in_multi = false;
            let mut deny_exec_once = false;
            let mut list_val = "A".to_owned();
            let mut pending_lset: Option<String> = None;

            while let Some(args) = read_mock_resp_command(&mut reader) {
                let cmd = args[0].to_ascii_uppercase();
                let key = args.get(1).map(String::as_str).unwrap_or("");
                match cmd.as_str() {
                    "INFO" => {
                        let body = "redis_version:7.4.0\r\n";
                        let _ = write!(writer, "${}\r\n{}\r\n", body.len(), body);
                    }
                    "CONFIG" => {
                        let _ = writer.write_all(b"*2\r\n$9\r\ndatabases\r\n$2\r\n16\r\n");
                    }
                    "SCAN" => {
                        let _ = writer.write_all(b"*2\r\n$1\r\n0\r\n*0\r\n");
                    }
                    "DBSIZE" => {
                        let _ = writer.write_all(b":1\r\n");
                    }
                    "EVAL" => {
                        let _ = writer.write_all(
                            b"-NOPERM this user has no permissions to run the 'eval' command\r\n",
                        );
                    }
                    "WATCH" => {
                        watch_srv.fetch_add(1, Ordering::SeqCst);
                        if key == "cas_list" && !watched_keys.is_empty() {
                            stale_srv.lock().unwrap().push(format!(
                                "stale watched keys still active before CAS: {watched_keys:?}"
                            ));
                        }
                        if key == "noperm_exec_key" {
                            deny_exec_once = true;
                        }
                        watched_keys.push(key.to_owned());
                        let _ = writer.write_all(b"+OK\r\n");
                    }
                    "UNWATCH" => {
                        unwatch_srv.fetch_add(1, Ordering::SeqCst);
                        if in_multi {
                            let _ = writer.write_all(b"+QUEUED\r\n");
                        } else {
                            watched_keys.clear();
                            let _ = writer.write_all(b"+OK\r\n");
                        }
                    }
                    "MULTI" => {
                        in_multi = true;
                        let _ = writer.write_all(b"+OK\r\n");
                    }
                    "DISCARD" => {
                        discard_srv.fetch_add(1, Ordering::SeqCst);
                        in_multi = false;
                        watched_keys.clear();
                        pending_lset = None;
                        let _ = writer.write_all(b"+OK\r\n");
                    }
                    "BADCMD" => {
                        let _ = writer.write_all(b"-ERR unknown command 'BADCMD'\r\n");
                    }
                    "TYPE" => {
                        let _ = writer.write_all(b"+list\r\n");
                    }
                    "TTL" => {
                        let _ = writer.write_all(b":-1\r\n");
                    }
                    "LINDEX" => {
                        let _ = write!(writer, "${}\r\n{}\r\n", list_val.len(), list_val);
                    }
                    "LSET" if in_multi => {
                        pending_lset = Some(args.get(3).cloned().unwrap_or_default());
                        let _ = writer.write_all(b"+QUEUED\r\n");
                    }
                    "SET" if in_multi => {
                        let _ = writer.write_all(b"+QUEUED\r\n");
                    }
                    "EXEC" => {
                        if deny_exec_once {
                            deny_exec_once = false;
                            // Simulate ACL denying EXEC while connection remains inside MULTI.
                            let _ = writer.write_all(
                                b"-NOPERM this user has no permissions to run the 'exec' command\r\n",
                            );
                        } else {
                            if let Some(new_val) = pending_lset.take() {
                                list_val = new_val;
                            }
                            in_multi = false;
                            watched_keys.clear();
                            let _ = writer.write_all(b"*1\r\n+OK\r\n");
                        }
                    }
                    "LLEN" => {
                        let _ = writer.write_all(b":1\r\n");
                    }
                    "LRANGE" => {
                        let _ = write!(writer, "*1\r\n${}\r\n{}\r\n", list_val.len(), list_val);
                    }
                    _ => {
                        let _ = writer.write_all(b"+OK\r\n");
                    }
                }
                let _ = writer.flush();
            }
        });

        crate::block_on(async {
            let (mut session, _) = open(&RedisConnectInput::Params {
                host: "127.0.0.1".into(),
                port: Some(port),
                db: Some(0),
                username: None,
                password: None,
                tls: Some(false),
                tls_verify: None,
                ssl_certs: None,
                ssh_tunnel: None,
            })
            .await
            .unwrap();

            // Standalone WATCH is rejected locally before sending anything on the wire.
            let standalone_err = session.execute("WATCH account").await.unwrap_err();
            assert_eq!(standalone_err.kind, ErrorKind::Validation);
            assert!(!standalone_err.disconnected);
            assert_eq!(watch_calls.load(Ordering::SeqCst), 0);

            // Mid-script error after WATCH triggers automatic UNWATCH cleanup.
            let mid_err = session
                .execute("WATCH account\nBADCMD\nMULTI\nSET account 1\nEXEC")
                .await
                .unwrap_err();
            assert_eq!(mid_err.kind, ErrorKind::RedisCommand);
            assert!(!mid_err.disconnected);
            assert!(!session.is_closed());
            assert_eq!(watch_calls.load(Ordering::SeqCst), 1);
            assert_eq!(unwatch_calls.load(Ordering::SeqCst), 1);

            // Follow-up list_set_cas_watch runs cleanly with zero stale WATCH state.
            let updated = session
                .list_set_cas_watch("cas_list", 0, "A", "A-updated")
                .await
                .unwrap();
            assert!(updated);
            assert!(!session.is_closed());

            // EXEC failing with NOPERM leaves server in MULTI -> UNWATCH returns QUEUED -> DISCARD cleans up.
            let exec_noperm_err = session
                .execute("WATCH noperm_exec_key\nMULTI\nSET noperm_exec_key 1\nEXEC")
                .await
                .unwrap_err();
            assert_eq!(exec_noperm_err.kind, ErrorKind::RedisCommand);
            assert!(!exec_noperm_err.disconnected);
            assert!(!session.is_closed());
            assert_eq!(discard_calls.load(Ordering::SeqCst), 1);

            // Follow-up list_set_cas_watch still sees a clean connection with no stale WATCH.
            let updated2 = session
                .list_set_cas_watch("cas_list", 0, "A-updated", "A-final")
                .await
                .unwrap();
            assert!(updated2);
            assert!(!session.is_closed());

            drop(session);
        });
        let _ = server.join();

        let stale = stale_watch_detected.lock().unwrap();
        assert!(stale.is_empty(), "unexpected stale WATCH state: {stale:?}");
    }

    #[test]
    fn redis_execute_watch_unwatch_failure_and_cancellation_close_session() {
        use std::io::{BufReader, Write};
        use std::net::TcpListener;

        // Scenario 1: BADCMD fails after WATCH AND cleanup UNWATCH also fails -> session closed.
        let listener1 = TcpListener::bind("127.0.0.1:0").unwrap();
        let port1 = listener1.local_addr().unwrap().port();
        let server1 = std::thread::spawn(move || {
            let Ok((stream, _)) = listener1.accept() else {
                return;
            };
            let mut writer = stream.try_clone().unwrap();
            let mut reader = BufReader::new(stream);

            while let Some(args) = read_mock_resp_command(&mut reader) {
                let cmd = args[0].to_ascii_uppercase();
                match cmd.as_str() {
                    "INFO" => {
                        let body = "redis_version:7.4.0\r\n";
                        let _ = write!(writer, "${}\r\n{}\r\n", body.len(), body);
                    }
                    "CONFIG" => {
                        let _ = writer.write_all(b"*2\r\n$9\r\ndatabases\r\n$2\r\n16\r\n");
                    }
                    "SCAN" => {
                        let _ = writer.write_all(b"*2\r\n$1\r\n0\r\n*0\r\n");
                    }
                    "DBSIZE" => {
                        let _ = writer.write_all(b":0\r\n");
                    }
                    "WATCH" => {
                        let _ = writer.write_all(b"+OK\r\n");
                    }
                    "BADCMD" => {
                        let _ = writer.write_all(b"-ERR unknown command 'BADCMD'\r\n");
                    }
                    "UNWATCH" => {
                        let _ = writer.write_all(
                            b"-NOPERM this user has no permissions to run the 'unwatch' command\r\n",
                        );
                    }
                    _ => {
                        let _ = writer.write_all(b"+OK\r\n");
                    }
                }
                let _ = writer.flush();
            }
        });

        crate::block_on(async {
            let (mut session, _) = open(&RedisConnectInput::Params {
                host: "127.0.0.1".into(),
                port: Some(port1),
                db: Some(0),
                username: None,
                password: None,
                tls: Some(false),
                tls_verify: None,
                ssl_certs: None,
                ssh_tunnel: None,
            })
            .await
            .unwrap();

            let err = session
                .execute("WATCH account\nBADCMD\nUNWATCH")
                .await
                .unwrap_err();
            assert!(err.disconnected);
            assert!(session.is_closed());

            let next_err = session.execute("PING").await.unwrap_err();
            assert_eq!(next_err.kind, ErrorKind::ConnectionClosed);
            assert!(next_err.disconnected);

            drop(session);
        });
        let _ = server1.join();

        // Scenario 2: Cancelling/dropping execute() mid-WATCH marks session closed via abort guard.
        let listener2 = TcpListener::bind("127.0.0.1:0").unwrap();
        let port2 = listener2.local_addr().unwrap().port();
        let (get_tx, get_rx) = tokio::sync::oneshot::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();

        let server2 = std::thread::spawn(move || {
            let Ok((stream, _)) = listener2.accept() else {
                return;
            };
            let mut writer = stream.try_clone().unwrap();
            let mut reader = BufReader::new(stream);
            let mut get_tx = Some(get_tx);

            while let Some(args) = read_mock_resp_command(&mut reader) {
                let cmd = args[0].to_ascii_uppercase();
                match cmd.as_str() {
                    "INFO" => {
                        let body = "redis_version:7.4.0\r\n";
                        let _ = write!(writer, "${}\r\n{}\r\n", body.len(), body);
                    }
                    "CONFIG" => {
                        let _ = writer.write_all(b"*2\r\n$9\r\ndatabases\r\n$2\r\n16\r\n");
                    }
                    "SCAN" => {
                        let _ = writer.write_all(b"*2\r\n$1\r\n0\r\n*0\r\n");
                    }
                    "DBSIZE" => {
                        let _ = writer.write_all(b":0\r\n");
                    }
                    "WATCH" => {
                        let _ = writer.write_all(b"+OK\r\n");
                    }
                    "GET" => {
                        if let Some(tx) = get_tx.take() {
                            let _ = tx.send(());
                        }
                        let _ = release_rx.recv_timeout(Duration::from_secs(5));
                        let _ = writer.write_all(b"$1\r\n1\r\n");
                    }
                    _ => {
                        let _ = writer.write_all(b"+OK\r\n");
                    }
                }
                let _ = writer.flush();
            }
        });

        crate::block_on(async {
            let (session, _) = open(&RedisConnectInput::Params {
                host: "127.0.0.1".into(),
                port: Some(port2),
                db: Some(0),
                username: None,
                password: None,
                tls: Some(false),
                tls_verify: None,
                ssl_certs: None,
                ssh_tunnel: None,
            })
            .await
            .unwrap();
            let session = Arc::new(tokio::sync::Mutex::new(session));

            let task_session = Arc::clone(&session);
            let handle = tokio::spawn(async move {
                let mut guard = task_session.lock().await;
                guard.execute("WATCH account\nGET account\nUNWATCH").await
            });

            get_rx.await.unwrap();
            handle.abort();
            assert!(handle.await.unwrap_err().is_cancelled());

            let mut guard = session.lock().await;
            assert!(guard.is_closed());
            let next_err = guard.execute("PING").await.unwrap_err();
            assert_eq!(next_err.kind, ErrorKind::ConnectionClosed);
            assert!(next_err.disconnected);
            drop(guard);

            let _ = release_tx.send(());
            drop(session);
        });
        let _ = server2.join();
    }

    #[test]
    fn redis_list_set_cas_watch_cancel_after_multi_after_lset_and_discard_failure() {
        use std::io::{BufReader, Write};
        use std::net::TcpListener;

        #[derive(Clone, Copy)]
        enum CasStageScenario {
            PauseAtLset,
            PauseAtExec,
            LsetErrorAndDiscardFail,
        }

        fn run_stage(scenario: CasStageScenario) {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let (stage_tx, stage_rx) = tokio::sync::oneshot::channel::<()>();
            let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();

            let server = std::thread::spawn(move || {
                let Ok((stream, _)) = listener.accept() else {
                    return;
                };
                let mut writer = stream.try_clone().unwrap();
                let mut reader = BufReader::new(stream);
                let mut stage_tx = Some(stage_tx);

                while let Some(args) = read_mock_resp_command(&mut reader) {
                    let cmd = args[0].to_ascii_uppercase();
                    match cmd.as_str() {
                        "INFO" => {
                            let body = "redis_version:7.4.0\r\n";
                            let _ = write!(writer, "${}\r\n{}\r\n", body.len(), body);
                        }
                        "CONFIG" => {
                            let _ = writer.write_all(b"*2\r\n$9\r\ndatabases\r\n$2\r\n16\r\n");
                        }
                        "SCAN" => {
                            let _ = writer.write_all(b"*2\r\n$1\r\n0\r\n*0\r\n");
                        }
                        "DBSIZE" => {
                            let _ = writer.write_all(b":1\r\n");
                        }
                        "EVAL" => {
                            let _ = writer.write_all(
                                b"-NOPERM this user has no permissions to run the 'eval' command\r\n",
                            );
                        }
                        "WATCH" | "MULTI" => {
                            let _ = writer.write_all(b"+OK\r\n");
                        }
                        "TYPE" => {
                            let _ = writer.write_all(b"+list\r\n");
                        }
                        "LINDEX" => {
                            let _ = writer.write_all(b"$1\r\nA\r\n");
                        }
                        "LSET" => match scenario {
                            CasStageScenario::PauseAtLset => {
                                if let Some(tx) = stage_tx.take() {
                                    let _ = tx.send(());
                                }
                                let _ = release_rx.recv_timeout(Duration::from_secs(5));
                                let _ = writer.write_all(b"+QUEUED\r\n");
                            }
                            CasStageScenario::PauseAtExec => {
                                let _ = writer.write_all(b"+QUEUED\r\n");
                            }
                            CasStageScenario::LsetErrorAndDiscardFail => {
                                let _ = writer.write_all(
                                    b"-NOPERM this user has no permissions to run the 'lset' command\r\n",
                                );
                            }
                        },
                        "EXEC" => {
                            if matches!(scenario, CasStageScenario::PauseAtExec) {
                                if let Some(tx) = stage_tx.take() {
                                    let _ = tx.send(());
                                }
                                let _ = release_rx.recv_timeout(Duration::from_secs(5));
                            }
                            let _ = writer.write_all(b"*1\r\n+OK\r\n");
                        }
                        "DISCARD" => {
                            let _ = writer.write_all(
                                b"-NOPERM this user has no permissions to run the 'discard' command\r\n",
                            );
                        }
                        _ => {
                            let _ = writer.write_all(b"+OK\r\n");
                        }
                    }
                    let _ = writer.flush();
                }
            });

            crate::block_on(async {
                let (session, _) = open(&RedisConnectInput::Params {
                    host: "127.0.0.1".into(),
                    port: Some(port),
                    db: Some(0),
                    username: None,
                    password: None,
                    tls: Some(false),
                    tls_verify: None,
                    ssl_certs: None,
                    ssh_tunnel: None,
                })
                .await
                .unwrap();
                let session = Arc::new(session);

                match scenario {
                    CasStageScenario::PauseAtLset | CasStageScenario::PauseAtExec => {
                        let task_session = Arc::clone(&session);
                        let handle = tokio::spawn(async move {
                            task_session
                                .list_set_cas_watch("stage_list", 0, "A", "B")
                                .await
                        });
                        stage_rx.await.unwrap();
                        handle.abort();
                        assert!(handle.await.unwrap_err().is_cancelled());
                    }
                    CasStageScenario::LsetErrorAndDiscardFail => {
                        let err = session
                            .list_set_cas_watch("stage_list", 0, "A", "B")
                            .await
                            .unwrap_err();
                        assert!(err.disconnected);
                    }
                }

                assert!(session.is_closed());
                let get_err = session.get_key("stage_list").await.unwrap_err();
                assert_eq!(get_err.kind, ErrorKind::ConnectionClosed);
                assert!(get_err.disconnected);

                let _ = release_tx.send(());
                drop(session);
            });
            let _ = server.join();
        }

        run_stage(CasStageScenario::PauseAtLset);
        run_stage(CasStageScenario::PauseAtExec);
        run_stage(CasStageScenario::LsetErrorAndDiscardFail);
    }
}
