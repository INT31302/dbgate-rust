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
pub const REDIS_VALUE_CHANGED_CODE: &str = "REDIS_VALUE_CHANGED";

const REDIS_LIST_SET_CAS_SCRIPT: &str = "\
local t = redis.call('TYPE', KEYS[1])\n\
if type(t) == 'table' then t = t.ok end\n\
if t ~= 'list' then return 0 end\n\
local cur = redis.call('LINDEX', KEYS[1], ARGV[1])\n\
if cur == false or cur ~= ARGV[2] then return 0 end\n\
redis.call('LSET', KEYS[1], ARGV[1], ARGV[3])\n\
return 1";

const REDIS_STRING_SET_CAS_SCRIPT: &str = "\
local t = redis.call('TYPE', KEYS[1])\n\
if type(t) == 'table' then t = t.ok end\n\
if ARGV[4] == '1' then\n\
  if t == 'none' then return 0 end\n\
  if t ~= 'string' then return t end\n\
  local cur = redis.call('GET', KEYS[1])\n\
  if cur == false or cur ~= ARGV[5] then return 0 end\n\
else\n\
  if t ~= 'string' and t ~= 'none' then return t end\n\
end\n\
if ARGV[2] == 'keepttl' then\n\
  redis.call('SET', KEYS[1], ARGV[1], 'KEEPTTL')\n\
elseif ARGV[2] == 'ex' then\n\
  redis.call('SET', KEYS[1], ARGV[1], 'EX', tonumber(ARGV[3]))\n\
else\n\
  redis.call('SET', KEYS[1], ARGV[1])\n\
end\n\
return 1";

const REDIS_HASH_SET_CAS_SCRIPT: &str = "\
local t = redis.call('TYPE', KEYS[1])\n\
if type(t) == 'table' then t = t.ok end\n\
if t ~= 'hash' then return t end\n\
local check_field = ARGV[1]\n\
if ARGV[3] == '1' then\n\
  check_field = ARGV[4]\n\
  if redis.call('HEXISTS', KEYS[1], ARGV[1]) == 1 then return -1 end\n\
end\n\
if ARGV[3] == '1' or ARGV[5] == '1' then\n\
  local cur = redis.call('HGET', KEYS[1], check_field)\n\
  if cur == false then return -2 end\n\
  if ARGV[5] == '1' and cur ~= ARGV[6] then return -2 end\n\
end\n\
redis.call('HSET', KEYS[1], ARGV[1], ARGV[2])\n\
if ARGV[3] == '1' then\n\
  redis.call('HDEL', KEYS[1], ARGV[4])\n\
end\n\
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
    #[serde(default)]
    pub is_binary: bool,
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
    #[serde(default)]
    pub row_is_binary: Vec<bool>,
}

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
        #[serde(default)]
        expected_value: Option<String>,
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
        #[serde(default)]
        expected_original_value: Option<String>,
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

    // redis-rs skips sending AUTH when a username is given without a password,
    // silently leaving the connection authenticated as `default`. Explicitly
    // authenticate as the requested user so the effective ACL user matches
    // `spec.username` (or fails fast with an auth error).
    if let Some(username) = spec.username.as_deref() {
        if spec.password.is_none() {
            let _: Value = timeout_at(
                deadline,
                redis::cmd("AUTH")
                    .arg(username)
                    .arg("")
                    .query_async(&mut conn),
            )
            .await
            .map_err(|_| CommandError::timeout("Redis 인증 시간이 초과되었습니다."))?
            .map_err(|err| connect_error(&err))?;
        }
    }

    let (info_text, configured_db_count) = if probe_only {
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

    let scan = match session.scan(None, Some(0), Some(DEFAULT_SCAN_COUNT)).await {
        Ok(scan) => scan,
        Err(err) if !err.disconnected => RedisScanResponse {
            keys: Vec::new(),
            cursor: 0,
            has_more: false,
            db_size: 0,
            db_size_known: false,
        },
        Err(err) => return Err(err),
    };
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

        let mut select_guard = WatchTxAbortGuard {
            closed: Arc::clone(&self.closed),
            armed: true,
        };
        let mut conn = self.conn.clone();
        let select_res: Result<Value, CommandError> = self
            .run_bounded(false, async move {
                redis::cmd("SELECT")
                    .arg(target_db)
                    .query_async(&mut conn)
                    .await
            })
            .await;
        match select_res {
            Ok(_) => {
                self.info.db = target_db;
                self.db_size.store(0, Ordering::Relaxed);
                self.db_size_known.store(false, Ordering::Relaxed);
                select_guard.armed = false;
            }
            Err(err) => {
                if !err.disconnected {
                    select_guard.armed = false;
                }
                return Err(err);
            }
        }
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
                let mut seen: HashSet<Vec<u8>> = HashSet::new();
                let mut collected: Vec<Vec<u8>> = Vec::with_capacity(limit.min(256));
                let mut batch_hint = limit;

                for _ in 0..MAX_SCAN_ROUNDTRIPS {
                    let ask_count = if is_wildcard {
                        limit.saturating_sub(collected.len()).max(1)
                    } else {
                        batch_hint
                    };
                    let (next_cur, batch): (u64, Vec<Vec<u8>>) = redis::cmd("SCAN")
                        .arg(cur)
                        .arg("MATCH")
                        .arg(&pattern)
                        .arg("COUNT")
                        .arg(ask_count)
                        .query_async(&mut conn)
                        .await?;
                    cur = next_cur;
                    let batch_matched = batch.len();
                    for key in batch {
                        if seen.insert(key.clone()) {
                            collected.push(key);
                        }
                    }
                    if cur == 0 || collected.len() >= limit {
                        break;
                    }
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

        let mut pipe = redis::pipe();
        for k in &raw_keys {
            pipe.cmd("TYPE").arg(k.as_slice());
            pipe.cmd("TTL").arg(k.as_slice());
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
        for (idx, key_bytes) in raw_keys.into_iter().enumerate() {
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
            let (key, is_binary) = decode_redis_bytes(&key_bytes, false);
            entries.push(RedisKeyEntry {
                key,
                key_type,
                ttl_seconds,
                is_binary,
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
                row_is_binary: Vec::new(),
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

        let raw_truncated = total_len > MAX_STRING_PREVIEW_BYTES as u64;
        let (text, is_binary) = decode_redis_bytes(&raw_bytes, raw_truncated);
        let truncated = raw_truncated || (is_binary && raw_bytes.len() > 4096);
        let truncation_reason = if truncated {
            Some(TruncationReason::Bytes)
        } else {
            None
        };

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
            row_is_binary: Vec::new(),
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
        let mut row_is_binary = Vec::with_capacity(pairs.len().min(MAX_PREVIEW_ROWS));
        let mut remaining = MAX_PREVIEW_BYTES;
        let mut truncated = false;
        let mut truncation_reason = None;

        for (field_b, val_b) in pairs {
            let (field, field_bin) = decode_redis_bytes(&field_b, false);
            let (val, val_bin) = decode_redis_bytes(&val_b, false);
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
            row_is_binary.push(field_bin || val_bin);
        }
        if !truncated && total_len > rows.len() as u64 {
            truncated = true;
            truncation_reason = Some(TruncationReason::Rows);
        }

        let any_binary = row_is_binary.iter().any(|&b| b);
        Ok(RedisKeyPreview {
            key: key.to_owned(),
            exists: true,
            key_type: "hash".into(),
            ttl_seconds,
            total_length: total_len,
            truncated,
            truncation_reason,
            string_value: None,
            is_binary: any_binary,
            columns: vec!["field".into(), "value".into()],
            rows,
            row_is_binary,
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
        let mut row_is_binary = Vec::with_capacity(items.len().min(MAX_PREVIEW_ROWS));
        let mut remaining = MAX_PREVIEW_BYTES;
        let mut truncated = false;
        let mut truncation_reason = None;

        for (idx, item_b) in items.into_iter().enumerate() {
            let idx_str = idx.to_string();
            let (val, val_bin) = decode_redis_bytes(&item_b, false);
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
            row_is_binary.push(val_bin);
        }
        if !truncated && total_len > rows.len() as u64 {
            truncated = true;
            truncation_reason = Some(TruncationReason::Rows);
        }

        let any_binary = row_is_binary.iter().any(|&b| b);
        Ok(RedisKeyPreview {
            key: key.to_owned(),
            exists: true,
            key_type: "list".into(),
            ttl_seconds,
            total_length: total_len,
            truncated,
            truncation_reason,
            string_value: None,
            is_binary: any_binary,
            columns: vec!["index".into(), "value".into()],
            rows,
            row_is_binary,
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
        let mut row_is_binary = Vec::with_capacity(members.len().min(MAX_PREVIEW_ROWS));
        let mut remaining = MAX_PREVIEW_BYTES;
        let mut truncated = false;
        let mut truncation_reason = None;

        for member_b in members {
            let (member, member_bin) = decode_redis_bytes(&member_b, false);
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
            row_is_binary.push(member_bin);
        }
        if !truncated && total_len > rows.len() as u64 {
            truncated = true;
            truncation_reason = Some(TruncationReason::Rows);
        }

        let any_binary = row_is_binary.iter().any(|&b| b);
        Ok(RedisKeyPreview {
            key: key.to_owned(),
            exists: true,
            key_type: "set".into(),
            ttl_seconds,
            total_length: total_len,
            truncated,
            truncation_reason,
            string_value: None,
            is_binary: any_binary,
            columns: vec!["member".into()],
            rows,
            row_is_binary,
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
        let mut row_is_binary = Vec::with_capacity(pairs.len().min(MAX_PREVIEW_ROWS));
        let mut remaining = MAX_PREVIEW_BYTES;
        let mut truncated = false;
        let mut truncation_reason = None;

        for (member_b, score) in pairs {
            let (member, member_bin) = decode_redis_bytes(&member_b, false);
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
            row_is_binary.push(member_bin);
        }
        if !truncated && total_len > rows.len() as u64 {
            truncated = true;
            truncation_reason = Some(TruncationReason::Rows);
        }

        let any_binary = row_is_binary.iter().any(|&b| b);
        Ok(RedisKeyPreview {
            key: key.to_owned(),
            exists: true,
            key_type: "zset".into(),
            ttl_seconds,
            total_length: total_len,
            truncated,
            truncation_reason,
            string_value: None,
            is_binary: any_binary,
            columns: vec!["member".into(), "score".into()],
            rows,
            row_is_binary,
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
            row_is_binary: Vec::new(),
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
                expected_value,
            } => {
                if let Some(ttl) = *ttl_seconds {
                    if ttl != -1 && ttl < 1 {
                        return Err(CommandError::validation(
                            "TTL은 -1(만료 없음) 또는 1 이상의 정수(초)여야 합니다.",
                            false,
                        ));
                    }
                }

                self.string_set_cas(key, value, *ttl_seconds, expected_value.as_deref())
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
                let applied: i64 = self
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
                if applied == 0 {
                    if ttl == -1 {
                        let key_check = key.clone();
                        let mut conn_check = self.conn.clone();
                        let exists: i64 = self
                            .run_bounded(false, async move {
                                redis::cmd("EXISTS")
                                    .arg(&key_check)
                                    .query_async(&mut conn_check)
                                    .await
                            })
                            .await?;
                        if exists == 0 {
                            return Err(CommandError::validation(
                                "대상 키가 존재하지 않거나 이미 만료되어 TTL을 해제하지 못했습니다.",
                                false,
                            ));
                        }
                    } else {
                        return Err(CommandError::validation(
                            "대상 키가 존재하지 않거나 이미 만료되어 TTL을 설정하지 못했습니다.",
                            false,
                        ));
                    }
                }
            }
            RedisKeyMutationInput::HashSet {
                key,
                field,
                value,
                original_field,
                expected_original_value,
            } => {
                if field.is_empty() {
                    return Err(CommandError::validation(
                        "해시 필드 이름을 입력하세요.",
                        false,
                    ));
                }
                let rename_from = original_field
                    .as_deref()
                    .filter(|orig| *orig != field.as_str());

                if rename_from.is_some() || expected_original_value.is_some() {
                    self.hash_set_cas(
                        key,
                        field,
                        value,
                        rename_from,
                        expected_original_value.as_deref(),
                    )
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

    async fn best_effort_discard_unlocked(&self) -> bool {
        if self.is_closed() {
            return false;
        }
        let mut conn = self.conn.clone();
        match self
            .run_bounded_unlocked(false, async move {
                redis::cmd("DISCARD").query_async::<Value>(&mut conn).await
            })
            .await
        {
            Ok(v) if is_redis_ok(&v) => true,
            _ => {
                self.closed.store(true, Ordering::Release);
                false
            }
        }
    }

    async fn string_set_cas(
        &self,
        key: &str,
        value: &str,
        ttl_seconds: Option<i64>,
        expected_value: Option<&str>,
    ) -> Result<(), CommandError> {
        let (ttl_mode, ttl_arg) = match ttl_seconds {
            None => ("keepttl", String::new()),
            Some(-1) => ("persist", String::new()),
            Some(ttl) => ("ex", ttl.to_string()),
        };
        let key_owned = key.to_owned();
        let val_owned = value.to_owned();
        let has_expected = if expected_value.is_some() { "1" } else { "0" };
        let expected_owned = expected_value.unwrap_or("").to_owned();
        let mut conn = self.conn.clone();
        let eval_res: Result<Value, CommandError> = self
            .run_bounded(false, async move {
                redis::cmd("EVAL")
                    .arg(REDIS_STRING_SET_CAS_SCRIPT)
                    .arg(1)
                    .arg(&key_owned)
                    .arg(&val_owned)
                    .arg(ttl_mode)
                    .arg(&ttl_arg)
                    .arg(has_expected)
                    .arg(&expected_owned)
                    .query_async(&mut conn)
                    .await
            })
            .await;

        match eval_res {
            Ok(Value::Int(1)) => Ok(()),
            Ok(Value::Int(0)) => Err(CommandError {
                kind: ErrorKind::Validation,
                code: Some(REDIS_VALUE_CHANGED_CODE.into()),
                message: "다른 클라이언트에서 문자열 값이 변경되었거나 키가 만료되었습니다. 새로고침 후 다시 시도하세요."
                    .into(),
                disconnected: false,
            }),
            Ok(Value::SimpleString(kt)) => Err(CommandError::redis_command(
                Some("WRONGTYPE".into()),
                format!("'{kt}' 타입 키에는 문자열 값을 덮어쓸 수 없습니다."),
            )),
            Ok(Value::BulkString(b)) => {
                let kt = String::from_utf8_lossy(&b);
                Err(CommandError::redis_command(
                    Some("WRONGTYPE".into()),
                    format!("'{kt}' 타입 키에는 문자열 값을 덮어쓸 수 없습니다."),
                ))
            }
            Ok(Value::ServerError(se)) => Err(CommandError::redis_command(
                Some(se.code().to_owned()),
                se.details()
                    .map(str::to_owned)
                    .unwrap_or_else(|| se.to_string()),
            )),
            Ok(_) => Err(CommandError::validation(
                "문자열 저장 결과를 확인하지 못했습니다. 새로고침 후 다시 시도하세요.",
                false,
            )),
            Err(err) if is_eval_disallowed_error(&err) => {
                self.string_set_cas_watch(key, value, ttl_seconds, expected_value)
                    .await
            }
            Err(err) => Err(err),
        }
    }

    async fn string_set_cas_watch(
        &self,
        key: &str,
        value: &str,
        ttl_seconds: Option<i64>,
        expected_value: Option<&str>,
    ) -> Result<(), CommandError> {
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

        if let Some(expected) = expected_value {
            if key_type == "none" {
                if !self.best_effort_unwatch_unlocked().await {
                    return Err(CommandError::connection_closed(
                        None,
                        "Redis 연결 상태를 정리하지 못해 연결을 종료했습니다. 다시 연결해 주세요.",
                    ));
                }
                abort_guard.armed = false;
                return Err(CommandError {
                    kind: ErrorKind::Validation,
                    code: Some(REDIS_VALUE_CHANGED_CODE.into()),
                    message: "대상 키가 만료되었거나 삭제되었습니다. 새로고침 후 다시 시도하세요."
                        .into(),
                    disconnected: false,
                });
            }
            if key_type != "string" {
                if !self.best_effort_unwatch_unlocked().await {
                    return Err(CommandError::connection_closed(
                        None,
                        "Redis 연결 상태를 정리하지 못해 연결을 종료했습니다. 다시 연결해 주세요.",
                    ));
                }
                abort_guard.armed = false;
                return Err(CommandError::redis_command(
                    Some("WRONGTYPE".into()),
                    format!("'{key_type}' 타입 키에는 문자열 값을 덮어쓸 수 없습니다."),
                ));
            }
            let key_owned = key.to_owned();
            let mut conn = self.conn.clone();
            let cur_val = match self
                .run_bounded_unlocked(false, async move {
                    redis::cmd("GET")
                        .arg(&key_owned)
                        .query_async::<Value>(&mut conn)
                        .await
                })
                .await
            {
                Ok(v) => v,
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
            if !redis_value_matches_expected(&cur_val, expected) {
                if !self.best_effort_unwatch_unlocked().await {
                    return Err(CommandError::connection_closed(
                        None,
                        "Redis 연결 상태를 정리하지 못해 연결을 종료했습니다. 다시 연결해 주세요.",
                    ));
                }
                abort_guard.armed = false;
                return Err(CommandError {
                    kind: ErrorKind::Validation,
                    code: Some(REDIS_VALUE_CHANGED_CODE.into()),
                    message: "다른 클라이언트에서 문자열 값이 변경되었습니다. 새로고침 후 다시 시도하세요."
                        .into(),
                    disconnected: false,
                });
            }
        } else if key_type != "string" && key_type != "none" {
            if !self.best_effort_unwatch_unlocked().await {
                return Err(CommandError::connection_closed(
                    None,
                    "Redis 연결 상태를 정리하지 못해 연결을 종료했습니다. 다시 연결해 주세요.",
                ));
            }
            abort_guard.armed = false;
            return Err(CommandError::redis_command(
                Some("WRONGTYPE".into()),
                format!("'{key_type}' 타입 키에는 문자열 값을 덮어쓸 수 없습니다."),
            ));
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
            Ok(v) if is_redis_ok(&v) => {}
            Ok(_) => {
                if self.best_effort_unwatch_unlocked().await {
                    abort_guard.armed = false;
                }
                return Err(CommandError::redis_command(
                    None,
                    "MULTI 트랜잭션을 시작하지 못했습니다.",
                ));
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
        }

        let key_owned = key.to_owned();
        let val_owned = value.to_owned();
        let mut conn = self.conn.clone();
        match self
            .run_bounded_unlocked(false, async move {
                let mut cmd = redis::cmd("SET");
                cmd.arg(&key_owned).arg(&val_owned);
                match ttl_seconds {
                    None => {
                        cmd.arg("KEEPTTL");
                    }
                    Some(-1) => {}
                    Some(ttl) => {
                        cmd.arg("EX").arg(ttl);
                    }
                }
                cmd.query_async::<Value>(&mut conn).await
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
                if self.best_effort_discard_unlocked().await {
                    abort_guard.armed = false;
                } else {
                    err.disconnected = true;
                }
                return Err(err);
            }
            Ok(_) => {}
            Err(mut err) => {
                if !err.disconnected {
                    if self.best_effort_discard_unlocked().await {
                        abort_guard.armed = false;
                    } else {
                        err.disconnected = true;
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
            Value::Nil => Err(CommandError {
                kind: ErrorKind::Validation,
                code: Some(REDIS_VALUE_CHANGED_CODE.into()),
                message: "저장 도중 다른 클라이언트에서 키가 변경되었습니다. 새로고침 후 다시 시도하세요."
                    .into(),
                disconnected: false,
            }),
            Value::Array(replies) => match replies.into_iter().next() {
                Some(Value::ServerError(se)) => Err(CommandError::redis_command(
                    Some(se.code().to_owned()),
                    se.details()
                        .map(str::to_owned)
                        .unwrap_or_else(|| se.to_string()),
                )),
                Some(_) => Ok(()),
                None => Err(CommandError::validation(
                    "문자열 저장 결과를 확인하지 못했습니다.",
                    false,
                )),
            },
            _ => Err(CommandError::validation(
                "문자열 저장 결과를 확인하지 못했습니다.",
                false,
            )),
        }
    }

    async fn hash_set_cas(
        &self,
        key: &str,
        field: &str,
        value: &str,
        rename_from: Option<&str>,
        expected_original_value: Option<&str>,
    ) -> Result<(), CommandError> {
        let key_owned = key.to_owned();
        let field_owned = field.to_owned();
        let val_owned = value.to_owned();
        let is_rename = if rename_from.is_some() { "1" } else { "0" };
        let orig_owned = rename_from.unwrap_or("").to_owned();
        let has_expected = if expected_original_value.is_some() {
            "1"
        } else {
            "0"
        };
        let expected_owned = expected_original_value.unwrap_or("").to_owned();
        let mut conn = self.conn.clone();
        let eval_res: Result<Value, CommandError> = self
            .run_bounded(false, async move {
                redis::cmd("EVAL")
                    .arg(REDIS_HASH_SET_CAS_SCRIPT)
                    .arg(1)
                    .arg(&key_owned)
                    .arg(&field_owned)
                    .arg(&val_owned)
                    .arg(is_rename)
                    .arg(&orig_owned)
                    .arg(has_expected)
                    .arg(&expected_owned)
                    .query_async(&mut conn)
                    .await
            })
            .await;

        match eval_res {
            Ok(Value::Int(1)) => Ok(()),
            Ok(Value::Int(-1)) => Err(CommandError::validation(
                format!(
                    "해시 필드 '{field}'이(가) 이미 존재합니다. 다른 필드 이름을 입력하세요."
                ),
                false,
            )),
            Ok(Value::Int(-2)) => Err(CommandError {
                kind: ErrorKind::Validation,
                code: Some(REDIS_VALUE_CHANGED_CODE.into()),
                message: "다른 클라이언트에서 원본 해시 필드가 변경되었거나 삭제되었습니다. 새로고침 후 다시 시도하세요."
                    .into(),
                disconnected: false,
            }),
            Ok(Value::SimpleString(kt)) => {
                if kt == "none" {
                    Err(CommandError {
                        kind: ErrorKind::Validation,
                        code: Some(REDIS_VALUE_CHANGED_CODE.into()),
                        message: "대상 해시 키가 만료되었거나 삭제되었습니다. 새로고침 후 다시 시도하세요."
                            .into(),
                        disconnected: false,
                    })
                } else {
                    Err(CommandError::redis_command(
                        Some("WRONGTYPE".into()),
                        format!("'{kt}' 타입 키에서는 해시 필드를 수정할 수 없습니다."),
                    ))
                }
            }
            Ok(Value::BulkString(b)) => {
                let kt = String::from_utf8_lossy(&b);
                if kt == "none" {
                    Err(CommandError {
                        kind: ErrorKind::Validation,
                        code: Some(REDIS_VALUE_CHANGED_CODE.into()),
                        message: "대상 해시 키가 만료되었거나 삭제되었습니다. 새로고침 후 다시 시도하세요."
                            .into(),
                        disconnected: false,
                    })
                } else {
                    Err(CommandError::redis_command(
                        Some("WRONGTYPE".into()),
                        format!("'{kt}' 타입 키에서는 해시 필드를 수정할 수 없습니다."),
                    ))
                }
            }
            Ok(Value::ServerError(se)) => Err(CommandError::redis_command(
                Some(se.code().to_owned()),
                se.details()
                    .map(str::to_owned)
                    .unwrap_or_else(|| se.to_string()),
            )),
            Ok(_) => Err(CommandError::validation(
                "해시 필드 저장 결과를 확인하지 못했습니다. 새로고침 후 다시 시도하세요.",
                false,
            )),
            Err(err) if is_eval_disallowed_error(&err) => {
                self.hash_set_cas_watch(key, field, value, rename_from, expected_original_value)
                    .await
            }
            Err(err) => Err(err),
        }
    }

    async fn hash_set_cas_watch(
        &self,
        key: &str,
        field: &str,
        value: &str,
        rename_from: Option<&str>,
        expected_original_value: Option<&str>,
    ) -> Result<(), CommandError> {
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

        if key_type != "hash" {
            if !self.best_effort_unwatch_unlocked().await {
                return Err(CommandError::connection_closed(
                    None,
                    "Redis 연결 상태를 정리하지 못해 연결을 종료했습니다. 다시 연결해 주세요.",
                ));
            }
            abort_guard.armed = false;
            return if key_type == "none" {
                Err(CommandError {
                    kind: ErrorKind::Validation,
                    code: Some(REDIS_VALUE_CHANGED_CODE.into()),
                    message: "대상 해시 키가 만료되었거나 삭제되었습니다. 새로고침 후 다시 시도하세요."
                        .into(),
                    disconnected: false,
                })
            } else {
                Err(CommandError::redis_command(
                    Some("WRONGTYPE".into()),
                    format!("'{key_type}' 타입 키에서는 해시 필드를 수정할 수 없습니다."),
                ))
            };
        }

        if rename_from.is_some() {
            let key_owned = key.to_owned();
            let field_owned = field.to_owned();
            let mut conn = self.conn.clone();
            let exists: bool = match self
                .run_bounded_unlocked(false, async move {
                    redis::cmd("HEXISTS")
                        .arg(&key_owned)
                        .arg(&field_owned)
                        .query_async(&mut conn)
                        .await
                })
                .await
            {
                Ok(ex) => ex,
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
            if exists {
                if !self.best_effort_unwatch_unlocked().await {
                    return Err(CommandError::connection_closed(
                        None,
                        "Redis 연결 상태를 정리하지 못해 연결을 종료했습니다. 다시 연결해 주세요.",
                    ));
                }
                abort_guard.armed = false;
                return Err(CommandError::validation(
                    format!(
                        "해시 필드 '{field}'이(가) 이미 존재합니다. 다른 필드 이름을 입력하세요."
                    ),
                    false,
                ));
            }
        }

        let check_field = rename_from.unwrap_or(field);
        let key_owned = key.to_owned();
        let check_field_owned = check_field.to_owned();
        let mut conn = self.conn.clone();
        let cur_val = match self
            .run_bounded_unlocked(false, async move {
                redis::cmd("HGET")
                    .arg(&key_owned)
                    .arg(&check_field_owned)
                    .query_async::<Value>(&mut conn)
                    .await
            })
            .await
        {
            Ok(v) => v,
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

        let original_ok = if let Some(expected) = expected_original_value {
            redis_value_matches_expected(&cur_val, expected)
        } else {
            !matches!(cur_val, Value::Nil)
        };
        if !original_ok {
            if !self.best_effort_unwatch_unlocked().await {
                return Err(CommandError::connection_closed(
                    None,
                    "Redis 연결 상태를 정리하지 못해 연결을 종료했습니다. 다시 연결해 주세요.",
                ));
            }
            abort_guard.armed = false;
            return Err(CommandError {
                kind: ErrorKind::Validation,
                code: Some(REDIS_VALUE_CHANGED_CODE.into()),
                message: "다른 클라이언트에서 원본 해시 필드가 변경되었거나 삭제되었습니다. 새로고침 후 다시 시도하세요."
                    .into(),
                disconnected: false,
            });
        }

        // Send MULTI first and verify OK before queueing HSET/HDEL so ACL denial on MULTI or HSET
        // can never execute a standalone HDEL that deletes the original field.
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
            Ok(v) if is_redis_ok(&v) => {}
            Ok(_) => {
                if self.best_effort_unwatch_unlocked().await {
                    abort_guard.armed = false;
                }
                return Err(CommandError::redis_command(
                    None,
                    "MULTI 트랜잭션을 시작하지 못했습니다.",
                ));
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
        }

        let key_owned = key.to_owned();
        let field_owned = field.to_owned();
        let val_owned = value.to_owned();
        let mut conn = self.conn.clone();
        match self
            .run_bounded_unlocked(false, async move {
                redis::cmd("HSET")
                    .arg(&key_owned)
                    .arg(&field_owned)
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
                if self.best_effort_discard_unlocked().await {
                    abort_guard.armed = false;
                } else {
                    err.disconnected = true;
                }
                return Err(err);
            }
            Ok(_) => {}
            Err(mut err) => {
                if !err.disconnected {
                    if self.best_effort_discard_unlocked().await {
                        abort_guard.armed = false;
                    } else {
                        err.disconnected = true;
                    }
                }
                return Err(err);
            }
        }

        if let Some(orig) = rename_from {
            let key_owned = key.to_owned();
            let orig_owned = orig.to_owned();
            let mut conn = self.conn.clone();
            match self
                .run_bounded_unlocked(false, async move {
                    redis::cmd("HDEL")
                        .arg(&key_owned)
                        .arg(&orig_owned)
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
                    if self.best_effort_discard_unlocked().await {
                        abort_guard.armed = false;
                    } else {
                        err.disconnected = true;
                    }
                    return Err(err);
                }
                Ok(_) => {}
                Err(mut err) => {
                    if !err.disconnected {
                        if self.best_effort_discard_unlocked().await {
                            abort_guard.armed = false;
                        } else {
                            err.disconnected = true;
                        }
                    }
                    return Err(err);
                }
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
            Value::Nil => Err(CommandError {
                kind: ErrorKind::Validation,
                code: Some(REDIS_VALUE_CHANGED_CODE.into()),
                message: "저장 도중 다른 클라이언트에서 해시 키가 변경되었습니다. 새로고침 후 다시 시도하세요."
                    .into(),
                disconnected: false,
            }),
            Value::Array(replies) => {
                for reply in replies {
                    if let Value::ServerError(se) = reply {
                        return Err(CommandError::redis_command(
                            Some(se.code().to_owned()),
                            se.details()
                                .map(str::to_owned)
                                .unwrap_or_else(|| se.to_string()),
                        ));
                    }
                }
                Ok(())
            }
            _ => Err(CommandError::validation(
                "해시 필드 저장 결과를 확인하지 못했습니다.",
                false,
            )),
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
            let redact = matches!(
                cmd_name.as_str(),
                "AUTH" | "HELLO" | "ACL" | "CONFIG" | "MIGRATE"
            );
            let maybe_select_db = if cmd_name == "SELECT" && tokens.len() == 2 {
                tokens[1].parse::<i64>().ok().filter(|&n| n >= 0)
            } else {
                None
            };
            let is_reset = cmd_name == "RESET" && tokens.len() == 1;

            if matches!(cmd_name.as_str(), "WATCH" | "MULTI" | "SELECT" | "RESET") {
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
            if sliced_at_cap && err.error_len().is_none() {
                if let Ok(valid) = std::str::from_utf8(&bytes[..err.valid_up_to()]) {
                    return (valid.to_owned(), false);
                }
            }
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
            let (formatted, truncated, truncation_reason) = if bytes.len() > MAX_PREVIEW_BYTES {
                let prefix = &bytes[..MAX_PREVIEW_BYTES];
                match std::str::from_utf8(prefix) {
                    Ok(s) => (s.to_owned(), true, Some(TruncationReason::Bytes)),
                    Err(err) if err.error_len().is_none() => {
                        let valid = std::str::from_utf8(&prefix[..err.valid_up_to()]).unwrap_or("");
                        (valid.to_owned(), true, Some(TruncationReason::Bytes))
                    }
                    Err(_) => {
                        let (raw, is_binary) = decode_redis_bytes(&bytes, false);
                        let (formatted, text_trunc, reason) = truncate_formatted_text(raw);
                        if text_trunc || (is_binary && bytes.len() > 4096) {
                            (formatted, true, reason.or(Some(TruncationReason::Bytes)))
                        } else {
                            (formatted, false, None)
                        }
                    }
                }
            } else {
                let (raw, is_binary) = decode_redis_bytes(&bytes, false);
                let (formatted, text_trunc, reason) = truncate_formatted_text(raw);
                if text_trunc || (is_binary && bytes.len() > 4096) {
                    (formatted, true, reason.or(Some(TruncationReason::Bytes)))
                } else {
                    (formatted, false, None)
                }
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
        row_is_binary: Vec::new(),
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
        row_is_binary: Vec::new(),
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

pub fn parse_redis_commands(script: &str) -> Result<Vec<Vec<String>>, CommandError> {
    let mut commands = Vec::new();
    for raw_line in script.lines() {
        if is_redis_script_comment_or_blank(raw_line) {
            continue;
        }
        let tokens = parse_redis_command_line(raw_line)?;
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
                    } else {
                        return Err(CommandError::validation(
                            "Redis 명령의 이스케이프 시퀀스가 올바르게 닫히지 않았습니다.",
                            false,
                        ));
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

        let mut tokens = match parse_redis_command_line(raw_line) {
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
        } else if tokens[0].eq_ignore_ascii_case("ACL")
            && tokens.len() >= 3
            && tokens[1].eq_ignore_ascii_case("SETUSER")
        {
            let mut redacted = false;
            for arg in &mut tokens[3..] {
                if let Some(prefix) = arg.chars().next()
                    && matches!(prefix, '>' | '<' | '#' | '!')
                    && arg.len() > 1
                {
                    *arg = format!("{prefix}***");
                    redacted = true;
                }
            }
            if redacted {
                sanitized_lines.push(format_redis_command_tokens(&tokens));
            } else {
                sanitized_lines.push(raw_line.to_owned());
            }
        } else if tokens[0].eq_ignore_ascii_case("CONFIG")
            && tokens.len() >= 4
            && tokens[1].eq_ignore_ascii_case("SET")
        {
            let mut redacted = false;
            let mut idx = 2;
            while idx + 1 < tokens.len() {
                let param = tokens[idx].to_ascii_lowercase();
                if matches!(
                    param.as_str(),
                    "requirepass" | "masterauth" | "tls-key-file-pass" | "tls-client-key-file-pass"
                ) {
                    tokens[idx + 1] = "***".to_owned();
                    redacted = true;
                }
                idx += 2;
            }
            if redacted {
                sanitized_lines.push(format_redis_command_tokens(&tokens));
            } else {
                sanitized_lines.push(raw_line.to_owned());
            }
        } else if tokens[0].eq_ignore_ascii_case("MIGRATE") {
            let mut redacted = false;
            let mut idx = 1;
            while idx < tokens.len() {
                if tokens[idx].eq_ignore_ascii_case("AUTH") {
                    if idx + 1 < tokens.len() {
                        tokens[idx + 1] = "***".to_owned();
                        redacted = true;
                    }
                    idx += 2;
                } else if tokens[idx].eq_ignore_ascii_case("AUTH2") {
                    if idx + 1 < tokens.len() {
                        tokens[idx + 1] = "***".to_owned();
                        redacted = true;
                    }
                    if idx + 2 < tokens.len() {
                        tokens[idx + 2] = "***".to_owned();
                        redacted = true;
                    }
                    idx += 3;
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

pub fn detect_redis_db_change_in_script(script: &str) -> Option<i64> {
    let mut commands = Vec::new();
    for raw_line in script.lines() {
        if is_redis_script_comment_or_blank(raw_line) {
            continue;
        }
        let tokens = parse_redis_command_line(raw_line).ok()?;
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

pub fn script_may_change_redis_db(script: &str) -> bool {
    for raw_line in script.lines() {
        if is_redis_script_comment_or_blank(raw_line) {
            continue;
        }
        if let Ok(tokens) = parse_redis_command_line(raw_line) {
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
mod tests;
