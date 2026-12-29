use crate::error::CommandError;
use crate::profiles::{SavedConnectionProfile, SavedEngine, SecretBundle};
use crate::ssh::SshAuthMode;
use openssl::memcmp;
use openssl::rand::rand_bytes;
use openssl::sha::sha256;
use openssl::symm::{decrypt_aead, encrypt_aead, Cipher};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use zeroize::{Zeroize, Zeroizing};

pub const DEFAULT_KEYCHAIN_SERVICE: &str = "org.dbgate.tauri";
pub const VAULT_FILE_NAME: &str = "secrets.enc";
const MASTER_KEY_ACCOUNT_DEFAULT: &str = "master-key-v1";
const MASTER_KEY_PREFIX: &str = "dbgv1:";
const MASTER_KEY_RAW_LEN: usize = 32;
const MASTER_KEY_ENCODED_LEN: usize = MASTER_KEY_PREFIX.len() + MASTER_KEY_RAW_LEN * 2;

const VAULT_MAGIC: [u8; 8] = *b"DBGVLT1\0";
const VAULT_FORMAT_VERSION: u16 = 1;
const VAULT_ALG_AES_256_GCM: u8 = 1;
const VAULT_PAYLOAD_VERSION: u32 = 1;
const VAULT_AAD_LEN: usize = 64;
const VAULT_TAG_LEN: usize = 16;
const VAULT_HEADER_LEN: usize = VAULT_AAD_LEN + VAULT_TAG_LEN;
const MAX_VAULT_FILE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_GENERATIONS_PER_KEY: u64 = 1u64 << 32;

const STORE_LOCK_FILE: &str = ".store.lock";
const COMMIT_TX_FILE: &str = ".commit-tx.json";
const NEXT_SECRETS_FILE: &str = ".secrets.enc.next";
static NEXT_TX_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SecretStorageState {
    LegacyOnly,
    MigratedPendingCleanup,
    Migrated,
    Deleted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretTargetBinding {
    pub engine: SavedEngine,
    pub host: String,
    pub port: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssl_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls_verify: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_user: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_auth_mode: Option<SshAuthMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_strict_host_key_check: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_cert_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_key_path: Option<String>,
}

impl SecretTargetBinding {
    pub fn from_profile(profile: &SavedConnectionProfile) -> Self {
        let ssh = profile.ssh_tunnel.as_ref();
        Self {
            engine: profile.engine,
            host: profile.host.clone(),
            port: profile.port,
            user: profile.user.clone(),
            username: profile.username.clone(),
            ssl_mode: profile.ssl_mode.clone(),
            tls: profile.tls,
            tls_verify: profile.tls_verify,
            ssh_host: ssh.map(|t| t.host.clone()),
            ssh_port: ssh.map(|t| t.port),
            ssh_user: ssh.map(|t| t.user.clone()),
            ssh_auth_mode: ssh.map(|t| t.auth_mode),
            ssh_strict_host_key_check: ssh.map(|t| t.strict_host_key_check),
            ca_cert_path: profile
                .ssl_certs
                .as_ref()
                .and_then(|c| c.ca_cert_path.clone()),
            client_key_path: profile
                .ssl_certs
                .as_ref()
                .and_then(|c| c.client_key_path.clone()),
        }
    }

    pub fn db_secret_compatible_with(&self, candidate: &Self) -> bool {
        if self.engine != candidate.engine
            || self.host != candidate.host
            || self.port != candidate.port
        {
            return false;
        }
        // SSH tunnel route changes (e.g., localhost via bastion A -> bastion B or direct)
        // reach a different endpoint and must not silently reuse the DB password.
        if self.ssh_host != candidate.ssh_host
            || self.ssh_port != candidate.ssh_port
            || self.ssh_user != candidate.ssh_user
            || self.ssh_auth_mode != candidate.ssh_auth_mode
            || candidate.ssh_strict_host_key_check.unwrap_or(false)
                < self.ssh_strict_host_key_check.unwrap_or(false)
        {
            return false;
        }
        // Changing custom CA trust store changes TLS trust anchor; do not silently reuse DB password.
        if self.ca_cert_path != candidate.ca_cert_path {
            return false;
        }
        match self.engine {
            SavedEngine::Postgres => {
                self.user == candidate.user
                    && pg_ssl_strength(candidate.ssl_mode.as_deref())
                        >= pg_ssl_strength(self.ssl_mode.as_deref())
            }
            SavedEngine::Redis => {
                self.username == candidate.username
                    && redis_tls_strength(candidate.tls, candidate.tls_verify)
                        >= redis_tls_strength(self.tls, self.tls_verify)
            }
        }
    }

    pub fn ssh_secret_compatible_with(&self, candidate: &Self) -> bool {
        self.ssh_host.is_some()
            && self.ssh_host == candidate.ssh_host
            && self.ssh_port == candidate.ssh_port
            && self.ssh_user == candidate.ssh_user
            && self.ssh_auth_mode == candidate.ssh_auth_mode
            && candidate.ssh_strict_host_key_check.unwrap_or(false)
                >= self.ssh_strict_host_key_check.unwrap_or(false)
    }

    pub fn client_key_secret_compatible_with(&self, candidate: &Self) -> bool {
        self.client_key_path.is_some()
            && self.client_key_path == candidate.client_key_path
            && match candidate.engine {
                SavedEngine::Postgres => pg_ssl_strength(candidate.ssl_mode.as_deref()) > 0,
                SavedEngine::Redis => candidate.tls.unwrap_or(false),
            }
    }
}

fn pg_ssl_strength(mode: Option<&str>) -> u8 {
    match mode.map(|m| m.trim().to_ascii_lowercase()).as_deref() {
        Some("disable") => 0,
        Some("prefer") | None => 1,
        Some("require") => 2,
        Some("verify-ca") => 3,
        Some("verify-full") => 4,
        Some(_) => 0,
    }
}

fn redis_tls_strength(tls: Option<bool>, tls_verify: Option<bool>) -> u8 {
    if !tls.unwrap_or(false) {
        return 0;
    }
    if tls_verify.unwrap_or(true) {
        2
    } else {
        1
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VaultEntry {
    #[serde(flatten)]
    pub secrets: SecretBundle,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<SecretTargetBinding>,
}

impl Drop for VaultEntry {
    fn drop(&mut self) {
        self.secrets.zeroize_in_place();
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VaultPayload {
    pub version: u32,
    #[serde(default)]
    pub entries: BTreeMap<String, VaultEntry>,
}

impl Default for VaultPayload {
    fn default() -> Self {
        Self {
            version: VAULT_PAYLOAD_VERSION,
            entries: BTreeMap::new(),
        }
    }
}

impl Drop for VaultPayload {
    fn drop(&mut self) {
        for entry in self.entries.values_mut() {
            entry.secrets.zeroize_in_place();
        }
        self.entries.clear();
    }
}

pub struct DecryptedVault {
    pub vault_id: [u8; 16],
    pub generation: u64,
    pub payload: VaultPayload,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeychainError {
    NoEntry,
    DuplicateItem,
    UserCanceled,
    LockedOrUnavailable,
    AccessDenied,
    Other(String),
}

pub trait KeychainBackend: Send + Sync {
    fn get_secret(
        &self,
        service: &str,
        account: &str,
    ) -> Result<Zeroizing<Vec<u8>>, KeychainError>;

    fn create_secret_only(
        &self,
        service: &str,
        account: &str,
        secret: &[u8],
    ) -> Result<(), KeychainError>;

    fn delete_secret(&self, service: &str, account: &str) -> Result<(), KeychainError>;
}

pub struct SystemKeychainBackend;

#[cfg(target_os = "macos")]
mod macos_keychain {
    use super::{KeychainBackend, KeychainError, SystemKeychainBackend};
    use core_foundation::array::CFArray;
    use core_foundation::base::TCFType;
    use security_framework::os::macos::keychain::{SecKeychain, SecPreferencesDomain};
    use security_framework::os::macos::keychain_item::SecKeychainItem;
    use security_framework::os::macos::passwords::find_generic_password;
    use security_framework_sys::keychain::SecKeychainFindGenericPassword;
    use security_framework_sys::keychain_item::SecKeychainItemDelete;
    use std::ptr;
    use zeroize::Zeroizing;

    const ERR_SEC_SUCCESS: i32 = 0;
    const ERR_SEC_USER_CANCELED: i32 = -128;
    const ERR_SEC_INVALID_OWNER_EDIT: i32 = -25290;
    const ERR_SEC_NOT_AVAILABLE: i32 = -25291;
    const ERR_SEC_READ_ONLY: i32 = -25292;
    const ERR_SEC_AUTH_FAILED: i32 = -25293;
    const ERR_SEC_NO_SUCH_KEYCHAIN: i32 = -25294;
    const ERR_SEC_INVALID_KEYCHAIN: i32 = -25295;
    const ERR_SEC_DUPLICATE_ITEM: i32 = -25299;
    const ERR_SEC_ITEM_NOT_FOUND: i32 = -25300;
    const ERR_SEC_INTERACTION_NOT_ALLOWED: i32 = -25308;
    const ERR_SEC_ACL_DENIED_A: i32 = -67857;
    const ERR_SEC_ACL_DENIED_B: i32 = -67712;

    fn map_os_status(code: i32) -> KeychainError {
        match code {
            ERR_SEC_ITEM_NOT_FOUND => KeychainError::NoEntry,
            ERR_SEC_DUPLICATE_ITEM => KeychainError::DuplicateItem,
            ERR_SEC_USER_CANCELED => KeychainError::UserCanceled,
            ERR_SEC_AUTH_FAILED
            | ERR_SEC_INVALID_OWNER_EDIT
            | ERR_SEC_ACL_DENIED_A
            | ERR_SEC_ACL_DENIED_B => KeychainError::AccessDenied,
            ERR_SEC_INTERACTION_NOT_ALLOWED
            | ERR_SEC_NOT_AVAILABLE
            | ERR_SEC_READ_ONLY
            | ERR_SEC_NO_SUCH_KEYCHAIN
            | ERR_SEC_INVALID_KEYCHAIN => KeychainError::LockedOrUnavailable,
            other => KeychainError::Other(format!("OSStatus({other})")),
        }
    }

    fn user_keychain() -> Result<SecKeychain, KeychainError> {
        SecKeychain::default_for_domain(SecPreferencesDomain::User)
            .map_err(|err| map_os_status(err.code()))
    }

    fn find_generic_item_ref(
        keychain: &SecKeychain,
        service: &str,
        account: &str,
    ) -> Result<SecKeychainItem, KeychainError> {
        let keychains = CFArray::from_CFTypes(std::slice::from_ref(keychain));
        let mut item_ref = ptr::null_mut();
        let status = unsafe {
            SecKeychainFindGenericPassword(
                keychains.as_CFTypeRef(),
                service.len() as u32,
                service.as_ptr().cast(),
                account.len() as u32,
                account.as_ptr().cast(),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut item_ref,
            )
        };
        if status != ERR_SEC_SUCCESS {
            return Err(map_os_status(status));
        }
        if item_ref.is_null() {
            return Err(KeychainError::Other("null SecKeychainItemRef".into()));
        }
        Ok(unsafe { SecKeychainItem::wrap_under_create_rule(item_ref) })
    }

    impl KeychainBackend for SystemKeychainBackend {
        fn get_secret(
            &self,
            service: &str,
            account: &str,
        ) -> Result<Zeroizing<Vec<u8>>, KeychainError> {
            if service.is_empty() || account.is_empty() {
                return Err(KeychainError::Other(
                    "keychain service/account must not be empty".into(),
                ));
            }
            let kc = user_keychain()?;
            let (password, _item) = find_generic_password(Some(&[kc]), service, account)
                .map_err(|err| map_os_status(err.code()))?;
            Ok(Zeroizing::new(password.as_ref().to_vec()))
        }

        fn create_secret_only(
            &self,
            service: &str,
            account: &str,
            secret: &[u8],
        ) -> Result<(), KeychainError> {
            if service.is_empty() || account.is_empty() {
                return Err(KeychainError::Other(
                    "keychain service/account must not be empty".into(),
                ));
            }
            let kc = user_keychain()?;
            kc.add_generic_password(service, account, secret)
                .map_err(|err| map_os_status(err.code()))
        }

        fn delete_secret(&self, service: &str, account: &str) -> Result<(), KeychainError> {
            if service.is_empty() || account.is_empty() {
                return Err(KeychainError::Other(
                    "keychain service/account must not be empty".into(),
                ));
            }
            let kc = user_keychain()?;
            let item = match find_generic_item_ref(&kc, service, account) {
                Ok(item) => item,
                Err(KeychainError::NoEntry) => return Ok(()),
                Err(err) => return Err(err),
            };
            let status = unsafe { SecKeychainItemDelete(item.as_concrete_TypeRef()) };
            drop(item);
            if status != ERR_SEC_SUCCESS && status != ERR_SEC_ITEM_NOT_FOUND {
                return Err(map_os_status(status));
            }
            match find_generic_item_ref(&kc, service, account) {
                Err(KeychainError::NoEntry) => Ok(()),
                Ok(_) => Err(KeychainError::Other(
                    "keychain item still present after SecKeychainItemDelete".into(),
                )),
                Err(err) => Err(err),
            }
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod fallback_keychain {
    use super::{KeychainBackend, KeychainError, SystemKeychainBackend};
    use zeroize::Zeroizing;

    fn map_keyring_error(err: keyring::Error) -> KeychainError {
        match err {
            keyring::Error::NoEntry => KeychainError::NoEntry,
            keyring::Error::NoStorageAccess(_) => KeychainError::LockedOrUnavailable,
            other => KeychainError::Other(other.to_string()),
        }
    }

    impl KeychainBackend for SystemKeychainBackend {
        fn get_secret(
            &self,
            service: &str,
            account: &str,
        ) -> Result<Zeroizing<Vec<u8>>, KeychainError> {
            let entry =
                keyring::Entry::new(service, account).map_err(map_keyring_error)?;
            let raw = entry.get_secret().map_err(map_keyring_error)?;
            Ok(Zeroizing::new(raw))
        }

        fn create_secret_only(
            &self,
            service: &str,
            account: &str,
            secret: &[u8],
        ) -> Result<(), KeychainError> {
            let entry =
                keyring::Entry::new(service, account).map_err(map_keyring_error)?;
            match entry.get_secret() {
                Ok(mut existing) => {
                    use zeroize::Zeroize;
                    existing.zeroize();
                    return Err(KeychainError::DuplicateItem);
                }
                Err(keyring::Error::NoEntry) => {}
                Err(err) => return Err(map_keyring_error(err)),
            }
            entry.set_secret(secret).map_err(map_keyring_error)
        }

        fn delete_secret(&self, service: &str, account: &str) -> Result<(), KeychainError> {
            let entry =
                keyring::Entry::new(service, account).map_err(map_keyring_error)?;
            match entry.delete_credential() {
                Ok(()) | Err(keyring::Error::NoEntry) => {}
                Err(err) => return Err(map_keyring_error(err)),
            }
            match entry.get_secret() {
                Err(keyring::Error::NoEntry) => Ok(()),
                Ok(mut remaining) => {
                    use zeroize::Zeroize;
                    remaining.zeroize();
                    Err(KeychainError::Other(
                        "keychain item still present after delete".into(),
                    ))
                }
                Err(err) => Err(map_keyring_error(err)),
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VaultError {
    Keychain(KeychainError),
    CorruptedMasterKey,
    MasterKeyVerificationFailed,
    MissingMasterKeyForExistingVault,
    MissingVaultFileForMigratedProfiles,
    KeyMismatch,
    AuthTagMismatch,
    CorruptedVaultFormat(String),
    UnsafeFileState(String),
    GenerationLimitReached,
    CryptoFailure(String),
    Io(String),
    LegacyCorrupted,
}

impl VaultError {
    pub fn into_command_error(self, disconnected: bool) -> CommandError {
        match self {
            VaultError::Keychain(KeychainError::UserCanceled) => CommandError::auth(
                None,
                "macOS 키체인 접근이 취소되었습니다. 저장된 자격 증명을 사용하려면 키체인 승인을 허용해 주세요.",
                disconnected,
            ),
            VaultError::Keychain(KeychainError::AccessDenied) => CommandError::auth(
                None,
                "macOS 키체인 접근 권한이 거부되었습니다. 키체인 접근 앱에서 앱 권한을 허용하거나 비밀번호를 다시 입력해 주세요.",
                disconnected,
            ),
            VaultError::Keychain(KeychainError::LockedOrUnavailable) => CommandError::auth(
                None,
                "macOS 키체인이 잠겨 있거나 접근할 수 없습니다. 키체인 잠금을 해제한 뒤 다시 시도해 주세요.",
                disconnected,
            ),
            VaultError::Keychain(KeychainError::NoEntry)
            | VaultError::Keychain(KeychainError::DuplicateItem)
            | VaultError::Keychain(KeychainError::Other(_)) => CommandError::auth(
                None,
                "macOS 키체인에서 마스터 키를 읽거나 생성하지 못했습니다. 키체인 상태와 접근 권한을 확인해 주세요.",
                disconnected,
            ),
            VaultError::CorruptedMasterKey | VaultError::MasterKeyVerificationFailed => {
                CommandError::auth(
                    None,
                    "macOS 키체인의 볼트 마스터 키가 손상되었습니다. 기존 암호화 파일(secrets.enc)은 보존되었으며, 복구 후 비밀번호를 다시 저장해 주세요.",
                    disconnected,
                )
            }
            VaultError::MissingMasterKeyForExistingVault => CommandError::auth(
                None,
                "암호화된 자격 증명 파일(secrets.enc)은 존재하지만 macOS 키체인에서 마스터 키를 찾을 수 없습니다. 기존 파일 보호를 위해 새 키를 자동 생성하지 않았습니다.",
                disconnected,
            ),
            VaultError::MissingVaultFileForMigratedProfiles => CommandError::auth(
                None,
                "이전 완료된 프로필의 암호화 자격 증명 파일(secrets.enc)이 누락되었습니다. 백업을 복구하거나 연결 편집에서 비밀번호를 다시 저장해 주세요.",
                disconnected,
            ),
            VaultError::KeyMismatch => CommandError::auth(
                None,
                "macOS 키체인의 마스터 키와 암호화 파일(secrets.enc)이 서로 일치하지 않습니다(백업 불일치 가능). 기존 파일은 보존되었습니다.",
                disconnected,
            ),
            VaultError::AuthTagMismatch => CommandError::auth(
                None,
                "암호화된 자격 증명 파일(secrets.enc)의 무결성 검증에 실패했습니다(손상 또는 키 불일치). 기존 파일은 보존되었습니다.",
                disconnected,
            ),
            VaultError::CorruptedVaultFormat(_) => CommandError::auth(
                None,
                "암호화된 자격 증명 파일(secrets.enc) 형식이 올바르지 않거나 지원되지 않는 버전입니다. 기존 파일은 보존되었습니다.",
                disconnected,
            ),
            VaultError::UnsafeFileState(msg) => CommandError::validation(msg, disconnected),
            VaultError::GenerationLimitReached => CommandError::validation(
                "자격 증명 볼트의 키 암호화 한도에 도달했습니다. 마스터 키를 교체한 뒤 다시 저장해 주세요.",
                disconnected,
            ),
            VaultError::CryptoFailure(_) => CommandError::validation(
                "자격 증명 암호화 또는 난수 생성에 실패했습니다. 시스템 보안 모듈 상태를 확인해 주세요.",
                disconnected,
            ),
            VaultError::Io(_) => CommandError::validation(
                "자격 증명 볼트 파일(secrets.enc)을 읽거나 저장하지 못했습니다. 디스크 공간과 권한을 확인해 주세요.",
                disconnected,
            ),
            VaultError::LegacyCorrupted => CommandError::auth(
                None,
                "기존 macOS 키체인에 저장된 자격 증명 형식이 손상되었습니다. 연결 편집에서 비밀번호를 다시 저장해 주세요.",
                disconnected,
            ),
        }
    }
}

fn ensure_secure_dir(dir: &Path) -> Result<(), CommandError> {
    if let Ok(meta) = fs::symlink_metadata(dir) {
        if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
            return Err(CommandError::validation(
                "연결 저장 디렉터리가 심볼릭 링크이거나 올바른 디렉터리가 아닙니다.",
                false,
            ));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            let euid = unsafe { libc::geteuid() };
            if meta.uid() != euid {
                return Err(CommandError::validation(
                    "연결 저장 디렉터리의 소유자가 현재 사용자와 일치하지 않습니다.",
                    false,
                ));
            }
            if meta.permissions().mode() & 0o077 != 0 {
                fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).map_err(|_| {
                    CommandError::validation(
                        "연결 저장 디렉터리 권한(0700)을 설정하지 못했습니다.",
                        false,
                    )
                })?;
            }
        }
        return Ok(());
    }
    fs::create_dir_all(dir).map_err(|_| {
        CommandError::validation("연결 저장 디렉터리를 생성하지 못했습니다.", false)
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).map_err(|_| {
            CommandError::validation("연결 저장 디렉터리 권한(0700)을 설정하지 못했습니다.", false)
        })?;
    }
    Ok(())
}

fn validate_regular_owned_file(path: &Path, max_bytes: Option<u64>, require_0600: bool) -> Result<u64, VaultError> {
    let meta = fs::symlink_metadata(path).map_err(|e| VaultError::Io(e.to_string()))?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err(VaultError::UnsafeFileState(format!(
            "저장소 파일({})이 심볼릭 링크이거나 일반 파일이 아닙니다.",
            path.file_name().and_then(|n| n.to_str()).unwrap_or("file")
        )));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let euid = unsafe { libc::geteuid() };
        if meta.uid() != euid {
            return Err(VaultError::UnsafeFileState(format!(
                "저장소 파일({})의 소유자가 현재 사용자와 일치하지 않습니다.",
                path.file_name().and_then(|n| n.to_str()).unwrap_or("file")
            )));
        }
        if require_0600 && (meta.permissions().mode() & 0o077 != 0) {
            return Err(VaultError::UnsafeFileState(format!(
                "저장소 파일({})의 권한이 안전하지 않습니다. 권한을 0600으로 제한해 주세요.",
                path.file_name().and_then(|n| n.to_str()).unwrap_or("file")
            )));
        }
    }
    let len = meta.len();
    if let Some(limit) = max_bytes {
        if len > limit {
            return Err(VaultError::CorruptedVaultFormat(
                "vault file exceeds maximum permitted size".into(),
            ));
        }
    }
    Ok(len)
}

fn sync_dir(dir: &Path) -> Result<(), std::io::Error> {
    #[cfg(unix)]
    {
        let d = File::open(dir)?;
        d.sync_all()?;
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
    }
    Ok(())
}

pub struct ProcessFileLock {
    #[cfg(unix)]
    file: File,
    #[cfg(not(unix))]
    _file: File,
}

impl ProcessFileLock {
    pub fn acquire(dir: &Path) -> Result<Self, CommandError> {
        ensure_secure_dir(dir)?;
        let lock_path = dir.join(STORE_LOCK_FILE);
        if let Ok(meta) = fs::symlink_metadata(&lock_path) {
            if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                return Err(CommandError::validation(
                    "저장소 잠금 파일이 올바른 일반 파일이 아닙니다.",
                    false,
                ));
            }
        }
        let mut opts = OpenOptions::new();
        opts.read(true).write(true).create(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let file = opts.open(&lock_path).map_err(|_| {
            CommandError::validation(
                "저장소 잠금 파일을 열지 못했습니다. 디렉터리 권한을 확인하세요.",
                false,
            )
        })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            use std::os::unix::io::AsRawFd;
            let _ = fs::set_permissions(&lock_path, fs::Permissions::from_mode(0o600));
            let fd = file.as_raw_fd();
            loop {
                let rc = unsafe { libc::flock(fd, libc::LOCK_EX) };
                if rc == 0 {
                    break;
                }
                let err = std::io::Error::last_os_error();
                if err.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(CommandError::validation(
                    "저장소 잠금을 획득하지 못했습니다.",
                    false,
                ));
            }
            Ok(Self { file })
        }
        #[cfg(not(unix))]
        {
            Ok(Self { _file: file })
        }
    }
}

#[cfg(unix)]
impl Drop for ProcessFileLock {
    fn drop(&mut self) {
        use std::os::unix::io::AsRawFd;
        unsafe {
            libc::flock(self.file.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CommitTxMarker {
    profiles_file_name: String,
    apply_profiles: bool,
    apply_secrets: bool,
}

fn next_profiles_path(dir: &Path, profiles_file_name: &str) -> PathBuf {
    dir.join(format!(".{profiles_file_name}.next"))
}

fn write_staged_file_0600(dir: &Path, target_path: &Path, bytes: &[u8]) -> Result<(), std::io::Error> {
    let seq = NEXT_TX_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = dir.join(format!(".stage.{}.{seq}.tmp", std::process::id()));
    let res = (|| -> Result<(), std::io::Error> {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&tmp_path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600))?;
        }
        fs::rename(&tmp_path, target_path)?;
        sync_dir(dir)?;
        Ok(())
    })();
    if res.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    res
}

pub fn write_atomic_0600(path: &Path, bytes: &[u8]) -> Result<(), CommandError> {
    let dir = path.parent().ok_or_else(|| {
        CommandError::validation("연결 저장 경로가 올바르지 않습니다.", false)
    })?;
    ensure_secure_dir(dir)?;
    if let Ok(meta) = fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
            return Err(CommandError::validation(
                "대상 저장 파일이 심볼릭 링크이거나 일반 파일이 아닙니다.",
                false,
            ));
        }
    }
    write_staged_file_0600(dir, path, bytes).map_err(|_| {
        CommandError::validation(
            "저장된 연결 목록 파일(connections.json)을 저장하지 못했습니다. 디스크 공간과 권한을 확인하세요.",
            false,
        )
    })
}

pub fn has_pending_commit(dir: &Path) -> bool {
    fs::symlink_metadata(dir.join(COMMIT_TX_FILE)).is_ok()
}

pub fn recover_pending_commit(dir: &Path, profiles_file_name: &str) -> Result<(), CommandError> {
    let tx_path = dir.join(COMMIT_TX_FILE);
    let next_secrets = dir.join(NEXT_SECRETS_FILE);
    let next_profiles = next_profiles_path(dir, profiles_file_name);

    match fs::symlink_metadata(&tx_path) {
        Ok(_) => {
            validate_regular_owned_file(&tx_path, Some(4096), true)
                .map_err(|e| e.into_command_error(false))?;
            let raw = fs::read(&tx_path).map_err(|_| {
                CommandError::validation("저장소 트랜잭션 상태를 읽지 못했습니다.", false)
            })?;
            let marker: CommitTxMarker = serde_json::from_slice(&raw).map_err(|_| {
                CommandError::validation("저장소 트랜잭션 상태 형식이 올바르지 않습니다.", false)
            })?;
            if marker.profiles_file_name != profiles_file_name
                || marker.profiles_file_name.contains('/')
                || marker.profiles_file_name.contains('\\')
                || marker.profiles_file_name.contains("..")
            {
                return Err(CommandError::validation(
                    "저장소 트랜잭션 대상 파일 이름이 올바르지 않습니다.",
                    false,
                ));
            }
            let marker_next_profiles = next_profiles_path(dir, &marker.profiles_file_name);
            let live_profiles = dir.join(&marker.profiles_file_name);
            let live_secrets = dir.join(VAULT_FILE_NAME);

            if marker.apply_secrets && fs::symlink_metadata(&next_secrets).is_ok() {
                fs::rename(&next_secrets, &live_secrets).map_err(|_| {
                    CommandError::validation(
                        "암호화 자격 증명 파일(secrets.enc) 복구 적용에 실패했습니다.",
                        false,
                    )
                })?;
                let _ = sync_dir(dir);
            }
            if marker.apply_profiles && fs::symlink_metadata(&marker_next_profiles).is_ok() {
                fs::rename(&marker_next_profiles, &live_profiles).map_err(|_| {
                    CommandError::validation(
                        "연결 목록 파일(connections.json) 복구 적용에 실패했습니다.",
                        false,
                    )
                })?;
                let _ = sync_dir(dir);
            }
            fs::remove_file(&tx_path).map_err(|_| {
                CommandError::validation("저장소 트랜잭션 마커 정리에 실패했습니다.", false)
            })?;
            let _ = sync_dir(dir);
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            let _ = fs::remove_file(&next_secrets);
            let _ = fs::remove_file(&next_profiles);
        }
        Err(_) => {
            return Err(CommandError::validation(
                "저장소 트랜잭션 상태를 확인하지 못했습니다.",
                false,
            ));
        }
    }
    Ok(())
}

pub fn commit_two_files(
    dir: &Path,
    profiles_file_name: &str,
    profiles_bytes: Option<&[u8]>,
    secrets_bytes: Option<&[u8]>,
    verify_secrets: Option<(&[u8; 32], &[u8; 16], u64, &VaultPayload)>,
) -> Result<(), CommandError> {
    ensure_secure_dir(dir)?;
    let next_secrets = dir.join(NEXT_SECRETS_FILE);
    let next_profiles = next_profiles_path(dir, profiles_file_name);
    let tx_path = dir.join(COMMIT_TX_FILE);

    let cleanup_staged = || {
        let _ = fs::remove_file(&next_secrets);
        let _ = fs::remove_file(&next_profiles);
    };

    if let Some(sb) = secrets_bytes {
        if write_staged_file_0600(dir, &next_secrets, sb).is_err() {
            cleanup_staged();
            return Err(CommandError::validation(
                "암호화 자격 증명 파일(secrets.enc)을 저장하지 못했습니다. 디스크 공간과 권한을 확인하세요.",
                false,
            ));
        }
        if let Some((key, expected_vault_id, expected_gen, expected_payload)) = verify_secrets {
            let verify_ok = (|| -> Result<(), VaultError> {
                validate_regular_owned_file(&next_secrets, Some(MAX_VAULT_FILE_BYTES), true)?;
                let reread = fs::read(&next_secrets).map_err(|e| VaultError::Io(e.to_string()))?;
                let decrypted = decrypt_vault_bytes(key, &reread)?;
                if &decrypted.vault_id != expected_vault_id
                    || decrypted.generation != expected_gen
                    || decrypted.payload.version != expected_payload.version
                    || decrypted.payload.entries.len() != expected_payload.entries.len()
                {
                    return Err(VaultError::CryptoFailure(
                        "post-write vault verification metadata mismatch".into(),
                    ));
                }
                for (id, expected_entry) in &expected_payload.entries {
                    let Some(actual) = decrypted.payload.entries.get(id) else {
                        return Err(VaultError::CryptoFailure(
                            "post-write vault verification missing profile".into(),
                        ));
                    };
                    if actual.target != expected_entry.target
                        || actual.secrets.password != expected_entry.secrets.password
                        || actual.secrets.ssh_password != expected_entry.secrets.ssh_password
                        || actual.secrets.ssh_passphrase != expected_entry.secrets.ssh_passphrase
                        || actual.secrets.client_key_password
                            != expected_entry.secrets.client_key_password
                    {
                        return Err(VaultError::CryptoFailure(
                            "post-write vault verification content mismatch".into(),
                        ));
                    }
                }
                Ok(())
            })();
            if let Err(err) = verify_ok {
                cleanup_staged();
                return Err(err.into_command_error(false));
            }
        }
    }

    if let Some(pb) = profiles_bytes {
        if write_staged_file_0600(dir, &next_profiles, pb).is_err() {
            cleanup_staged();
            return Err(CommandError::validation(
                "저장된 연결 목록 파일(connections.json)을 저장하지 못했습니다. 디스크 공간과 권한을 확인하세요.",
                false,
            ));
        }
    }

    let marker = CommitTxMarker {
        profiles_file_name: profiles_file_name.to_owned(),
        apply_profiles: profiles_bytes.is_some(),
        apply_secrets: secrets_bytes.is_some(),
    };
    let marker_bytes = serde_json::to_vec(&marker).map_err(|_| {
        cleanup_staged();
        CommandError::validation("트랜잭션 마커를 직렬화하지 못했습니다.", false)
    })?;
    if write_staged_file_0600(dir, &tx_path, &marker_bytes).is_err() {
        cleanup_staged();
        return Err(CommandError::validation(
            "저장소 트랜잭션을 커밋하지 못했습니다. 디스크 공간과 권한을 확인하세요.",
            false,
        ));
    }

    recover_pending_commit(dir, profiles_file_name)
}

fn encode_hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn decode_hex_32(hex: &[u8]) -> Option<Zeroizing<[u8; 32]>> {
    if hex.len() != 64 {
        return None;
    }
    let mut key = Zeroizing::new([0u8; 32]);
    for i in 0..32 {
        let hi = hex_nibble(hex[i * 2])?;
        let lo = hex_nibble(hex[i * 2 + 1])?;
        key[i] = (hi << 4) | lo;
    }
    Some(key)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub fn encode_master_key(key: &[u8; 32]) -> Zeroizing<Vec<u8>> {
    let mut out = Zeroizing::new(Vec::with_capacity(MASTER_KEY_ENCODED_LEN));
    out.extend_from_slice(MASTER_KEY_PREFIX.as_bytes());
    let mut hex = encode_hex_lower(key);
    out.extend_from_slice(hex.as_bytes());
    hex.zeroize();
    out
}

pub fn parse_master_key(raw: &[u8]) -> Result<Zeroizing<[u8; 32]>, VaultError> {
    if raw.len() != MASTER_KEY_ENCODED_LEN || !raw.starts_with(MASTER_KEY_PREFIX.as_bytes()) {
        return Err(VaultError::CorruptedMasterKey);
    }
    decode_hex_32(&raw[MASTER_KEY_PREFIX.len()..]).ok_or(VaultError::CorruptedMasterKey)
}

pub fn derive_key_id(key: &[u8; 32]) -> [u8; 16] {
    let mut input = Zeroizing::new(Vec::with_capacity(64));
    input.extend_from_slice(b"dbgate-vault-key-id-v1\0");
    input.extend_from_slice(key);
    let digest = sha256(&input);
    let mut id = [0u8; 16];
    id.copy_from_slice(&digest[..16]);
    id
}

pub fn generate_random_id_16() -> Result<[u8; 16], VaultError> {
    let mut id = [0u8; 16];
    rand_bytes(&mut id).map_err(|e| VaultError::CryptoFailure(e.to_string()))?;
    Ok(id)
}

pub fn encrypt_vault_bytes(
    key: &[u8; 32],
    vault_id: [u8; 16],
    generation: u64,
    payload: &VaultPayload,
) -> Result<Vec<u8>, VaultError> {
    if generation == 0 || generation >= MAX_GENERATIONS_PER_KEY {
        return Err(VaultError::GenerationLimitReached);
    }
    let plaintext = Zeroizing::new(
        serde_json::to_vec(payload)
            .map_err(|e| VaultError::CryptoFailure(format!("vault serialize failed: {e}")))?,
    );

    let mut nonce = [0u8; 12];
    rand_bytes(&mut nonce).map_err(|e| VaultError::CryptoFailure(e.to_string()))?;

    let key_id = derive_key_id(key);
    let mut aad = [0u8; VAULT_AAD_LEN];
    aad[0..8].copy_from_slice(&VAULT_MAGIC);
    aad[8..10].copy_from_slice(&VAULT_FORMAT_VERSION.to_be_bytes());
    aad[10] = VAULT_ALG_AES_256_GCM;
    aad[11] = 0;
    aad[12..28].copy_from_slice(&vault_id);
    aad[28..44].copy_from_slice(&key_id);
    aad[44..52].copy_from_slice(&generation.to_be_bytes());
    aad[52..64].copy_from_slice(&nonce);

    let mut tag = [0u8; VAULT_TAG_LEN];
    let ciphertext = encrypt_aead(
        Cipher::aes_256_gcm(),
        &key[..],
        Some(&nonce),
        &aad,
        &plaintext,
        &mut tag,
    )
    .map_err(|e| VaultError::CryptoFailure(e.to_string()))?;

    let mut out = Vec::with_capacity(VAULT_HEADER_LEN + ciphertext.len());
    out.extend_from_slice(&aad);
    out.extend_from_slice(&tag);
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

pub fn decrypt_vault_bytes(
    key: &[u8; 32],
    raw: &[u8],
) -> Result<DecryptedVault, VaultError> {
    if raw.len() < VAULT_HEADER_LEN || raw.len() as u64 > MAX_VAULT_FILE_BYTES {
        return Err(VaultError::CorruptedVaultFormat(
            "invalid vault file size".into(),
        ));
    }
    if raw[0..8] != VAULT_MAGIC {
        return Err(VaultError::CorruptedVaultFormat("invalid magic".into()));
    }
    let version = u16::from_be_bytes([raw[8], raw[9]]);
    if version != VAULT_FORMAT_VERSION {
        return Err(VaultError::CorruptedVaultFormat(format!(
            "unsupported format version {version}"
        )));
    }
    if raw[10] != VAULT_ALG_AES_256_GCM || raw[11] != 0 {
        return Err(VaultError::CorruptedVaultFormat(
            "unsupported algorithm or reserved flags".into(),
        ));
    }

    let mut vault_id = [0u8; 16];
    vault_id.copy_from_slice(&raw[12..28]);
    let file_key_id = &raw[28..44];
    let generation = u64::from_be_bytes(raw[44..52].try_into().unwrap());
    if generation == 0 {
        return Err(VaultError::CorruptedVaultFormat("invalid generation 0".into()));
    }
    let nonce = &raw[52..64];
    let aad = &raw[0..VAULT_AAD_LEN];
    let tag = &raw[VAULT_AAD_LEN..VAULT_HEADER_LEN];
    let ciphertext = &raw[VAULT_HEADER_LEN..];

    let expected_key_id = derive_key_id(key);
    if !memcmp::eq(file_key_id, &expected_key_id) {
        return Err(VaultError::KeyMismatch);
    }

    let plaintext = Zeroizing::new(
        decrypt_aead(
            Cipher::aes_256_gcm(),
            &key[..],
            Some(nonce),
            aad,
            ciphertext,
            tag,
        )
        .map_err(|_| VaultError::AuthTagMismatch)?,
    );

    let payload: VaultPayload = serde_json::from_slice(&plaintext).map_err(|_| {
        VaultError::CorruptedVaultFormat("decrypted vault payload is not valid JSON".into())
    })?;
    if payload.version != VAULT_PAYLOAD_VERSION {
        return Err(VaultError::CorruptedVaultFormat(format!(
            "unsupported payload version {}",
            payload.version
        )));
    }

    Ok(DecryptedVault {
        vault_id,
        generation,
        payload,
    })
}

#[derive(Clone)]
pub struct VaultManager {
    backend: Arc<dyn KeychainBackend>,
    legacy_service_override: Option<String>,
    keychain_lock: Arc<StdMutex<Option<KeychainError>>>,
    master_key_abort_epoch: Arc<AtomicU64>,
}

impl VaultManager {
    pub fn new_system() -> Self {
        Self {
            backend: Arc::new(SystemKeychainBackend),
            legacy_service_override: None,
            keychain_lock: Arc::new(StdMutex::new(None)),
            master_key_abort_epoch: Arc::new(AtomicU64::new(0)),
        }
    }

    #[cfg(test)]
    pub fn with_backend(
        backend: Arc<dyn KeychainBackend>,
        legacy_service: impl Into<String>,
    ) -> Self {
        Self {
            backend,
            legacy_service_override: Some(legacy_service.into()),
            keychain_lock: Arc::new(StdMutex::new(None)),
            master_key_abort_epoch: Arc::new(AtomicU64::new(0)),
        }
    }

    #[cfg(test)]
    pub fn new_system_with_service(legacy_service: impl Into<String>) -> Self {
        Self {
            backend: Arc::new(SystemKeychainBackend),
            legacy_service_override: Some(legacy_service.into()),
            keychain_lock: Arc::new(StdMutex::new(None)),
            master_key_abort_epoch: Arc::new(AtomicU64::new(0)),
        }
    }

    pub fn legacy_service_name(&self) -> String {
        if let Some(ref svc) = self.legacy_service_override {
            return svc.clone();
        }
        std::env::var("DBGATE_TAURI_KEYCHAIN_SERVICE")
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_KEYCHAIN_SERVICE.to_owned())
    }

    pub fn vault_service_name(&self) -> String {
        format!("{}.vault", self.legacy_service_name())
    }

    pub fn master_key_account(&self, config_dir: &Path) -> String {
        let has_service_override = self.legacy_service_override.is_some()
            || std::env::var("DBGATE_TAURI_KEYCHAIN_SERVICE")
                .ok()
                .is_some_and(|s| !s.trim().is_empty());
        let has_config_dir_override = std::env::var_os("DBGATE_TAURI_CONFIG_DIR")
            .is_some_and(|v| !v.is_empty());
        if !has_service_override && has_config_dir_override {
            let canonical = fs::canonicalize(config_dir).unwrap_or_else(|_| config_dir.to_path_buf());
            let digest = sha256(canonical.to_string_lossy().as_bytes());
            let suffix = encode_hex_lower(&digest[..8]);
            return format!("{MASTER_KEY_ACCOUNT_DEFAULT}-{suffix}");
        }
        MASTER_KEY_ACCOUNT_DEFAULT.to_owned()
    }

    fn load_master_key_unlocked(&self, config_dir: &Path) -> Result<Zeroizing<[u8; 32]>, VaultError> {
        let svc = self.vault_service_name();
        let account = self.master_key_account(config_dir);
        let raw = self
            .backend
            .get_secret(&svc, &account)
            .map_err(VaultError::Keychain)?;
        parse_master_key(&raw)
    }

    pub fn load_master_key(&self, config_dir: &Path) -> Result<Zeroizing<[u8; 32]>, VaultError> {
        let observed_epoch = self.master_key_abort_epoch.load(Ordering::SeqCst);
        let mut last_abort = self.keychain_lock.lock().unwrap_or_else(|e| e.into_inner());
        if self.master_key_abort_epoch.load(Ordering::SeqCst) != observed_epoch {
            let err = last_abort
                .clone()
                .unwrap_or(KeychainError::UserCanceled);
            return Err(VaultError::Keychain(err));
        }

        match self.load_master_key_unlocked(config_dir) {
            Ok(key) => {
                *last_abort = None;
                Ok(key)
            }
            Err(VaultError::Keychain(err @ (KeychainError::UserCanceled | KeychainError::AccessDenied))) => {
                *last_abort = Some(err.clone());
                self.master_key_abort_epoch.fetch_add(1, Ordering::SeqCst);
                Err(VaultError::Keychain(err))
            }
            Err(err) => Err(err),
        }
    }

    pub fn ensure_master_key_for_write(
        &self,
        config_dir: &Path,
        has_migrated_profiles: bool,
    ) -> Result<Zeroizing<[u8; 32]>, VaultError> {
        let vault_path = config_dir.join(VAULT_FILE_NAME);
        let vault_exists = fs::symlink_metadata(&vault_path).is_ok();
        let mut last_abort = self.keychain_lock.lock().unwrap_or_else(|e| e.into_inner());

        match self.load_master_key_unlocked(config_dir) {
            Ok(key) => {
                *last_abort = None;
                Ok(key)
            }
            Err(VaultError::Keychain(KeychainError::NoEntry)) => {
                if vault_exists {
                    return Err(VaultError::MissingMasterKeyForExistingVault);
                }
                if has_migrated_profiles {
                    return Err(VaultError::MissingVaultFileForMigratedProfiles);
                }
                let mut key = Zeroizing::new([0u8; 32]);
                rand_bytes(&mut key[..]).map_err(|e| VaultError::CryptoFailure(e.to_string()))?;
                let encoded = encode_master_key(&key);
                let svc = self.vault_service_name();
                let account = self.master_key_account(config_dir);

                match self.backend.create_secret_only(&svc, &account, &encoded) {
                    Ok(()) => {
                        let verified = self.load_master_key_unlocked(config_dir).map_err(|err| match err {
                            VaultError::Keychain(k) => VaultError::Keychain(k),
                            _ => VaultError::MasterKeyVerificationFailed,
                        })?;
                        if !memcmp::eq(&verified[..], &key[..]) {
                            return Err(VaultError::MasterKeyVerificationFailed);
                        }
                        *last_abort = None;
                        Ok(verified)
                    }
                    Err(KeychainError::DuplicateItem) => {
                        let existing = self.load_master_key_unlocked(config_dir)?;
                        *last_abort = None;
                        Ok(existing)
                    }
                    Err(err) => Err(VaultError::Keychain(err)),
                }
            }
            Err(err) => Err(err),
        }
    }

    pub fn read_vault_file(
        &self,
        config_dir: &Path,
        key: &[u8; 32],
    ) -> Result<Option<DecryptedVault>, VaultError> {
        let path = config_dir.join(VAULT_FILE_NAME);
        match fs::symlink_metadata(&path) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(VaultError::Io(err.to_string())),
            Ok(_) => {}
        }
        validate_regular_owned_file(&path, Some(MAX_VAULT_FILE_BYTES), true)?;
        let raw = fs::read(&path).map_err(|e| VaultError::Io(e.to_string()))?;
        decrypt_vault_bytes(key, &raw).map(Some)
    }

    pub fn read_legacy_secret(&self, profile_id: &str) -> Result<Option<SecretBundle>, VaultError> {
        let _guard = self.keychain_lock.lock().unwrap_or_else(|e| e.into_inner());
        let svc = self.legacy_service_name();
        match self.backend.get_secret(&svc, profile_id) {
            Ok(raw) => {
                let parsed = serde_json::from_slice::<SecretBundle>(&raw)
                    .map_err(|_| VaultError::LegacyCorrupted)?;
                Ok(Some(parsed))
            }
            Err(KeychainError::NoEntry) => Ok(None),
            Err(err) => Err(VaultError::Keychain(err)),
        }
    }

    pub fn delete_legacy_secret(&self, profile_id: &str) -> Result<(), VaultError> {
        let _guard = self.keychain_lock.lock().unwrap_or_else(|e| e.into_inner());
        let svc = self.legacy_service_name();
        self.backend
            .delete_secret(&svc, profile_id)
            .map_err(VaultError::Keychain)
    }

    #[cfg(test)]
    pub fn delete_master_key_for_test(&self, config_dir: &Path) -> Result<(), VaultError> {
        let svc = self.vault_service_name();
        let account = self.master_key_account(config_dir);
        self.backend
            .delete_secret(&svc, &account)
            .map_err(VaultError::Keychain)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    struct RaceCreateKeychain {
        winning_encoded: Vec<u8>,
        get_calls: AtomicUsize,
    }

    impl KeychainBackend for RaceCreateKeychain {
        fn get_secret(
            &self,
            _service: &str,
            _account: &str,
        ) -> Result<Zeroizing<Vec<u8>>, KeychainError> {
            let n = self.get_calls.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                Err(KeychainError::NoEntry)
            } else {
                Ok(Zeroizing::new(self.winning_encoded.clone()))
            }
        }

        fn create_secret_only(
            &self,
            _service: &str,
            _account: &str,
            _secret: &[u8],
        ) -> Result<(), KeychainError> {
            Err(KeychainError::DuplicateItem)
        }

        fn delete_secret(&self, _service: &str, _account: &str) -> Result<(), KeychainError> {
            Ok(())
        }
    }

    #[test]
    fn vault_constants_preserve_keychain_service_and_header_layout() {
        assert_eq!(DEFAULT_KEYCHAIN_SERVICE, "org.dbgate.tauri");
        assert_eq!(VAULT_AAD_LEN, 64);
        assert_eq!(VAULT_HEADER_LEN, 80);
        assert_eq!(MAX_GENERATIONS_PER_KEY, 1u64 << 32);
    }

    #[test]
    fn ensure_master_key_for_write_reads_existing_key_on_duplicate_item_race() {
        let winning_key = [0x42u8; 32];
        let encoded = encode_master_key(&winning_key);
        let backend = Arc::new(RaceCreateKeychain {
            winning_encoded: encoded.to_vec(),
            get_calls: AtomicUsize::new(0),
        });
        let manager = VaultManager::with_backend(backend.clone(), "test.vault.race");
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("dbgate-vault-race-{unique}"));
        fs::create_dir_all(&dir).unwrap();

        let key = manager.ensure_master_key_for_write(&dir, false).unwrap();
        assert_eq!(&key[..], &winning_key);
        assert_eq!(backend.get_calls.load(Ordering::SeqCst), 2);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn has_pending_commit_and_recover_discard_uncommitted_staged_files() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("dbgate-vault-recover-{unique}"));
        fs::create_dir_all(&dir).unwrap();

        let staged_secrets = dir.join(NEXT_SECRETS_FILE);
        let staged_profiles = dir.join(".connections.json.next");
        fs::write(&staged_secrets, b"partial-secrets").unwrap();
        fs::write(&staged_profiles, b"partial-profiles").unwrap();

        assert!(!has_pending_commit(&dir));
        let _lock = ProcessFileLock::acquire(&dir).unwrap();
        recover_pending_commit(&dir, "connections.json").unwrap();
        assert!(!staged_secrets.exists());
        assert!(!staged_profiles.exists());

        let _ = fs::remove_dir_all(&dir);
    }
}
