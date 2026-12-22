use crate::error::CommandError;
use crate::postgres::{self, PostgresConnectInput};
use crate::redis_db::{self, RedisConnectInput};
use crate::ssh::{SshAuthMode, SshTunnelConfig};
use crate::ssl::{SslCertConfig, SslCertSummary};
use crate::ConnectInput;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{SystemTime, UNIX_EPOCH};

pub const DEFAULT_KEYCHAIN_SERVICE: &str = "org.dbgate.tauri";
pub const DEFAULT_APP_IDENTIFIER: &str = "org.dbgate.postgres";
const PROFILES_FILE_VERSION: u32 = 1;
static NEXT_PROFILE_SEQ: AtomicU64 = AtomicU64::new(1);
static NEXT_FOLDER_SEQ: AtomicU64 = AtomicU64::new(1);
static NEXT_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

fn zeroize_string(secret: &mut String) {
    let mut bytes = std::mem::take(secret).into_bytes();
    bytes.fill(0);
    std::hint::black_box(&bytes);
}

fn zeroize_opt_string(secret: &mut Option<String>) {
    if let Some(mut s) = secret.take() {
        zeroize_string(&mut s);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SavedEngine {
    Postgres,
    Redis,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedSshTunnelProfile {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub auth_mode: SshAuthMode,
    #[serde(default)]
    pub private_key_path: Option<String>,
    #[serde(default)]
    pub strict_host_key_check: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedConnectionFolder {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub sort_order: i64,
    #[serde(default)]
    pub collapsed: bool,
    #[serde(default)]
    pub updated_at: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedWorkspaceLayout {
    pub folders: Vec<SavedConnectionFolder>,
    pub profiles: Vec<SavedConnectionProfile>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedConnectionProfile {
    pub id: String,
    pub name: String,
    pub engine: SavedEngine,
    pub host: String,
    pub port: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub database: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssl_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_tunnel: Option<SavedSshTunnelProfile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub db: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls_verify: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssl_certs: Option<SslCertSummary>,
    #[serde(default)]
    pub folder_id: Option<String>,
    #[serde(default)]
    pub sort_order: i64,
    #[serde(default)]
    pub save_secrets: bool,
    #[serde(default)]
    pub has_saved_password: bool,
    #[serde(default)]
    pub has_saved_ssh_password: bool,
    #[serde(default)]
    pub has_saved_ssh_passphrase: bool,
    #[serde(default)]
    pub has_saved_client_key_password: bool,
    pub updated_at: u64,
}

impl SavedConnectionProfile {
    fn has_any_saved_secret(&self) -> bool {
        self.has_saved_password
            || self.has_saved_ssh_password
            || self.has_saved_ssh_passphrase
            || self.has_saved_client_key_password
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveConnectionInput {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    pub connect_input: ConnectInput,
    #[serde(default)]
    pub folder_id: Option<String>,
    #[serde(default)]
    pub save_secrets: bool,
    #[serde(default)]
    pub keep_existing_secrets: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveFolderInput {
    #[serde(default)]
    pub id: Option<String>,
    pub name: String,
    #[serde(default)]
    pub collapsed: Option<bool>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfilePlacementInput {
    pub id: String,
    #[serde(default)]
    pub folder_id: Option<String>,
    pub sort_order: i64,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReorderConnectionsInput {
    #[serde(default)]
    pub folder_order: Option<Vec<String>>,
    #[serde(default)]
    pub profile_placements: Option<Vec<ProfilePlacementInput>>,
}

#[derive(Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectSecretsOverride {
    #[serde(default)]
    pub password: Option<String>,
    #[serde(default)]
    pub ssh_password: Option<String>,
    #[serde(default)]
    pub ssh_passphrase: Option<String>,
    #[serde(default)]
    pub client_key_password: Option<String>,
}

impl Drop for ConnectSecretsOverride {
    fn drop(&mut self) {
        zeroize_opt_string(&mut self.password);
        zeroize_opt_string(&mut self.ssh_password);
        zeroize_opt_string(&mut self.ssh_passphrase);
        zeroize_opt_string(&mut self.client_key_password);
    }
}

impl fmt::Debug for ConnectSecretsOverride {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConnectSecretsOverride")
            .field("password", &self.password.as_ref().map(|_| "[REDACTED]"))
            .field(
                "ssh_password",
                &self.ssh_password.as_ref().map(|_| "[REDACTED]"),
            )
            .field(
                "ssh_passphrase",
                &self.ssh_passphrase.as_ref().map(|_| "[REDACTED]"),
            )
            .field(
                "client_key_password",
                &self.client_key_password.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

/// Stored ONLY inside the OS Keychain (1 single JSON entry per profile), NEVER in `connections.json`
/// and NEVER returned over IPC.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretBundle {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_password: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_passphrase: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_key_password: Option<String>,
}

impl SecretBundle {
    fn is_empty(&self) -> bool {
        self.password.is_none()
            && self.ssh_password.is_none()
            && self.ssh_passphrase.is_none()
            && self.client_key_password.is_none()
    }
}

impl Drop for SecretBundle {
    fn drop(&mut self) {
        zeroize_opt_string(&mut self.password);
        zeroize_opt_string(&mut self.ssh_password);
        zeroize_opt_string(&mut self.ssh_passphrase);
        zeroize_opt_string(&mut self.client_key_password);
    }
}

impl fmt::Debug for SecretBundle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SecretBundle")
            .field("password", &self.password.as_ref().map(|_| "[REDACTED]"))
            .field(
                "ssh_password",
                &self.ssh_password.as_ref().map(|_| "[REDACTED]"),
            )
            .field(
                "ssh_passphrase",
                &self.ssh_passphrase.as_ref().map(|_| "[REDACTED]"),
            )
            .field(
                "client_key_password",
                &self.client_key_password.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProfilesFile {
    version: u32,
    #[serde(default)]
    folders: Vec<SavedConnectionFolder>,
    #[serde(default)]
    profiles: Vec<SavedConnectionProfile>,
}

pub trait SecretStore: Send + Sync {
    fn get(&self, profile_id: &str) -> Result<Option<SecretBundle>, CommandError>;
    fn set(&self, profile_id: &str, bundle: &SecretBundle) -> Result<(), CommandError>;
    fn delete(&self, profile_id: &str) -> Result<(), CommandError>;
}

pub struct KeyringSecretStore {
    service_override: Option<String>,
}

impl Default for KeyringSecretStore {
    fn default() -> Self {
        Self::new()
    }
}

impl KeyringSecretStore {
    pub fn new() -> Self {
        Self {
            service_override: None,
        }
    }

    pub fn with_service(service: impl Into<String>) -> Self {
        Self {
            service_override: Some(service.into()),
        }
    }

    fn service_name(&self) -> String {
        if let Some(ref svc) = self.service_override {
            return svc.clone();
        }
        std::env::var("DBGATE_TAURI_KEYCHAIN_SERVICE")
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_KEYCHAIN_SERVICE.to_owned())
    }
}

impl SecretStore for KeyringSecretStore {
    fn get(&self, profile_id: &str) -> Result<Option<SecretBundle>, CommandError> {
        let service = self.service_name();
        let entry = keyring::Entry::new(&service, profile_id).map_err(|_| {
            CommandError::auth(
                None,
                "macOS 키체인 항목에 접근할 수 없습니다. 키체인 상태를 확인하세요.",
                true,
            )
        })?;
        match entry.get_password() {
            Ok(mut raw_json) => {
                let parsed = serde_json::from_str::<SecretBundle>(&raw_json).map_err(|_| {
                    CommandError::auth(
                        None,
                        "macOS 키체인에 저장된 자격 증명 형식이 손상되었습니다. 연결 편집에서 비밀번호를 다시 저장해 주세요.",
                        true,
                    )
                });
                zeroize_string(&mut raw_json);
                parsed.map(Some)
            }
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(_) => Err(CommandError::auth(
                None,
                "macOS 키체인에서 저장된 자격 증명을 읽지 못했습니다. 키체인 잠금 해제 상태와 앱 접근 권한을 확인하세요.",
                true,
            )),
        }
    }

    fn set(&self, profile_id: &str, bundle: &SecretBundle) -> Result<(), CommandError> {
        let service = self.service_name();
        let entry = keyring::Entry::new(&service, profile_id).map_err(|_| {
            CommandError::validation(
                "macOS 키체인 항목을 초기화하지 못했습니다. 키체인 상태를 확인하세요.",
                false,
            )
        })?;
        let mut payload = serde_json::to_string(bundle).map_err(|_| {
            CommandError::validation("자격 증명 번들을 직렬화하지 못했습니다.", false)
        })?;
        let res = entry.set_password(&payload).map_err(|_| {
            CommandError::validation(
                "macOS 키체인에 비밀번호를 저장하지 못했습니다. 키체인 잠금 해제 상태와 접근 권한을 확인하세요.",
                false,
            )
        });
        zeroize_string(&mut payload);
        res
    }

    fn delete(&self, profile_id: &str) -> Result<(), CommandError> {
        let service = self.service_name();
        let entry = keyring::Entry::new(&service, profile_id).map_err(|_| {
            CommandError::validation("macOS 키체인 항목에 접근하지 못했습니다.", false)
        })?;
        match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(_) => Err(CommandError::validation(
                "macOS 키체인에서 저장된 비밀번호를 삭제하지 못했습니다. 키체인 상태를 확인하세요.",
                false,
            )),
        }
    }
}

#[derive(Clone)]
pub struct ProfileStore {
    lock: Arc<StdMutex<()>>,
    secrets: Arc<dyn SecretStore>,
}

impl Default for ProfileStore {
    fn default() -> Self {
        Self::new_system()
    }
}

impl ProfileStore {
    pub fn new_system() -> Self {
        Self {
            lock: Arc::new(StdMutex::new(())),
            secrets: Arc::new(KeyringSecretStore::new()),
        }
    }

    pub fn with_secret_store(secrets: Arc<dyn SecretStore>) -> Self {
        Self {
            lock: Arc::new(StdMutex::new(())),
            secrets,
        }
    }

    pub fn list(&self, file_path: &Path) -> Result<Vec<SavedConnectionProfile>, CommandError> {
        let layout = self.list_workspace_layout(file_path)?;
        Ok(layout.profiles)
    }

    pub fn list_workspace_layout(
        &self,
        file_path: &Path,
    ) -> Result<SavedWorkspaceLayout, CommandError> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut data = read_profiles_file(file_path)?;
        sort_folders(&mut data.folders);
        sort_profiles(&mut data.profiles);
        Ok(SavedWorkspaceLayout {
            folders: data.folders,
            profiles: data.profiles,
        })
    }

    pub fn save_folder(
        &self,
        file_path: &Path,
        input: &SaveFolderInput,
    ) -> Result<SavedConnectionFolder, CommandError> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let name = input.name.trim();
        if name.is_empty() {
            return Err(CommandError::validation("폴더 이름을 입력하세요.", false));
        }

        let mut data = read_profiles_file(file_path)?;
        let updated_at = now_epoch_millis();

        let saved = match input
            .id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
        {
            Some(requested_id) => {
                validate_profile_id(requested_id)?;
                let idx = data
                    .folders
                    .iter()
                    .position(|f| f.id == requested_id)
                    .ok_or_else(|| {
                        CommandError::validation("수정할 폴더를 찾을 수 없습니다.", false)
                    })?;
                data.folders[idx].name = name.to_owned();
                if let Some(collapsed) = input.collapsed {
                    data.folders[idx].collapsed = collapsed;
                }
                data.folders[idx].updated_at = updated_at;
                data.folders[idx].clone()
            }
            None => {
                let next_order = data
                    .folders
                    .iter()
                    .map(|f| f.sort_order)
                    .max()
                    .map_or(0, |m| m.saturating_add(1));
                let folder = SavedConnectionFolder {
                    id: generate_folder_id(),
                    name: name.to_owned(),
                    sort_order: next_order,
                    collapsed: input.collapsed.unwrap_or(false),
                    updated_at,
                };
                data.folders.push(folder.clone());
                folder
            }
        };

        sort_folders(&mut data.folders);
        sort_profiles(&mut data.profiles);
        write_profiles_file_atomic(file_path, &data.folders, &data.profiles)?;
        Ok(saved)
    }

    pub fn delete_folder(
        &self,
        file_path: &Path,
        folder_id: &str,
    ) -> Result<SavedWorkspaceLayout, CommandError> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let trimmed = folder_id.trim();
        if trimmed.is_empty() {
            return Err(CommandError::validation(
                "삭제할 폴더 ID가 올바르지 않습니다.",
                false,
            ));
        }

        let mut data = read_profiles_file(file_path)?;
        let had_folder = data.folders.iter().any(|f| f.id == trimmed);
        data.folders.retain(|f| f.id != trimmed);

        if had_folder {
            sort_folders(&mut data.folders);
            for (idx, folder) in data.folders.iter_mut().enumerate() {
                folder.sort_order = idx as i64;
            }
        }

        // Safely move all profiles in the deleted folder back to root (folderId = None)
        // appended after existing root profiles, NEVER deleting any profile or Keychain secret.
        sort_profiles(&mut data.profiles);
        let mut root_next_order = data
            .profiles
            .iter()
            .filter(|p| p.folder_id.is_none())
            .map(|p| p.sort_order)
            .max()
            .map_or(0, |m| m.saturating_add(1));

        let mut moved_any = false;
        for profile in &mut data.profiles {
            if profile.folder_id.as_deref() == Some(trimmed) {
                profile.folder_id = None;
                profile.sort_order = root_next_order;
                root_next_order = root_next_order.saturating_add(1);
                moved_any = true;
            }
        }

        normalize_group_sort_orders(&mut data.profiles, None);
        sort_folders(&mut data.folders);
        sort_profiles(&mut data.profiles);
        if had_folder || moved_any {
            write_profiles_file_atomic(file_path, &data.folders, &data.profiles)?;
        }

        Ok(SavedWorkspaceLayout {
            folders: data.folders,
            profiles: data.profiles,
        })
    }

    pub fn reorder_connections(
        &self,
        file_path: &Path,
        input: &ReorderConnectionsInput,
    ) -> Result<SavedWorkspaceLayout, CommandError> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut data = read_profiles_file(file_path)?;
        sort_folders(&mut data.folders);
        sort_profiles(&mut data.profiles);

        let valid_folder_ids: std::collections::HashSet<String> =
            data.folders.iter().map(|f| f.id.clone()).collect();

        if let Some(ref folder_order) = input.folder_order {
            let mut rank_map: std::collections::HashMap<String, usize> =
                std::collections::HashMap::new();
            for raw_id in folder_order {
                let fid = raw_id.trim();
                if !valid_folder_ids.contains(fid) {
                    return Err(CommandError::validation(
                        "존재하지 않는 폴더가 순서 변경 요청에 포함되어 있습니다.",
                        false,
                    ));
                }
                let next_rank = rank_map.len();
                rank_map.entry(fid.to_owned()).or_insert(next_rank);
            }

            let mut indexed: Vec<(usize, SavedConnectionFolder)> =
                data.folders.into_iter().enumerate().collect();
            indexed.sort_by_key(|(orig_idx, folder)| {
                match rank_map.get(&folder.id) {
                    Some(&rank) => (0u8, rank, *orig_idx),
                    None => (1u8, 0usize, *orig_idx),
                }
            });
            data.folders = indexed
                .into_iter()
                .enumerate()
                .map(|(new_idx, (_, mut folder))| {
                    folder.sort_order = new_idx as i64;
                    folder
                })
                .collect();
        }

        if let Some(ref placements) = input.profile_placements {
            let mut placement_meta: std::collections::HashMap<String, (Option<String>, i64, usize)> =
                std::collections::HashMap::new();
            for (p_idx, placement) in placements.iter().enumerate() {
                let pid = placement.id.trim();
                if !data.profiles.iter().any(|p| p.id == pid) {
                    return Err(CommandError::validation(
                        "재정렬할 저장 연결 프로필을 찾을 수 없습니다.",
                        false,
                    ));
                }
                let target_folder = placement
                    .folder_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|f| !f.is_empty())
                    .map(str::to_owned);
                if let Some(ref fid) = target_folder {
                    if !valid_folder_ids.contains(fid) {
                        return Err(CommandError::validation(
                            "이동할 대상 폴더를 찾을 수 없습니다.",
                            false,
                        ));
                    }
                }
                placement_meta.insert(pid.to_owned(), (target_folder, placement.sort_order, p_idx));
            }

            for profile in &mut data.profiles {
                if let Some((target_folder, requested_order, _)) = placement_meta.get(&profile.id) {
                    profile.folder_id = target_folder.clone();
                    profile.sort_order = *requested_order;
                }
            }

            // Collect all distinct groups (root + every existing folder) and normalize 0..N per group.
            let mut groups: Vec<Option<String>> = Vec::with_capacity(data.folders.len() + 1);
            groups.push(None);
            for f in &data.folders {
                groups.push(Some(f.id.clone()));
            }
            for group_id in groups {
                normalize_group_sort_orders_with_hints(
                    &mut data.profiles,
                    group_id.as_deref(),
                    &placement_meta,
                );
            }
        }

        sort_folders(&mut data.folders);
        sort_profiles(&mut data.profiles);
        write_profiles_file_atomic(file_path, &data.folders, &data.profiles)?;

        Ok(SavedWorkspaceLayout {
            folders: data.folders,
            profiles: data.profiles,
        })
    }

    pub fn save(
        &self,
        file_path: &Path,
        input: &SaveConnectionInput,
    ) -> Result<SavedConnectionProfile, CommandError> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut data = read_profiles_file(file_path)?;

        let existing_idx = match input
            .id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
        {
            Some(requested_id) => {
                validate_profile_id(requested_id)?;
                data.profiles.iter().position(|p| p.id == requested_id)
            }
            None => None,
        };

        let target_folder_id = input
            .folder_id
            .as_deref()
            .map(str::trim)
            .filter(|f| !f.is_empty())
            .map(str::to_owned);
        if let Some(ref fid) = target_folder_id {
            if !data.folders.iter().any(|f| &f.id == fid) {
                return Err(CommandError::validation(
                    "선택한 폴더를 찾을 수 없습니다.",
                    false,
                ));
            }
        }

        let profile_id = match existing_idx {
            Some(idx) => data.profiles[idx].id.clone(),
            None => match input
                .id
                .as_deref()
                .map(str::trim)
                .filter(|id| !id.is_empty())
            {
                Some(requested_id) => requested_id.to_owned(),
                None => generate_profile_id(),
            },
        };

        let is_new = existing_idx.is_none();
        let extracted = extract_profile_and_secrets(&input.connect_input)?;
        let name = resolve_profile_name(input.name.as_deref(), &extracted.draft);
        let updated_at = now_epoch_millis();

        let sort_order = match existing_idx {
            Some(idx) if data.profiles[idx].folder_id == target_folder_id => {
                data.profiles[idx].sort_order
            }
            _ => data
                .profiles
                .iter()
                .filter(|p| p.id != profile_id && p.folder_id == target_folder_id)
                .map(|p| p.sort_order)
                .max()
                .map_or(0, |m| m.saturating_add(1)),
        };

        let same_engine = existing_idx
            .is_some_and(|idx| data.profiles[idx].engine == extracted.draft.engine);

        let final_bundle = if input.save_secrets {
            let existing_bundle = if input.keep_existing_secrets && same_engine {
                self.secrets.get(&profile_id)?.unwrap_or_default()
            } else {
                SecretBundle::default()
            };
            merge_secret_bundles(
                extracted.incoming_secrets,
                existing_bundle,
                extracted.secret_applicability,
            )
        } else {
            SecretBundle::default()
        };

        let mut wrote_keychain_for_new = false;
        if input.save_secrets && !final_bundle.is_empty() {
            self.secrets.set(&profile_id, &final_bundle)?;
            if is_new {
                wrote_keychain_for_new = true;
            }
        } else {
            // Remove any prior Keychain entry when save_secrets=false or no secrets apply.
            self.secrets.delete(&profile_id)?;
        }

        let saved = SavedConnectionProfile {
            id: profile_id.clone(),
            name,
            engine: extracted.draft.engine,
            host: extracted.draft.host,
            port: extracted.draft.port,
            database: extracted.draft.database,
            user: extracted.draft.user,
            ssl_mode: extracted.draft.ssl_mode,
            ssh_tunnel: extracted.draft.ssh_tunnel,
            db: extracted.draft.db,
            username: extracted.draft.username,
            tls: extracted.draft.tls,
            tls_verify: extracted.draft.tls_verify,
            ssl_certs: extracted.draft.ssl_certs,
            folder_id: target_folder_id,
            sort_order,
            save_secrets: input.save_secrets,
            has_saved_password: input.save_secrets && final_bundle.password.is_some(),
            has_saved_ssh_password: input.save_secrets && final_bundle.ssh_password.is_some(),
            has_saved_ssh_passphrase: input.save_secrets && final_bundle.ssh_passphrase.is_some(),
            has_saved_client_key_password: input.save_secrets
                && final_bundle.client_key_password.is_some(),
            updated_at,
        };

        if let Some(idx) = existing_idx {
            data.profiles[idx] = saved.clone();
        } else {
            data.profiles.push(saved.clone());
        }
        sort_folders(&mut data.folders);
        sort_profiles(&mut data.profiles);

        if let Err(err) = write_profiles_file_atomic(file_path, &data.folders, &data.profiles) {
            if wrote_keychain_for_new {
                let _ = self.secrets.delete(&profile_id);
            }
            return Err(err);
        }

        Ok(saved)
    }

    pub fn delete(&self, file_path: &Path, profile_id: &str) -> Result<(), CommandError> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let trimmed = profile_id.trim();
        if trimmed.is_empty() {
            return Err(CommandError::validation(
                "삭제할 연결 프로필 ID가 올바르지 않습니다.",
                false,
            ));
        }

        let mut data = read_profiles_file(file_path)?;
        let before_len = data.profiles.len();
        data.profiles.retain(|p| p.id != trimmed);
        if data.profiles.len() != before_len {
            sort_folders(&mut data.folders);
            sort_profiles(&mut data.profiles);
            write_profiles_file_atomic(file_path, &data.folders, &data.profiles)?;
        }
        self.secrets.delete(trimmed)?;
        Ok(())
    }

    #[cfg(test)]
    pub fn prepare_connect(
        &self,
        file_path: &Path,
        profile_id: &str,
        secrets_override: Option<ConnectSecretsOverride>,
    ) -> Result<ConnectInput, CommandError> {
        self.prepare_connect_with_database(file_path, profile_id, secrets_override, None)
    }

    pub fn prepare_connect_with_database(
        &self,
        file_path: &Path,
        profile_id: &str,
        secrets_override: Option<ConnectSecretsOverride>,
        database_override: Option<&str>,
    ) -> Result<ConnectInput, CommandError> {
        let trimmed = profile_id.trim();
        if trimmed.is_empty() {
            return Err(CommandError::validation(
                "연결할 저장 프로필 ID가 올바르지 않습니다.",
                true,
            ));
        }

        // Release the profile-file lock BEFORE blocking macOS Keychain IPC so concurrent
        // folder/layout operations never stall while Keychain unlocks or prompts.
        let mut profile = {
            let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
            let data = read_profiles_file(file_path)?;
            data.profiles
                .into_iter()
                .find(|p| p.id == trimmed)
                .ok_or_else(|| {
                    CommandError::validation("저장된 연결 프로필을 찾을 수 없습니다.", true)
                })?
        };

        if let Some(db_override) = database_override.map(str::trim).filter(|s| !s.is_empty()) {
            match profile.engine {
                SavedEngine::Postgres => {
                    profile.database = Some(db_override.to_owned());
                }
                SavedEngine::Redis => {
                    if let Ok(db_num) = db_override.parse::<i64>() {
                        if db_num >= 0 {
                            profile.db = Some(db_num);
                        }
                    }
                }
            }
        }

        let stored_bundle = if profile.save_secrets && profile.has_any_saved_secret() {
            self.secrets.get(&profile.id)?.unwrap_or_default()
        } else {
            SecretBundle::default()
        };

        let resolved = resolve_connect_secrets(secrets_override, stored_bundle);
        Ok(build_connect_input_from_profile(&profile, &resolved))
    }

    pub fn merge_test_secrets(
        &self,
        file_path: &Path,
        input: ConnectInput,
        profile_id: Option<&str>,
    ) -> Result<ConnectInput, CommandError> {
        let Some(trimmed_id) = profile_id.map(str::trim).filter(|id| !id.is_empty()) else {
            return Ok(input);
        };

        let profile = {
            let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
            let data = read_profiles_file(file_path)?;
            match data.profiles.into_iter().find(|p| p.id == trimmed_id) {
                Some(p) => p,
                None => return Ok(input),
            }
        };

        let input_engine = match &input {
            ConnectInput::Postgres(_) => SavedEngine::Postgres,
            ConnectInput::Redis(_) => SavedEngine::Redis,
        };
        if profile.engine != input_engine
            || !profile.save_secrets
            || !profile.has_any_saved_secret()
        {
            return Ok(input);
        }

        let stored = self.secrets.get(&profile.id)?.unwrap_or_default();
        Ok(merge_secrets_into_connect_input(input, &stored))
    }
}

fn fill_opt_secret(slot: &mut Option<String>, fallback: Option<&str>) {
    let is_empty = slot.as_deref().is_none_or(str::is_empty);
    if is_empty {
        if let Some(fb) = fallback.filter(|s| !s.is_empty()) {
            *slot = Some(fb.to_owned());
        }
    }
}

fn fill_uri_password_if_missing(uri: &mut String, fallback: Option<&str>) {
    let Some(pw) = fallback.filter(|s| !s.is_empty()) else {
        return;
    };
    let Ok(mut parsed) = url::Url::parse(uri.trim()) else {
        return;
    };
    if parsed.password().is_none_or(str::is_empty) && parsed.set_password(Some(pw)).is_ok() {
        *uri = parsed.to_string();
    }
}

fn fill_ssl_cert_password(ssl_certs: &mut Option<SslCertConfig>, fallback: Option<&str>) {
    let Some(certs) = ssl_certs.as_mut() else {
        return;
    };
    let has_key_path = certs
        .client_key_path
        .as_deref()
        .is_some_and(|p| !p.trim().is_empty());
    if has_key_path {
        fill_opt_secret(&mut certs.client_key_password, fallback);
    }
}

fn fill_ssh_secrets(
    ssh_tunnel: &mut Option<SshTunnelConfig>,
    ssh_password: Option<&str>,
    ssh_passphrase: Option<&str>,
) {
    let Some(tunnel) = ssh_tunnel.as_mut() else {
        return;
    };
    match tunnel.auth_mode {
        SshAuthMode::Password => fill_opt_secret(&mut tunnel.password, ssh_password),
        SshAuthMode::KeyFile => fill_opt_secret(&mut tunnel.passphrase, ssh_passphrase),
    }
}

fn merge_secrets_into_connect_input(
    mut input: ConnectInput,
    stored: &SecretBundle,
) -> ConnectInput {
    let (ssh_tunnel, ssl_certs) = match &mut input {
        ConnectInput::Postgres(PostgresConnectInput::Params {
            password,
            ssh_tunnel,
            ssl_certs,
            ..
        })
        | ConnectInput::Redis(RedisConnectInput::Params {
            password,
            ssh_tunnel,
            ssl_certs,
            ..
        }) => {
            fill_opt_secret(password, stored.password.as_deref());
            (ssh_tunnel, ssl_certs)
        }
        ConnectInput::Postgres(PostgresConnectInput::Uri {
            uri,
            ssh_tunnel,
            ssl_certs,
        })
        | ConnectInput::Redis(RedisConnectInput::Uri {
            uri,
            ssh_tunnel,
            ssl_certs,
            ..
        }) => {
            fill_uri_password_if_missing(uri, stored.password.as_deref());
            (ssh_tunnel, ssl_certs)
        }
    };
    fill_ssh_secrets(
        ssh_tunnel,
        stored.ssh_password.as_deref(),
        stored.ssh_passphrase.as_deref(),
    );
    fill_ssl_cert_password(ssl_certs, stored.client_key_password.as_deref());
    input
}

#[derive(Clone, Copy)]
struct SecretApplicability {
    ssh_password: bool,
    ssh_passphrase: bool,
    client_key_password: bool,
}

struct ProfileDraft {
    engine: SavedEngine,
    host: String,
    port: u16,
    database: Option<String>,
    user: Option<String>,
    ssl_mode: Option<String>,
    ssh_tunnel: Option<SavedSshTunnelProfile>,
    db: Option<i64>,
    username: Option<String>,
    tls: Option<bool>,
    tls_verify: Option<bool>,
    ssl_certs: Option<SslCertSummary>,
}

struct ExtractedProfileData {
    draft: ProfileDraft,
    incoming_secrets: SecretBundle,
    secret_applicability: SecretApplicability,
}

fn non_empty_opt(raw: Option<String>) -> Option<String> {
    raw.filter(|s| !s.is_empty())
}

fn extract_ssh_profile_and_secrets(
    cfg: &SshTunnelConfig,
) -> Result<(SavedSshTunnelProfile, Option<String>, Option<String>), CommandError> {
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

    let (private_key_path, ssh_password, ssh_passphrase) = match cfg.auth_mode {
        SshAuthMode::Password => (None, non_empty_opt(cfg.password.clone()), None),
        SshAuthMode::KeyFile => {
            let key_path = cfg
                .private_key_path
                .as_deref()
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .map(str::to_owned);
            if key_path.is_none() {
                return Err(CommandError::validation(
                    "개인 키 인증을 사용하려면 SSH 개인 키 경로를 입력해야 합니다.",
                    true,
                ));
            }
            (key_path, None, non_empty_opt(cfg.passphrase.clone()))
        }
    };

    Ok((
        SavedSshTunnelProfile {
            host: host.to_owned(),
            port,
            user: user.to_owned(),
            auth_mode: cfg.auth_mode,
            private_key_path,
            strict_host_key_check: cfg.strict_host_key_check.unwrap_or(false),
        },
        ssh_password,
        ssh_passphrase,
    ))
}

fn extract_profile_and_secrets(
    connect_input: &ConnectInput,
) -> Result<ExtractedProfileData, CommandError> {
    let (mut draft, ssh_config, password, client_key_password) = match connect_input {
        ConnectInput::Postgres(pg_input) => {
            let parts = postgres::extract_profile_parts(pg_input)?;
            let draft = ProfileDraft {
                engine: SavedEngine::Postgres,
                host: parts.host,
                port: parts.port,
                database: parts.database,
                user: Some(parts.user),
                ssl_mode: Some(parts.ssl_mode),
                ssh_tunnel: None,
                db: None,
                username: None,
                tls: None,
                tls_verify: None,
                ssl_certs: parts.ssl_certs,
            };
            (
                draft,
                parts.ssh_tunnel,
                parts.password,
                parts.client_key_password,
            )
        }
        ConnectInput::Redis(redis_input) => {
            let parts = redis_db::extract_profile_parts(redis_input)?;
            let draft = ProfileDraft {
                engine: SavedEngine::Redis,
                host: parts.host,
                port: parts.port,
                database: None,
                user: None,
                ssl_mode: None,
                ssh_tunnel: None,
                db: Some(parts.db),
                username: parts.username,
                tls: Some(parts.tls),
                tls_verify: Some(parts.tls_verify),
                ssl_certs: if parts.tls { parts.ssl_certs } else { None },
            };
            (
                draft,
                redis_input.ssh_tunnel().cloned(),
                parts.password,
                parts.client_key_password,
            )
        }
    };
    let (ssh_password, ssh_passphrase) = if let Some(cfg) = ssh_config {
        let (saved, pw, pass) = extract_ssh_profile_and_secrets(&cfg)?;
        draft.ssh_tunnel = Some(saved);
        (pw, pass)
    } else {
        (None, None)
    };
    let ssh_mode = draft.ssh_tunnel.as_ref().map(|t| t.auth_mode);
    let has_client_key = draft
        .ssl_certs
        .as_ref()
        .and_then(|c| c.client_key_path.as_ref())
        .is_some();
    Ok(ExtractedProfileData {
        draft,
        incoming_secrets: SecretBundle {
            password: non_empty_opt(password),
            ssh_password,
            ssh_passphrase,
            client_key_password: if has_client_key {
                non_empty_opt(client_key_password)
            } else {
                None
            },
        },
        secret_applicability: SecretApplicability {
            ssh_password: ssh_mode == Some(SshAuthMode::Password),
            ssh_passphrase: ssh_mode == Some(SshAuthMode::KeyFile),
            client_key_password: has_client_key,
        },
    })
}

fn merge_secret_bundles(
    incoming: SecretBundle,
    existing: SecretBundle,
    applicability: SecretApplicability,
) -> SecretBundle {
    SecretBundle {
        password: incoming.password.clone().or_else(|| existing.password.clone()),
        ssh_password: if applicability.ssh_password {
            incoming
                .ssh_password
                .clone()
                .or_else(|| existing.ssh_password.clone())
        } else {
            None
        },
        ssh_passphrase: if applicability.ssh_passphrase {
            incoming
                .ssh_passphrase
                .clone()
                .or_else(|| existing.ssh_passphrase.clone())
        } else {
            None
        },
        client_key_password: if applicability.client_key_password {
            incoming
                .client_key_password
                .clone()
                .or_else(|| existing.client_key_password.clone())
        } else {
            None
        },
    }
}

fn resolve_connect_secrets(
    override_secrets: Option<ConnectSecretsOverride>,
    stored: SecretBundle,
) -> SecretBundle {
    let ov = override_secrets.unwrap_or_default();
    SecretBundle {
        password: non_empty_opt(ov.password.clone()).or_else(|| stored.password.clone()),
        ssh_password: non_empty_opt(ov.ssh_password.clone())
            .or_else(|| stored.ssh_password.clone()),
        ssh_passphrase: non_empty_opt(ov.ssh_passphrase.clone())
            .or_else(|| stored.ssh_passphrase.clone()),
        client_key_password: non_empty_opt(ov.client_key_password.clone())
            .or_else(|| stored.client_key_password.clone()),
    }
}

fn build_connect_input_from_profile(
    profile: &SavedConnectionProfile,
    secrets: &SecretBundle,
) -> ConnectInput {
    let ssh_tunnel = profile.ssh_tunnel.as_ref().map(|t| SshTunnelConfig {
        host: t.host.clone(),
        port: Some(t.port),
        user: t.user.clone(),
        auth_mode: t.auth_mode,
        password: if t.auth_mode == SshAuthMode::Password {
            secrets.ssh_password.clone()
        } else {
            None
        },
        private_key_path: if t.auth_mode == SshAuthMode::KeyFile {
            t.private_key_path.clone()
        } else {
            None
        },
        passphrase: if t.auth_mode == SshAuthMode::KeyFile {
            secrets.ssh_passphrase.clone()
        } else {
            None
        },
        strict_host_key_check: Some(t.strict_host_key_check),
    });

    match profile.engine {
        SavedEngine::Postgres => {
            let ssl_disabled = profile
                .ssl_mode
                .as_deref()
                .is_some_and(|m| m.eq_ignore_ascii_case("disable"));
            let ssl_certs = if ssl_disabled {
                None
            } else {
                profile.ssl_certs.as_ref().map(|certs| SslCertConfig {
                    ca_cert_path: certs.ca_cert_path.clone(),
                    client_cert_path: certs.client_cert_path.clone(),
                    client_key_path: certs.client_key_path.clone(),
                    client_key_password: if certs.client_key_path.is_some() {
                        secrets.client_key_password.clone()
                    } else {
                        None
                    },
                })
            };

            ConnectInput::Postgres(PostgresConnectInput::Params {
                host: profile.host.clone(),
                port: Some(profile.port),
                database: profile.database.clone(),
                user: profile.user.clone().unwrap_or_default(),
                password: secrets.password.clone(),
                ssl_mode: profile.ssl_mode.clone(),
                ssh_tunnel,
                ssl_certs,
            })
        }
        SavedEngine::Redis => {
            let tls_enabled = profile.tls.unwrap_or(false);
            let ssl_certs = if tls_enabled {
                profile.ssl_certs.as_ref().map(|certs| SslCertConfig {
                    ca_cert_path: certs.ca_cert_path.clone(),
                    client_cert_path: certs.client_cert_path.clone(),
                    client_key_path: certs.client_key_path.clone(),
                    client_key_password: if certs.client_key_path.is_some() {
                        secrets.client_key_password.clone()
                    } else {
                        None
                    },
                })
            } else {
                None
            };

            ConnectInput::Redis(RedisConnectInput::Params {
                ssh_tunnel,
                host: profile.host.clone(),
                port: Some(profile.port),
                db: profile.db,
                username: profile.username.clone(),
                password: secrets.password.clone(),
                tls: Some(tls_enabled),
                tls_verify: profile.tls_verify,
                ssl_certs,
            })
        }
    }
}

fn resolve_profile_name(requested: Option<&str>, draft: &ProfileDraft) -> String {
    if let Some(trimmed) = requested.map(str::trim).filter(|n| !n.is_empty()) {
        return trimmed.to_owned();
    }
    match draft.engine {
        SavedEngine::Postgres => match draft.database.as_deref() {
            Some(db) if !db.is_empty() => format!("{}:{}/{db}", draft.host, draft.port),
            _ => match draft.user.as_deref() {
                Some(user) if !user.is_empty() => format!("{user}@{}:{}", draft.host, draft.port),
                _ => format!("{}:{}", draft.host, draft.port),
            },
        },
        SavedEngine::Redis => format!("{}:{}/db{}", draft.host, draft.port, draft.db.unwrap_or(0)),
    }
}

fn validate_profile_id(id: &str) -> Result<(), CommandError> {
    if id.is_empty()
        || id.len() > 64
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(CommandError::validation(
            "저장 연결 프로필 ID 형식이 올바르지 않습니다.",
            false,
        ));
    }
    Ok(())
}

fn now_epoch_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn generate_profile_id() -> String {
    let ts = now_epoch_millis();
    let seq = NEXT_PROFILE_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    format!("prof-{ts:013x}-{pid:x}-{seq:04x}")
}

fn generate_folder_id() -> String {
    let ts = now_epoch_millis();
    let seq = NEXT_FOLDER_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    format!("fld-{ts:013x}-{pid:x}-{seq:04x}")
}

fn sort_folders(folders: &mut [SavedConnectionFolder]) {
    folders.sort_by(|a, b| {
        a.sort_order
            .cmp(&b.sort_order)
            .then_with(|| a.updated_at.cmp(&b.updated_at))
            .then_with(|| a.id.cmp(&b.id))
    });
}

fn sort_profiles(profiles: &mut [SavedConnectionProfile]) {
    profiles.sort_by(|a, b| {
        a.sort_order
            .cmp(&b.sort_order)
            .then_with(|| a.updated_at.cmp(&b.updated_at))
            .then_with(|| a.id.cmp(&b.id))
    });
}

fn normalize_group_sort_orders(profiles: &mut [SavedConnectionProfile], group_id: Option<&str>) {
    let mut indices: Vec<usize> = profiles
        .iter()
        .enumerate()
        .filter(|(_, p)| p.folder_id.as_deref() == group_id)
        .map(|(i, _)| i)
        .collect();
    indices.sort_by(|&a, &b| {
        profiles[a]
            .sort_order
            .cmp(&profiles[b].sort_order)
            .then_with(|| profiles[a].updated_at.cmp(&profiles[b].updated_at))
            .then_with(|| profiles[a].id.cmp(&profiles[b].id))
    });
    for (order, idx) in indices.into_iter().enumerate() {
        profiles[idx].sort_order = order as i64;
    }
}

fn normalize_group_sort_orders_with_hints(
    profiles: &mut [SavedConnectionProfile],
    group_id: Option<&str>,
    hints: &std::collections::HashMap<String, (Option<String>, i64, usize)>,
) {
    let mut indices: Vec<usize> = profiles
        .iter()
        .enumerate()
        .filter(|(_, p)| p.folder_id.as_deref() == group_id)
        .map(|(i, _)| i)
        .collect();
    indices.sort_by(|&a, &b| {
        let pa = &profiles[a];
        let pb = &profiles[b];
        let hint_a = hints.get(&pa.id);
        let hint_b = hints.get(&pb.id);
        pa.sort_order
            .cmp(&pb.sort_order)
            .then_with(|| hint_b.is_some().cmp(&hint_a.is_some()))
            .then_with(|| {
                hint_a
                    .map(|h| h.2)
                    .unwrap_or(usize::MAX)
                    .cmp(&hint_b.map(|h| h.2).unwrap_or(usize::MAX))
            })
            .then_with(|| pa.updated_at.cmp(&pb.updated_at))
            .then_with(|| pa.id.cmp(&pb.id))
    });
    for (order, idx) in indices.into_iter().enumerate() {
        profiles[idx].sort_order = order as i64;
    }
}

fn read_profiles_file(file_path: &Path) -> Result<ProfilesFile, CommandError> {
    if !file_path.exists() {
        return Ok(ProfilesFile {
            version: PROFILES_FILE_VERSION,
            folders: Vec::new(),
            profiles: Vec::new(),
        });
    }
    let bytes = fs::read(file_path).map_err(|_| {
        CommandError::validation(
            "저장된 연결 목록 파일(connections.json)을 읽지 못했습니다. 파일 권한을 확인하세요.",
            false,
        )
    })?;
    if bytes.iter().all(|b| b.is_ascii_whitespace()) {
        return Ok(ProfilesFile {
            version: PROFILES_FILE_VERSION,
            folders: Vec::new(),
            profiles: Vec::new(),
        });
    }
    if let Ok(mut file) = serde_json::from_slice::<ProfilesFile>(&bytes) {
        for profile in &mut file.profiles {
            profile.folder_id = profile
                .folder_id
                .as_deref()
                .map(str::trim)
                .filter(|f| !f.is_empty())
                .map(str::to_owned);
        }
        return Ok(file);
    }
    if let Ok(mut list) = serde_json::from_slice::<Vec<SavedConnectionProfile>>(&bytes) {
        for profile in &mut list {
            profile.folder_id = profile
                .folder_id
                .as_deref()
                .map(str::trim)
                .filter(|f| !f.is_empty())
                .map(str::to_owned);
        }
        return Ok(ProfilesFile {
            version: PROFILES_FILE_VERSION,
            folders: Vec::new(),
            profiles: list,
        });
    }
    Err(CommandError::validation(
        "저장된 연결 목록 파일(connections.json) 형식이 올바르지 않습니다.",
        false,
    ))
}

fn write_profiles_file_atomic(
    file_path: &Path,
    folders: &[SavedConnectionFolder],
    profiles: &[SavedConnectionProfile],
) -> Result<(), CommandError> {
    let parent = file_path.parent().ok_or_else(|| {
        CommandError::validation("연결 저장 경로가 올바르지 않습니다.", false)
    })?;
    if !parent.exists() {
        fs::create_dir_all(parent).map_err(|_| {
            CommandError::validation("연결 저장 디렉터리를 생성하지 못했습니다.", false)
        })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
        }
    }

    let payload = ProfilesFile {
        version: PROFILES_FILE_VERSION,
        folders: folders.to_vec(),
        profiles: profiles.to_vec(),
    };
    let json = serde_json::to_vec_pretty(&payload).map_err(|_| {
        CommandError::validation("연결 목록을 직렬화하지 못했습니다.", false)
    })?;

    let seq = NEXT_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!(".connections.json.tmp.{}.{seq}", std::process::id());
    let tmp_path = parent.join(tmp_name);

    let write_result = (|| -> Result<(), std::io::Error> {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&tmp_path)?;
        file.write_all(&json)?;
        file.sync_all()?;
        drop(file);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600))?;
        }
        fs::rename(&tmp_path, file_path)?;
        Ok(())
    })();

    if write_result.is_err() {
        let _ = fs::remove_file(&tmp_path);
        return Err(CommandError::validation(
            "저장된 연결 목록 파일(connections.json)을 저장하지 못했습니다. 디스크 공간과 권한을 확인하세요.",
            false,
        ));
    }

    Ok(())
}

pub fn resolve_profiles_file_path_from_dir(app_data_dir: Option<PathBuf>) -> Result<PathBuf, CommandError> {
    if let Some(override_dir) = std::env::var_os("DBGATE_TAURI_CONFIG_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
    {
        return Ok(override_dir.join("connections.json"));
    }
    let dir = app_data_dir.ok_or_else(|| {
        CommandError::validation("앱 설정 디렉터리를 확인할 수 없습니다.", false)
    })?;
    Ok(dir.join("connections.json"))
}

/// Returns the default platform application data directory matching Tauri's `app_data_dir()`
/// for `DEFAULT_APP_IDENTIFIER` (`org.dbgate.postgres`), so non-Tauri frontends share the
/// exact same `connections.json` file.
pub fn default_app_data_dir() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        crate::ssh::home_dir().map(|home| {
            home.join("Library")
                .join("Application Support")
                .join(DEFAULT_APP_IDENTIFIER)
        })
    }
    #[cfg(target_os = "windows")]
    {
        std::env::var_os("APPDATA")
            .filter(|v| !v.is_empty())
            .map(|dir| PathBuf::from(dir).join(DEFAULT_APP_IDENTIFIER))
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        if let Some(xdg) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(xdg).join(DEFAULT_APP_IDENTIFIER));
        }
        crate::ssh::home_dir().map(|home| {
            home.join(".local")
                .join("share")
                .join(DEFAULT_APP_IDENTIFIER)
        })
    }
}

pub fn resolve_default_profiles_file_path() -> Result<PathBuf, CommandError> {
    resolve_profiles_file_path_from_dir(default_app_data_dir())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorKind;
    use std::collections::HashMap;

    #[derive(Default)]
    struct InMemorySecretStore {
        entries: StdMutex<HashMap<String, SecretBundle>>,
    }

    impl InMemorySecretStore {
        fn snapshot(&self, profile_id: &str) -> Option<SecretBundle> {
            self.entries
                .lock()
                .unwrap()
                .get(profile_id)
                .cloned()
        }

        fn len(&self) -> usize {
            self.entries.lock().unwrap().len()
        }
    }

    impl SecretStore for InMemorySecretStore {
        fn get(&self, profile_id: &str) -> Result<Option<SecretBundle>, CommandError> {
            Ok(self.entries.lock().unwrap().get(profile_id).cloned())
        }

        fn set(&self, profile_id: &str, bundle: &SecretBundle) -> Result<(), CommandError> {
            self.entries
                .lock()
                .unwrap()
                .insert(profile_id.to_owned(), bundle.clone());
            Ok(())
        }

        fn delete(&self, profile_id: &str) -> Result<(), CommandError> {
            self.entries.lock().unwrap().remove(profile_id);
            Ok(())
        }
    }

    fn temp_profiles_path(tag: &str) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "dbgate-profiles-test-{tag}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let file = dir.join("connections.json");
        (dir, file)
    }

    #[test]
    fn profile_roundtrip_strips_uri_secrets_enforces_0600_and_never_writes_secrets_to_disk() {
        let (dir, file) = temp_profiles_path("roundtrip");
        let secrets = Arc::new(InMemorySecretStore::default());
        let store = ProfileStore::with_secret_store(Arc::clone(&secrets) as Arc<dyn SecretStore>);

        // Missing file -> empty list without creating file
        assert!(store.list(&file).unwrap().is_empty());
        assert!(!file.exists());

        // Save PostgreSQL from URI + SSH encrypted key + mTLS encrypted client key
        let pg_secret = "PgUriSuperSecret!2026";
        let ssh_passphrase = "SshKeyPassSecret!2026";
        let client_key_pw = "ClientKeyPassSecret!2026";

        let pg_saved = store
            .save(
                &file,
                &SaveConnectionInput {
                    id: None,
                    name: Some("Prod PG (URI)".into()),
                    connect_input: ConnectInput::Postgres(PostgresConnectInput::Uri {
                        uri: "postgresql://mvp_user:PgUriSuperSecret%212026@pg-internal.mvp.test:55432/mvp_primary?sslmode=verify-full"
                            .to_owned(),
                        ssh_tunnel: Some(SshTunnelConfig {
                            host: "127.0.0.1".into(),
                            port: Some(52222),
                            user: "mvp_ssh_user".into(),
                            auth_mode: SshAuthMode::KeyFile,
                            password: None,
                            private_key_path: Some("~/.ssh/id_ed25519".into()),
                            passphrase: Some(ssh_passphrase.into()),
                            strict_host_key_check: Some(true),
                        }),
                        ssl_certs: Some(SslCertConfig {
                            ca_cert_path: Some("/tmp/ca.crt".into()),
                            client_cert_path: Some("/tmp/client.crt".into()),
                            client_key_path: Some("/tmp/client.key".into()),
                            client_key_password: Some(client_key_pw.into()),
                        }),
                    }),
                    folder_id: None,
                    save_secrets: true,
                    keep_existing_secrets: false,
                },
            )
            .unwrap();

        assert_eq!(pg_saved.name, "Prod PG (URI)");
        assert_eq!(pg_saved.engine, SavedEngine::Postgres);
        assert_eq!(pg_saved.host, "pg-internal.mvp.test");
        assert_eq!(pg_saved.port, 55432);
        assert_eq!(pg_saved.database.as_deref(), Some("mvp_primary"));
        assert_eq!(pg_saved.user.as_deref(), Some("mvp_user"));
        assert_eq!(pg_saved.ssl_mode.as_deref(), Some("verify-full"));
        assert!(pg_saved.save_secrets);
        assert!(pg_saved.has_saved_password);
        assert!(!pg_saved.has_saved_ssh_password);
        assert!(pg_saved.has_saved_ssh_passphrase);
        assert!(pg_saved.has_saved_client_key_password);

        // Save Redis from URI
        let redis_secret = "RedisUriSuperSecret!2026";
        let redis_saved = store
            .save(
                &file,
                &SaveConnectionInput {
                    id: None,
                    name: None,
                    connect_input: ConnectInput::Redis(RedisConnectInput::Uri {
                        ssh_tunnel: Some(SshTunnelConfig {
                            host: "bastion.example.com".into(),
                            port: Some(2222),
                            user: "tester".into(),
                            auth_mode: SshAuthMode::Password,
                            password: Some("RedisSshPassword!".into()),
                            private_key_path: None,
                            passphrase: None,
                            strict_host_key_check: Some(true),
                        }),
                        uri: "rediss://acl_user:RedisUriSuperSecret%212026@localhost:56380/2"
                            .into(),
                        tls_verify: Some(true),
                        ssl_certs: Some(SslCertConfig {
                            ca_cert_path: Some("/tmp/ca.crt".into()),
                            ..Default::default()
                        }),
                    }),
                    folder_id: None,
                    save_secrets: true,
                    keep_existing_secrets: false,
                },
            )
            .unwrap();

        assert_eq!(redis_saved.name, "localhost:56380/db2");
        assert_eq!(redis_saved.engine, SavedEngine::Redis);
        assert_eq!(redis_saved.db, Some(2));
        assert_eq!(redis_saved.username.as_deref(), Some("acl_user"));
        assert_eq!(redis_saved.tls, Some(true));
        assert_eq!(redis_saved.tls_verify, Some(true));
        assert!(redis_saved.has_saved_password);
        assert!(redis_saved.has_saved_ssh_password);
        assert!(!serde_json::to_string(&redis_saved)
            .unwrap()
            .contains("RedisSshPassword!"));
        let ConnectInput::Redis(reloaded) =
            store.prepare_connect(&file, &redis_saved.id, None).unwrap()
        else {
            panic!("expected Redis");
        };
        let tunnel = reloaded.ssh_tunnel().unwrap();
        assert_eq!(tunnel.host, "bastion.example.com");
        assert_eq!(tunnel.port, Some(2222));
        assert_eq!(tunnel.strict_host_key_check, Some(true));
        assert_eq!(tunnel.password.as_deref(), Some("RedisSshPassword!"));
        assert!(!redis_saved.has_saved_client_key_password);

        // STRICT SECURITY AUDIT: connections.json on disk must have ZERO secrets & ZERO raw URIs!
        let disk_text = fs::read_to_string(&file).unwrap();
        for forbidden in [
            pg_secret,
            "PgUriSuperSecret%212026",
            ssh_passphrase,
            client_key_pw,
            redis_secret,
            "RedisSshPassword!",
            "RedisUriSuperSecret%212026",
            "postgresql://",
            "rediss://",
            "clientKeyPassword",
            "sshPassword",
            "sshPassphrase",
        ] {
            assert!(
                !disk_text.contains(forbidden),
                "connections.json leaked forbidden substring {forbidden:?}"
            );
        }

        // IPC serialized profile JSON must also contain ZERO secrets
        let ipc_json = serde_json::to_string(&pg_saved).unwrap();
        assert!(!ipc_json.contains(pg_secret));
        assert!(!ipc_json.contains(ssh_passphrase));
        assert!(!ipc_json.contains(client_key_pw));

        // Unix 0o600 permissions check
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&file).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "connections.json must be chmod 0600");
        }

        // Keychain received exact 1 bundle per profile with decoded secrets
        let pg_bundle = secrets.snapshot(&pg_saved.id).unwrap();
        assert_eq!(pg_bundle.password.as_deref(), Some(pg_secret));
        assert_eq!(pg_bundle.ssh_passphrase.as_deref(), Some(ssh_passphrase));
        assert_eq!(
            pg_bundle.client_key_password.as_deref(),
            Some(client_key_pw)
        );
        assert_eq!(pg_bundle.ssh_password, None);

        let redis_bundle = secrets.snapshot(&redis_saved.id).unwrap();
        assert_eq!(redis_bundle.password.as_deref(), Some(redis_secret));

        // Debug redaction checks
        assert!(!format!("{pg_bundle:?}").contains(pg_secret));
        assert!(!format!("{pg_bundle:?}").contains(ssh_passphrase));
        assert!(!format!("{pg_bundle:?}").contains(client_key_pw));

        let listed = store.list(&file).unwrap();
        assert_eq!(listed.len(), 2);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn redis_ssh_key_passphrase_is_restored_for_testing_and_reconnect() {
        let (dir, file) = temp_profiles_path("redis-ssh-key");
        let store = ProfileStore::with_secret_store(Arc::new(InMemorySecretStore::default()));
        let input = |passphrase: Option<&str>| {
            ConnectInput::Redis(RedisConnectInput::Params {
                host: "cache.internal.test".into(),
                port: Some(6379),
                db: Some(1),
                username: None,
                password: None,
                tls: Some(false),
                tls_verify: None,
                ssl_certs: None,
                ssh_tunnel: Some(SshTunnelConfig {
                    host: "bastion.test".into(),
                    port: Some(22),
                    user: "tester".into(),
                    auth_mode: SshAuthMode::KeyFile,
                    private_key_path: Some("~/.ssh/id_test".into()),
                    passphrase: passphrase.map(str::to_owned),
                    password: None,
                    strict_host_key_check: Some(true),
                }),
            })
        };
        let saved = store
            .save(
                &file,
                &SaveConnectionInput {
                    id: None,
                    name: None,
                    folder_id: None,
                    connect_input: input(Some("mock-key-secret")),
                    save_secrets: true,
                    keep_existing_secrets: false,
                },
            )
            .unwrap();
        assert!(saved.has_saved_ssh_passphrase);
        assert!(!fs::read_to_string(&file)
            .unwrap()
            .contains("mock-key-secret"));
        for request in [
            store
                .merge_test_secrets(&file, input(None), Some(&saved.id))
                .unwrap(),
            store.prepare_connect(&file, &saved.id, None).unwrap(),
        ] {
            let ConnectInput::Redis(redis) = request else { panic!("expected Redis") };
            let ssh = redis.ssh_tunnel().unwrap();
            assert_eq!(ssh.private_key_path.as_deref(), Some("~/.ssh/id_test"));
            assert_eq!(ssh.passphrase.as_deref(), Some("mock-key-secret"));
            assert!(ssh.password.is_none());
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn keep_existing_secrets_save_secrets_false_delete_and_connect_resolution() {
        let (dir, file) = temp_profiles_path("lifecycle");
        let secrets = Arc::new(InMemorySecretStore::default());
        let store = ProfileStore::with_secret_store(Arc::clone(&secrets) as Arc<dyn SecretStore>);

        // 1. Initial save with password + SSH password + client key password
        let initial = store
            .save(
                &file,
                &SaveConnectionInput {
                    id: None,
                    name: Some("Primary".into()),
                    connect_input: ConnectInput::Postgres(PostgresConnectInput::Params {
                        host: "localhost".into(),
                        port: Some(55432),
                        database: Some("mvp_primary".into()),
                        user: "mvp_user".into(),
                        password: Some("OldPgPass!".into()),
                        ssl_mode: Some("verify-full".into()),
                        ssh_tunnel: Some(SshTunnelConfig {
                            host: "127.0.0.1".into(),
                            port: Some(52222),
                            user: "mvp_ssh_user".into(),
                            auth_mode: SshAuthMode::Password,
                            password: Some("OldSshPass!".into()),
                            private_key_path: None,
                            passphrase: None,
                            strict_host_key_check: Some(false),
                        }),
                        ssl_certs: Some(SslCertConfig {
                            ca_cert_path: Some("/tmp/ca.crt".into()),
                            client_cert_path: Some("/tmp/client.crt".into()),
                            client_key_path: Some("/tmp/client.key".into()),
                            client_key_password: Some("OldKeyPass!".into()),
                        }),
                    }),
                    folder_id: None,
                    save_secrets: true,
                    keep_existing_secrets: false,
                },
            )
            .unwrap();
        assert!(initial.has_saved_password);
        assert!(initial.has_saved_ssh_password);
        assert!(initial.has_saved_client_key_password);

        // 2. Edit with keepExistingSecrets=true: leave DB password & client key password blank,
        //    overwrite SSH password -> preserves OldPgPass! & OldKeyPass!, updates SSH password!
        let updated = store
            .save(
                &file,
                &SaveConnectionInput {
                    id: Some(initial.id.clone()),
                    name: Some("Primary Renamed".into()),
                    connect_input: ConnectInput::Postgres(PostgresConnectInput::Params {
                        host: "localhost".into(),
                        port: Some(55432),
                        database: Some("mvp_secondary".into()),
                        user: "mvp_user".into(),
                        password: Some("".into()),
                        ssl_mode: Some("verify-full".into()),
                        ssh_tunnel: Some(SshTunnelConfig {
                            host: "127.0.0.1".into(),
                            port: Some(52222),
                            user: "mvp_ssh_user".into(),
                            auth_mode: SshAuthMode::Password,
                            password: Some("NewSshPass!".into()),
                            private_key_path: None,
                            passphrase: None,
                            strict_host_key_check: Some(false),
                        }),
                        ssl_certs: Some(SslCertConfig {
                            ca_cert_path: Some("/tmp/ca.crt".into()),
                            client_cert_path: Some("/tmp/client.crt".into()),
                            client_key_path: Some("/tmp/client.key".into()),
                            client_key_password: None,
                        }),
                    }),
                    folder_id: None,
                    save_secrets: true,
                    keep_existing_secrets: true,
                },
            )
            .unwrap();
        assert_eq!(updated.id, initial.id);
        assert_eq!(updated.name, "Primary Renamed");
        assert!(updated.has_saved_password);
        assert!(updated.has_saved_ssh_password);
        assert!(updated.has_saved_client_key_password);

        // 3. prepare_connect resolves Keychain secrets & allows per-field runtime override
        let resolved_kc = store.prepare_connect(&file, &updated.id, None).unwrap();
        match resolved_kc {
            ConnectInput::Postgres(PostgresConnectInput::Params {
                password,
                ssh_tunnel,
                ssl_certs,
                ..
            }) => {
                assert_eq!(password.as_deref(), Some("OldPgPass!"));
                assert_eq!(
                    ssh_tunnel.unwrap().password.as_deref(),
                    Some("NewSshPass!")
                );
                assert_eq!(
                    ssl_certs.unwrap().client_key_password.as_deref(),
                    Some("OldKeyPass!")
                );
            }
            _ => panic!("expected postgres params"),
        }

        let resolved_ov = store
            .prepare_connect(
                &file,
                &updated.id,
                Some(ConnectSecretsOverride {
                    password: Some("OverridePgPass!".into()),
                    ssh_password: None,
                    ssh_passphrase: None,
                    client_key_password: Some("OverrideKeyPass!".into()),
                }),
            )
            .unwrap();
        match resolved_ov {
            ConnectInput::Postgres(PostgresConnectInput::Params {
                password,
                ssh_tunnel,
                ssl_certs,
                ..
            }) => {
                assert_eq!(password.as_deref(), Some("OverridePgPass!"));
                assert_eq!(
                    ssh_tunnel.unwrap().password.as_deref(),
                    Some("NewSshPass!")
                );
                assert_eq!(
                    ssl_certs.unwrap().client_key_password.as_deref(),
                    Some("OverrideKeyPass!")
                );
            }
            _ => panic!("expected postgres params"),
        }

        // 4. Saving with save_secrets=false removes the Keychain entry & clears flags
        let no_secrets = store
            .save(
                &file,
                &SaveConnectionInput {
                    id: Some(initial.id.clone()),
                    name: Some("Primary No Keychain".into()),
                    connect_input: ConnectInput::Postgres(PostgresConnectInput::Params {
                        host: "localhost".into(),
                        port: Some(55432),
                        database: Some("mvp_primary".into()),
                        user: "mvp_user".into(),
                        password: Some("ShouldNotPersist!".into()),
                        ssl_mode: Some("require".into()),
                        ssh_tunnel: None,
                        ssl_certs: None,
                    }),
                    folder_id: None,
                    save_secrets: false,
                    keep_existing_secrets: false,
                },
            )
            .unwrap();
        assert!(!no_secrets.save_secrets);
        assert!(!no_secrets.has_saved_password);
        assert!(!no_secrets.has_saved_ssh_password);
        assert!(!no_secrets.has_saved_client_key_password);
        assert!(secrets.snapshot(&initial.id).is_none());
        assert_eq!(secrets.len(), 0);
        assert!(!fs::read_to_string(&file)
            .unwrap()
            .contains("ShouldNotPersist!"));

        // 5. Re-save with secrets, then delete -> removes both JSON entry AND Keychain entry
        store
            .save(
                &file,
                &SaveConnectionInput {
                    id: Some(initial.id.clone()),
                    name: Some("Temp".into()),
                    connect_input: ConnectInput::Redis(RedisConnectInput::Params {
                        ssh_tunnel: None,
                        host: "127.0.0.1".into(),
                        port: Some(56379),
                        db: Some(0),
                        username: None,
                        password: Some("TempRedisPw!".into()),
                        tls: Some(false),
                        tls_verify: Some(false),
                        ssl_certs: None,
                    }),
                    folder_id: None,
                    save_secrets: true,
                    keep_existing_secrets: false,
                },
            )
            .unwrap();
        assert_eq!(secrets.len(), 1);
        store.delete(&file, &initial.id).unwrap();
        assert!(store.list(&file).unwrap().is_empty());
        assert_eq!(secrets.len(), 0);

        // 6. Switching engine on an existing profile with keepExistingSecrets=true MUST NOT
        //    carry the previous engine's password over into the new engine!
        let pg_for_switch = store
            .save(
                &file,
                &SaveConnectionInput {
                    id: None,
                    name: Some("Engine Switch Guard".into()),
                    connect_input: ConnectInput::Postgres(PostgresConnectInput::Params {
                        host: "localhost".into(),
                        port: Some(55432),
                        database: Some("mvp_primary".into()),
                        user: "mvp_user".into(),
                        password: Some("PgOnlySecret!".into()),
                        ssl_mode: Some("require".into()),
                        ssh_tunnel: None,
                        ssl_certs: None,
                    }),
                    folder_id: None,
                    save_secrets: true,
                    keep_existing_secrets: false,
                },
            )
            .unwrap();
        assert!(pg_for_switch.has_saved_password);

        let switched_to_redis = store
            .save(
                &file,
                &SaveConnectionInput {
                    id: Some(pg_for_switch.id.clone()),
                    name: Some("Engine Switch Guard".into()),
                    connect_input: ConnectInput::Redis(RedisConnectInput::Params {
                        ssh_tunnel: None,
                        host: "127.0.0.1".into(),
                        port: Some(56379),
                        db: Some(0),
                        username: None,
                        password: None,
                        tls: Some(false),
                        tls_verify: Some(false),
                        ssl_certs: None,
                    }),
                    folder_id: None,
                    save_secrets: true,
                    keep_existing_secrets: true,
                },
            )
            .unwrap();
        assert_eq!(switched_to_redis.engine, SavedEngine::Redis);
        assert!(!switched_to_redis.has_saved_password);
        assert!(secrets.snapshot(&pg_for_switch.id).is_none());

        // 7. prepare_connect for deleted/missing profile returns Korean validation error
        let missing = store.prepare_connect(&file, &initial.id, None).unwrap_err();
        assert_eq!(missing.kind, ErrorKind::Validation);
        assert!(missing.disconnected);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn folders_custom_ordering_safe_delete_and_legacy_json_compat() {
        let (dir, file) = temp_profiles_path("folders-ordering");
        let secrets = Arc::new(InMemorySecretStore::default());
        let store = ProfileStore::with_secret_store(Arc::clone(&secrets) as Arc<dyn SecretStore>);

        // 1. Backwards-compatible load of legacy connections.json without `folders`, `folderId`, or `sortOrder`
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            &file,
            r#"{
  "version": 1,
  "profiles": [
    {
      "id": "legacy-1",
      "name": "Legacy PG",
      "engine": "postgres",
      "host": "localhost",
      "port": 5432,
      "user": "postgres",
      "sslMode": "prefer",
      "saveSecrets": false,
      "hasSavedPassword": false,
      "hasSavedSshPassword": false,
      "hasSavedSshPassphrase": false,
      "hasSavedClientKeyPassword": false,
      "updatedAt": 100
    }
  ]
}"#,
        )
        .unwrap();

        let legacy_layout = store.list_workspace_layout(&file).unwrap();
        assert!(legacy_layout.folders.is_empty());
        assert_eq!(legacy_layout.profiles.len(), 1);
        assert_eq!(legacy_layout.profiles[0].id, "legacy-1");
        assert_eq!(legacy_layout.profiles[0].folder_id, None);
        assert_eq!(legacy_layout.profiles[0].sort_order, 0);

        // 2. Folder validation & CRUD
        let blank_err = store
            .save_folder(
                &file,
                &SaveFolderInput {
                    id: None,
                    name: "   ".into(),
                    collapsed: None,
                },
            )
            .unwrap_err();
        assert_eq!(blank_err.kind, ErrorKind::Validation);

        let f_prod = store
            .save_folder(
                &file,
                &SaveFolderInput {
                    id: None,
                    name: "운영 DB".into(),
                    collapsed: None,
                },
            )
            .unwrap();
        let f_dev = store
            .save_folder(
                &file,
                &SaveFolderInput {
                    id: None,
                    name: "개발 DB".into(),
                    collapsed: Some(true),
                },
            )
            .unwrap();
        assert_eq!(f_prod.sort_order, 0);
        assert!(!f_prod.collapsed);
        assert_eq!(f_dev.sort_order, 1);
        assert!(f_dev.collapsed);

        // Rename preserves collapsed & sortOrder when collapsed=None
        let f_dev_renamed = store
            .save_folder(
                &file,
                &SaveFolderInput {
                    id: Some(f_dev.id.clone()),
                    name: "스테이징 DB".into(),
                    collapsed: None,
                },
            )
            .unwrap();
        assert_eq!(f_dev_renamed.name, "스테이징 DB");
        assert!(f_dev_renamed.collapsed);
        assert_eq!(f_dev_renamed.sort_order, 1);

        // Saving profile to unknown folder fails with Korean validation error
        let bad_folder_err = store
            .save(
                &file,
                &SaveConnectionInput {
                    id: None,
                    name: Some("Bad".into()),
                    connect_input: ConnectInput::Redis(RedisConnectInput::Params {
                        ssh_tunnel: None,
                        host: "127.0.0.1".into(),
                        port: Some(6379),
                        db: Some(0),
                        username: None,
                        password: None,
                        tls: Some(false),
                        tls_verify: Some(false),
                        ssl_certs: None,
                    }),
                    folder_id: Some("fld-nonexistent".into()),
                    save_secrets: false,
                    keep_existing_secrets: false,
                },
            )
            .unwrap_err();
        assert_eq!(bad_folder_err.kind, ErrorKind::Validation);

        // 3. Save profiles into folders & root with secrets
        let p_a = store
            .save(
                &file,
                &SaveConnectionInput {
                    id: None,
                    name: Some("Prod A".into()),
                    connect_input: ConnectInput::Redis(RedisConnectInput::Params {
                        ssh_tunnel: None,
                        host: "127.0.0.1".into(),
                        port: Some(56379),
                        db: Some(0),
                        username: None,
                        password: Some("SecretA!".into()),
                        tls: Some(false),
                        tls_verify: Some(false),
                        ssl_certs: None,
                    }),
                    folder_id: Some(f_prod.id.clone()),
                    save_secrets: true,
                    keep_existing_secrets: false,
                },
            )
            .unwrap();
        let p_b = store
            .save(
                &file,
                &SaveConnectionInput {
                    id: None,
                    name: Some("Prod B".into()),
                    connect_input: ConnectInput::Redis(RedisConnectInput::Params {
                        ssh_tunnel: None,
                        host: "127.0.0.1".into(),
                        port: Some(56380),
                        db: Some(1),
                        username: None,
                        password: Some("SecretB!".into()),
                        tls: Some(false),
                        tls_verify: Some(false),
                        ssl_certs: None,
                    }),
                    folder_id: Some(f_prod.id.clone()),
                    save_secrets: true,
                    keep_existing_secrets: false,
                },
            )
            .unwrap();
        assert_eq!(p_a.sort_order, 0);
        assert_eq!(p_b.sort_order, 1);

        // 4. Reorder folders (swap dev ahead of prod) AND reorder profiles inside prod (B ahead of A)
        //    AND move legacy-1 into f_dev
        let reordered = store
            .reorder_connections(
                &file,
                &ReorderConnectionsInput {
                    folder_order: Some(vec![f_dev.id.clone(), f_prod.id.clone()]),
                    profile_placements: Some(vec![
                        ProfilePlacementInput {
                            id: p_b.id.clone(),
                            folder_id: Some(f_prod.id.clone()),
                            sort_order: 0,
                        },
                        ProfilePlacementInput {
                            id: p_a.id.clone(),
                            folder_id: Some(f_prod.id.clone()),
                            sort_order: 1,
                        },
                        ProfilePlacementInput {
                            id: "legacy-1".into(),
                            folder_id: Some(f_dev.id.clone()),
                            sort_order: 0,
                        },
                    ]),
                },
            )
            .unwrap();
        assert_eq!(reordered.folders[0].id, f_dev.id);
        assert_eq!(reordered.folders[0].sort_order, 0);
        assert_eq!(reordered.folders[1].id, f_prod.id);
        assert_eq!(reordered.folders[1].sort_order, 1);

        let prod_ids: Vec<&str> = reordered
            .profiles
            .iter()
            .filter(|p| p.folder_id.as_deref() == Some(f_prod.id.as_str()))
            .map(|p| p.id.as_str())
            .collect();
        assert_eq!(prod_ids, vec![p_b.id.as_str(), p_a.id.as_str()]);

        // 5. Editing p_b in the same folder preserves sortOrder=0 (does NOT reset order by updatedAt!)
        let p_b_edited = store
            .save(
                &file,
                &SaveConnectionInput {
                    id: Some(p_b.id.clone()),
                    name: Some("Prod B Edited".into()),
                    connect_input: ConnectInput::Redis(RedisConnectInput::Params {
                        ssh_tunnel: None,
                        host: "127.0.0.1".into(),
                        port: Some(56380),
                        db: Some(1),
                        username: None,
                        password: None,
                        tls: Some(false),
                        tls_verify: Some(false),
                        ssl_certs: None,
                    }),
                    folder_id: Some(f_prod.id.clone()),
                    save_secrets: true,
                    keep_existing_secrets: true,
                },
            )
            .unwrap();
        assert_eq!(p_b_edited.sort_order, 0);
        assert!(p_b_edited.has_saved_password);

        // Reloading from disk respects exact custom order
        let reloaded = store.list_workspace_layout(&file).unwrap();
        let reloaded_prod_ids: Vec<&str> = reloaded
            .profiles
            .iter()
            .filter(|p| p.folder_id.as_deref() == Some(f_prod.id.as_str()))
            .map(|p| p.id.as_str())
            .collect();
        assert_eq!(reloaded_prod_ids, vec![p_b.id.as_str(), p_a.id.as_str()]);

        // 6. Deleting f_prod moves p_b & p_a safely to root (folderId = None) in their preserved order
        //    WITHOUT deleting any profile or Keychain secret!
        let after_del = store.delete_folder(&file, &f_prod.id).unwrap();
        assert_eq!(after_del.folders.len(), 1);
        assert_eq!(after_del.folders[0].id, f_dev.id);
        assert_eq!(after_del.folders[0].sort_order, 0);

        let root_ids: Vec<&str> = after_del
            .profiles
            .iter()
            .filter(|p| p.folder_id.is_none())
            .map(|p| p.id.as_str())
            .collect();
        assert_eq!(root_ids, vec![p_b.id.as_str(), p_a.id.as_str()]);
        // Both Keychain secrets MUST still exist untouched!
        assert_eq!(
            secrets.snapshot(&p_a.id).unwrap().password.as_deref(),
            Some("SecretA!")
        );
        assert_eq!(
            secrets.snapshot(&p_b.id).unwrap().password.as_deref(),
            Some("SecretB!")
        );

        // Deleting a profile preserves remaining folders
        store.delete(&file, &p_a.id).unwrap();
        let after_prof_del = store.list_workspace_layout(&file).unwrap();
        assert_eq!(after_prof_del.folders.len(), 1);
        assert_eq!(after_prof_del.folders[0].id, f_dev.id);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn merge_test_secrets_honors_same_engine_guard_and_explicit_overrides() {
        let (dir, file) = temp_profiles_path("test-merge");
        let secrets = Arc::new(InMemorySecretStore::default());
        let store = ProfileStore::with_secret_store(Arc::clone(&secrets) as Arc<dyn SecretStore>);

        let saved_pg = store
            .save(
                &file,
                &SaveConnectionInput {
                    id: None,
                    name: Some("PG Secret Profile".into()),
                    connect_input: ConnectInput::Postgres(PostgresConnectInput::Params {
                        host: "localhost".into(),
                        port: Some(55432),
                        database: Some("mvp_primary".into()),
                        user: "mvp_user".into(),
                        password: Some("SavedPgPw!".into()),
                        ssl_mode: Some("verify-full".into()),
                        ssh_tunnel: Some(SshTunnelConfig {
                            host: "127.0.0.1".into(),
                            port: Some(52222),
                            user: "mvp_ssh_user".into(),
                            auth_mode: SshAuthMode::KeyFile,
                            password: None,
                            private_key_path: Some("~/.ssh/id_ed25519".into()),
                            passphrase: Some("SavedSshPass!".into()),
                            strict_host_key_check: Some(false),
                        }),
                        ssl_certs: Some(SslCertConfig {
                            ca_cert_path: Some("/tmp/ca.crt".into()),
                            client_cert_path: Some("/tmp/client.crt".into()),
                            client_key_path: Some("/tmp/client.key".into()),
                            client_key_password: Some("SavedKeyPw!".into()),
                        }),
                    }),
                    folder_id: None,
                    save_secrets: true,
                    keep_existing_secrets: false,
                },
            )
            .unwrap();

        // 1. Same engine: fills blank fields from Keychain while keeping explicit typed override!
        let merged_pg = store
            .merge_test_secrets(
                &file,
                ConnectInput::Postgres(PostgresConnectInput::Params {
                    host: "localhost".into(),
                    port: Some(55432),
                    database: Some("mvp_primary".into()),
                    user: "mvp_user".into(),
                    password: Some("".into()),
                    ssl_mode: Some("verify-full".into()),
                    ssh_tunnel: Some(SshTunnelConfig {
                        host: "127.0.0.1".into(),
                        port: Some(52222),
                        user: "mvp_ssh_user".into(),
                        auth_mode: SshAuthMode::KeyFile,
                        password: None,
                        private_key_path: Some("~/.ssh/id_ed25519".into()),
                        passphrase: Some("TypedSshOverride!".into()),
                        strict_host_key_check: Some(false),
                    }),
                    ssl_certs: Some(SslCertConfig {
                        ca_cert_path: Some("/tmp/ca.crt".into()),
                        client_cert_path: Some("/tmp/client.crt".into()),
                        client_key_path: Some("/tmp/client.key".into()),
                        client_key_password: None,
                    }),
                }),
                Some(&saved_pg.id),
            )
            .unwrap();

        match merged_pg {
            ConnectInput::Postgres(PostgresConnectInput::Params {
                password,
                ssh_tunnel,
                ssl_certs,
                ..
            }) => {
                assert_eq!(password.as_deref(), Some("SavedPgPw!"));
                assert_eq!(
                    ssh_tunnel.unwrap().passphrase.as_deref(),
                    Some("TypedSshOverride!")
                );
                assert_eq!(
                    ssl_certs.unwrap().client_key_password.as_deref(),
                    Some("SavedKeyPw!")
                );
            }
            _ => panic!("expected postgres params"),
        }

        // 2. Cross-engine: MUST NOT inject PG password into a Redis test_connection input!
        let cross_redis = store
            .merge_test_secrets(
                &file,
                ConnectInput::Redis(RedisConnectInput::Params {
                    ssh_tunnel: None,
                    host: "127.0.0.1".into(),
                    port: Some(56379),
                    db: Some(0),
                    username: None,
                    password: None,
                    tls: Some(false),
                    tls_verify: Some(false),
                    ssl_certs: None,
                }),
                Some(&saved_pg.id),
            )
            .unwrap();
        match cross_redis {
            ConnectInput::Redis(RedisConnectInput::Params { password, .. }) => {
                assert_eq!(password, None);
            }
            _ => panic!("expected redis params"),
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    #[ignore = "exercises real macOS Keychain + live PostgreSQL/Redis persistence with isolated service & cleanup"]
    fn live_saved_connections_keychain_persistence() {
        crate::block_on(async {
            let pg_url = std::env::var("DBGATE_TEST_URL")
                .expect("Set DBGATE_TEST_URL=postgresql://user:pass@localhost:55432/mvp_primary");
            let ca_cert = std::env::var("DBGATE_TEST_CA_CERT").ok();
            let client_cert = std::env::var("DBGATE_TEST_CLIENT_CERT").ok();
            let client_key = std::env::var("DBGATE_TEST_CLIENT_KEY").ok();
            let client_key_pass = std::env::var("DBGATE_TEST_CLIENT_KEY_PASS").ok();

            let service = format!("org.dbgate.tauri.live-test.{}", std::process::id());
            let (dir, file) = temp_profiles_path("live-kc");
            let keyring = Arc::new(KeyringSecretStore::with_service(service));
            let store = ProfileStore::with_secret_store(Arc::clone(&keyring) as Arc<dyn SecretStore>);

            // Guard cleanup even on panic
            struct CleanupGuard {
                dir: PathBuf,
                keyring: Arc<KeyringSecretStore>,
                ids: StdMutex<Vec<String>>,
            }
            impl Drop for CleanupGuard {
                fn drop(&mut self) {
                    if let Ok(ids) = self.ids.lock() {
                        for id in ids.iter() {
                            let _ = self.keyring.delete(id);
                        }
                    }
                    let _ = fs::remove_dir_all(&self.dir);
                }
            }
            let cleanup = CleanupGuard {
                dir: dir.clone(),
                keyring: Arc::clone(&keyring),
                ids: StdMutex::new(Vec::new()),
            };

            let mut uri_with_ssl = url::Url::parse(&pg_url).unwrap();
            if ca_cert.is_some() {
                uri_with_ssl.set_query(Some("sslmode=verify-full"));
            } else {
                uri_with_ssl.set_query(Some("sslmode=require"));
            }
            let ssl_certs = if ca_cert.is_some() || (client_cert.is_some() && client_key.is_some()) {
                Some(SslCertConfig {
                    ca_cert_path: ca_cert.clone(),
                    client_cert_path: client_cert.clone(),
                    client_key_path: client_key.clone(),
                    client_key_password: client_key_pass.clone(),
                })
            } else {
                None
            };

            // 1. Create folder + save PG profile from URI into connections.json + real macOS Keychain
            let folder = store
                .save_folder(
                    &file,
                    &SaveFolderInput {
                        id: None,
                        name: "Live Test Folder".into(),
                        collapsed: Some(false),
                    },
                )
                .expect("creating folder should succeed");

            let saved_pg = store
                .save(
                    &file,
                    &SaveConnectionInput {
                        id: None,
                        name: Some("Live PG Keychain Test".into()),
                        connect_input: ConnectInput::Postgres(PostgresConnectInput::Uri {
                            uri: uri_with_ssl.to_string(),
                            ssh_tunnel: None,
                            ssl_certs,
                        }),
                        folder_id: Some(folder.id.clone()),
                        save_secrets: true,
                        keep_existing_secrets: false,
                    },
                )
                .expect("saving profile to connections.json + macOS Keychain should succeed");
            cleanup.ids.lock().unwrap().push(saved_pg.id.clone());
            assert!(saved_pg.has_saved_password);
            assert_eq!(saved_pg.folder_id.as_deref(), Some(folder.id.as_str()));

            // Verify zero secrets on disk
            let disk_json = fs::read_to_string(&file).unwrap();
            if let Some(raw_pw) = uri_with_ssl.password() {
                assert!(!disk_json.contains(raw_pw));
            }
            if let Some(ref kp) = client_key_pass {
                assert!(!disk_json.contains(kp));
            }
            assert!(!disk_json.contains("postgresql://"));

            // 2. Simulate app restart: create a brand-new ProfileStore pointing to same file & Keychain service
            let restarted_store =
                ProfileStore::with_secret_store(Arc::clone(&keyring) as Arc<dyn SecretStore>);
            let reloaded_layout = restarted_store.list_workspace_layout(&file).unwrap();
            assert_eq!(reloaded_layout.folders.len(), 1);
            assert_eq!(reloaded_layout.folders[0].id, folder.id);
            assert_eq!(reloaded_layout.profiles.len(), 1);
            assert_eq!(reloaded_layout.profiles[0].id, saved_pg.id);
            assert_eq!(
                reloaded_layout.profiles[0].folder_id.as_deref(),
                Some(folder.id.as_str())
            );

            // Deleting the folder moves the profile safely to root WITHOUT deleting its Keychain secret
            let after_folder_del = restarted_store.delete_folder(&file, &folder.id).unwrap();
            assert!(after_folder_del.folders.is_empty());
            assert_eq!(after_folder_del.profiles.len(), 1);
            assert_eq!(after_folder_del.profiles[0].folder_id, None);

            // 3. Connect using ONLY profileId (resolving password + clientKeyPassword from macOS Keychain!)
            let _guard = crate::error::test_env::EnvVarGuard::remove("SSL_CERT_FILE");

            // 3a. Also verify test_connection secret merge + live open/drop without mutating profile or Keychain
            let merged_for_test = restarted_store
                .merge_test_secrets(
                    &file,
                    ConnectInput::Postgres(PostgresConnectInput::Params {
                        host: uri_with_ssl.host_str().unwrap().to_owned(),
                        port: uri_with_ssl.port(),
                        database: Some(
                            uri_with_ssl
                                .path()
                                .trim_start_matches('/')
                                .to_owned(),
                        ),
                        user: uri_with_ssl.username().to_owned(),
                        password: None,
                        ssl_mode: Some(if ca_cert.is_some() {
                            "verify-full".into()
                        } else {
                            "require".into()
                        }),
                        ssh_tunnel: None,
                        ssl_certs: ca_cert.clone().map(|ca| SslCertConfig {
                            ca_cert_path: Some(ca),
                            client_cert_path: client_cert.clone(),
                            client_key_path: client_key.clone(),
                            client_key_password: None,
                        }),
                    }),
                    Some(&saved_pg.id),
                )
                .expect("merge_test_secrets with macOS Keychain should succeed");
            let test_res = crate::run_test_connection(&merged_for_test)
                .await
                .expect("live test_connection with Keychain secrets should succeed");
            assert_eq!(test_res.engine, SavedEngine::Postgres);
            assert!(test_res.tls_active);
            assert!(!test_res.server_version.is_empty());

            // Wrong password in test_connection returns Auth error cleanly without mutating saved profile
            let bad_test = crate::run_test_connection(&ConnectInput::Postgres(
                PostgresConnectInput::Params {
                    host: uri_with_ssl.host_str().unwrap().to_owned(),
                    port: uri_with_ssl.port(),
                    database: Some(uri_with_ssl.path().trim_start_matches('/').to_owned()),
                    user: uri_with_ssl.username().to_owned(),
                    password: Some("WrongTestPass!999".into()),
                    ssl_mode: Some("require".into()),
                    ssh_tunnel: None,
                    ssl_certs: None,
                },
            ))
            .await
            .unwrap_err();
            assert_eq!(bad_test.kind, ErrorKind::Auth);
            assert!(!bad_test.message.contains("WrongTestPass!999"));

            let connect_input = restarted_store
                .prepare_connect(&file, &saved_pg.id, None)
                .expect("resolving Keychain bundle after restart should succeed");
            match connect_input {
                ConnectInput::Postgres(pg_in) => {
                    let db = postgres::open(&pg_in)
                        .await
                        .expect("live PG connect via saved profile + Keychain should succeed");
                    let res = db.execute("SELECT 1").await.unwrap();
                    assert_eq!(res.rows, vec![vec![Some("1".into())]]);
                    drop(db);
                }
                _ => panic!("expected postgres"),
            }

            // 4. Delete saved profile and verify Keychain entry is removed cleanly
            restarted_store.delete(&file, &saved_pg.id).unwrap();
            assert!(restarted_store.list(&file).unwrap().is_empty());
            assert!(keyring.get(&saved_pg.id).unwrap().is_none());
        });
    }

    #[test]
    fn prepare_connect_with_database_overrides_target_db_for_pg_and_redis() {
        let (dir, file) = temp_profiles_path("db_override");
        let mem = Arc::new(InMemorySecretStore::default());
        let store = ProfileStore::with_secret_store(Arc::clone(&mem) as Arc<dyn SecretStore>);

        let saved_pg = store
            .save(
                &file,
                &SaveConnectionInput {
                    id: None,
                    name: Some("PG".into()),
                    connect_input: ConnectInput::Postgres(PostgresConnectInput::Params {
                        host: "db.local".into(),
                        port: Some(5432),
                        database: Some("primary_db".into()),
                        user: "alice".into(),
                        password: Some("s3cr3t".into()),
                        ssl_mode: Some("prefer".into()),
                        ssh_tunnel: None,
                        ssl_certs: None,
                    }),
                    folder_id: None,
                    save_secrets: true,
                    keep_existing_secrets: false,
                },
            )
            .unwrap();

        match store
            .prepare_connect_with_database(&file, &saved_pg.id, None, Some("analytics_db"))
            .unwrap()
        {
            ConnectInput::Postgres(PostgresConnectInput::Params { database, .. }) => {
                assert_eq!(database.as_deref(), Some("analytics_db"));
            }
            _ => panic!("expected postgres params"),
        }

        let saved_redis = store
            .save(
                &file,
                &SaveConnectionInput {
                    id: None,
                    name: Some("Redis".into()),
                    connect_input: ConnectInput::Redis(RedisConnectInput::Params {
                        host: "redis.local".into(),
                        port: Some(6379),
                        db: Some(0),
                        username: None,
                        password: None,
                        tls: Some(false),
                        tls_verify: None,
                        ssl_certs: None,
                        ssh_tunnel: None,
                    }),
                    folder_id: None,
                    save_secrets: false,
                    keep_existing_secrets: false,
                },
            )
            .unwrap();

        match store
            .prepare_connect_with_database(&file, &saved_redis.id, None, Some("5"))
            .unwrap()
        {
            ConnectInput::Redis(RedisConnectInput::Params { db, .. }) => {
                assert_eq!(db, Some(5));
            }
            _ => panic!("expected redis params"),
        }
        let _ = fs::remove_dir_all(&dir);
    }
}
