use crate::error::CommandError;
use crate::ssh::{expand_tilde, home_dir};
use openssl::pkey::{PKey, Private};
use openssl::ssl::{SslConnector, SslConnectorBuilder, SslMethod};
use openssl::x509::X509;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

const MAX_PEM_FILE_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SslCertConfig {
    #[serde(default)]
    pub ca_cert_path: Option<String>,
    #[serde(default)]
    pub client_cert_path: Option<String>,
    #[serde(default)]
    pub client_key_path: Option<String>,
    #[serde(default)]
    pub client_key_password: Option<String>,
}

impl fmt::Debug for SslCertConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SslCertConfig")
            .field("ca_cert_path", &self.ca_cert_path)
            .field("client_cert_path", &self.client_cert_path)
            .field("client_key_path", &self.client_key_path)
            .field(
                "client_key_password",
                &self.client_key_password.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SslCertSummary {
    #[serde(default)]
    pub ca_cert_path: Option<String>,
    #[serde(default)]
    pub client_cert_path: Option<String>,
    #[serde(default)]
    pub client_key_path: Option<String>,
}

#[derive(Clone)]
pub struct NormalizedSslCerts {
    pub ca_cert_path: Option<PathBuf>,
    pub client_cert_path: Option<PathBuf>,
    pub client_key_path: Option<PathBuf>,
    pub client_key_password: Option<String>,
    pub summary: SslCertSummary,
}

impl fmt::Debug for NormalizedSslCerts {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NormalizedSslCerts")
            .field("ca_cert_path", &self.ca_cert_path)
            .field("client_cert_path", &self.client_cert_path)
            .field("client_key_path", &self.client_key_path)
            .field(
                "client_key_password",
                &self.client_key_password.as_ref().map(|_| "[REDACTED]"),
            )
            .field("summary", &self.summary)
            .finish()
    }
}

#[derive(Clone)]
pub struct LoadedClientTls {
    pub cert_chain_pem: Vec<u8>,
    pub private_key_pkcs8_pem: Vec<u8>,
}

impl Drop for LoadedClientTls {
    fn drop(&mut self) {
        self.private_key_pkcs8_pem.fill(0);
        std::hint::black_box(&self.private_key_pkcs8_pem);
    }
}

impl fmt::Debug for LoadedClientTls {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LoadedClientTls")
            .field("cert_chain_pem", &"[REDACTED]")
            .field("private_key_pkcs8_pem", &"[REDACTED]")
            .finish()
    }
}

#[derive(Clone)]
pub struct LoadedSslCerts {
    pub ca_certs_pem: Option<Vec<u8>>,
    pub client_tls: Option<LoadedClientTls>,
    pub summary: SslCertSummary,
}

impl fmt::Debug for LoadedSslCerts {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LoadedSslCerts")
            .field("has_ca_certs", &self.ca_certs_pem.is_some())
            .field("has_client_tls", &self.client_tls.is_some())
            .field("summary", &self.summary)
            .finish()
    }
}

fn trim_optional_path(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

pub fn normalize_ssl_certs(
    cfg: Option<&SslCertConfig>,
) -> Result<Option<NormalizedSslCerts>, CommandError> {
    let Some(cfg) = cfg else {
        return Ok(None);
    };

    let ca_display = trim_optional_path(cfg.ca_cert_path.as_deref());
    let cert_display = trim_optional_path(cfg.client_cert_path.as_deref());
    let key_display = trim_optional_path(cfg.client_key_path.as_deref());

    if cert_display.is_some() != key_display.is_some() {
        return Err(CommandError::validation(
            "클라이언트 인증서와 클라이언트 키 파일은 함께 지정해야 합니다.",
            true,
        ));
    }

    if ca_display.is_none() && cert_display.is_none() && key_display.is_none() {
        return Ok(None);
    }

    let ca_cert_path = ca_display.as_deref().map(expand_tilde);
    let client_cert_path = cert_display.as_deref().map(expand_tilde);
    let client_key_path = key_display.as_deref().map(expand_tilde);
    // Keep passphrase only when a client key path is present; ignore harmlessly otherwise.
    let client_key_password = if client_key_path.is_some() {
        cfg.client_key_password
            .as_deref()
            .filter(|pw| !pw.is_empty())
            .map(str::to_owned)
    } else {
        None
    };

    Ok(Some(NormalizedSslCerts {
        ca_cert_path,
        client_cert_path,
        client_key_path,
        client_key_password,
        summary: SslCertSummary {
            ca_cert_path: ca_display,
            client_cert_path: cert_display,
            client_key_path: key_display,
        },
    }))
}

fn read_pem_file(path: &Path, label: &str) -> Result<Vec<u8>, CommandError> {
    let meta = std::fs::metadata(path).map_err(|err| classify_pem_io_error(&err, label))?;
    if meta.is_dir() {
        return Err(CommandError::tls_certificate(format!(
            "{label} 경로가 디렉터리입니다. 올바른 PEM 파일을 선택하세요."
        )));
    }
    if meta.len() > MAX_PEM_FILE_BYTES {
        return Err(CommandError::tls_certificate(format!(
            "{label} 파일 크기가 너무 큽니다(최대 4 MiB). 올바른 PEM 파일을 선택하세요."
        )));
    }
    let bytes = std::fs::read(path).map_err(|err| classify_pem_io_error(&err, label))?;
    if bytes.is_empty() {
        return Err(CommandError::tls_certificate(format!(
            "{label} 파일이 비어 있습니다. 올바른 PEM 파일을 선택하세요."
        )));
    }
    Ok(bytes)
}

fn classify_pem_io_error(err: &io::Error, label: &str) -> CommandError {
    let detail = match err.kind() {
        io::ErrorKind::NotFound => "파일을 찾을 수 없음",
        io::ErrorKind::PermissionDenied => "접근 권한 없음",
        _ => "파일을 읽을 수 없음",
    };
    CommandError::tls_certificate(format!(
        "{label} 파일을 불러오지 못했습니다({detail}). 파일 경로와 권한을 확인하세요."
    ))
}

fn encode_certs_to_canonical_pem(certs: &[X509], label: &str) -> Result<Vec<u8>, CommandError> {
    let mut out = Vec::new();
    for cert in certs {
        let pem = cert.to_pem().map_err(|_| {
            CommandError::tls_certificate(format!(
                "{label} 파일을 처리하지 못했습니다. PEM 형식을 확인하세요."
            ))
        })?;
        out.extend_from_slice(&pem);
    }
    Ok(out)
}

fn is_encrypted_key_pem(pem_bytes: &[u8]) -> bool {
    let text = String::from_utf8_lossy(pem_bytes);
    let upper = text.to_ascii_uppercase();
    upper.contains("BEGIN ENCRYPTED PRIVATE KEY")
        || upper.contains("DEK-INFO:")
        || (upper.contains("PROC-TYPE:") && upper.contains("ENCRYPTED"))
}

fn load_client_private_key(
    key_bytes: &[u8],
    passphrase: Option<&str>,
) -> Result<PKey<Private>, CommandError> {
    let encrypted_hint = is_encrypted_key_pem(key_bytes);

    if encrypted_hint && passphrase.is_none() {
        return Err(CommandError::tls_certificate(
            "암호화된 클라이언트 키 파일입니다. 인증서 키 비밀번호를 입력하세요.",
        ));
    }

    if let Some(pass) = passphrase {
        if pass.as_bytes().contains(&0) {
            return Err(CommandError::tls_certificate(
                "인증서 키 비밀번호에 사용할 수 없는 문자가 포함되어 있습니다.",
            ));
        }
    }

    // Always use `private_key_from_pem_passphrase` (even with empty `b""`) so OpenSSL passes
    // a non-NULL userdata pointer and NEVER tries to prompt interactively on stdin/TTY.
    let pass_bytes = passphrase.map_or(&b""[..], str::as_bytes);
    PKey::private_key_from_pem_passphrase(key_bytes, pass_bytes).map_err(|err| {
        let reasons_lc: String = err
            .errors()
            .iter()
            .filter_map(|e| e.reason())
            .collect::<Vec<_>>()
            .join(" ")
            .to_ascii_lowercase();

        let looks_like_decrypt_failure = encrypted_hint
            || reasons_lc.contains("bad decrypt")
            || reasons_lc.contains("bad password")
            || reasons_lc.contains("wrong password")
            || reasons_lc.contains("pass phrase")
            || reasons_lc.contains("evp")
            || reasons_lc.contains("decryption");

        if looks_like_decrypt_failure {
            if passphrase.is_some() {
                CommandError::tls_certificate(
                    "클라이언트 키 파일을 복호화하지 못했습니다. 인증서 키 비밀번호와 키 파일 형식을 확인하세요.",
                )
            } else {
                CommandError::tls_certificate(
                    "암호화된 클라이언트 키 파일입니다. 인증서 키 비밀번호를 입력하세요.",
                )
            }
        } else {
            CommandError::tls_certificate(
                "클라이언트 키 파일이 올바른 PEM 개인 키 형식이 아닙니다. 키 파일을 확인하세요.",
            )
        }
    })
}

fn is_key_mismatch_error(err: &openssl::error::ErrorStack) -> bool {
    err.errors().iter().any(|e| {
        e.reason().is_some_and(|r| {
            let lc = r.to_ascii_lowercase();
            lc.contains("mismatch") || lc.contains("key values")
        })
    })
}

fn verify_client_cert_key_pair(certs: &[X509], pkey: &PKey<Private>) -> Result<(), CommandError> {
    let mut builder = SslConnector::builder(SslMethod::tls()).map_err(|_| {
        CommandError::tls_connection("OpenSSL TLS 커넥터를 초기화할 수 없습니다.")
    })?;
    builder.set_certificate(&certs[0]).map_err(|_| {
        CommandError::tls_certificate(
            "클라이언트 인증서를 불러오지 못했습니다. PEM 형식의 인증서 파일을 확인하세요.",
        )
    })?;
    for extra in certs.iter().skip(1) {
        builder.add_extra_chain_cert(extra.clone()).map_err(|_| {
            CommandError::tls_certificate(
                "클라이언트 인증서 체인을 불러오지 못했습니다. PEM 형식을 확인하세요.",
            )
        })?;
    }
    builder.set_private_key(pkey).map_err(|err| {
        if is_key_mismatch_error(&err) {
            CommandError::tls_certificate(
                "클라이언트 인증서와 클라이언트 키 파일이 일치하지 않습니다. 같은 쌍의 인증서와 키 파일을 선택하세요.",
            )
        } else {
            CommandError::tls_certificate(
                "클라이언트 키를 적용하지 못했습니다. 클라이언트 인증서와 호환되는 개인 키인지 확인하세요.",
            )
        }
    })?;
    builder.check_private_key().map_err(|_| {
        CommandError::tls_certificate(
            "클라이언트 인증서와 클라이언트 키 파일이 일치하지 않습니다. 같은 쌍의 인증서와 키 파일을 선택하세요.",
        )
    })?;
    Ok(())
}

pub fn load_ssl_certs(
    normalized: Option<&NormalizedSslCerts>,
) -> Result<Option<LoadedSslCerts>, CommandError> {
    let Some(norm) = normalized else {
        return Ok(None);
    };

    let ca_certs_pem = if let Some(ref ca_path) = norm.ca_cert_path {
        let raw = read_pem_file(ca_path, "CA 인증서")?;
        let certs = X509::stack_from_pem(&raw).map_err(|_| {
            CommandError::tls_certificate(
                "CA 인증서 파일이 올바른 PEM 형식이 아닙니다. PEM 형식의 인증서 파일을 확인하세요.",
            )
        })?;
        if certs.is_empty() {
            return Err(CommandError::tls_certificate(
                "CA 인증서 파일에서 유효한 인증서를 찾을 수 없습니다. PEM 형식의 CA 인증서를 선택하세요.",
            ));
        }
        Some(encode_certs_to_canonical_pem(&certs, "CA 인증서")?)
    } else {
        None
    };

    let client_tls = match (&norm.client_cert_path, &norm.client_key_path) {
        (Some(cert_path), Some(key_path)) => {
            let cert_raw = read_pem_file(cert_path, "클라이언트 인증서")?;
            let certs = X509::stack_from_pem(&cert_raw).map_err(|_| {
                CommandError::tls_certificate(
                    "클라이언트 인증서 파일이 올바른 PEM 형식이 아닙니다. PEM 형식의 인증서 파일을 확인하세요.",
                )
            })?;
            if certs.is_empty() {
                return Err(CommandError::tls_certificate(
                    "클라이언트 인증서 파일에서 유효한 인증서를 찾을 수 없습니다.",
                ));
            }

            let key_raw = read_pem_file(key_path, "클라이언트 키")?;
            let pkey = load_client_private_key(&key_raw, norm.client_key_password.as_deref())?;
            verify_client_cert_key_pair(&certs, &pkey)?;

            let cert_chain_pem = encode_certs_to_canonical_pem(&certs, "클라이언트 인증서")?;
            let private_key_pkcs8_pem = pkey.private_key_to_pem_pkcs8().map_err(|_| {
                CommandError::tls_certificate(
                    "클라이언트 키를 메모리에서 변환하지 못했습니다. 키 파일 형식을 확인하세요.",
                )
            })?;

            Some(LoadedClientTls {
                cert_chain_pem,
                private_key_pkcs8_pem,
            })
        }
        (None, None) => None,
        _ => {
            return Err(CommandError::validation(
                "클라이언트 인증서와 클라이언트 키 파일은 함께 지정해야 합니다.",
                true,
            ));
        }
    };

    Ok(Some(LoadedSslCerts {
        ca_certs_pem,
        client_tls,
        summary: norm.summary.clone(),
    }))
}

pub fn apply_to_openssl_builder(
    builder: &mut SslConnectorBuilder,
    ssl_certs: &LoadedSslCerts,
) -> Result<(), CommandError> {
    if let Some(ref ca_pem) = ssl_certs.ca_certs_pem {
        let certs = X509::stack_from_pem(ca_pem).map_err(|_| {
            CommandError::tls_certificate(
                "CA 인증서 파일이 올바른 PEM 형식이 아닙니다. PEM 형식의 인증서 파일을 확인하세요.",
            )
        })?;
        if certs.is_empty() {
            return Err(CommandError::tls_certificate(
                "CA 인증서 파일에서 유효한 인증서를 찾을 수 없습니다.",
            ));
        }
        let store = builder.cert_store_mut();
        for cert in certs {
            if let Err(err) = store.add_cert(cert) {
                let is_duplicate = err.errors().iter().any(|e| {
                    e.reason()
                        .is_some_and(|r| r.to_ascii_lowercase().contains("already in hash table"))
                });
                if !is_duplicate {
                    return Err(CommandError::tls_certificate(
                        "CA 인증서를 신뢰 저장소에 등록하지 못했습니다. CA 인증서 파일을 확인하세요.",
                    ));
                }
            }
        }
    }

    if let Some(ref client_tls) = ssl_certs.client_tls {
        let certs = X509::stack_from_pem(&client_tls.cert_chain_pem).map_err(|_| {
            CommandError::tls_certificate(
                "클라이언트 인증서를 불러오지 못했습니다. PEM 형식의 인증서 파일을 확인하세요.",
            )
        })?;
        if certs.is_empty() {
            return Err(CommandError::tls_certificate(
                "클라이언트 인증서 파일에서 유효한 인증서를 찾을 수 없습니다.",
            ));
        }
        builder.set_certificate(&certs[0]).map_err(|_| {
            CommandError::tls_certificate(
                "클라이언트 인증서를 TLS 구성에 적용하지 못했습니다.",
            )
        })?;
        for extra in certs.into_iter().skip(1) {
            builder.add_extra_chain_cert(extra).map_err(|_| {
                CommandError::tls_certificate(
                    "클라이언트 인증서 체인을 TLS 구성에 적용하지 못했습니다.",
                )
            })?;
        }
        let pkey = PKey::private_key_from_pem_passphrase(&client_tls.private_key_pkcs8_pem, b"")
            .map_err(|_| {
                CommandError::tls_certificate("클라이언트 키를 TLS 구성에 적용하지 못했습니다.")
            })?;
        builder.set_private_key(&pkey).map_err(|err| {
            if is_key_mismatch_error(&err) {
                CommandError::tls_certificate(
                    "클라이언트 인증서와 클라이언트 키 파일이 일치하지 않습니다. 같은 쌍의 인증서와 키 파일을 선택하세요.",
                )
            } else {
                CommandError::tls_certificate("클라이언트 키를 TLS 구성에 적용하지 못했습니다.")
            }
        })?;
        builder.check_private_key().map_err(|_| {
            CommandError::tls_certificate(
                "클라이언트 인증서와 클라이언트 키 파일이 일치하지 않습니다. 같은 쌍의 인증서와 키 파일을 선택하세요.",
            )
        })?;
    }

    Ok(())
}

pub fn resolve_ssl_file_dialog_title(kind: Option<&str>, title: Option<&str>) -> String {
    if let Some(custom) = title.map(str::trim).filter(|t| !t.is_empty()) {
        return custom.to_owned();
    }
    match kind
        .map(|k| k.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("ca") => "CA 인증서 파일 선택",
        Some("cert") => "클라이언트 인증서 파일 선택",
        Some("key") => "클라이언트 키 파일 선택",
        _ => "SSL 인증서 파일 선택",
    }
    .to_owned()
}

pub fn default_ssl_file_start_dir(current_path: Option<&str>) -> Option<PathBuf> {
    let home = home_dir();
    resolve_ssl_file_start_dir(current_path, home.as_deref())
}

fn resolve_ssl_file_start_dir(current_path: Option<&str>, home: Option<&Path>) -> Option<PathBuf> {
    if let Some(trimmed) = current_path.map(str::trim).filter(|p| !p.is_empty()) {
        let expanded = expand_tilde_with_home(trimmed, home);
        if expanded.is_dir() {
            return Some(expanded);
        }
        if let Some(parent) = expanded.parent().filter(|p| p.is_dir()) {
            return Some(parent.to_path_buf());
        }
    }
    home.filter(|h| h.is_dir()).map(Path::to_path_buf)
}

fn expand_tilde_with_home(path: &str, home: Option<&Path>) -> PathBuf {
    let trimmed = path.trim();
    if trimmed == "~" {
        if let Some(h) = home {
            return h.to_path_buf();
        }
    } else if let Some(rest) = trimmed.strip_prefix("~/") {
        if let Some(h) = home {
            return h.join(rest);
        }
    }
    PathBuf::from(trimmed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorKind;
    use openssl::asn1::Asn1Time;
    use openssl::bn::BigNum;
    use openssl::hash::MessageDigest;
    use openssl::rsa::Rsa;
    use openssl::symm::Cipher;
    use openssl::x509::{X509Builder, X509NameBuilder};

    fn generate_self_signed_cert_and_key(cn: &str) -> (X509, PKey<Private>) {
        let rsa = Rsa::generate(2048).unwrap();
        let pkey = PKey::from_rsa(rsa).unwrap();
        let mut name = X509NameBuilder::new().unwrap();
        name.append_entry_by_text("CN", cn).unwrap();
        let name = name.build();

        let mut builder = X509Builder::new().unwrap();
        builder.set_version(2).unwrap();
        builder
            .set_serial_number(&BigNum::from_u32(1).unwrap().to_asn1_integer().unwrap())
            .unwrap();
        builder.set_subject_name(&name).unwrap();
        builder.set_issuer_name(&name).unwrap();
        builder.set_pubkey(&pkey).unwrap();
        builder
            .set_not_before(&Asn1Time::days_from_now(0).unwrap())
            .unwrap();
        builder
            .set_not_after(&Asn1Time::days_from_now(7).unwrap())
            .unwrap();
        builder.sign(&pkey, MessageDigest::sha256()).unwrap();
        (builder.build(), pkey)
    }

    #[test]
    fn normalize_trims_validates_pair_expands_tilde_and_never_leaks_password() {
        // All blank -> Ok(None) even if password was passed without key path
        let blank = normalize_ssl_certs(Some(&SslCertConfig {
            ca_cert_path: Some("   ".into()),
            client_cert_path: Some("".into()),
            client_key_path: None,
            client_key_password: Some("SuperSecretKeyPass!".into()),
        }))
        .unwrap();
        assert!(blank.is_none());

        // Client cert without key -> Korean validation error
        let cert_only = normalize_ssl_certs(Some(&SslCertConfig {
            ca_cert_path: None,
            client_cert_path: Some("/tmp/client.crt".into()),
            client_key_path: Some("  ".into()),
            client_key_password: Some("SuperSecretKeyPass!".into()),
        }))
        .unwrap_err();
        assert_eq!(cert_only.kind, ErrorKind::Validation);
        assert!(cert_only.disconnected);
        assert_eq!(
            cert_only.message,
            "클라이언트 인증서와 클라이언트 키 파일은 함께 지정해야 합니다."
        );
        assert!(!cert_only.message.contains("SuperSecretKeyPass!"));

        // Client key without cert -> Korean validation error
        let key_only = normalize_ssl_certs(Some(&SslCertConfig {
            ca_cert_path: None,
            client_cert_path: None,
            client_key_path: Some("/tmp/client.key".into()),
            client_key_password: Some("SuperSecretKeyPass!".into()),
        }))
        .unwrap_err();
        assert_eq!(key_only.kind, ErrorKind::Validation);
        assert_eq!(
            key_only.message,
            "클라이언트 인증서와 클라이언트 키 파일은 함께 지정해야 합니다."
        );
        assert!(!key_only.message.contains("SuperSecretKeyPass!"));

        // Debug representation must redact client_key_password
        let cfg = SslCertConfig {
            ca_cert_path: Some(" ~/certs/ca.crt ".into()),
            client_cert_path: Some("~/certs/client.crt".into()),
            client_key_path: Some("~/certs/client.key".into()),
            client_key_password: Some("NeverShowInDebug!".into()),
        };
        assert!(!format!("{cfg:?}").contains("NeverShowInDebug!"));

        let norm = normalize_ssl_certs(Some(&cfg)).unwrap().unwrap();
        assert!(!format!("{norm:?}").contains("NeverShowInDebug!"));
        assert_eq!(norm.summary.ca_cert_path.as_deref(), Some("~/certs/ca.crt"));
        assert_eq!(
            norm.summary.client_cert_path.as_deref(),
            Some("~/certs/client.crt")
        );
        assert_eq!(
            norm.summary.client_key_path.as_deref(),
            Some("~/certs/client.key")
        );
        if let Some(home) = home_dir() {
            assert_eq!(
                norm.ca_cert_path.as_deref(),
                Some(home.join("certs/ca.crt").as_path())
            );
            assert_eq!(
                norm.client_cert_path.as_deref(),
                Some(home.join("certs/client.crt").as_path())
            );
            assert_eq!(
                norm.client_key_path.as_deref(),
                Some(home.join("certs/client.key").as_path())
            );
        }

        // SslCertSummary JSON serialization has ONLY non-secret path fields (never password)
        let summary_json = serde_json::to_value(&norm.summary).unwrap();
        assert_eq!(
            summary_json,
            serde_json::json!({
                "caCertPath": "~/certs/ca.crt",
                "clientCertPath": "~/certs/client.crt",
                "clientKeyPath": "~/certs/client.key"
            })
        );
        assert!(summary_json.get("clientKeyPassword").is_none());
    }

    #[test]
    fn load_ssl_certs_handles_encrypted_key_mismatch_invalid_pem_and_missing_files() {
        let dir = std::env::temp_dir().join(format!(
            "dbgate-ssl-unit-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let (ca_cert, _) = generate_self_signed_cert_and_key("Test CA");
        let (client_cert, client_key) = generate_self_signed_cert_and_key("client-a");
        let (_, other_key) = generate_self_signed_cert_and_key("client-b");

        let ca_path = dir.join("ca.crt");
        let cert_path = dir.join("client.crt");
        let plain_key_path = dir.join("client_plain.key");
        let enc_key_path = dir.join("client_enc.key");
        let other_key_path = dir.join("other.key");
        let garbage_path = dir.join("garbage.pem");

        std::fs::write(&ca_path, ca_cert.to_pem().unwrap()).unwrap();
        std::fs::write(&cert_path, client_cert.to_pem().unwrap()).unwrap();
        std::fs::write(&plain_key_path, client_key.private_key_to_pem_pkcs8().unwrap()).unwrap();
        let pass = "UnitTestCertPass!2026";
        std::fs::write(
            &enc_key_path,
            client_key
                .private_key_to_pem_pkcs8_passphrase(Cipher::aes_256_cbc(), pass.as_bytes())
                .unwrap(),
        )
        .unwrap();
        std::fs::write(&other_key_path, other_key.private_key_to_pem_pkcs8().unwrap()).unwrap();
        std::fs::write(&garbage_path, b"not a valid pem block").unwrap();

        // 1. Missing CA file -> Korean tls_certificate error
        let missing_norm = normalize_ssl_certs(Some(&SslCertConfig {
            ca_cert_path: Some(dir.join("missing-ca.crt").to_string_lossy().into_owned()),
            ..Default::default()
        }))
        .unwrap();
        let missing_err = load_ssl_certs(missing_norm.as_ref()).unwrap_err();
        assert_eq!(missing_err.kind, ErrorKind::TlsCertificate);
        assert!(missing_err.message.contains("파일을 찾을 수 없음"));

        // 2. Invalid CA PEM -> Korean tls_certificate error
        let bad_ca_norm = normalize_ssl_certs(Some(&SslCertConfig {
            ca_cert_path: Some(garbage_path.to_string_lossy().into_owned()),
            ..Default::default()
        }))
        .unwrap();
        let bad_ca_err = load_ssl_certs(bad_ca_norm.as_ref()).unwrap_err();
        assert_eq!(bad_ca_err.kind, ErrorKind::TlsCertificate);
        assert!(bad_ca_err.message.contains("PEM"));

        // 3. Encrypted key WITHOUT passphrase -> immediate Korean error (never hangs on TTY!)
        let no_pass_norm = normalize_ssl_certs(Some(&SslCertConfig {
            ca_cert_path: Some(ca_path.to_string_lossy().into_owned()),
            client_cert_path: Some(cert_path.to_string_lossy().into_owned()),
            client_key_path: Some(enc_key_path.to_string_lossy().into_owned()),
            client_key_password: None,
        }))
        .unwrap();
        let no_pass_err = load_ssl_certs(no_pass_norm.as_ref()).unwrap_err();
        assert_eq!(no_pass_err.kind, ErrorKind::TlsCertificate);
        assert!(no_pass_err.message.contains("암호화된 클라이언트 키"));

        // 4. Encrypted key with WRONG passphrase -> Korean error, NEVER leaks passphrase
        let wrong_pass = "WrongPassShouldNeverLeak!999";
        let wrong_pass_norm = normalize_ssl_certs(Some(&SslCertConfig {
            ca_cert_path: Some(ca_path.to_string_lossy().into_owned()),
            client_cert_path: Some(cert_path.to_string_lossy().into_owned()),
            client_key_path: Some(enc_key_path.to_string_lossy().into_owned()),
            client_key_password: Some(wrong_pass.into()),
        }))
        .unwrap();
        let wrong_pass_err = load_ssl_certs(wrong_pass_norm.as_ref()).unwrap_err();
        assert_eq!(wrong_pass_err.kind, ErrorKind::TlsCertificate);
        assert!(wrong_pass_err.message.contains("복호화하지 못했습니다"));
        assert!(!wrong_pass_err.message.contains(wrong_pass));
        assert!(!wrong_pass_err.message.contains("PRIVATE KEY"));

        // 5. Passphrase containing NUL byte -> safe Korean error (no panic, no leak)
        let nul_pass_norm = normalize_ssl_certs(Some(&SslCertConfig {
            client_cert_path: Some(cert_path.to_string_lossy().into_owned()),
            client_key_path: Some(enc_key_path.to_string_lossy().into_owned()),
            client_key_password: Some("bad\0secret".into()),
            ..Default::default()
        }))
        .unwrap();
        let nul_err = load_ssl_certs(nul_pass_norm.as_ref()).unwrap_err();
        assert_eq!(nul_err.kind, ErrorKind::TlsCertificate);
        assert!(!nul_err.message.contains("bad\0secret"));

        // 6. Mismatched cert & key pair -> Korean error
        let mismatch_norm = normalize_ssl_certs(Some(&SslCertConfig {
            client_cert_path: Some(cert_path.to_string_lossy().into_owned()),
            client_key_path: Some(other_key_path.to_string_lossy().into_owned()),
            ..Default::default()
        }))
        .unwrap();
        let mismatch_err = load_ssl_certs(mismatch_norm.as_ref()).unwrap_err();
        assert_eq!(mismatch_err.kind, ErrorKind::TlsCertificate);
        assert!(mismatch_err.message.contains("일치하지 않습니다"));

        // 7. Valid CA + encrypted client key with CORRECT passphrase -> succeeds in memory!
        let ok_norm = normalize_ssl_certs(Some(&SslCertConfig {
            ca_cert_path: Some(ca_path.to_string_lossy().into_owned()),
            client_cert_path: Some(cert_path.to_string_lossy().into_owned()),
            client_key_path: Some(enc_key_path.to_string_lossy().into_owned()),
            client_key_password: Some(pass.into()),
        }))
        .unwrap();
        let loaded = load_ssl_certs(ok_norm.as_ref()).unwrap().unwrap();
        assert!(loaded.ca_certs_pem.is_some());
        let client_tls = loaded.client_tls.as_ref().unwrap();
        assert!(String::from_utf8_lossy(&client_tls.private_key_pkcs8_pem)
            .contains("BEGIN PRIVATE KEY"));
        assert!(!format!("{loaded:?}").contains("BEGIN PRIVATE KEY"));
        assert!(!format!("{loaded:?}").contains(pass));

        // 8. Applies cleanly to an OpenSSL SslConnectorBuilder (including duplicate CA certs)
        let mut builder = SslConnector::builder(SslMethod::tls()).unwrap();
        apply_to_openssl_builder(&mut builder, &loaded).unwrap();
        // Applying again tests duplicate cert tolerance in X509Store
        apply_to_openssl_builder(&mut builder, &loaded).unwrap();

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ssl_file_dialog_title_and_start_dir_resolution() {
        assert_eq!(
            resolve_ssl_file_dialog_title(Some("ca"), None),
            "CA 인증서 파일 선택"
        );
        assert_eq!(
            resolve_ssl_file_dialog_title(Some("cert"), None),
            "클라이언트 인증서 파일 선택"
        );
        assert_eq!(
            resolve_ssl_file_dialog_title(Some("key"), None),
            "클라이언트 키 파일 선택"
        );
        assert_eq!(
            resolve_ssl_file_dialog_title(Some("other"), None),
            "SSL 인증서 파일 선택"
        );
        assert_eq!(
            resolve_ssl_file_dialog_title(None, None),
            "SSL 인증서 파일 선택"
        );
        assert_eq!(
            resolve_ssl_file_dialog_title(Some("ca"), Some(" Custom Title ")),
            "Custom Title"
        );

        let base = std::env::temp_dir().join(format!(
            "dbgate-ssl-dir-test-{}",
            std::process::id()
        ));
        let sub = base.join("certs");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&sub).unwrap();
        let file = sub.join("ca.crt");
        std::fs::write(&file, b"test").unwrap();

        // Existing parent dir of current_path wins
        assert_eq!(
            resolve_ssl_file_start_dir(Some(file.to_string_lossy().as_ref()), Some(&base)),
            Some(sub.clone())
        );
        // Tilde path expands against home
        assert_eq!(
            resolve_ssl_file_start_dir(Some("~/certs/ca.crt"), Some(&base)),
            Some(sub.clone())
        );
        // Nonexistent parent falls back to home
        assert_eq!(
            resolve_ssl_file_start_dir(Some("/nonexistent_dir_xyz/ca.crt"), Some(&base)),
            Some(base.clone())
        );
        // Empty/None current_path falls back to home
        assert_eq!(
            resolve_ssl_file_start_dir(None, Some(&base)),
            Some(base.clone())
        );
        assert_eq!(resolve_ssl_file_start_dir(None, None), None);

        let _ = std::fs::remove_dir_all(&base);
    }
}
