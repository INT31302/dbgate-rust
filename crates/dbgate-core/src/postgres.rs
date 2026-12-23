use crate::error::{
    CommandError, TruncationReason, CONNECT_TIMEOUT_SECS, MAX_PREVIEW_BYTES, MAX_PREVIEW_ROWS,
    QUERY_TIMEOUT_SECS,
};
use crate::ssh::{SshTunnel, SshTunnelConfig, SshTunnelInfo};
use crate::ssl::{
    apply_to_openssl_builder, load_ssl_certs, normalize_ssl_certs, LoadedSslCerts,
    NormalizedSslCerts, SslCertConfig, SslCertSummary,
};
use futures_util::TryStreamExt;
use openssl::error::ErrorStack;
use openssl::ssl::{SslConnector, SslMethod, SslVerifyMode};
use postgres_openssl::MakeTlsConnector;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::error::Error as StdError;
use std::future::Future;
use std::io;
use std::net::{IpAddr, Ipv4Addr};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::RwLock;
use tokio::time::{timeout, timeout_at, Instant};
use tokio_postgres::types::Type;
use tokio_postgres::{
    config::SslMode, error::Severity, tls::MakeTlsConnect, tls::TlsConnect, Client, Config, Error,
    NoTls, SimpleQueryMessage,
};
use url::Url;

#[path = "pg_preview.rs"]
mod preview;
#[path = "pg_table.rs"]
mod table;
pub use table::{
    PgApplyChangesResult, PgCellValue, PgColumnMeta, PgDataRow, PgDdlResponse, PgDeleteRowInput,
    PgFilterOperator, PgForeignKeyDirection, PgForeignKeyLink, PgIdentityMode, PgInsertRowInput,
    PgRowIdentity, PgSortDirection, PgTableChangesInput, PgTableDataQueryOptions,
    PgTableDataResponse, PgTableFilterInput, PgTableSortInput, PgUpdateRowInput,
};

const CANCEL_TIMEOUT_SECS: u64 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TlsPolicy {
    Disable,
    Prefer,
    Require,
    VerifyCa,
    VerifyFull,
}

impl TlsPolicy {
    fn parse(value: &str) -> Result<Self, CommandError> {
        match value.trim().to_ascii_lowercase().as_str() {
            "" | "prefer" => Ok(Self::Prefer),
            "disable" => Ok(Self::Disable),
            "require" => Ok(Self::Require),
            "verify-ca" => Ok(Self::VerifyCa),
            "verify-full" => Ok(Self::VerifyFull),
            _ => Err(CommandError::validation(
                "지원하지 않는 sslmode입니다. disable, prefer, require, verify-ca, verify-full 중 하나를 사용하세요.",
                true,
            )),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Disable => "disable",
            Self::Prefer => "prefer",
            Self::Require => "require",
            Self::VerifyCa => "verify-ca",
            Self::VerifyFull => "verify-full",
        }
    }

    fn pg_ssl_mode(self) -> SslMode {
        match self {
            Self::Disable => SslMode::Disable,
            Self::Prefer => SslMode::Prefer,
            Self::Require | Self::VerifyCa | Self::VerifyFull => SslMode::Require,
        }
    }

    fn pg_ssl_mode_str(self) -> &'static str {
        match self.pg_ssl_mode() {
            SslMode::Disable => "disable",
            SslMode::Prefer => "prefer",
            SslMode::Require => "require",
            _ => "prefer",
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(tag = "mode", rename_all = "camelCase")]
pub enum PostgresConnectInput {
    #[serde(rename_all = "camelCase")]
    Uri {
        uri: String,
        #[serde(default)]
        ssh_tunnel: Option<SshTunnelConfig>,
        #[serde(default)]
        ssl_certs: Option<SslCertConfig>,
    },
    #[serde(rename_all = "camelCase")]
    Params {
        host: String,
        #[serde(default)]
        port: Option<u16>,
        #[serde(default)]
        database: Option<String>,
        user: String,
        #[serde(default)]
        password: Option<String>,
        #[serde(default)]
        ssl_mode: Option<String>,
        #[serde(default)]
        ssh_tunnel: Option<SshTunnelConfig>,
        #[serde(default)]
        ssl_certs: Option<SslCertConfig>,
    },
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionInfo {
    pub host: String,
    pub port: u16,
    pub database: String,
    pub user: String,
    pub ssl_mode: String,
    pub ssl_active: bool,
    pub server_version: String,
    pub ssh_tunnel: Option<SshTunnelInfo>,
    pub ssl_certs: Option<SslCertSummary>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Relation {
    pub schema: String,
    pub name: String,
    pub kind: String,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QueryResult {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Option<String>>>,
    pub count: u64,
    pub truncated: bool,
    pub truncation_reason: Option<TruncationReason>,
    pub statement_count: usize,
}

#[derive(Debug, Clone)]
struct ConnectionSpec {
    config: Config,
    tls: TlsPolicy,
    host: String,
    port: u16,
    connect_timeout: Duration,
    user: String,
    explicit_database: Option<String>,
    ssl_certs: Option<LoadedSslCerts>,
}

pub struct Database {
    client: Client,
    driver: tokio::task::JoinHandle<()>,
    info: ConnectionInfo,
    tls: TlsPolicy,
    tls_connector: Option<MakeTlsConnector>,
    query_timeout: Duration,
    spec: ConnectionSpec,
    ssh_tunnel: Option<Arc<SshTunnel>>,
    meta_cache: RwLock<HashMap<(String, String), Arc<table::RelationMeta>>>,
}

impl Drop for Database {
    fn drop(&mut self) {
        self.driver.abort();
    }
}

pub(crate) struct ExtractedPostgresProfile {
    pub host: String,
    pub port: u16,
    pub database: Option<String>,
    pub user: String,
    pub ssl_mode: String,
    pub password: Option<String>,
    pub ssh_tunnel: Option<SshTunnelConfig>,
    pub ssl_certs: Option<SslCertSummary>,
    pub client_key_password: Option<String>,
}

pub(crate) fn extract_profile_parts(
    input: &PostgresConnectInput,
) -> Result<ExtractedPostgresProfile, CommandError> {
    let (spec, normalized_ssl) = build_spec(input, None)?;
    let password = spec
        .config
        .get_password()
        .map(|p| String::from_utf8_lossy(p).into_owned())
        .filter(|p| !p.is_empty());
    let ssh_tunnel = ssh_tunnel_config(input).cloned();
    let (ssl_certs, client_key_password) = match normalized_ssl {
        Some(norm) => (Some(norm.summary), norm.client_key_password),
        None => (None, None),
    };
    Ok(ExtractedPostgresProfile {
        host: spec.host,
        port: spec.port,
        database: spec.explicit_database,
        user: spec.user,
        ssl_mode: spec.tls.as_str().to_owned(),
        password,
        ssh_tunnel,
        ssl_certs,
        client_key_password,
    })
}

fn build_spec(
    input: &PostgresConnectInput,
    tunnel_local_port: Option<u16>,
) -> Result<(ConnectionSpec, Option<NormalizedSslCerts>), CommandError> {
    let (spec, raw_ssl_certs) = match input {
        PostgresConnectInput::Uri { uri, ssl_certs, .. } => {
            (parse_uri(uri.trim(), tunnel_local_port)?, ssl_certs.as_ref())
        }
        PostgresConnectInput::Params {
            host,
            port,
            database,
            user,
            password,
            ssl_mode,
            ssl_certs,
            ..
        } => (
            build_params(
                host,
                *port,
                database.as_deref(),
                user,
                password.as_deref().unwrap_or(""),
                ssl_mode.as_deref(),
                tunnel_local_port,
            )?,
            ssl_certs.as_ref(),
        ),
    };

    let normalized_ssl = if spec.tls == TlsPolicy::Disable {
        None
    } else {
        normalize_ssl_certs(raw_ssl_certs)?
    };
    Ok((spec, normalized_ssl))
}

fn resolve_candidate_databases(explicit_db: Option<&str>, user: &str) -> Vec<String> {
    if let Some(db) = explicit_db.map(str::trim).filter(|d| !d.is_empty()) {
        return vec![db.to_owned()];
    }
    let mut candidates = Vec::with_capacity(3);
    for name in ["postgres", user.trim(), "template1"] {
        if !name.is_empty() && !candidates.iter().any(|existing| existing == name) {
            candidates.push(name.to_owned());
        }
    }
    candidates
}

fn should_fallback_database(err: &CommandError) -> bool {
    matches!(err.code.as_deref(), Some("3D000") | Some("42501"))
}

fn parse_connect_timeout(value: &str) -> Result<Duration, CommandError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Ok(Duration::from_secs(CONNECT_TIMEOUT_SECS));
    }
    let secs = trimmed.parse::<u64>().map_err(|_| {
        CommandError::validation(
            "connect_timeout 값이 올바르지 않습니다. 양의 정수(초)를 입력하세요.",
            true,
        )
    })?;
    let effective = if secs == 0 {
        CONNECT_TIMEOUT_SECS
    } else {
        secs.min(CONNECT_TIMEOUT_SECS)
    };
    Ok(Duration::from_secs(effective))
}

fn parse_uri(
    uri: &str,
    tunnel_local_port: Option<u16>,
) -> Result<ConnectionSpec, CommandError> {
    // Never forward parser diagnostics that may contain credentials to the UI.
    let invalid = "호스트와 사용자가 포함된 PostgreSQL 연결 문자열을 입력하세요.";
    let url = Url::parse(uri).map_err(|_| CommandError::validation(invalid, true))?;
    let host = match url.host_str() {
        Some(h) if !h.is_empty() => h.to_owned(),
        _ => return Err(CommandError::validation(invalid, true)),
    };
    if !matches!(url.scheme(), "postgresql" | "postgres")
        || url.username().is_empty()
        || url.fragment().is_some()
    {
        return Err(CommandError::validation(invalid, true));
    }

    let mut tls = TlsPolicy::Prefer;
    let mut connect_timeout = Duration::from_secs(CONNECT_TIMEOUT_SECS);
    let mut normalized_pairs: Vec<(String, String)> = Vec::new();
    for (key, value) in url.query_pairs() {
        match key.as_ref() {
            "sslmode" => {
                tls = TlsPolicy::parse(&value)?;
                normalized_pairs.push(("sslmode".into(), tls.pg_ssl_mode_str().into()));
            }
            "connect_timeout" => {
                connect_timeout = parse_connect_timeout(&value)?;
                normalized_pairs.push((
                    "connect_timeout".into(),
                    connect_timeout.as_secs().to_string(),
                ));
            }
            "channel_binding"
            | "application_name"
            | "options"
            | "target_session_attrs"
            | "keepalives"
            | "keepalives_idle"
            | "sslnegotiation" => {
                normalized_pairs.push((key.into_owned(), value.into_owned()));
            }
            unsupported => {
                return Err(CommandError::validation(
                    format!(
                        "지원하지 않는 URL 옵션 '{unsupported}'입니다. 지원 옵션: sslmode, channel_binding, application_name, connect_timeout, options, target_session_attrs."
                    ),
                    true,
                ));
            }
        }
    }

    let target_port = url.port().unwrap_or(5432);
    let mut normalized = url.clone();
    if let Some(local_port) = tunnel_local_port {
        // Keep the original target hostname in `normalized` for TLS SNI / verify-full,
        // while replacing only the TCP port and dialing 127.0.0.1 via hostaddr below.
        normalized
            .set_port(Some(local_port))
            .map_err(|_| CommandError::validation(invalid, true))?;
    }
    {
        let mut pairs = normalized.query_pairs_mut();
        pairs.clear();
        for (k, v) in &normalized_pairs {
            pairs.append_pair(k, v);
        }
    }

    let mut config: Config = normalized
        .as_str()
        .parse()
        .map_err(|_| CommandError::validation(invalid, true))?;
    config.ssl_mode(tls.pg_ssl_mode());
    config.connect_timeout(connect_timeout);
    if tunnel_local_port.is_some() {
        config.hostaddr(IpAddr::V4(Ipv4Addr::LOCALHOST));
    }
    if config.get_application_name().is_none() {
        config.application_name("DbGate.rs");
    }

    let user = config
        .get_user()
        .map(str::to_owned)
        .unwrap_or_else(|| url.username().to_owned());
    let explicit_database = if url.path().trim_matches('/').is_empty() {
        None
    } else {
        config
            .get_dbname()
            .map(str::trim)
            .filter(|d| !d.is_empty())
            .map(str::to_owned)
    };

    Ok(ConnectionSpec {
        config,
        tls,
        host,
        port: target_port,
        connect_timeout,
        user,
        explicit_database,
        ssl_certs: None,
    })
}

fn build_params(
    host: &str,
    port: Option<u16>,
    database: Option<&str>,
    user: &str,
    password: &str,
    ssl_mode: Option<&str>,
    tunnel_local_port: Option<u16>,
) -> Result<ConnectionSpec, CommandError> {
    let host = host.trim();
    let explicit_database = database
        .map(str::trim)
        .filter(|d| !d.is_empty())
        .map(str::to_owned);
    let user = user.trim();
    let target_port = port.unwrap_or(5432);

    if host.is_empty() || user.is_empty() {
        return Err(CommandError::validation(
            "호스트와 사용자 이름은 필수 항목입니다.",
            true,
        ));
    }
    if target_port == 0 {
        return Err(CommandError::validation(
            "포트는 1에서 65535 사이여야 합니다.",
            true,
        ));
    }

    let tls = TlsPolicy::parse(ssl_mode.unwrap_or("prefer"))?;
    let connect_timeout = Duration::from_secs(CONNECT_TIMEOUT_SECS);
    let dial_port = tunnel_local_port.unwrap_or(target_port);

    let mut config = Config::new();
    // `host` always stays the target PG hostname so OpenSSL verifies SNI & SAN/CN under verify-full.
    config
        .host(host)
        .port(dial_port)
        .user(user)
        .ssl_mode(tls.pg_ssl_mode())
        .connect_timeout(connect_timeout)
        .application_name("DbGate.rs");
    if let Some(ref db) = explicit_database {
        config.dbname(db);
    }
    if tunnel_local_port.is_some() {
        // TCP dials the SSH tunnel loopback listener instead of resolving/dialing `host` directly.
        config.hostaddr(IpAddr::V4(Ipv4Addr::LOCALHOST));
    }
    if !password.is_empty() {
        config.password(password);
    }

    Ok(ConnectionSpec {
        config,
        tls,
        host: host.to_owned(),
        port: target_port,
        connect_timeout,
        user: user.to_owned(),
        explicit_database,
        ssl_certs: None,
    })
}

/// Wraps `MakeTlsConnector` to record whether PostgreSQL actually upgraded the TCP stream to TLS
/// (e.g. under `sslmode=prefer`), eliminating the extra `pg_stat_ssl` round-trip query on connect.
#[derive(Clone)]
struct TrackingMakeTlsConnector {
    inner: MakeTlsConnector,
    ssl_active: Arc<AtomicBool>,
}

struct TrackingTlsConnect {
    inner: postgres_openssl::TlsConnector,
    ssl_active: Arc<AtomicBool>,
}

impl<S> MakeTlsConnect<S> for TrackingMakeTlsConnector
where
    MakeTlsConnector: MakeTlsConnect<
        S,
        Stream = postgres_openssl::TlsStream<S>,
        TlsConnect = postgres_openssl::TlsConnector,
    >,
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    type Stream = postgres_openssl::TlsStream<S>;
    type TlsConnect = TrackingTlsConnect;
    type Error = <MakeTlsConnector as MakeTlsConnect<S>>::Error;

    fn make_tls_connect(&mut self, domain: &str) -> Result<Self::TlsConnect, Self::Error> {
        let inner = self.inner.make_tls_connect(domain)?;
        Ok(TrackingTlsConnect {
            inner,
            ssl_active: Arc::clone(&self.ssl_active),
        })
    }
}

impl<S> TlsConnect<S> for TrackingTlsConnect
where
    postgres_openssl::TlsConnector: TlsConnect<S>,
    <postgres_openssl::TlsConnector as TlsConnect<S>>::Future: Send + 'static,
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    type Stream = <postgres_openssl::TlsConnector as TlsConnect<S>>::Stream;
    type Error = <postgres_openssl::TlsConnector as TlsConnect<S>>::Error;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Stream, Self::Error>> + Send>>;

    fn connect(self, stream: S) -> Self::Future {
        let flag = self.ssl_active;
        let fut = self.inner.connect(stream);
        Box::pin(async move {
            let res = fut.await;
            if res.is_ok() {
                flag.store(true, Ordering::Release);
            }
            res
        })
    }
}

fn make_tls_connector(
    policy: TlsPolicy,
    ssl_certs: Option<&LoadedSslCerts>,
) -> Result<MakeTlsConnector, CommandError> {
    let mut builder = SslConnector::builder(SslMethod::tls())
        .map_err(|_| CommandError::tls_connection("OpenSSL TLS 커넥터를 초기화할 수 없습니다."))?;
    if let Some(certs) = ssl_certs {
        apply_to_openssl_builder(&mut builder, certs)?;
    }
    match policy {
        TlsPolicy::Prefer | TlsPolicy::Require => {
            builder.set_verify(SslVerifyMode::NONE);
            let mut connector = MakeTlsConnector::new(builder.build());
            connector.set_callback(|ssl, _| {
                ssl.set_verify_hostname(false);
                Ok(())
            });
            Ok(connector)
        }
        TlsPolicy::VerifyCa => {
            builder.set_verify(SslVerifyMode::PEER);
            let mut connector = MakeTlsConnector::new(builder.build());
            connector.set_callback(|ssl, _| {
                ssl.set_verify_hostname(false);
                Ok(())
            });
            Ok(connector)
        }
        TlsPolicy::VerifyFull => {
            builder.set_verify(SslVerifyMode::PEER);
            Ok(MakeTlsConnector::new(builder.build()))
        }
        TlsPolicy::Disable => unreachable!("TLS connector should not be created for disable mode"),
    }
}

#[derive(Debug, PartialEq, Eq)]
enum TlsErrorKind {
    Certificate(Option<String>),
    ServerNoTls,
    Timeout,
    Handshake,
}

const SPECIFIC_X509_PHRASES: &[(&str, &str)] = &[
    (
        "self-signed certificate in certificate chain",
        "인증서 체인의 자체 서명 인증서",
    ),
    (
        "self signed certificate in certificate chain",
        "인증서 체인의 자체 서명 인증서",
    ),
    ("self-signed certificate", "자체 서명 인증서"),
    ("self signed certificate", "자체 서명 인증서"),
    (
        "unable to get local issuer certificate",
        "로컬 발급자 인증서를 찾을 수 없음",
    ),
    (
        "unable to get issuer certificate",
        "발급자 인증서를 찾을 수 없음",
    ),
    (
        "unable to verify the first certificate",
        "첫 번째 인증서를 검증할 수 없음",
    ),
    ("hostname mismatch", "호스트 이름 불일치"),
    ("ip address mismatch", "IP 주소 불일치"),
    ("certificate has expired", "인증서 만료"),
    ("certificate is not yet valid", "인증서 유효 기간 전"),
    ("certificate revoked", "폐기된 인증서"),
    ("certificate untrusted", "신뢰할 수 없는 인증서"),
    ("certificate rejected", "거부된 인증서"),
    ("invalid ca certificate", "유효하지 않은 CA 인증서"),
    ("certificate signature failure", "인증서 서명 검증 실패"),
    (
        "unsuitable certificate purpose",
        "적합하지 않은 인증서 용도",
    ),
    ("unknown ca", "신뢰할 수 없는 CA"),
    ("bad certificate", "잘못된 인증서"),
    ("certificate required", "클라이언트 인증서 필요"),
];

fn extract_specific_x509_reason(text: &str) -> Option<&'static str> {
    let lower = text.to_ascii_lowercase();
    for &(needle, label) in SPECIFIC_X509_PHRASES {
        if lower.contains(needle) {
            return Some(label);
        }
    }
    None
}

fn is_cert_verify_text(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("certificate verify failed")
        || lower.contains("x509")
        || extract_specific_x509_reason(&lower).is_some()
}

fn inspect_openssl_stack(stack: &ErrorStack) -> (bool, Option<String>, Option<String>) {
    let mut is_cert = false;
    let mut specific_reason: Option<String> = None;
    let mut fallback_reason: Option<String> = None;

    for err in stack.errors() {
        let lib = err.library().unwrap_or("");
        let reason = err.reason().unwrap_or("");
        let lib_lc = lib.to_ascii_lowercase();

        if let Some(label) = extract_specific_x509_reason(reason) {
            is_cert = true;
            if specific_reason.is_none() {
                specific_reason = Some(label.to_owned());
            }
        } else if lib_lc.contains("x509") || is_cert_verify_text(reason) {
            is_cert = true;
            if fallback_reason.is_none() && !reason.is_empty() {
                fallback_reason = Some(reason.to_owned());
            }
        }
    }

    (is_cert, specific_reason, fallback_reason)
}

fn inspect_tls_error_chain(error: &(dyn StdError + 'static)) -> TlsErrorKind {
    let mut is_cert_error = false;
    let mut specific_reason: Option<String> = None;
    let mut generic_reason: Option<String> = None;
    let mut is_server_no_tls = false;
    let mut is_timeout = false;

    let mut current = error.source();
    while let Some(src) = current {
        if let Some(io_err) = src.downcast_ref::<io::Error>() {
            if io_err.kind() == io::ErrorKind::TimedOut {
                is_timeout = true;
            }
        }

        if let Some(ssl_err) = src.downcast_ref::<openssl::ssl::Error>() {
            if ssl_err
                .io_error()
                .is_some_and(|io_err| io_err.kind() == io::ErrorKind::TimedOut)
            {
                is_timeout = true;
            }
            if let Some(stack) = ssl_err.ssl_error() {
                let (cert, spec, fallback) = inspect_openssl_stack(stack);
                if cert {
                    is_cert_error = true;
                    if let Some(r) = spec {
                        specific_reason.get_or_insert(r);
                    }
                    if let Some(r) = fallback {
                        generic_reason.get_or_insert(r);
                    }
                }
            }
        }

        if let Some(stack) = src.downcast_ref::<ErrorStack>() {
            let (cert, spec, fallback) = inspect_openssl_stack(stack);
            if cert {
                is_cert_error = true;
                if let Some(r) = spec {
                    specific_reason.get_or_insert(r);
                }
                if let Some(r) = fallback {
                    generic_reason.get_or_insert(r);
                }
            }
        }

        let display = src.to_string();
        let display_lc = display.to_ascii_lowercase();
        if display_lc.contains("server does not support tls") {
            is_server_no_tls = true;
        }
        if let Some(label) = extract_specific_x509_reason(&display) {
            is_cert_error = true;
            specific_reason.get_or_insert_with(|| label.to_owned());
        } else if is_cert_verify_text(&display) {
            is_cert_error = true;
        }

        current = src.source();
    }

    if is_cert_error {
        TlsErrorKind::Certificate(specific_reason.or(generic_reason))
    } else if is_server_no_tls {
        TlsErrorKind::ServerNoTls
    } else if is_timeout {
        TlsErrorKind::Timeout
    } else {
        TlsErrorKind::Handshake
    }
}

fn find_io_error_kind(error: &(dyn StdError + 'static)) -> Option<io::ErrorKind> {
    let mut current = error.source();
    while let Some(src) = current {
        if let Some(io_err) = src.downcast_ref::<io::Error>() {
            return Some(io_err.kind());
        }
        if let Some(ssl_err) = src.downcast_ref::<openssl::ssl::Error>() {
            if let Some(io_err) = ssl_err.io_error() {
                return Some(io_err.kind());
            }
        }
        current = src.source();
    }
    None
}

fn source_chain_contains(error: &(dyn StdError + 'static), needle: &str) -> bool {
    let needle_lc = needle.to_ascii_lowercase();
    let mut current = error.source();
    while let Some(src) = current {
        if src.to_string().to_ascii_lowercase().contains(&needle_lc) {
            return true;
        }
        current = src.source();
    }
    false
}

fn parse_severity_str(severity: &str) -> Option<Severity> {
    match severity.to_ascii_uppercase().as_str() {
        "PANIC" => Some(Severity::Panic),
        "FATAL" => Some(Severity::Fatal),
        "ERROR" => Some(Severity::Error),
        "WARNING" => Some(Severity::Warning),
        "NOTICE" => Some(Severity::Notice),
        "DEBUG" => Some(Severity::Debug),
        "INFO" => Some(Severity::Info),
        "LOG" => Some(Severity::Log),
        _ => None,
    }
}

fn is_connection_closed_sqlstate(code: &str) -> bool {
    matches!(
        code,
        "57P01" | "57P02" | "57P03" | "08000" | "08003" | "08006"
    )
}

fn classify_db_error(
    code: &str,
    message: &str,
    detail: Option<&str>,
    severity: Option<Severity>,
    is_connect: bool,
) -> CommandError {
    let is_fatal = matches!(severity, Some(Severity::Fatal | Severity::Panic));

    if code == "28P01" || code == "28000" || code.starts_with("28") {
        return CommandError::auth(
            Some(code.to_owned()),
            format!("인증에 실패했습니다: {message}"),
            is_connect || is_fatal,
        );
    }

    if is_connection_closed_sqlstate(code) {
        return CommandError::connection_closed(
            Some(code.to_owned()),
            format!("PostgreSQL 연결이 종료되었습니다: {message}. 다시 연결해 주세요."),
        );
    }

    if is_connect {
        return CommandError::connection(Some(code.to_owned()), message.to_owned());
    }

    if is_fatal {
        return CommandError::connection_closed(
            Some(code.to_owned()),
            format!("PostgreSQL 세션이 종료되었습니다: {message}. 다시 연결해 주세요."),
        );
    }

    let formatted = match detail.map(str::trim).filter(|d| !d.is_empty()) {
        Some(detail) => format!("{message} (상세: {detail})"),
        None => message.to_owned(),
    };
    CommandError::sql(Some(code.to_owned()), formatted)
}

fn classify_pg_error(error: &Error, tls: TlsPolicy, is_connect: bool) -> CommandError {
    if let Some(db_error) = error.as_db_error() {
        let severity = db_error
            .parsed_severity()
            .or_else(|| parse_severity_str(db_error.severity()));
        return classify_db_error(
            db_error.code().code(),
            db_error.message(),
            db_error.detail(),
            severity,
            is_connect,
        );
    }

    if error.is_closed() {
        return CommandError::connection_closed(
            None,
            "PostgreSQL 연결이 종료되었습니다. 다시 연결해 주세요.",
        );
    }

    match error.to_string().as_str() {
        "error performing TLS handshake" => match inspect_tls_error_chain(error) {
            TlsErrorKind::Certificate(Some(detail)) => CommandError::tls_certificate(format!(
                "TLS 인증서 검증에 실패했습니다({detail}). 서버 인증서, 신뢰할 수 있는 CA 및 호스트 이름을 확인하세요."
            )),
            TlsErrorKind::Certificate(None) => CommandError::tls_certificate(
                "TLS 인증서 검증에 실패했습니다. 서버 인증서, 신뢰할 수 있는 CA 및 호스트 이름을 확인하세요.",
            ),
            TlsErrorKind::ServerNoTls => CommandError::tls_connection(
                "PostgreSQL 서버가 TLS 연결을 지원하지 않습니다. 신뢰할 수 있는 로컬 네트워크에서만 SSL 모드를 prefer 또는 disable로 변경하세요.",
            ),
            TlsErrorKind::Timeout => CommandError::timeout(
                "PostgreSQL TLS 핸드셰이크 시간이 초과되었습니다. 서버와 네트워크 상태를 확인한 뒤 다시 시도하세요.",
            ),
            TlsErrorKind::Handshake => CommandError::tls_connection(match tls {
                TlsPolicy::VerifyCa | TlsPolicy::VerifyFull => {
                    "PostgreSQL TLS 핸드셰이크에 실패했습니다. 서버의 TLS 지원 여부와 SSL 설정을 확인하세요."
                }
                _ => {
                    "PostgreSQL TLS 연결에 실패했습니다. 서버가 SSL/TLS 연결을 허용하는지 확인하세요."
                }
            }),
        },
        "authentication error" => {
            let msg = if source_chain_contains(error, "channel binding") {
                "인증에 실패했습니다: 서버가 필수 채널 바인딩(channel binding)을 충족하지 못했습니다."
            } else if source_chain_contains(error, "unsupported authentication method") {
                "인증에 실패했습니다: 서버가 지원하지 않는 인증 방식을 요구했습니다."
            } else if source_chain_contains(error, "unsupported sasl mechanism") {
                "인증에 실패했습니다: 서버가 지원하지 않는 SASL 인증 방식을 요구했습니다."
            } else {
                "인증에 실패했습니다. 사용자 이름, 비밀번호 및 서버 인증 설정을 확인하세요."
            };
            CommandError::auth(None, msg, true)
        }
        "invalid configuration" => {
            if source_chain_contains(error, "password missing") {
                CommandError::auth(
                    None,
                    "인증에 실패했습니다: PostgreSQL 서버에서 비밀번호가 필요합니다.",
                    true,
                )
            } else {
                CommandError::validation("PostgreSQL 연결 설정이 올바르지 않습니다.", is_connect)
            }
        }
        "invalid connection string" => CommandError::validation(
            "호스트, 데이터베이스, 사용자가 포함된 PostgreSQL 연결 문자열을 입력하세요.",
            true,
        ),
        "timeout waiting for server" => {
            CommandError::timeout("PostgreSQL 서버 응답 대기 시간이 초과되었습니다.")
        }
        "error connecting to server" => match find_io_error_kind(error) {
            Some(io::ErrorKind::TimedOut) => CommandError::timeout(
                "PostgreSQL 서버에 연결하는 동안 시간이 초과되었습니다.",
            ),
            Some(io::ErrorKind::ConnectionRefused) => CommandError::connection(
                None,
                "PostgreSQL에 연결할 수 없습니다(연결 거부됨). 호스트와 포트를 확인하세요.",
            ),
            Some(
                io::ErrorKind::ConnectionReset
                | io::ErrorKind::ConnectionAborted
                | io::ErrorKind::BrokenPipe
                | io::ErrorKind::UnexpectedEof,
            ) => CommandError::connection(
                None,
                "PostgreSQL에 연결할 수 없습니다. 서버가 연결을 종료했습니다.",
            ),
            Some(io::ErrorKind::PermissionDenied) => CommandError::connection(
                None,
                "PostgreSQL에 연결할 수 없습니다. 서버 세션 모드가 target_session_attrs 조건과 일치하지 않습니다.",
            ),
            _ => CommandError::connection(
                None,
                "PostgreSQL에 연결할 수 없습니다. 호스트, 포트 및 네트워크 상태를 확인하세요.",
            ),
        },
        "error communicating with the server" => match find_io_error_kind(error) {
            Some(io::ErrorKind::TimedOut) => {
                CommandError::timeout("PostgreSQL 서버와 통신하는 동안 시간이 초과되었습니다.")
            }
            _ if !is_connect => CommandError::connection_closed(
                None,
                "PostgreSQL 연결이 중단되었습니다. 다시 연결해 주세요.",
            ),
            _ => CommandError::connection(
                None,
                "시작 단계에서 PostgreSQL 연결에 실패했습니다. 호스트, 포트, SSL 모드 및 네트워크를 확인하세요.",
            ),
        },
        _ if is_connect => CommandError::connection(
            None,
            "PostgreSQL 연결에 실패했습니다. 호스트, 포트, 자격 증명, SSL 모드 및 네트워크를 확인하세요.",
        ),
        _ => CommandError::connection_closed(
            None,
            "PostgreSQL 세션에서 예기치 않은 프로토콜 오류가 발생했습니다. 다시 연결해 주세요.",
        ),
    }
}

#[cfg(test)]
fn append_preview_row(
    result: &mut QueryResult,
    remaining_bytes: &mut usize,
    row_values: impl Iterator<Item = Option<String>>,
    row_byte_size: usize,
    max_rows: usize,
) {
    if result.truncated {
        return;
    }
    if result.rows.len() >= max_rows {
        result.truncated = true;
        result.truncation_reason = Some(TruncationReason::Rows);
        return;
    }
    if row_byte_size > *remaining_bytes {
        result.truncated = true;
        result.truncation_reason = Some(TruncationReason::Bytes);
        return;
    }
    *remaining_bytes -= row_byte_size;
    result.rows.push(row_values.collect());
}

fn ssh_tunnel_config(input: &PostgresConnectInput) -> Option<&SshTunnelConfig> {
    match input {
        PostgresConnectInput::Uri { ssh_tunnel, .. }
        | PostgresConnectInput::Params { ssh_tunnel, .. } => ssh_tunnel.as_ref(),
    }
}

fn classify_connect_with_tunnel(
    err: &Error,
    tls: TlsPolicy,
    tunnel: Option<&SshTunnel>,
) -> CommandError {
    let pg_err = classify_pg_error(err, tls, true);
    if let Some(ssh) = tunnel {
        // If PostgreSQL itself never responded (no DB SQLSTATE and no TLS cert error) and the SSH
        // port-forwarder recorded a direct-tcpip failure, surface the SSH error instead.
        if pg_err.code.is_none()
            && !matches!(
                pg_err.kind,
                crate::error::ErrorKind::Auth
                    | crate::error::ErrorKind::TlsCertificate
                    | crate::error::ErrorKind::TlsConnection
                    | crate::error::ErrorKind::Timeout
            )
        {
            if let Some(ssh_err) = ssh.take_last_forward_error() {
                return ssh_err;
            }
            if ssh.is_closed() {
                return CommandError::ssh_connection(
                    "PostgreSQL에 연결하는 동안 SSH 터널이 종료되었습니다.",
                );
            }
        }
    }
    pg_err
}

const RELATIONS_QUERY_SQL: &str = "SELECT n.nspname::text,
        c.relname::text,
        CASE c.relkind
          WHEN 'v' THEN 'view'
          WHEN 'm' THEN 'materialized_view'
          WHEN 'f' THEN 'foreign_table'
          ELSE 'table'
        END
 FROM pg_catalog.pg_class c
 JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
 WHERE c.relkind IN ('r', 'p', 'v', 'm', 'f')
   AND n.nspname NOT IN ('pg_catalog', 'information_schema')
   AND n.nspname !~ '^pg_(toast|temp)'
 ORDER BY n.nspname, c.relname";

const DATABASES_QUERY_SQL: &str = "SELECT datname::text
 FROM pg_catalog.pg_database
 WHERE NOT datistemplate AND datallowconn
 ORDER BY datname";

fn rows_to_relations(rows: &[tokio_postgres::Row]) -> Vec<Relation> {
    rows.iter()
        .map(|r| Relation {
            schema: r.get(0),
            name: r.get(1),
            kind: r.get(2),
        })
        .collect()
}

fn rows_to_databases(rows: Option<Vec<tokio_postgres::Row>>, current_db: &str) -> Vec<String> {
    let mut list: Vec<String> = match rows {
        Some(rows) => rows.iter().map(|r| r.get::<_, String>(0)).collect(),
        None => Vec::new(),
    };
    if !list.iter().any(|d| d == current_db) {
        list.push(current_db.to_owned());
        list.sort();
    }
    list
}

async fn open_single_database(
    spec: &ConnectionSpec,
    ssh_tunnel: Option<Arc<SshTunnel>>,
    cached_tls_connector: Option<MakeTlsConnector>,
    deadline: Instant,
    load_workspace: bool,
) -> Result<(Database, Vec<Relation>, Vec<String>), CommandError> {
    let timeout_secs = spec.connect_timeout.as_secs();

    let (client, driver, ssl_active, tls_connector) = match spec.tls {
        TlsPolicy::Disable => {
            let (client, connection) = timeout_at(deadline, spec.config.connect(NoTls))
                .await
                .map_err(|_| {
                    CommandError::timeout(format!(
                        "{timeout_secs}초 내에 연결하지 못했습니다. 호스트, 포트 및 네트워크 상태를 확인하세요."
                    ))
                })?
                .map_err(|err| classify_connect_with_tunnel(&err, spec.tls, ssh_tunnel.as_deref()))?;
            let driver = tokio::spawn(async move {
                let _ = connection.await;
            });
            (client, driver, false, None)
        }
        policy => {
            let connector = match cached_tls_connector {
                Some(c) => c,
                None => make_tls_connector(policy, spec.ssl_certs.as_ref())?,
            };
            let ssl_flag = Arc::new(AtomicBool::new(false));
            let tracker = TrackingMakeTlsConnector {
                inner: connector.clone(),
                ssl_active: Arc::clone(&ssl_flag),
            };
            let (client, connection) = timeout_at(deadline, spec.config.connect(tracker))
                .await
                .map_err(|_| {
                    CommandError::timeout(format!(
                        "{timeout_secs}초 내에 연결하지 못했습니다. 호스트, 포트 및 네트워크 상태를 확인하세요."
                    ))
                })?
                .map_err(|err| classify_connect_with_tunnel(&err, spec.tls, ssh_tunnel.as_deref()))?;
            let driver = tokio::spawn(async move {
                let _ = connection.await;
            });
            let active = ssl_flag.load(Ordering::Acquire);
            (client, driver, active, Some(connector))
        }
    };

    const META_SQL: &str =
        "SELECT current_database()::text, current_user::text, current_setting('server_version')::text";

    let (meta_row, relations, databases_rows) = if load_workspace {
        // Pipeline meta + relations + databases in a SINGLE round-trip via `query_typed*`!
        let (meta_res, rel_res, db_res) = tokio::join!(
            timeout_at(deadline, client.query_typed_one(META_SQL, &[])),
            timeout(
                Duration::from_secs(QUERY_TIMEOUT_SECS),
                client.query_typed(RELATIONS_QUERY_SQL, &[])
            ),
            timeout(
                Duration::from_secs(5),
                client.query_typed(DATABASES_QUERY_SQL, &[])
            ),
        );

        let meta_row = match meta_res {
            Ok(Ok(row)) => row,
            Ok(Err(err)) => {
                driver.abort();
                return Err(classify_connect_with_tunnel(
                    &err,
                    spec.tls,
                    ssh_tunnel.as_deref(),
                ));
            }
            Err(_) => {
                driver.abort();
                return Err(CommandError::timeout(format!(
                    "연결 핸드셰이크가 {timeout_secs}초를 초과했습니다."
                )));
            }
        };

        let relations = match rel_res {
            Ok(Ok(rows)) => rows_to_relations(&rows),
            Ok(Err(err)) => {
                driver.abort();
                let mut cmd_err = classify_pg_error(&err, spec.tls, false);
                cmd_err.disconnected = true;
                return Err(cmd_err);
            }
            Err(_) => {
                driver.abort();
                return Err(CommandError::timeout(format!(
                    "쿼리가 {QUERY_TIMEOUT_SECS}초를 초과하여 세션 연결을 종료했습니다. 다시 연결한 뒤 실행하세요. 이전 SQL은 자동으로 재실행되지 않습니다."
                )));
            }
        };

        let db_rows = match db_res {
            Ok(Ok(rows)) => Some(rows),
            _ => None,
        };
        (meta_row, relations, db_rows)
    } else {
        let meta_row = match timeout_at(deadline, client.query_typed_one(META_SQL, &[])).await {
            Ok(Ok(row)) => row,
            Ok(Err(err)) => {
                driver.abort();
                return Err(classify_connect_with_tunnel(
                    &err,
                    spec.tls,
                    ssh_tunnel.as_deref(),
                ));
            }
            Err(_) => {
                driver.abort();
                return Err(CommandError::timeout(format!(
                    "연결 핸드셰이크가 {timeout_secs}초를 초과했습니다."
                )));
            }
        };
        (meta_row, Vec::new(), None)
    };

    let current_db: String = meta_row.get(0);
    let databases = if load_workspace {
        rows_to_databases(databases_rows, &current_db)
    } else {
        Vec::new()
    };

    let info = ConnectionInfo {
        host: spec.host.clone(),
        port: spec.port,
        database: current_db,
        user: meta_row.get(1),
        ssl_mode: spec.tls.as_str().to_owned(),
        ssl_active,
        server_version: meta_row.get(2),
        ssh_tunnel: ssh_tunnel.as_ref().map(|t| t.info().clone()),
        ssl_certs: if ssl_active {
            spec.ssl_certs.as_ref().map(|c| c.summary.clone())
        } else {
            None
        },
    };

    let db = Database {
        client,
        driver,
        info,
        tls: spec.tls,
        tls_connector,
        query_timeout: Duration::from_secs(QUERY_TIMEOUT_SECS),
        spec: spec.clone(),
        ssh_tunnel,
        meta_cache: RwLock::new(HashMap::new()),
    };

    Ok((db, relations, databases))
}

async fn open_internal(
    input: &PostgresConnectInput,
    load_workspace: bool,
) -> Result<(Database, Vec<Relation>, Vec<String>), CommandError> {
    // Validate PG input and load SSL cert/key files on a blocking thread before touching SSH or network.
    let (mut initial_spec, normalized_ssl) = build_spec(input, None)?;
    let tls_policy = initial_spec.tls;
    let (loaded_ssl, cached_tls_connector) = tokio::task::spawn_blocking(move || {
        let loaded = load_ssl_certs(normalized_ssl.as_ref())?;
        drop(normalized_ssl);
        let connector = if tls_policy == TlsPolicy::Disable {
            None
        } else {
            Some(make_tls_connector(tls_policy, loaded.as_ref())?)
        };
        Ok::<_, CommandError>((loaded, connector))
    })
    .await
    .map_err(|_| CommandError::tls_connection("TLS 인증서를 불러오지 못했습니다."))??;
    initial_spec.ssl_certs = loaded_ssl.clone();

    let deadline = Instant::now() + initial_spec.connect_timeout;

    let (ssh_tunnel, base_spec) = if let Some(ssh_cfg) = ssh_tunnel_config(input) {
        let tunnel = Arc::new(
            SshTunnel::open(ssh_cfg, &initial_spec.host, initial_spec.port, deadline).await?,
        );
        let (mut tunneled_spec, _) = build_spec(input, Some(tunnel.local_port()))?;
        tunneled_spec.ssl_certs = loaded_ssl;
        (Some(tunnel), tunneled_spec)
    } else {
        (None, initial_spec)
    };

    let candidates =
        resolve_candidate_databases(base_spec.explicit_database.as_deref(), &base_spec.user);
    let mut last_err: Option<CommandError> = None;

    for (idx, candidate_db) in candidates.iter().enumerate() {
        let mut candidate_spec = base_spec.clone();
        candidate_spec.config.dbname(candidate_db);

        match open_single_database(
            &candidate_spec,
            ssh_tunnel.clone(),
            cached_tls_connector.clone(),
            deadline,
            load_workspace,
        )
        .await
        {
            Ok(result) => return Ok(result),
            Err(err) => {
                let has_more = idx + 1 < candidates.len();
                // Fall back ONLY on 3D000 (invalid_catalog_name) or 42501 (insufficient_privilege).
                // Never retry on auth (28P01/28000), TLS/cert, SSH, or timeout errors.
                if has_more && should_fallback_database(&err) {
                    last_err = Some(err);
                    continue;
                }
                return Err(err);
            }
        }
    }

    Err(last_err.unwrap_or_else(|| {
        CommandError::connection(
            None,
            "PostgreSQL 기본 데이터베이스에 연결하지 못했습니다.",
        )
    }))
}

pub async fn open(input: &PostgresConnectInput) -> Result<Database, CommandError> {
    let (db, _, _) = open_internal(input, false).await?;
    Ok(db)
}

pub async fn open_with_workspace(
    input: &PostgresConnectInput,
) -> Result<(Database, Vec<Relation>, Vec<String>), CommandError> {
    open_internal(input, true).await
}

impl Database {
    pub fn info(&self) -> &ConnectionInfo {
        &self.info
    }

    pub fn is_closed(&self) -> bool {
        self.client.is_closed()
            || self
                .ssh_tunnel
                .as_deref()
                .is_some_and(SshTunnel::is_closed)
    }

    #[cfg(test)]
    pub async fn databases(&self) -> Vec<String> {
        let query_res = timeout(
            Duration::from_secs(5),
            self.client.query_typed(DATABASES_QUERY_SQL, &[]),
        )
        .await;

        let rows = match query_res {
            Ok(Ok(rows)) => Some(rows),
            _ => None,
        };
        rows_to_databases(rows, &self.info.database)
    }

    pub async fn clear_meta_cache(&self) {
        self.meta_cache.write().await.clear();
    }

    pub async fn refresh_workspace(&self) -> Result<(Vec<Relation>, Vec<String>), CommandError> {
        if self.is_closed() {
            return Err(CommandError::connection_closed(
                None,
                "PostgreSQL 연결이 종료되었습니다. 다시 연결해 주세요.",
            ));
        }
        self.clear_meta_cache().await;
        // Pipeline relations + databases in a single round-trip via `query_typed`.
        let (rel_res, db_res) = tokio::join!(
            self.bounded(self.client.query_typed(RELATIONS_QUERY_SQL, &[])),
            timeout(
                Duration::from_secs(5),
                self.client.query_typed(DATABASES_QUERY_SQL, &[]),
            ),
        );
        let relations = rows_to_relations(&rel_res?);
        let db_rows = match db_res {
            Ok(Ok(rows)) => Some(rows),
            _ => None,
        };
        let databases = rows_to_databases(db_rows, &self.info.database);
        Ok((relations, databases))
    }

    pub async fn switch_database(
        &mut self,
        target_db: &str,
    ) -> Result<(ConnectionInfo, Vec<Relation>, Vec<String>), CommandError> {
        if self.is_closed() {
            return Err(CommandError::connection_closed(
                None,
                "PostgreSQL 연결이 종료되었습니다. 다시 연결해 주세요.",
            ));
        }

        let target_db = target_db.trim();
        if target_db.is_empty() {
            return Err(CommandError::validation(
                "전환할 데이터베이스 이름을 입력하세요.",
                false,
            ));
        }

        if target_db == self.info.database {
            let (relations, databases) = self.refresh_workspace().await?;
            return Ok((self.info.clone(), relations, databases));
        }

        let mut next_spec = self.spec.clone();
        next_spec.config.dbname(target_db);
        next_spec.explicit_database = Some(target_db.to_owned());
        let deadline = Instant::now() + next_spec.connect_timeout;

        let (new_db, relations, databases) = match open_single_database(
            &next_spec,
            self.ssh_tunnel.clone(),
            self.tls_connector.clone(),
            deadline,
            true,
        )
        .await
        {
            Ok(tuple) => tuple,
            Err(mut err) => {
                // Keep the previous active PostgreSQL connection alive on non-fatal switch errors
                // (e.g., 3D000 missing DB, 42501 insufficient privilege, per-DB 28000 pg_hba).
                if !self.is_closed()
                    && !matches!(
                        err.kind,
                        crate::error::ErrorKind::ConnectionClosed
                            | crate::error::ErrorKind::SshConnection
                    )
                {
                    err.disconnected = false;
                }
                return Err(err);
            }
        };

        let info = new_db.info().clone();

        // Swapping drops only the old PG client/driver; the shared Arc<SshTunnel> remains open.
        *self = new_db;
        Ok((info, relations, databases))
    }

    #[cfg(test)]
    fn set_query_timeout(&mut self, duration: Duration) {
        self.query_timeout = duration;
    }

    async fn cancel_best_effort(&self) {
        let token = self.client.cancel_token();
        let cancel_limit = Duration::from_secs(CANCEL_TIMEOUT_SECS);
        match self.tls {
            TlsPolicy::Disable => {
                let _ = timeout(cancel_limit, token.cancel_query(NoTls)).await;
            }
            policy => {
                let connector = self
                    .tls_connector
                    .clone()
                    .or_else(|| make_tls_connector(policy, self.spec.ssl_certs.as_ref()).ok());
                if let Some(connector) = connector {
                    let _ = timeout(cancel_limit, token.cancel_query(connector)).await;
                }
            }
        }
    }

    async fn bounded<T>(
        &self,
        operation: impl std::future::Future<Output = Result<T, Error>>,
    ) -> Result<T, CommandError> {
        match timeout(self.query_timeout, operation).await {
            Ok(result) => result.map_err(|err| classify_pg_error(&err, self.tls, false)),
            Err(_) => {
                self.cancel_best_effort().await;
                self.driver.abort();
                Err(CommandError::timeout(format!(
                    "쿼리가 {}초를 초과하여 세션 연결을 종료했습니다. 다시 연결한 뒤 실행하세요. 이전 SQL은 자동으로 재실행되지 않습니다.",
                    self.query_timeout.as_secs()
                )))
            }
        }
    }

    #[cfg(test)]
    pub async fn relations(&self) -> Result<Vec<Relation>, CommandError> {
        if self.is_closed() {
            return Err(CommandError::connection_closed(
                None,
                "PostgreSQL 연결이 종료되었습니다. 다시 연결해 주세요.",
            ));
        }

        let rows = self
            .bounded(self.client.query_typed(RELATIONS_QUERY_SQL, &[]))
            .await?;

        Ok(rows_to_relations(&rows))
    }

    /// Volatile functions can have side effects, which must not be cut off by the preview limit.
    /// Any function with a matching name counts, overloads and schemas are not resolved.
    async fn calls_volatile_function(&self, names: &[String]) -> bool {
        if names.is_empty() {
            return false;
        }
        self.client
            .query_typed_one(
                "SELECT EXISTS (SELECT 1 FROM pg_catalog.pg_proc
                 WHERE proname = ANY ($1) AND provolatile = 'v')",
                &[(&names, Type::NAME_ARRAY)],
            )
            .await
            // On failure the original SQL runs and reports the error itself.
            .map_or(true, |row| row.get(0))
    }

    pub async fn execute(&self, sql: &str) -> Result<QueryResult, CommandError> {
        if self.is_closed() {
            return Err(CommandError::connection_closed(
                None,
                "PostgreSQL 연결이 종료되었습니다. 다시 연결해 주세요.",
            ));
        }
        if sql.trim().is_empty() {
            return Err(CommandError::validation(
                "실행할 SQL 문을 입력하세요.",
                false,
            ));
        }

        self.bounded(async {
            // One row over the preview limit is enough to know that the result is truncated.
            let limited = match preview::limit_query(sql, MAX_PREVIEW_ROWS + 1) {
                Some(query)
                    if preview::supports_limit(&self.info.server_version)
                        && !self.calls_volatile_function(&query.called_names).await =>
                {
                    Some(query.sql)
                }
                _ => None,
            };
            // Simple query text protocol preserves arbitrary Postgres types, decimal precision,
            // multi-statement scripts, and duplicate column names.
            let stream = self
                .client
                .simple_query_raw(limited.as_deref().unwrap_or(sql))
                .await?;
            tokio::pin!(stream);
            let mut result = QueryResult::default();
            let mut remaining = MAX_PREVIEW_BYTES;
            let mut completed = false;
            let mut statement_count = 0usize;

            while let Some(event) = stream.try_next().await? {
                match event {
                    SimpleQueryMessage::RowDescription(cols) => {
                        if completed {
                            result = QueryResult::default();
                            remaining = MAX_PREVIEW_BYTES;
                            completed = false;
                        }
                        result.columns = cols.iter().map(|c| c.name().to_owned()).collect();
                    }
                    SimpleQueryMessage::Row(row) => {
                        if completed {
                            result = QueryResult::default();
                            remaining = MAX_PREVIEW_BYTES;
                            completed = false;
                        }
                        // Fast path: once truncated, skip UTF-8 decoding & allocation for remaining rows.
                        if result.truncated {
                            continue;
                        }
                        if result.rows.len() >= MAX_PREVIEW_ROWS {
                            result.truncated = true;
                            result.truncation_reason = Some(TruncationReason::Rows);
                            continue;
                        }
                        // Single-pass UTF-8 decode & byte-budget check (avoids double row.get per cell).
                        let col_count = row.len();
                        let mut values = Vec::with_capacity(col_count);
                        let mut row_bytes = 0usize;
                        let mut exceeded = false;
                        for i in 0..col_count {
                            let val = row.get(i);
                            row_bytes += 8 + val.map_or(0, str::len);
                            if row_bytes > remaining {
                                exceeded = true;
                                break;
                            }
                            values.push(val.map(str::to_owned));
                        }
                        if exceeded {
                            result.truncated = true;
                            result.truncation_reason = Some(TruncationReason::Bytes);
                        } else {
                            remaining -= row_bytes;
                            result.rows.push(values);
                        }
                    }
                    SimpleQueryMessage::CommandComplete(count) => {
                        if completed {
                            result = QueryResult::default();
                            remaining = MAX_PREVIEW_BYTES;
                        }
                        result.count = count;
                        statement_count += 1;
                        completed = true;
                    }
                    _ => {}
                }
            }
            result.statement_count = statement_count;
            if limited.is_some() {
                // The extra row only signals truncation, the total row count is unknown.
                result.count = result.count.min(MAX_PREVIEW_ROWS as u64);
            }
            Ok(result)
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::test_env::EnvVarGuard;
    use crate::error::ErrorKind;
    use crate::ssh::SshAuthMode;
    use std::fmt;
    use tokio_postgres::config::{ChannelBinding, Host};

    #[derive(Debug)]
    struct SyntheticError {
        msg: String,
        source: Option<Box<dyn StdError + Send + Sync>>,
    }

    impl SyntheticError {
        fn new(msg: impl Into<String>) -> Self {
            Self {
                msg: msg.into(),
                source: None,
            }
        }

        fn with_source(
            msg: impl Into<String>,
            source: impl StdError + Send + Sync + 'static,
        ) -> Self {
            Self {
                msg: msg.into(),
                source: Some(Box::new(source)),
            }
        }
    }

    impl fmt::Display for SyntheticError {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str(&self.msg)
        }
    }

    impl StdError for SyntheticError {
        fn source(&self) -> Option<&(dyn StdError + 'static)> {
            self.source.as_deref().map(|e| e as _)
        }
    }

    #[test]
    fn command_error_and_query_result_serialize_to_ipc_contract() {
        let err = CommandError::sql(Some("22012".into()), "division by zero");
        let err_json = serde_json::to_value(&err).unwrap();
        assert_eq!(
            err_json,
            serde_json::json!({
                "kind": "sql",
                "code": "22012",
                "message": "division by zero",
                "disconnected": false
            })
        );

        let res = QueryResult {
            columns: vec!["id".into()],
            rows: vec![vec![Some("1".into())]],
            count: 501,
            truncated: true,
            truncation_reason: Some(TruncationReason::Rows),
            statement_count: 1,
        };
        let res_json = serde_json::to_value(&res).unwrap();
        assert_eq!(
            res_json,
            serde_json::json!({
                "columns": ["id"],
                "rows": [["1"]],
                "count": 501,
                "truncated": true,
                "truncationReason": "rows",
                "statementCount": 1
            })
        );
    }

    #[test]
    fn tunneled_spec_preserves_target_hostname_for_sni_while_dialing_loopback() {
        let (params_spec, _) = build_spec(
            &PostgresConnectInput::Params {
                host: "pg-internal.mvp.test".into(),
                port: Some(55432),
                database: Some("mvp_primary".into()),
                user: "mvp_user".into(),
                password: Some("pw".into()),
                ssl_mode: Some("verify-full".into()),
                ssh_tunnel: None,
                ssl_certs: None,
            },
            Some(43210),
        )
        .unwrap();
        assert_eq!(params_spec.host, "pg-internal.mvp.test");
        assert_eq!(params_spec.port, 55432);
        assert_eq!(
            params_spec.config.get_hosts(),
            &[Host::Tcp("pg-internal.mvp.test".into())]
        );
        assert_eq!(
            params_spec.config.get_hostaddrs(),
            &[IpAddr::V4(Ipv4Addr::LOCALHOST)]
        );
        assert_eq!(params_spec.config.get_ports(), &[43210]);

        let uri_spec = parse_uri(
            "postgresql://mvp_user:pw@pg-internal.mvp.test:55432/mvp_primary?sslmode=verify-full",
            Some(43211),
        )
        .unwrap();
        assert_eq!(uri_spec.host, "pg-internal.mvp.test");
        assert_eq!(uri_spec.port, 55432);
        assert_eq!(
            uri_spec.config.get_hosts(),
            &[Host::Tcp("pg-internal.mvp.test".into())]
        );
        assert_eq!(
            uri_spec.config.get_hostaddrs(),
            &[IpAddr::V4(Ipv4Addr::LOCALHOST)]
        );
        assert_eq!(uri_spec.config.get_ports(), &[43211]);
    }

    #[test]
    fn uri_supports_standard_postgres_and_all_ssl_modes_and_connect_timeout() {
        let default_spec =
            parse_uri("postgresql://demo:p%40ss@localhost:5432/appdb", None).unwrap();
        assert_eq!(default_spec.tls, TlsPolicy::Prefer);
        assert_eq!(default_spec.config.get_ssl_mode(), SslMode::Prefer);
        assert_eq!(default_spec.config.get_password(), Some(&b"p@ss"[..]));
        assert_eq!(default_spec.config.get_application_name(), Some("DbGate.rs"));
        assert_eq!(default_spec.host, "localhost");
        assert_eq!(default_spec.port, 5432);
        assert_eq!(
            default_spec.connect_timeout,
            Duration::from_secs(CONNECT_TIMEOUT_SECS)
        );

        let disable_spec = parse_uri(
            "postgres://postgres@127.0.0.1/devdb?sslmode=disable&connect_timeout=5",
            None,
        )
        .unwrap();
        assert_eq!(disable_spec.tls, TlsPolicy::Disable);
        assert_eq!(disable_spec.connect_timeout, Duration::from_secs(5));
        assert_eq!(
            disable_spec.config.get_connect_timeout(),
            Some(&Duration::from_secs(5))
        );

        let capped_spec =
            parse_uri("postgres://postgres@localhost/devdb?connect_timeout=120", None).unwrap();
        assert_eq!(
            capped_spec.connect_timeout,
            Duration::from_secs(CONNECT_TIMEOUT_SECS)
        );

        let remote_spec = parse_uri(
            "postgresql://demo:s3cr3t@db.example.com:6432/prod?sslmode=verify-full&channel_binding=require&application_name=custom",
            None,
        )
        .unwrap();
        assert_eq!(remote_spec.tls, TlsPolicy::VerifyFull);
        assert_eq!(
            remote_spec.config.get_channel_binding(),
            ChannelBinding::Require
        );
        assert_eq!(remote_spec.config.get_application_name(), Some("custom"));
        assert_eq!(remote_spec.port, 6432);
    }

    #[test]
    fn optional_database_resolution_uri_parsing_and_fallback_policy() {
        assert_eq!(
            resolve_candidate_databases(None, "mvp_user"),
            vec!["postgres", "mvp_user", "template1"]
        );
        assert_eq!(
            resolve_candidate_databases(Some("   "), "postgres"),
            vec!["postgres", "template1"]
        );
        assert_eq!(
            resolve_candidate_databases(None, "template1"),
            vec!["postgres", "template1"]
        );
        assert_eq!(
            resolve_candidate_databases(Some("mvp_primary"), "mvp_user"),
            vec!["mvp_primary"]
        );

        let no_path = parse_uri("postgresql://mvp_user:pw@localhost:55432", None).unwrap();
        assert_eq!(no_path.explicit_database, None);
        assert_eq!(no_path.user, "mvp_user");

        let trailing_slash =
            parse_uri("postgresql://mvp_user:pw@localhost:55432/?sslmode=require", None).unwrap();
        assert_eq!(trailing_slash.explicit_database, None);
        assert_eq!(trailing_slash.tls, TlsPolicy::Require);

        let (blank_params, _) = build_spec(
            &PostgresConnectInput::Params {
                host: "localhost".into(),
                port: Some(55432),
                database: None,
                user: "mvp_user".into(),
                password: Some("pw".into()),
                ssl_mode: None,
                ssh_tunnel: None,
                ssl_certs: None,
            },
            None,
        )
        .unwrap();
        assert_eq!(blank_params.explicit_database, None);

        // Fallback triggers ONLY on 3D000 / 42501
        assert!(should_fallback_database(&CommandError::connection(
            Some("3D000".into()),
            "missing db"
        )));
        assert!(should_fallback_database(&CommandError::connection(
            Some("42501".into()),
            "permission denied"
        )));
        // Never fallback on auth, TLS, SSH, timeout, or generic connection errors
        assert!(!should_fallback_database(&CommandError::auth(
            Some("28P01".into()),
            "bad pass",
            true
        )));
        assert!(!should_fallback_database(&CommandError::auth(
            Some("28000".into()),
            "no pg_hba",
            true
        )));
        assert!(!should_fallback_database(&CommandError::tls_certificate(
            "cert err"
        )));
        assert!(!should_fallback_database(&CommandError::tls_connection(
            "tls err"
        )));
        assert!(!should_fallback_database(&CommandError::ssh_auth(
            "ssh auth"
        )));
        assert!(!should_fallback_database(&CommandError::timeout("timeout")));
        assert!(!should_fallback_database(&CommandError::connection(
            None,
            "refused"
        )));
    }

    #[test]
    fn uri_validation_hides_credentials_and_raw_uri() {
        let cases = [
            ("postgres://demo:topsecret@localhost/db?unknown=1", Some("unknown")),
            ("postgres://demo:topsecret@localhost/db?sslmode=bogus", Some("sslmode")),
            ("postgres://demo:topsecret@localhost/db?connect_timeout=abc", Some("connect_timeout")),
            ("postgres://demo:topsecret@localhost/db?connect_timeout=-5", Some("connect_timeout")),
            ("postgres://demo:topsecret@localhost/db?password=topsecret", Some("password")),
            ("http://demo:topsecret@localhost/db", None),
            ("postgresql://:topsecret@localhost/db", None),
            ("postgresql://demo:topsecret@localhost/db#frag", None),
            ("not-a-uri-topsecret", None),
        ];

        for (raw, expected_substr) in cases {
            let err = parse_uri(raw, None).unwrap_err();
            assert_eq!(err.kind, ErrorKind::Validation);
            assert!(err.disconnected);
            assert!(!err.message.contains("topsecret"));
            assert!(!err.message.contains(raw));
            if let Some(substr) = expected_substr {
                assert!(err.message.contains(substr));
            }
        }
    }

    #[test]
    fn params_builds_localhost_and_remote_specs() {
        let (local, _) = build_spec(
            &PostgresConnectInput::Params {
                host: "localhost".into(),
                port: Some(5432),
                database: Some("postgres".into()),
                user: "postgres".into(),
                password: Some("".into()),
                ssl_mode: Some("disable".into()),
                ssh_tunnel: None,
                ssl_certs: None,
            },
            None,
        )
        .unwrap();
        assert_eq!(local.tls, TlsPolicy::Disable);
        assert_eq!(local.config.get_password(), None);

        let (remote, _) = build_spec(
            &PostgresConnectInput::Params {
                host: "pg.internal.example".into(),
                port: None,
                database: Some("analytics".into()),
                user: "reader".into(),
                password: Some("pw".into()),
                ssl_mode: Some("verify-full".into()),
                ssh_tunnel: None,
                ssl_certs: None,
            },
            None,
        )
        .unwrap();
        assert_eq!(remote.port, 5432);
        assert_eq!(remote.tls, TlsPolicy::VerifyFull);
        assert_eq!(remote.config.get_password(), Some(&b"pw"[..]));
    }

    #[test]
    fn db_error_classification_covers_auth_closed_sql_and_connect_errors() {
        let auth_28p01 = classify_db_error(
            "28P01",
            "password authentication failed for user \"mvp_user\"",
            None,
            Some(Severity::Fatal),
            true,
        );
        assert_eq!(auth_28p01.kind, ErrorKind::Auth);
        assert_eq!(auth_28p01.code.as_deref(), Some("28P01"));
        assert!(auth_28p01.disconnected);

        for code in ["57P01", "57P02", "57P03", "08000", "08003", "08006"] {
            let err = classify_db_error(
                code,
                "terminating connection due to administrator command",
                None,
                Some(Severity::Fatal),
                false,
            );
            assert_eq!(err.kind, ErrorKind::ConnectionClosed);
            assert!(err.disconnected);
        }

        let div_zero = classify_db_error(
            "22012",
            "division by zero",
            None,
            Some(Severity::Error),
            false,
        );
        assert_eq!(div_zero.kind, ErrorKind::Sql);
        assert_eq!(div_zero.code.as_deref(), Some("22012"));
        assert!(!div_zero.disconnected);
    }

    #[test]
    fn tls_error_chain_distinguishes_certificate_vs_server_no_tls_vs_handshake_vs_timeout() {
        let self_signed = SyntheticError::with_source(
            "error performing TLS handshake",
            SyntheticError::new(
                "error:0A000086:SSL routines:tls_post_process_server_certificate:certificate verify failed: self-signed certificate in certificate chain",
            ),
        );
        assert_eq!(
            inspect_tls_error_chain(&self_signed),
            TlsErrorKind::Certificate(Some("인증서 체인의 자체 서명 인증서".into()))
        );

        let hostname_mismatch = SyntheticError::with_source(
            "error performing TLS handshake",
            SyntheticError::new(
                "error:0A000086:SSL routines:tls_post_process_server_certificate:certificate verify failed: Hostname mismatch",
            ),
        );
        assert_eq!(
            inspect_tls_error_chain(&hostname_mismatch),
            TlsErrorKind::Certificate(Some("호스트 이름 불일치".into()))
        );

        let no_tls = SyntheticError::with_source(
            "error performing TLS handshake",
            SyntheticError::new("server does not support TLS"),
        );
        assert_eq!(inspect_tls_error_chain(&no_tls), TlsErrorKind::ServerNoTls);

        let proto_err = SyntheticError::with_source(
            "error performing TLS handshake",
            SyntheticError::new("error:0A00010B:SSL routines::wrong version number"),
        );
        assert_eq!(inspect_tls_error_chain(&proto_err), TlsErrorKind::Handshake);

        let tls_timeout = SyntheticError::with_source(
            "error performing TLS handshake",
            io::Error::new(io::ErrorKind::TimedOut, "timed out"),
        );
        assert_eq!(inspect_tls_error_chain(&tls_timeout), TlsErrorKind::Timeout);
    }

    #[test]
    fn connection_refused_under_verify_full_classifies_as_connection_not_tls_certificate() {
        crate::block_on(async {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let unused_port = listener.local_addr().unwrap().port();
            drop(listener);

            let err = open(&PostgresConnectInput::Params {
                host: "127.0.0.1".into(),
                port: Some(unused_port),
                database: Some("postgres".into()),
                user: "postgres".into(),
                password: Some("NeverLeakThisPassword!".into()),
                ssl_mode: Some("verify-full".into()),
                ssh_tunnel: None,
                ssl_certs: None,
            })
            .await
            .err()
            .expect("connecting to closed port must fail");

            assert_eq!(err.kind, ErrorKind::Connection);
            assert!(err.disconnected);
            assert!(!err.message.contains("NeverLeakThisPassword!"));
        });
    }

    #[test]
    fn server_without_tls_classifies_as_tls_connection_not_tls_certificate() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            for _ in 0..2 {
                if let Ok((mut stream, _)) = listener.accept() {
                    let mut req = [0u8; 8];
                    let _ = stream.read_exact(&mut req);
                    let _ = stream.write_all(b"N");
                    let _ = stream.flush();
                }
            }
        });

        crate::block_on(async {
            for ssl_mode in ["require", "verify-full"] {
                let err = open(&PostgresConnectInput::Params {
                    host: "127.0.0.1".into(),
                    port: Some(port),
                    database: Some("postgres".into()),
                    user: "postgres".into(),
                    password: Some("TopSecretNoTlsPass!".into()),
                    ssl_mode: Some(ssl_mode.into()),
                    ssh_tunnel: None,
                    ssl_certs: None,
                })
                .await
                .err()
                .expect("non-TLS server must reject required TLS");

                assert_eq!(err.kind, ErrorKind::TlsConnection);
                assert!(err.disconnected);
                assert!(!err.message.contains("TopSecretNoTlsPass!"));
            }
        });

        let _ = server.join();
    }

    #[test]
    fn stalled_tcp_server_respects_uri_connect_timeout_and_classifies_as_timeout() {
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            if let Ok((_stream, _)) = listener.accept() {
                std::thread::sleep(Duration::from_secs(3));
            }
        });

        crate::block_on(async {
            let uri = format!(
                "postgresql://demo:TimeoutSecret!@127.0.0.1:{port}/postgres?sslmode=disable&connect_timeout=1"
            );
            let started = std::time::Instant::now();
            let err = open(&PostgresConnectInput::Uri {
                uri: uri.clone(),
                ssh_tunnel: None,
                ssl_certs: None,
            })
            .await
            .err()
            .expect("stalled server must time out");
            let elapsed = started.elapsed();

            assert_eq!(err.kind, ErrorKind::Timeout);
            assert!(err.disconnected);
            assert!(elapsed < Duration::from_secs(5));
            assert!(!err.message.contains("TimeoutSecret!"));
            assert!(!err.message.contains(&uri));
        });

        let _ = server.join();
    }

    #[test]
    fn real_openssl_untrusted_cert_under_verify_full_classifies_as_tls_certificate() {
        use openssl::asn1::Asn1Time;
        use openssl::bn::BigNum;
        use openssl::hash::MessageDigest;
        use openssl::pkey::PKey;
        use openssl::rsa::Rsa;
        use openssl::ssl::{SslAcceptor, SslMethod};
        use openssl::x509::{X509Builder, X509NameBuilder};
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let rsa = Rsa::generate(2048).unwrap();
        let pkey = PKey::from_rsa(rsa).unwrap();
        let mut name_builder = X509NameBuilder::new().unwrap();
        name_builder
            .append_entry_by_text("CN", "untrusted.example.test")
            .unwrap();
        let name = name_builder.build();

        let mut cert_builder = X509Builder::new().unwrap();
        cert_builder.set_version(2).unwrap();
        cert_builder
            .set_serial_number(&BigNum::from_u32(1).unwrap().to_asn1_integer().unwrap())
            .unwrap();
        cert_builder.set_subject_name(&name).unwrap();
        cert_builder.set_issuer_name(&name).unwrap();
        cert_builder.set_pubkey(&pkey).unwrap();
        cert_builder
            .set_not_before(&Asn1Time::days_from_now(0).unwrap())
            .unwrap();
        cert_builder
            .set_not_after(&Asn1Time::days_from_now(7).unwrap())
            .unwrap();
        cert_builder.sign(&pkey, MessageDigest::sha256()).unwrap();
        let cert = cert_builder.build();

        let mut acceptor_builder = SslAcceptor::mozilla_intermediate_v5(SslMethod::tls()).unwrap();
        acceptor_builder.set_private_key(&pkey).unwrap();
        acceptor_builder.set_certificate(&cert).unwrap();
        let acceptor = acceptor_builder.build();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut req = [0u8; 8];
                if stream.read_exact(&mut req).is_ok() {
                    let _ = stream.write_all(b"S");
                    let _ = stream.flush();
                    let _ = acceptor.accept(stream);
                }
            }
        });

        crate::block_on(async {
            let _guard = EnvVarGuard::remove("SSL_CERT_FILE");
            let err = open(&PostgresConnectInput::Params {
                host: "127.0.0.1".into(),
                port: Some(port),
                database: Some("postgres".into()),
                user: "postgres".into(),
                password: Some("CertTestSecret!".into()),
                ssl_mode: Some("verify-full".into()),
                ssh_tunnel: None,
                ssl_certs: None,
            })
            .await
            .err()
            .expect("untrusted self-signed cert must fail under verify-full");

            assert_eq!(err.kind, ErrorKind::TlsCertificate);
            assert!(err.disconnected);
            assert!(!err.message.contains("CertTestSecret!"));
        });

        let _ = server.join();
    }

    #[test]
    fn ssh_tunnel_verify_full_enforces_target_hostname_against_trusted_ca() {
        use openssl::asn1::Asn1Time;
        use openssl::bn::BigNum;
        use openssl::hash::MessageDigest;
        use openssl::pkey::PKey;
        use openssl::rsa::Rsa;
        use openssl::ssl::{SslAcceptor, SslMethod};
        use openssl::x509::extension::{BasicConstraints, SubjectAlternativeName};
        use openssl::x509::{X509Builder, X509NameBuilder};
        use russh::keys::ssh_key::Algorithm;
        use russh::keys::PrivateKey;
        use russh::server::{self, Auth, ChannelOpenHandle, Msg, Server as _, Session};
        use russh::{Channel, ChannelOpenFailure};
        use std::io::{Read, Write};
        use std::sync::Arc;
        use tokio::io::copy_bidirectional;
        use tokio::net::{TcpListener, TcpStream};

        // 1. Generate a CA + server cert whose SAN is ONLY `DNS:pg-internal.mvp.test`.
        let ca_rsa = Rsa::generate(2048).unwrap();
        let ca_pkey = PKey::from_rsa(ca_rsa).unwrap();
        let mut ca_name = X509NameBuilder::new().unwrap();
        ca_name.append_entry_by_text("CN", "DbGate Test CA").unwrap();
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
        srv_name
            .append_entry_by_text("CN", "pg-internal.mvp.test")
            .unwrap();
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
            .dns("pg-internal.mvp.test")
            .build(&srv_builder.x509v3_context(Some(&ca_cert), None))
            .unwrap();
        srv_builder.append_extension(san).unwrap();
        srv_builder.sign(&ca_pkey, MessageDigest::sha256()).unwrap();
        let srv_cert = srv_builder.build();

        let ca_pem_path = std::env::temp_dir().join(format!(
            "dbgate-pg-ssh-ca-{}.pem",
            std::process::id()
        ));
        std::fs::write(&ca_pem_path, ca_cert.to_pem().unwrap()).unwrap();
        let _cert_guard = EnvVarGuard::set(
            "SSL_CERT_FILE",
            ca_pem_path.to_string_lossy().as_ref(),
        );

        let mut acceptor_builder = SslAcceptor::mozilla_intermediate_v5(SslMethod::tls()).unwrap();
        acceptor_builder.set_private_key(&srv_pkey).unwrap();
        acceptor_builder.set_certificate(&srv_cert).unwrap();
        let acceptor = Arc::new(acceptor_builder.build());

        // Mock PG TLS listener: replies 'S' to SSLRequest, completes TLS handshake, then closes cleanly.
        let pg_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let pg_port = pg_listener.local_addr().unwrap().port();
        let pg_acceptor = Arc::clone(&acceptor);
        let pg_thread = std::thread::spawn(move || {
            for _ in 0..2 {
                if let Ok((mut stream, _)) = pg_listener.accept() {
                    let mut req = [0u8; 8];
                    if stream.read_exact(&mut req).is_ok() {
                        let _ = stream.write_all(b"S");
                        let _ = stream.flush();
                        if let Ok(mut tls_stream) = pg_acceptor.accept(stream) {
                            // Read PG startup packet and immediately close (proving TLS verify-full SUCCEEDED!)
                            let mut buf = [0u8; 8];
                            let _ = tls_stream.read(&mut buf);
                        }
                    }
                }
            }
        });

        #[derive(Clone)]
        struct ForwardToMockPg {
            pg_port: u16,
        }
        impl server::Server for ForwardToMockPg {
            type Handler = Self;
            fn new_client(&mut self, _: Option<std::net::SocketAddr>) -> Self {
                self.clone()
            }
        }
        impl server::Handler for ForwardToMockPg {
            type Error = russh::Error;
            async fn auth_password(
                &mut self,
                user: &str,
                password: &str,
            ) -> Result<Auth, Self::Error> {
                if user == "sshuser" && password == "sshpass" {
                    Ok(Auth::Accept)
                } else {
                    Ok(Auth::reject())
                }
            }
            async fn channel_open_direct_tcpip(
                &mut self,
                channel: Channel<Msg>,
                _host: &str,
                _port: u32,
                _orig_host: &str,
                _orig_port: u32,
                reply: ChannelOpenHandle,
                _session: &mut Session,
            ) -> Result<(), Self::Error> {
                let Ok(mut upstream) = TcpStream::connect(("127.0.0.1", self.pg_port)).await else {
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
        }

        crate::block_on(async {
            let host_key = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap();
            let mut srv_cfg = server::Config {
                auth_rejection_time: Duration::from_millis(10),
                ..Default::default()
            };
            srv_cfg.keys.push(host_key);
            let ssh_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let ssh_port = ssh_listener.local_addr().unwrap().port();
            let ssh_task = tokio::spawn(async move {
                let mut s = ForwardToMockPg { pg_port };
                let _ = s.run_on_socket(Arc::new(srv_cfg), &ssh_listener).await;
            });

            let ssh_cfg = SshTunnelConfig {
                host: "127.0.0.1".into(),
                port: Some(ssh_port),
                user: "sshuser".into(),
                auth_mode: SshAuthMode::Password,
                password: Some("sshpass".into()),
                private_key_path: None,
                passphrase: None,
                strict_host_key_check: Some(false),
            };

            // A) Hostname MISMATCH (`wrong-host.mvp.test`) over SSH tunnel MUST fail with `tls_certificate`
            //    even though TCP dials 127.0.0.1 and the CA is trusted!
            let mismatch_err = open(&PostgresConnectInput::Params {
                host: "wrong-host.mvp.test".into(),
                port: Some(55432),
                database: Some("postgres".into()),
                user: "postgres".into(),
                password: Some("pgsecret".into()),
                ssl_mode: Some("verify-full".into()),
                ssh_tunnel: Some(ssh_cfg.clone()),
                ssl_certs: None,
            })
            .await
            .err()
            .expect("hostname mismatch over SSH tunnel must fail");
            assert_eq!(
                mismatch_err.kind,
                ErrorKind::TlsCertificate,
                "expected tls_certificate for hostname mismatch, got {:?}",
                mismatch_err
            );
            assert!(
                mismatch_err.message.contains("호스트 이름 불일치"),
                "expected hostname mismatch detail, got {}",
                mismatch_err.message
            );

            // B) Matching SAN (`pg-internal.mvp.test`) over SSH tunnel MUST pass TLS verification
            //    (and fail only after handshake when our mock PG closes the stream -> NOT tls_certificate!).
            let matched_err = open(&PostgresConnectInput::Params {
                host: "pg-internal.mvp.test".into(),
                port: Some(55432),
                database: Some("postgres".into()),
                user: "postgres".into(),
                password: Some("pgsecret".into()),
                ssl_mode: Some("verify-full".into()),
                ssh_tunnel: Some(ssh_cfg),
                ssl_certs: None,
            })
            .await
            .err()
            .expect("mock PG closes after TLS handshake");
            assert_ne!(
                matched_err.kind,
                ErrorKind::TlsCertificate,
                "matching SAN over SSH tunnel must pass verify-full, got {:?}",
                matched_err
            );
            assert_ne!(matched_err.kind, ErrorKind::TlsConnection);

            ssh_task.abort();
        });

        let _ = pg_thread.join();
        let _ = std::fs::remove_file(&ca_pem_path);
    }

    #[test]
    fn truncation_metadata_distinguishes_row_limit_and_byte_limit() {
        let mut res = QueryResult::default();
        let mut remaining = MAX_PREVIEW_BYTES;
        for i in 0..MAX_PREVIEW_ROWS {
            append_preview_row(
                &mut res,
                &mut remaining,
                std::iter::once(Some(i.to_string())),
                16,
                MAX_PREVIEW_ROWS,
            );
        }
        assert_eq!(res.rows.len(), MAX_PREVIEW_ROWS);
        assert!(!res.truncated);
        assert_eq!(res.truncation_reason, None);

        append_preview_row(
            &mut res,
            &mut remaining,
            std::iter::once(Some("500".into())),
            16,
            MAX_PREVIEW_ROWS,
        );
        assert!(res.truncated);
        assert_eq!(res.truncation_reason, Some(TruncationReason::Rows));

        let mut byte_res = QueryResult::default();
        let mut byte_remaining = 100usize;
        append_preview_row(
            &mut byte_res,
            &mut byte_remaining,
            std::iter::once(Some("a".repeat(60))),
            68,
            MAX_PREVIEW_ROWS,
        );
        append_preview_row(
            &mut byte_res,
            &mut byte_remaining,
            std::iter::once(Some("b".repeat(60))),
            68,
            MAX_PREVIEW_ROWS,
        );
        assert!(byte_res.truncated);
        assert_eq!(byte_res.truncation_reason, Some(TruncationReason::Bytes));
        assert_eq!(byte_res.rows.len(), 1);
    }

    #[test]
    fn custom_ca_and_mtls_encrypted_key_handshake_in_process() {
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

        let (ca_cert, ca_key) = make_ca("DbGate PG mTLS CA");
        let (other_ca_cert, _) = make_ca("Unrelated Other CA");

        // Server cert signed by ca_cert with SAN IP:127.0.0.1 & DNS:localhost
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

        // Client cert signed by ca_cert
        let cli_key = PKey::from_rsa(Rsa::generate(2048).unwrap()).unwrap();
        let other_cli_key = PKey::from_rsa(Rsa::generate(2048).unwrap()).unwrap();
        let mut cli_name = X509NameBuilder::new().unwrap();
        cli_name.append_entry_by_text("CN", "mvp_user").unwrap();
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

        let dir = std::env::temp_dir().join(format!("dbgate-pg-mtls-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let ca_path = dir.join("ca.crt");
        let other_ca_path = dir.join("other_ca.crt");
        let cli_cert_path = dir.join("client.crt");
        let cli_enc_key_path = dir.join("client_enc.key");
        let cli_other_key_path = dir.join("unrelated.key");
        let key_pass = "PgMtlsPass!2026";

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
                if let Ok((mut stream, _)) = listener.accept() {
                    let mut req = [0u8; 8];
                    if stream.read_exact(&mut req).is_ok() {
                        let _ = stream.write_all(b"S");
                        let _ = stream.flush();
                        if let Ok(mut tls_stream) = srv_acc.accept(stream) {
                            let mut buf = [0u8; 8];
                            let _ = tls_stream.read(&mut buf);
                        }
                    }
                }
            }
        });

        crate::block_on(async {
            let _guard = EnvVarGuard::remove("SSL_CERT_FILE");

            // 1. Unpaired client cert without key -> validation error before network
            let unpaired = open(&PostgresConnectInput::Params {
                host: "127.0.0.1".into(),
                port: Some(port),
                database: Some("postgres".into()),
                user: "mvp_user".into(),
                password: Some("pw".into()),
                ssl_mode: Some("verify-full".into()),
                ssh_tunnel: None,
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

            // 2. Wrong passphrase -> immediate tls_certificate without leaking passphrase
            let wrong_pass = "WrongPgKeyPass!999";
            let bad_pw = open(&PostgresConnectInput::Params {
                host: "127.0.0.1".into(),
                port: Some(port),
                database: Some("postgres".into()),
                user: "mvp_user".into(),
                password: Some("pw".into()),
                ssl_mode: Some("verify-full".into()),
                ssh_tunnel: None,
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

            // 3. Mismatched cert & key -> immediate tls_certificate before network
            let mismatch = open(&PostgresConnectInput::Params {
                host: "127.0.0.1".into(),
                port: Some(port),
                database: Some("postgres".into()),
                user: "mvp_user".into(),
                password: Some("pw".into()),
                ssl_mode: Some("verify-full".into()),
                ssh_tunnel: None,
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
            let wrong_ca = open(&PostgresConnectInput::Params {
                host: "127.0.0.1".into(),
                port: Some(port),
                database: Some("postgres".into()),
                user: "mvp_user".into(),
                password: Some("pw".into()),
                ssl_mode: Some("verify-full".into()),
                ssh_tunnel: None,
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

            // 5. Correct CA but missing client cert -> server rejects mTLS handshake
            let no_cli = open(&PostgresConnectInput::Params {
                host: "127.0.0.1".into(),
                port: Some(port),
                database: Some("postgres".into()),
                user: "mvp_user".into(),
                password: Some("pw".into()),
                ssl_mode: Some("verify-full".into()),
                ssh_tunnel: None,
                ssl_certs: Some(SslCertConfig {
                    ca_cert_path: Some(ca_path.to_string_lossy().into_owned()),
                    ..Default::default()
                }),
            })
            .await
            .err()
            .unwrap();
            assert!(
                matches!(
                    no_cli.kind,
                    ErrorKind::TlsCertificate | ErrorKind::TlsConnection | ErrorKind::Connection
                ),
                "expected mTLS rejection without client cert, got {:?}",
                no_cli
            );

            // 6. Correct CA + client cert + encrypted client key + passphrase under verify-full (SSL_CERT_FILE unset!)
            //    Passes TLS+mTLS handshake cleanly and only hits mock PG closing stream afterward!
            let ok_tls = open(&PostgresConnectInput::Params {
                host: "127.0.0.1".into(),
                port: Some(port),
                database: Some("postgres".into()),
                user: "mvp_user".into(),
                password: Some("pw".into()),
                ssl_mode: Some("verify-full".into()),
                ssh_tunnel: None,
                ssl_certs: Some(SslCertConfig {
                    ca_cert_path: Some(ca_path.to_string_lossy().into_owned()),
                    client_cert_path: Some(cli_cert_path.to_string_lossy().into_owned()),
                    client_key_path: Some(cli_enc_key_path.to_string_lossy().into_owned()),
                    client_key_password: Some(key_pass.into()),
                }),
            })
            .await
            .err()
            .expect("mock PG closes after TLS+mTLS handshake");
            assert_ne!(
                ok_tls.kind,
                ErrorKind::TlsCertificate,
                "custom CA + encrypted mTLS key should pass verify-full, got {:?}",
                ok_tls
            );
            assert_ne!(ok_tls.kind, ErrorKind::TlsConnection);

            // 7. URI mode also applies custom CA + mTLS cleanly
            let ok_uri_tls = open(&PostgresConnectInput::Uri {
                uri: format!("postgresql://mvp_user:pw@127.0.0.1:{port}/postgres?sslmode=verify-full"),
                ssh_tunnel: None,
                ssl_certs: Some(SslCertConfig {
                    ca_cert_path: Some(ca_path.to_string_lossy().into_owned()),
                    client_cert_path: Some(cli_cert_path.to_string_lossy().into_owned()),
                    client_key_path: Some(cli_enc_key_path.to_string_lossy().into_owned()),
                    client_key_password: Some(key_pass.into()),
                }),
            })
            .await
            .err()
            .expect("mock PG closes after URI TLS+mTLS handshake");
            assert_ne!(ok_uri_tls.kind, ErrorKind::TlsCertificate);
            assert_ne!(ok_uri_tls.kind, ErrorKind::TlsConnection);
        });

        let _ = server.join();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[ignore = "requires DBGATE_TEST_URL pointing to a live PostgreSQL server"]
    fn live_query_preview_stops_at_row_limit() {
        crate::block_on(async {
            let db = open(&PostgresConnectInput::Uri {
                uri: std::env::var("DBGATE_TEST_URL")
                    .expect("Set DBGATE_TEST_URL=postgresql://user:pass@localhost:5432/postgres"),
                ssh_tunnel: None,
                ssl_certs: None,
            })
            .await
            .unwrap();
            let cell = |res: &QueryResult| res.rows[0][0].clone().unwrap();

            db.execute(
                "DROP SCHEMA IF EXISTS dbgate_preview_test CASCADE;
                 CREATE SCHEMA dbgate_preview_test;
                 SET search_path = dbgate_preview_test;
                 CREATE TABLE log (id int);
                 CREATE TABLE small AS SELECT g AS id FROM generate_series(1, 600) g;
                 CREATE FUNCTION touch(v int) RETURNS int LANGUAGE sql VOLATILE
                   AS 'INSERT INTO log VALUES (v) RETURNING id';
                 CREATE FUNCTION plus_one(v int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT v + 1';",
            )
            .await
            .unwrap();

            // Would run for hours if the server had to produce all rows.
            let endless = "SELECT a.id, b.id, 'x' AS id, plus_one(a.id)
                 FROM small a, small b, small c, small d; -- note";
            let started = std::time::Instant::now();
            let res = db.execute(endless).await.unwrap();
            assert!(started.elapsed() < Duration::from_secs(5));
            assert_eq!(res.columns, ["id", "id", "id", "plus_one"]);
            assert_eq!(res.rows.len(), MAX_PREVIEW_ROWS);
            assert_eq!(res.truncation_reason, Some(TruncationReason::Rows));
            // The total is not known, so it must not be reported as 501.
            assert_eq!(res.count, MAX_PREVIEW_ROWS as u64);
            assert_eq!(res.statement_count, 1);

            // Results which fit keep the exact count, order is preserved.
            let exact = db
                .execute("SELECT id FROM small WHERE id <= 500 ORDER BY id DESC")
                .await
                .unwrap();
            assert_eq!((exact.rows.len(), exact.count, exact.truncated), (500, 500, false));
            assert_eq!(cell(&exact), "500");
            assert_eq!(exact.rows[499][0].as_deref(), Some("1"));

            // Side effects are never cut off.
            let touched = db.execute("SELECT touch(id) FROM small").await.unwrap();
            assert_eq!((touched.rows.len(), touched.count, touched.truncated), (500, 600, true));
            assert_eq!(cell(&db.execute("SELECT count(*) FROM log").await.unwrap()), "600");
            let written = db
                .execute("WITH d AS (DELETE FROM log RETURNING id) SELECT * FROM d")
                .await
                .unwrap();
            assert_eq!(written.count, 600);
            assert_eq!(cell(&db.execute("SELECT count(*) FROM log").await.unwrap()), "0");

            // The user's transaction survives and errors keep their codes.
            db.execute("BEGIN").await.unwrap();
            db.execute("INSERT INTO log VALUES (1)").await.unwrap();
            assert_eq!(db.execute(endless).await.unwrap().rows.len(), MAX_PREVIEW_ROWS);
            assert_eq!(cell(&db.execute("SELECT count(*) FROM log").await.unwrap()), "1");
            db.execute("ROLLBACK").await.unwrap();
            assert_eq!(cell(&db.execute("SELECT count(*) FROM log").await.unwrap()), "0");

            for (sql, code) in [
                ("SELECT * FROM missing_table", "42P01"),
                ("SELECT missing_function(1)", "42883"),
                ("SELECT 1/0", "22012"),
                ("SELECT 1 FROM", "42601"),
            ] {
                assert_eq!(db.execute(sql).await.unwrap_err().code.as_deref(), Some(code), "{sql}");
            }
            db.execute("BEGIN").await.unwrap();
            db.execute("SELECT 1/0").await.unwrap_err();
            let aborted = db.execute("SELECT plus_one(1)").await.unwrap_err();
            assert_eq!(aborted.code.as_deref(), Some("25P02"));
            db.execute("ROLLBACK").await.unwrap();

            // Forms with special parsing rules.
            for (sql, rows) in [
                ("VALUES (1), (2)", 2),
                ("TABLE small", 500),
                ("SELECT FROM small WHERE id < 4", 3),
                ("(SELECT 1) UNION ALL (SELECT 1) ORDER BY 1", 2),
                ("SELECT * FROM small LIMIT 3 OFFSET 2", 3),
                ("SELECT * FROM small LIMIT 3 FOR UPDATE", 3),
                ("SELECT 1; SELECT id FROM small LIMIT 2", 2),
            ] {
                assert_eq!(db.execute(sql).await.unwrap().rows.len(), rows, "{sql}");
            }

            db.execute("DROP SCHEMA dbgate_preview_test CASCADE").await.unwrap();
        });
    }

    #[test]
    #[ignore = "requires DBGATE_TEST_URL pointing to a live PostgreSQL server"]
    fn live_postgres() {
        crate::block_on(async {
            let base_url = std::env::var("DBGATE_TEST_URL")
                .expect("Set DBGATE_TEST_URL=postgresql://user:pass@localhost:5432/postgres");
            let parsed = Url::parse(&base_url).unwrap();
            let base_spec = parse_uri(&base_url, None).unwrap();
            let decoded_user = base_spec.config.get_user().unwrap().to_owned();
            let decoded_password = base_spec
                .config
                .get_password()
                .map(|p| String::from_utf8(p.to_vec()).unwrap())
                .unwrap_or_default();
            let decoded_db = base_spec.config.get_dbname().unwrap().to_owned();

            // 1. Plain localhost connection (sslmode=disable)
            let mut plain_url = parsed.clone();
            plain_url.set_query(Some("sslmode=disable"));
            let plain_db = open(&PostgresConnectInput::Uri {
                uri: plain_url.to_string(),
                ssh_tunnel: None,
                ssl_certs: None,
            })
            .await
            .expect("plain localhost connection should succeed");
            assert!(!plain_db.info().ssl_active);
            assert_eq!(plain_db.info().ssl_mode, "disable");
            assert!(plain_db.info().ssh_tunnel.is_none());
            assert!(plain_db.info().ssl_certs.is_none());
            drop(plain_db);

            // 2. Wrong password auth failure
            let wrong_pw = "WrongSecretPass!999";
            let auth_err = open(&PostgresConnectInput::Params {
                host: base_spec.host.clone(),
                port: Some(base_spec.port),
                database: Some(decoded_db.clone()),
                user: decoded_user.clone(),
                password: Some(wrong_pw.into()),
                ssl_mode: Some("require".into()),
                ssh_tunnel: None,
                ssl_certs: None,
            })
            .await
            .err()
            .expect("wrong password must fail");
            assert_eq!(auth_err.kind, ErrorKind::Auth);
            assert!(auth_err.disconnected);
            assert!(matches!(
                auth_err.code.as_deref(),
                Some("28P01") | Some("28000")
            ));
            assert!(!auth_err.message.contains(wrong_pw));

            // 2a. Wrong password with omitted DB must also fail immediately with auth (no retry)
            let omitted_auth_err = open(&PostgresConnectInput::Params {
                host: base_spec.host.clone(),
                port: Some(base_spec.port),
                database: None,
                user: decoded_user.clone(),
                password: Some(wrong_pw.into()),
                ssl_mode: Some("require".into()),
                ssh_tunnel: None,
                ssl_certs: None,
            })
            .await
            .err()
            .expect("wrong password with omitted DB must fail");
            assert_eq!(omitted_auth_err.kind, ErrorKind::Auth);
            assert!(omitted_auth_err.disconnected);
            assert!(!omitted_auth_err.message.contains(wrong_pw));

            // 2b. Missing password against password-protected server
            if !decoded_password.is_empty() {
                let missing_pw_err = open(&PostgresConnectInput::Params {
                    host: base_spec.host.clone(),
                    port: Some(base_spec.port),
                    database: Some(decoded_db.clone()),
                    user: decoded_user.clone(),
                    password: Some("".into()),
                    ssl_mode: Some("require".into()),
                    ssh_tunnel: None,
                    ssl_certs: None,
                })
                .await
                .err()
                .expect("empty password must fail");
                assert_eq!(missing_pw_err.kind, ErrorKind::Auth);
                assert!(missing_pw_err.disconnected);
            }

            // 2c. Connect with omitted database (Params + URI without /dbname) & switch_database
            let mut no_db_url = parsed.clone();
            no_db_url.set_path("");
            no_db_url.set_query(Some("sslmode=require"));
            let omitted_uri_db = open(&PostgresConnectInput::Uri {
                uri: no_db_url.to_string(),
                ssh_tunnel: None,
                ssl_certs: None,
            })
            .await
            .expect("URI without /dbname should connect to default database");
            assert!(!omitted_uri_db.info().database.is_empty());
            drop(omitted_uri_db);

            let mut omitted_db = open(&PostgresConnectInput::Params {
                host: base_spec.host.clone(),
                port: Some(base_spec.port),
                database: None,
                user: decoded_user.clone(),
                password: Some(decoded_password.clone()),
                ssl_mode: Some("require".into()),
                ssh_tunnel: None,
                ssl_certs: None,
            })
            .await
            .expect("Params without database should connect to default database");
            let server_dbs = omitted_db.databases().await;
            assert!(server_dbs.contains(&decoded_db));

            // Switch from default DB -> decoded_db (mvp_primary)
            let (sw_info, _sw_rels, sw_dbs) = omitted_db.switch_database(&decoded_db).await.unwrap();
            assert_eq!(sw_info.database, decoded_db);
            assert!(sw_dbs.contains(&decoded_db));
            assert_eq!(
                omitted_db
                    .execute("SELECT current_database()")
                    .await
                    .unwrap()
                    .rows[0][0]
                    .as_deref(),
                Some(decoded_db.as_str())
            );

            // Switch to mvp_secondary if present on server
            if sw_dbs.iter().any(|d| d == "mvp_secondary") {
                let (sec_info, sec_rels, _) =
                    omitted_db.switch_database("mvp_secondary").await.unwrap();
                assert_eq!(sec_info.database, "mvp_secondary");
                assert!(sec_rels.iter().any(|r| r.name == "secondary_only_table"));
            }

            // Non-fatal switch failure (3D000) keeps previous PG connection alive!
            let current_before_bad_switch = omitted_db.info().database.clone();
            let bad_sw = omitted_db
                .switch_database("__dbgate_nonexistent_db_999__")
                .await
                .unwrap_err();
            assert_eq!(bad_sw.code.as_deref(), Some("3D000"));
            assert!(!bad_sw.disconnected);
            assert!(!omitted_db.is_closed());
            assert_eq!(
                omitted_db
                    .execute("SELECT current_database()")
                    .await
                    .unwrap()
                    .rows[0][0]
                    .as_deref(),
                Some(current_before_bad_switch.as_str())
            );
            drop(omitted_db);

            // 3. Untrusted self-signed cert under verify-full -> tls_certificate
            {
                let _guard = EnvVarGuard::remove("SSL_CERT_FILE");
                let mut untrusted_url = parsed.clone();
                untrusted_url.set_query(Some("sslmode=verify-full"));
                let cert_err = open(&PostgresConnectInput::Uri {
                    uri: untrusted_url.to_string(),
                    ssh_tunnel: None,
                    ssl_certs: None,
                })
                .await
                .err()
                .expect("untrusted cert must fail");
                assert_eq!(cert_err.kind, ErrorKind::TlsCertificate);
                assert!(cert_err.disconnected);
                assert!(!cert_err.message.contains(&decoded_password));
            }

            // 4. Trusted verify-ca / verify-full when SSL_CERT_FILE is provided
            if std::env::var("SSL_CERT_FILE").is_ok() {
                let mut verify_ca_url = parsed.clone();
                verify_ca_url.set_query(Some("sslmode=verify-ca"));
                let verified_ca = open(&PostgresConnectInput::Uri {
                    uri: verify_ca_url.to_string(),
                    ssh_tunnel: None,
                    ssl_certs: None,
                })
                .await
                .expect("verify-ca with SSL_CERT_FILE should succeed");
                assert!(verified_ca.info().ssl_active);
                assert_eq!(verified_ca.info().ssl_mode, "verify-ca");

                let mut verify_url = parsed.clone();
                verify_url.set_query(Some("sslmode=verify-full"));
                let verified_db = open(&PostgresConnectInput::Uri {
                    uri: verify_url.to_string(),
                    ssh_tunnel: None,
                    ssl_certs: None,
                })
                .await
                .expect("verify-full with SSL_CERT_FILE should succeed");
                assert!(verified_db.info().ssl_active);
                assert_eq!(verified_db.info().ssl_mode, "verify-full");
            }

            // 4b. Custom caCertPath & mTLS WITHOUT SSL_CERT_FILE env var
            if let Ok(ca_cert_path) = std::env::var("DBGATE_TEST_CA_CERT") {
                let _guard = EnvVarGuard::remove("SSL_CERT_FILE");

                // Params + verify-full + caCertPath (no SSL_CERT_FILE!)
                let mut ca_db = open(&PostgresConnectInput::Params {
                    host: base_spec.host.clone(),
                    port: Some(base_spec.port),
                    database: Some(decoded_db.clone()),
                    user: decoded_user.clone(),
                    password: Some(decoded_password.clone()),
                    ssl_mode: Some("verify-full".into()),
                    ssh_tunnel: None,
                    ssl_certs: Some(SslCertConfig {
                        ca_cert_path: Some(ca_cert_path.clone()),
                        ..Default::default()
                    }),
                })
                .await
                .expect("verify-full with custom caCertPath (and SSL_CERT_FILE unset) must succeed");
                assert!(ca_db.info().ssl_active);
                assert_eq!(ca_db.info().ssl_mode, "verify-full");
                assert_eq!(
                    ca_db.info().ssl_certs.as_ref().and_then(|s| s.ca_cert_path.as_deref()),
                    Some(ca_cert_path.as_str())
                );
                // switch_database reuses custom CA without SSL_CERT_FILE
                if ca_db.databases().await.iter().any(|d| d == "mvp_secondary") {
                    let (sw_info, _, _) = ca_db.switch_database("mvp_secondary").await.unwrap();
                    assert_eq!(sw_info.database, "mvp_secondary");
                    assert_eq!(
                        sw_info.ssl_certs.as_ref().and_then(|s| s.ca_cert_path.as_deref()),
                        Some(ca_cert_path.as_str())
                    );
                }
                // CancelToken::cancel_query also reuses custom CA connector under verify-full
                let ca_pid: i32 = ca_db
                    .execute("SELECT pg_backend_pid()")
                    .await
                    .unwrap()
                    .rows[0][0]
                    .as_ref()
                    .unwrap()
                    .parse()
                    .unwrap();
                ca_db.set_query_timeout(Duration::from_secs(1));
                let ca_to = ca_db.execute("SELECT pg_sleep(10)").await.unwrap_err();
                assert_eq!(ca_to.kind, ErrorKind::Timeout);
                drop(ca_db);

                // URI + verify-full + caCertPath (no SSL_CERT_FILE!)
                let mut ca_uri = parsed.clone();
                ca_uri.set_query(Some("sslmode=verify-full"));
                let ca_uri_db = open(&PostgresConnectInput::Uri {
                    uri: ca_uri.to_string(),
                    ssh_tunnel: None,
                    ssl_certs: Some(SslCertConfig {
                        ca_cert_path: Some(ca_cert_path.clone()),
                        ..Default::default()
                    }),
                })
                .await
                .expect("URI verify-full with custom caCertPath must succeed");
                assert!(ca_uri_db.info().ssl_active);
                tokio::time::sleep(Duration::from_millis(200)).await;
                let active_after_cancel = ca_uri_db
                    .execute(&format!(
                        "SELECT count(*) FROM pg_stat_activity WHERE pid = {ca_pid} AND state = 'active'"
                    ))
                    .await
                    .unwrap();
                assert_eq!(active_after_cancel.rows[0][0].as_deref(), Some("0"));
                drop(ca_uri_db);

                // Strict mTLS test when client cert + key are provided
                if let (Ok(client_cert_path), Ok(client_key_path)) = (
                    std::env::var("DBGATE_TEST_CLIENT_CERT"),
                    std::env::var("DBGATE_TEST_CLIENT_KEY"),
                ) {
                    let key_pass = std::env::var("DBGATE_TEST_CLIENT_KEY_PASS").ok();
                    let mtls_user = std::env::var("DBGATE_TEST_MTLS_USER")
                        .unwrap_or_else(|_| decoded_user.clone());

                    // If a strict mTLS user is configured, verify connection WITHOUT client cert fails
                    if mtls_user != decoded_user {
                        let no_cert_err = open(&PostgresConnectInput::Params {
                            host: base_spec.host.clone(),
                            port: Some(base_spec.port),
                            database: Some(decoded_db.clone()),
                            user: mtls_user.clone(),
                            password: Some(decoded_password.clone()),
                            ssl_mode: Some("verify-full".into()),
                            ssh_tunnel: None,
                            ssl_certs: Some(SslCertConfig {
                                ca_cert_path: Some(ca_cert_path.clone()),
                                ..Default::default()
                            }),
                        })
                        .await
                        .err()
                        .expect("strict mTLS user without client cert must fail");
                        assert!(no_cert_err.disconnected);
                    }

                    // Wrong passphrase -> immediate tls_certificate without leaking passphrase
                    if key_pass.is_some() {
                        let wrong_key_pw = "WrongLiveMtlsPass!999";
                        let bad_key_err = open(&PostgresConnectInput::Params {
                            host: base_spec.host.clone(),
                            port: Some(base_spec.port),
                            database: Some(decoded_db.clone()),
                            user: mtls_user.clone(),
                            password: Some(decoded_password.clone()),
                            ssl_mode: Some("verify-full".into()),
                            ssh_tunnel: None,
                            ssl_certs: Some(SslCertConfig {
                                ca_cert_path: Some(ca_cert_path.clone()),
                                client_cert_path: Some(client_cert_path.clone()),
                                client_key_path: Some(client_key_path.clone()),
                                client_key_password: Some(wrong_key_pw.into()),
                            }),
                        })
                        .await
                        .err()
                        .expect("wrong client key passphrase must fail");
                        assert_eq!(bad_key_err.kind, ErrorKind::TlsCertificate);
                        assert!(!bad_key_err.message.contains(wrong_key_pw));
                    }

                    // Valid mTLS cert + encrypted key + passphrase succeeds & survives switch_database
                    let mut mtls_db = open(&PostgresConnectInput::Params {
                        host: base_spec.host.clone(),
                        port: Some(base_spec.port),
                        database: Some(decoded_db.clone()),
                        user: mtls_user.clone(),
                        password: Some(decoded_password.clone()),
                        ssl_mode: Some("verify-full".into()),
                        ssh_tunnel: None,
                        ssl_certs: Some(SslCertConfig {
                            ca_cert_path: Some(ca_cert_path.clone()),
                            client_cert_path: Some(client_cert_path.clone()),
                            client_key_path: Some(client_key_path.clone()),
                            client_key_password: key_pass,
                        }),
                    })
                    .await
                    .expect("PG verify-full + mTLS with encrypted key must succeed");
                    assert!(mtls_db.info().ssl_active);
                    assert_eq!(
                        mtls_db.info().ssl_certs,
                        Some(SslCertSummary {
                            ca_cert_path: Some(ca_cert_path.clone()),
                            client_cert_path: Some(client_cert_path),
                            client_key_path: Some(client_key_path),
                        })
                    );
                    let whoami = mtls_db.execute("SELECT current_user").await.unwrap();
                    assert_eq!(whoami.rows[0][0].as_deref(), Some(mtls_user.as_str()));
                    if mtls_db.databases().await.iter().any(|d| d == "mvp_secondary") {
                        let (sw_mtls, _, _) =
                            mtls_db.switch_database("mvp_secondary").await.unwrap();
                        assert_eq!(sw_mtls.database, "mvp_secondary");
                        assert!(sw_mtls.ssl_certs.is_some());
                    }
                    drop(mtls_db);
                }
            }

            // 5. TLS connection via structured Params
            let tls_db = open(&PostgresConnectInput::Params {
                host: base_spec.host.clone(),
                port: Some(base_spec.port),
                database: Some(decoded_db.clone()),
                user: decoded_user.clone(),
                password: Some(decoded_password.clone()),
                ssl_mode: Some("require".into()),
                ssh_tunnel: None,
                ssl_certs: None,
            })
            .await
            .expect("TLS require should succeed");
            assert!(tls_db.info().ssl_active);
            assert_eq!(tls_db.info().ssl_mode, "require");

            // 6. Table with spaces, Korean, NULL, large ints, view, truncation, SQL recovery
            tls_db
                .execute(
                    r#"DROP SCHEMA IF EXISTS dbgate_core_relations_test CASCADE;
                       CREATE SCHEMA dbgate_core_relations_test;
                       CREATE TABLE dbgate_core_relations_test."order items" (
                         id int PRIMARY KEY,
                         label text,
                         big_id bigint,
                         huge_num numeric
                       );
                       INSERT INTO dbgate_core_relations_test."order items" VALUES
                         (1, '한글 테스트', 9007199254740993, 12345678901234567890),
                         (2, NULL, -9007199254740993, NULL);
                       CREATE VIEW dbgate_core_relations_test.order_items_view AS
                         SELECT id, label, big_id, huge_num FROM dbgate_core_relations_test."order items";"#,
                )
                .await
                .unwrap();

            let relations = tls_db.relations().await.unwrap();
            assert!(relations
                .iter()
                .any(|r| r.schema == "dbgate_core_relations_test" && r.name == "order items" && r.kind == "table"));
            assert!(relations
                .iter()
                .any(|r| r.schema == "dbgate_core_relations_test" && r.name == "order_items_view" && r.kind == "view"));

            let preview = tls_db
                .execute(
                    r#"SELECT id, label, big_id, huge_num FROM dbgate_core_relations_test.order_items_view ORDER BY id"#,
                )
                .await
                .unwrap();
            assert_eq!(
                preview.rows[0],
                vec![
                    Some("1".into()),
                    Some("한글 테스트".into()),
                    Some("9007199254740993".into()),
                    Some("12345678901234567890".into()),
                ]
            );
            assert_eq!(preview.rows[1][1], None);

            let truncated_rows = tls_db
                .execute("SELECT generate_series(1, 501)")
                .await
                .unwrap();
            assert_eq!(truncated_rows.rows.len(), 500);
            assert_eq!(truncated_rows.count, 500);
            assert!(truncated_rows.truncated);
            assert_eq!(truncated_rows.truncation_reason, Some(TruncationReason::Rows));

            let truncated_bytes = tls_db
                .execute("SELECT repeat('x', 1000000) FROM generate_series(1, 10)")
                .await
                .unwrap();
            assert!(truncated_bytes.truncated);
            assert_eq!(
                truncated_bytes.truncation_reason,
                Some(TruncationReason::Bytes)
            );

            let div_zero = tls_db.execute("SELECT 1/0").await.unwrap_err();
            assert_eq!(div_zero.kind, ErrorKind::Sql);
            assert_eq!(div_zero.code.as_deref(), Some("22012"));
            assert!(!div_zero.disconnected);
            assert_eq!(
                tls_db.execute("SELECT 42").await.unwrap().rows,
                vec![vec![Some("42".into())]]
            );

            tls_db
                .execute("DROP SCHEMA IF EXISTS dbgate_core_relations_test CASCADE")
                .await
                .unwrap();

            // 7. pg_terminate_backend (idle & in-flight)
            let victim_db = open(&PostgresConnectInput::Params {
                host: base_spec.host.clone(),
                port: Some(base_spec.port),
                database: Some(decoded_db.clone()),
                user: decoded_user.clone(),
                password: Some(decoded_password.clone()),
                ssl_mode: Some("require".into()),
                ssh_tunnel: None,
                ssl_certs: None,
            })
            .await
            .unwrap();
            let victim_pid: i32 = victim_db
                .execute("SELECT pg_backend_pid()")
                .await
                .unwrap()
                .rows[0][0]
                .as_ref()
                .unwrap()
                .parse()
                .unwrap();
            tls_db
                .execute(&format!("SELECT pg_terminate_backend({victim_pid})"))
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_millis(150)).await;
            let closed_err = victim_db.execute("SELECT 1").await.unwrap_err();
            assert_eq!(closed_err.kind, ErrorKind::ConnectionClosed);
            assert!(closed_err.disconnected);
            drop(victim_db);

            // 8. Query timeout cancel & disconnect
            let mut timeout_db = open(&PostgresConnectInput::Params {
                host: base_spec.host.clone(),
                port: Some(base_spec.port),
                database: Some(decoded_db.clone()),
                user: decoded_user.clone(),
                password: Some(decoded_password.clone()),
                ssl_mode: Some("require".into()),
                ssh_tunnel: None,
                ssl_certs: None,
            })
            .await
            .unwrap();
            let timeout_pid: i32 = timeout_db
                .execute("SELECT pg_backend_pid()")
                .await
                .unwrap()
                .rows[0][0]
                .as_ref()
                .unwrap()
                .parse()
                .unwrap();
            timeout_db.set_query_timeout(Duration::from_secs(1));
            let to_err = timeout_db.execute("SELECT pg_sleep(10)").await.unwrap_err();
            assert_eq!(to_err.kind, ErrorKind::Timeout);
            assert!(to_err.disconnected);
            drop(timeout_db);

            tokio::time::sleep(Duration::from_millis(200)).await;
            let active = tls_db
                .execute(&format!(
                    "SELECT count(*) FROM pg_stat_activity WHERE pid = {timeout_pid} AND state = 'active'"
                ))
                .await
                .unwrap();
            assert_eq!(active.rows[0][0].as_deref(), Some("0"));

            // 9. Optional live SSH tunnel tests when DBGATE_SSH_TEST_PORT is set
            if let Ok(ssh_port_str) = std::env::var("DBGATE_SSH_TEST_PORT") {
                let ssh_port: u16 = ssh_port_str.parse().unwrap();
                let ssh_user = std::env::var("DBGATE_SSH_TEST_USER")
                    .expect("Set DBGATE_SSH_TEST_USER for SSH tunnel tests");
                let ssh_password = || {
                    std::env::var("DBGATE_SSH_TEST_PASS")
                        .expect("Set DBGATE_SSH_TEST_PASS for SSH password authentication")
                };

                // 9a. Password auth + verify-full with pg-internal.mvp.test (in SAN) + omitted DB + switch_database reusing Arc<SshTunnel>
                if std::env::var("SSL_CERT_FILE").is_ok() {
                    let mut tunneled = open(&PostgresConnectInput::Params {
                        host: "pg-internal.mvp.test".into(),
                        port: Some(base_spec.port),
                        database: None,
                        user: decoded_user.clone(),
                        password: Some(decoded_password.clone()),
                        ssl_mode: Some("verify-full".into()),
                        ssh_tunnel: Some(SshTunnelConfig {
                            host: "127.0.0.1".into(),
                            port: Some(ssh_port),
                            user: ssh_user.clone(),
                            auth_mode: SshAuthMode::Password,
                            password: Some(ssh_password()),
                            private_key_path: None,
                            passphrase: None,
                            strict_host_key_check: Some(false),
                        }),
                        ssl_certs: None,
                    })
                    .await
                    .expect("PG verify-full over SSH password tunnel with omitted DB should succeed");
                    assert!(tunneled.info().ssl_active);
                    assert_eq!(tunneled.info().ssl_mode, "verify-full");
                    assert_eq!(tunneled.info().host, "pg-internal.mvp.test");
                    let tunnel_port_before = tunneled.ssh_tunnel.as_ref().unwrap().local_port();

                    // Switch DB over the EXACT same SSH tunnel!
                    let (sw_info, _, sw_dbs) = tunneled.switch_database(&decoded_db).await.unwrap();
                    assert_eq!(sw_info.database, decoded_db);
                    assert_eq!(
                        tunneled.ssh_tunnel.as_ref().unwrap().local_port(),
                        tunnel_port_before,
                        "switch_database must reuse existing Arc<SshTunnel>"
                    );
                    if sw_dbs.iter().any(|d| d == "mvp_secondary") {
                        let (sec_info, _, _) =
                            tunneled.switch_database("mvp_secondary").await.unwrap();
                        assert_eq!(sec_info.database, "mvp_secondary");
                        assert_eq!(
                            tunneled.ssh_tunnel.as_ref().unwrap().local_port(),
                            tunnel_port_before
                        );
                    }
                    let r = tunneled.execute("SELECT 99").await.unwrap();
                    assert_eq!(r.rows, vec![vec![Some("99".into())]]);
                    drop(tunneled);

                    // 9b. Hostname mismatch over SSH (`wrong-host.mvp.test`) -> tls_certificate
                    let mismatch = open(&PostgresConnectInput::Params {
                        host: "wrong-host.mvp.test".into(),
                        port: Some(base_spec.port),
                        database: Some(decoded_db.clone()),
                        user: decoded_user.clone(),
                        password: Some(decoded_password.clone()),
                        ssl_mode: Some("verify-full".into()),
                        ssh_tunnel: Some(SshTunnelConfig {
                            host: "127.0.0.1".into(),
                            port: Some(ssh_port),
                            user: ssh_user.clone(),
                            auth_mode: SshAuthMode::Password,
                            password: Some(ssh_password()),
                            private_key_path: None,
                            passphrase: None,
                            strict_host_key_check: Some(false),
                        }),
                        ssl_certs: None,
                    })
                    .await
                    .err()
                    .expect("wrong-host.mvp.test over SSH must fail verify-full");
                    assert_eq!(mismatch.kind, ErrorKind::TlsCertificate);
                }

                // 9b2. SSH tunnel + verify-full + custom caCertPath WITHOUT SSL_CERT_FILE
                if let Ok(ca_cert_path) = std::env::var("DBGATE_TEST_CA_CERT") {
                    let _guard = EnvVarGuard::remove("SSL_CERT_FILE");
                    let mut ssh_ca_db = open(&PostgresConnectInput::Params {
                        host: "pg-internal.mvp.test".into(),
                        port: Some(base_spec.port),
                        database: Some(decoded_db.clone()),
                        user: decoded_user.clone(),
                        password: Some(decoded_password.clone()),
                        ssl_mode: Some("verify-full".into()),
                        ssh_tunnel: Some(SshTunnelConfig {
                            host: "127.0.0.1".into(),
                            port: Some(ssh_port),
                            user: ssh_user.clone(),
                            auth_mode: SshAuthMode::Password,
                            password: Some(ssh_password()),
                            private_key_path: None,
                            passphrase: None,
                            strict_host_key_check: Some(false),
                        }),
                        ssl_certs: Some(SslCertConfig {
                            ca_cert_path: Some(ca_cert_path.clone()),
                            ..Default::default()
                        }),
                    })
                    .await
                    .expect("PG verify-full + custom caCertPath over SSH must succeed without SSL_CERT_FILE");
                    assert!(ssh_ca_db.info().ssl_active);
                    assert_eq!(
                        ssh_ca_db
                            .info()
                            .ssl_certs
                            .as_ref()
                            .and_then(|s| s.ca_cert_path.as_deref()),
                        Some(ca_cert_path.as_str())
                    );
                    if ssh_ca_db.databases().await.iter().any(|d| d == "mvp_secondary") {
                        let (sec_info, _, _) =
                            ssh_ca_db.switch_database("mvp_secondary").await.unwrap();
                        assert_eq!(sec_info.database, "mvp_secondary");
                    }
                    drop(ssh_ca_db);
                }

                // 9c. Encrypted key + passphrase auth when DBGATE_SSH_TEST_ENC_KEY is provided
                if let Ok(enc_key_path) = std::env::var("DBGATE_SSH_TEST_ENC_KEY") {
                    let key_pass = std::env::var("DBGATE_SSH_TEST_KEY_PASS")
                        .expect("Set DBGATE_SSH_TEST_KEY_PASS for the encrypted SSH key");
                    let key_db = open(&PostgresConnectInput::Params {
                        host: base_spec.host.clone(),
                        port: Some(base_spec.port),
                        database: Some(decoded_db.clone()),
                        user: decoded_user.clone(),
                        password: Some(decoded_password.clone()),
                        ssl_mode: Some("require".into()),
                        ssh_tunnel: Some(SshTunnelConfig {
                            host: "127.0.0.1".into(),
                            port: Some(ssh_port),
                            user: ssh_user.clone(),
                            auth_mode: SshAuthMode::KeyFile,
                            password: None,
                            private_key_path: Some(enc_key_path),
                            passphrase: Some(key_pass),
                            strict_host_key_check: Some(false),
                        }),
                        ssl_certs: None,
                    })
                    .await
                    .expect("PG over SSH encrypted key tunnel should succeed");
                    assert_eq!(
                        key_db.info().ssh_tunnel.as_ref().unwrap().auth_mode,
                        SshAuthMode::KeyFile
                    );
                    assert_eq!(
                        key_db.execute("SELECT 7").await.unwrap().rows,
                        vec![vec![Some("7".into())]]
                    );
                    drop(key_db);
                }
            }
        });
    }
}
