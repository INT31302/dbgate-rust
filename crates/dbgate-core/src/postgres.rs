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
    normalize_custom_where_clause, PgApplyChangesResult, PgCellValue, PgColumnMeta, PgDataRow,
    PgDdlResponse, PgDeleteRowInput, PgFilterOperator, PgForeignKeyDirection, PgForeignKeyLink,
    PgIdentityMode, PgInsertRowInput, PgRowIdentity, PgSortDirection, PgTableChangesInput,
    PgTableDataQueryOptions, PgTableDataResponse, PgTableFilterInput, PgTableSortInput,
    PgUpdateRowInput,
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
            let limited = match preview::limit_query(sql, MAX_PREVIEW_ROWS + 1) {
                Some(query)
                    if preview::supports_limit(&self.info.server_version)
                        && !self.calls_volatile_function(&query.called_names).await =>
                {
                    Some(query.sql)
                }
                _ => None,
            };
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
                        if result.truncated {
                            continue;
                        }
                        if result.rows.len() >= MAX_PREVIEW_ROWS {
                            result.truncated = true;
                            result.truncation_reason = Some(TruncationReason::Rows);
                            continue;
                        }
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
                result.count = result.count.min(MAX_PREVIEW_ROWS as u64);
            }
            Ok(result)
        })
        .await
    }
}

#[cfg(test)]
mod tests;
