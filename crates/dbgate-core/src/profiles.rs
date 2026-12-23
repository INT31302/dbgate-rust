use crate::error::CommandError;
use crate::postgres::{self, PostgresConnectInput};
use crate::redis_db::{self, RedisConnectInput};
use crate::ssh::{SshAuthMode, SshTunnelConfig};
use crate::ssl::{SslCertConfig, SslCertSummary};
#[cfg(test)]
use crate::vault;
use crate::vault::{
    commit_two_files, encrypt_vault_bytes, generate_random_id_16, has_pending_commit,
    recover_pending_commit, write_atomic_0600, DecryptedVault, KeychainError, ProcessFileLock,
    SecretStorageState, SecretTargetBinding, VaultEntry, VaultError, VaultManager, VaultPayload,
    VAULT_FILE_NAME,
};
use crate::ConnectInput;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{SystemTime, UNIX_EPOCH};
use zeroize::Zeroize;

pub use crate::vault::DEFAULT_KEYCHAIN_SERVICE;
pub const DEFAULT_APP_IDENTIFIER: &str = "org.dbgate.postgres";
const PROFILES_FILE_VERSION: u32 = 1;
const MAX_PROFILES_FILE_BYTES: u64 = 16 * 1024 * 1024;
static NEXT_PROFILE_SEQ: AtomicU64 = AtomicU64::new(1);
static NEXT_FOLDER_SEQ: AtomicU64 = AtomicU64::new(1);

fn zeroize_opt_string(secret: &mut Option<String>) {
    if let Some(ref mut s) = secret {
        s.zeroize();
    }
    *secret = None;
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

/// Stored ONLY inside the encrypted secrets vault (`secrets.enc`, protected by a single
/// macOS Keychain master key), NEVER in `connections.json` and NEVER returned over IPC.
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

    pub fn zeroize_in_place(&mut self) {
        zeroize_opt_string(&mut self.password);
        zeroize_opt_string(&mut self.ssh_password);
        zeroize_opt_string(&mut self.ssh_passphrase);
        zeroize_opt_string(&mut self.client_key_password);
    }
}

impl Drop for SecretBundle {
    fn drop(&mut self) {
        self.zeroize_in_place();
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
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    secret_states: BTreeMap<String, SecretStorageState>,
}

pub trait SecretStore: Send + Sync {
    fn get(&self, profile_id: &str) -> Result<Option<SecretBundle>, CommandError>;
    fn set(&self, profile_id: &str, bundle: &SecretBundle) -> Result<(), CommandError>;
    fn delete(&self, profile_id: &str) -> Result<(), CommandError>;
}

#[derive(Clone)]
enum SecretBackendMode {
    Vault(VaultManager),
    Direct(Arc<dyn SecretStore>),
}

#[derive(Clone)]
pub struct ProfileStore {
    lock: Arc<StdMutex<()>>,
    backend: SecretBackendMode,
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
            backend: SecretBackendMode::Vault(VaultManager::new_system()),
        }
    }

    #[cfg(test)]
    pub fn with_vault_manager(vault: VaultManager) -> Self {
        Self {
            lock: Arc::new(StdMutex::new(())),
            backend: SecretBackendMode::Vault(vault),
        }
    }

    #[cfg(test)]
    pub fn with_keychain_backend(
        backend: Arc<dyn vault::KeychainBackend>,
        legacy_service: impl Into<String>,
    ) -> Self {
        Self::with_vault_manager(VaultManager::with_backend(backend, legacy_service))
    }

    pub fn with_secret_store(secrets: Arc<dyn SecretStore>) -> Self {
        Self {
            lock: Arc::new(StdMutex::new(())),
            backend: SecretBackendMode::Direct(secrets),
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
        let (dir, file_name) = profiles_dir_and_name(file_path)?;
        if !dir.exists() {
            return Ok(SavedWorkspaceLayout {
                folders: Vec::new(),
                profiles: Vec::new(),
            });
        }
        if has_pending_commit(dir) {
            let _flock = ProcessFileLock::acquire(dir)?;
            recover_pending_commit(dir, &file_name)?;
        }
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

        let (dir, file_name) = profiles_dir_and_name(file_path)?;
        let _flock = ProcessFileLock::acquire(dir)?;
        recover_pending_commit(dir, &file_name)?;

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
        write_profiles_file_atomic(file_path, &data)?;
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

        let (dir, file_name) = profiles_dir_and_name(file_path)?;
        let _flock = ProcessFileLock::acquire(dir)?;
        recover_pending_commit(dir, &file_name)?;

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
        // appended after existing root profiles, NEVER deleting any profile or vault secret.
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
            write_profiles_file_atomic(file_path, &data)?;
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
        let (dir, file_name) = profiles_dir_and_name(file_path)?;
        let _flock = ProcessFileLock::acquire(dir)?;
        recover_pending_commit(dir, &file_name)?;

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
        write_profiles_file_atomic(file_path, &data)?;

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
        let (dir, file_name) = profiles_dir_and_name(file_path)?;
        let _flock = ProcessFileLock::acquire(dir)?;
        recover_pending_commit(dir, &file_name)?;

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

        let existing_profile = existing_idx.map(|idx| data.profiles[idx].clone());
        let same_engine = existing_profile
            .as_ref()
            .is_some_and(|p| p.engine == extracted.draft.engine);

        let mut saved = SavedConnectionProfile {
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
            has_saved_password: false,
            has_saved_ssh_password: false,
            has_saved_ssh_passphrase: false,
            has_saved_client_key_password: false,
            updated_at,
        };
        let new_binding = SecretTargetBinding::from_profile(&saved);
        let old_binding = existing_profile
            .as_ref()
            .map(SecretTargetBinding::from_profile);

        match &self.backend {
            SecretBackendMode::Vault(vault) => {
                let prev_state = existing_profile
                    .as_ref()
                    .map(|p| effective_secret_state(p, &data.secret_states));
                let had_legacy_entry = matches!(
                    prev_state,
                    Some(SecretStorageState::LegacyOnly | SecretStorageState::MigratedPendingCleanup)
                );
                let has_other_migrated =
                    any_migrated_profile_except(&data, Some(&profile_id));
                let vault_exists_on_disk =
                    fs::symlink_metadata(dir.join(VAULT_FILE_NAME)).is_ok();

                let mut loaded_key: Option<zeroize::Zeroizing<[u8; 32]>> = None;
                let mut loaded_vault: Option<DecryptedVault> = None;

                let existing_bundle = if input.save_secrets
                    && input.keep_existing_secrets
                    && same_engine
                {
                    match prev_state {
                        Some(
                            SecretStorageState::Migrated
                            | SecretStorageState::MigratedPendingCleanup,
                        ) => {
                            let key = vault
                                .load_master_key(dir)
                                .map_err(|e| e.into_command_error(false))?;
                            let dec = vault
                                .read_vault_file(dir, &key)
                                .map_err(|e| e.into_command_error(false))?
                                .ok_or_else(|| {
                                    VaultError::MissingVaultFileForMigratedProfiles
                                        .into_command_error(false)
                                })?;
                            let found = dec
                                .payload
                                .entries
                                .get(&profile_id)
                                .map(|e| e.secrets.clone())
                                .unwrap_or_default();
                            loaded_key = Some(key);
                            loaded_vault = Some(dec);
                            found
                        }
                        Some(SecretStorageState::LegacyOnly) => {
                            if vault_exists_on_disk {
                                let key = vault
                                    .load_master_key(dir)
                                    .map_err(|e| e.into_command_error(false))?;
                                let dec = vault
                                    .read_vault_file(dir, &key)
                                    .map_err(|e| e.into_command_error(false))?
                                    .ok_or_else(|| {
                                        VaultError::MissingVaultFileForMigratedProfiles
                                            .into_command_error(false)
                                    })?;
                                let from_vault = dec
                                    .payload
                                    .entries
                                    .get(&profile_id)
                                    .map(|e| e.secrets.clone());
                                loaded_key = Some(key);
                                loaded_vault = Some(dec);
                                match from_vault {
                                    Some(b) => b,
                                    None => vault
                                        .read_legacy_secret(&profile_id)
                                        .map_err(|e| e.into_command_error(false))?
                                        .unwrap_or_default(),
                                }
                            } else {
                                // Fail closed before reading legacy if master key is denied/corrupted.
                                match vault.load_master_key(dir) {
                                    Ok(key) => {
                                        loaded_key = Some(key);
                                    }
                                    Err(VaultError::Keychain(KeychainError::NoEntry)) => {}
                                    Err(err) => return Err(err.into_command_error(false)),
                                }
                                vault
                                    .read_legacy_secret(&profile_id)
                                    .map_err(|e| e.into_command_error(false))?
                                    .unwrap_or_default()
                            }
                        }
                        Some(SecretStorageState::Deleted) | None => SecretBundle::default(),
                    }
                } else {
                    SecretBundle::default()
                };

                let compatible_existing = match old_binding.as_ref() {
                    Some(ob) => filter_secrets_by_target_compatibility(
                        existing_bundle,
                        ob,
                        &new_binding,
                    ),
                    None => SecretBundle::default(),
                };

                let final_bundle = if input.save_secrets {
                    merge_secret_bundles(
                        extracted.incoming_secrets,
                        compatible_existing,
                        extracted.secret_applicability,
                    )
                } else {
                    SecretBundle::default()
                };

                saved.has_saved_password = input.save_secrets && final_bundle.password.is_some();
                saved.has_saved_ssh_password =
                    input.save_secrets && final_bundle.ssh_password.is_some();
                saved.has_saved_ssh_passphrase =
                    input.save_secrets && final_bundle.ssh_passphrase.is_some();
                saved.has_saved_client_key_password =
                    input.save_secrets && final_bundle.client_key_password.is_some();

                if let Some(idx) = existing_idx {
                    data.profiles[idx] = saved.clone();
                } else {
                    data.profiles.push(saved.clone());
                }
                sort_folders(&mut data.folders);
                sort_profiles(&mut data.profiles);

                if input.save_secrets && !final_bundle.is_empty() {
                    let key = match loaded_key {
                        Some(k) => k,
                        None => vault
                            .ensure_master_key_for_write(dir, has_other_migrated)
                            .map_err(|e| e.into_command_error(false))?,
                    };
                    let mut dec = match loaded_vault {
                        Some(v) => v,
                        None => match vault
                            .read_vault_file(dir, &key)
                            .map_err(|e| e.into_command_error(false))?
                        {
                            Some(v) => v,
                            None if has_other_migrated => {
                                return Err(VaultError::MissingVaultFileForMigratedProfiles
                                    .into_command_error(false));
                            }
                            None => DecryptedVault {
                                vault_id: generate_random_id_16()
                                    .map_err(|e| e.into_command_error(false))?,
                                generation: 0,
                                payload: VaultPayload::default(),
                            },
                        },
                    };

                    dec.payload.entries.insert(
                        profile_id.clone(),
                        VaultEntry {
                            secrets: final_bundle,
                            target: Some(new_binding),
                        },
                    );
                    let next_gen = dec
                        .generation
                        .checked_add(1)
                        .ok_or_else(|| VaultError::GenerationLimitReached.into_command_error(false))?;
                    let secrets_bytes =
                        encrypt_vault_bytes(&key, dec.vault_id, next_gen, &dec.payload)
                            .map_err(|e| e.into_command_error(false))?;

                    let target_state = if had_legacy_entry {
                        SecretStorageState::MigratedPendingCleanup
                    } else {
                        SecretStorageState::Migrated
                    };
                    data.secret_states.insert(profile_id.clone(), target_state);
                    let profiles_bytes = serialize_profiles_file(&data)?;

                    commit_two_files(
                        dir,
                        &file_name,
                        Some(&profiles_bytes),
                        Some(&secrets_bytes),
                        Some((&key, &dec.vault_id, next_gen, &dec.payload)),
                    )?;

                    if had_legacy_entry && vault.delete_legacy_secret(&profile_id).is_ok() {
                        data.secret_states
                            .insert(profile_id.clone(), SecretStorageState::Migrated);
                        let _ = write_profiles_file_atomic(file_path, &data);
                    }
                } else {
                    data.secret_states
                        .insert(profile_id.clone(), SecretStorageState::Deleted);
                    let profiles_bytes = serialize_profiles_file(&data)?;

                    let need_vault_removal = vault_exists_on_disk
                        && matches!(
                            prev_state,
                            Some(
                                SecretStorageState::Migrated
                                    | SecretStorageState::MigratedPendingCleanup
                            )
                        );
                    if need_vault_removal {
                        let key = match loaded_key {
                            Some(k) => k,
                            None => vault
                                .load_master_key(dir)
                                .map_err(|e| e.into_command_error(false))?,
                        };
                        let mut dec = match loaded_vault {
                            Some(v) => v,
                            None => vault
                                .read_vault_file(dir, &key)
                                .map_err(|e| e.into_command_error(false))?
                                .ok_or_else(|| {
                                    VaultError::MissingVaultFileForMigratedProfiles
                                        .into_command_error(false)
                                })?,
                        };
                        if dec.payload.entries.remove(&profile_id).is_some() {
                            let next_gen = dec.generation.checked_add(1).ok_or_else(|| {
                                VaultError::GenerationLimitReached.into_command_error(false)
                            })?;
                            let secrets_bytes =
                                encrypt_vault_bytes(&key, dec.vault_id, next_gen, &dec.payload)
                                    .map_err(|e| e.into_command_error(false))?;
                            commit_two_files(
                                dir,
                                &file_name,
                                Some(&profiles_bytes),
                                Some(&secrets_bytes),
                                Some((&key, &dec.vault_id, next_gen, &dec.payload)),
                            )?;
                        } else {
                            write_atomic_0600(file_path, &profiles_bytes)?;
                        }
                    } else {
                        write_atomic_0600(file_path, &profiles_bytes)?;
                    }

                    if had_legacy_entry {
                        // `connections.json` already persisted `Deleted` so old credentials can never
                        // resurrect even if legacy cleanup fails, while returning any deletion error.
                        vault
                            .delete_legacy_secret(&profile_id)
                            .map_err(|e| e.into_command_error(false))?;
                    }
                }

                Ok(saved)
            }
            SecretBackendMode::Direct(secrets) => {
                let final_bundle = if input.save_secrets {
                    let existing_bundle = if input.keep_existing_secrets && same_engine {
                        let raw = secrets.get(&profile_id)?.unwrap_or_default();
                        match old_binding.as_ref() {
                            Some(ob) => {
                                filter_secrets_by_target_compatibility(raw, ob, &new_binding)
                            }
                            None => raw,
                        }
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
                    secrets.set(&profile_id, &final_bundle)?;
                    if is_new {
                        wrote_keychain_for_new = true;
                    }
                } else {
                    secrets.delete(&profile_id)?;
                }

                saved.has_saved_password = input.save_secrets && final_bundle.password.is_some();
                saved.has_saved_ssh_password =
                    input.save_secrets && final_bundle.ssh_password.is_some();
                saved.has_saved_ssh_passphrase =
                    input.save_secrets && final_bundle.ssh_passphrase.is_some();
                saved.has_saved_client_key_password =
                    input.save_secrets && final_bundle.client_key_password.is_some();

                if let Some(idx) = existing_idx {
                    data.profiles[idx] = saved.clone();
                } else {
                    data.profiles.push(saved.clone());
                }
                sort_folders(&mut data.folders);
                sort_profiles(&mut data.profiles);

                if let Err(err) = write_profiles_file_atomic(file_path, &data) {
                    if wrote_keychain_for_new {
                        let _ = secrets.delete(&profile_id);
                    }
                    return Err(err);
                }

                Ok(saved)
            }
        }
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

        let (dir, file_name) = profiles_dir_and_name(file_path)?;
        let _flock = ProcessFileLock::acquire(dir)?;
        recover_pending_commit(dir, &file_name)?;

        let mut data = read_profiles_file(file_path)?;
        let existing_profile = data.profiles.iter().find(|p| p.id == trimmed).cloned();

        match &self.backend {
            SecretBackendMode::Vault(vault) => {
                let prev_state = existing_profile
                    .as_ref()
                    .map(|p| effective_secret_state(p, &data.secret_states))
                    .or_else(|| data.secret_states.get(trimmed).copied());
                let had_legacy = matches!(
                    prev_state,
                    Some(SecretStorageState::LegacyOnly | SecretStorageState::MigratedPendingCleanup)
                );
                let vault_exists = fs::symlink_metadata(dir.join(VAULT_FILE_NAME)).is_ok();

                if matches!(prev_state, Some(SecretStorageState::LegacyOnly)) {
                    // Delete legacy Keychain item first; if Keychain is locked/canceled, keep profile so user can retry.
                    vault
                        .delete_legacy_secret(trimmed)
                        .map_err(|e| e.into_command_error(false))?;
                }

                let before_len = data.profiles.len();
                data.profiles.retain(|p| p.id != trimmed);
                let state_removed = data.secret_states.remove(trimmed).is_some();
                let profiles_changed = data.profiles.len() != before_len || state_removed;
                if profiles_changed {
                    sort_folders(&mut data.folders);
                    sort_profiles(&mut data.profiles);
                }

                let should_check_vault = vault_exists
                    && matches!(
                        prev_state,
                        Some(
                            SecretStorageState::Migrated
                                | SecretStorageState::MigratedPendingCleanup
                        )
                    );

                if should_check_vault {
                    let key = vault
                        .load_master_key(dir)
                        .map_err(|e| e.into_command_error(false))?;
                    let mut dec = vault
                        .read_vault_file(dir, &key)
                        .map_err(|e| e.into_command_error(false))?
                        .ok_or_else(|| {
                            VaultError::MissingVaultFileForMigratedProfiles
                                .into_command_error(false)
                        })?;
                    let removed_from_vault = dec.payload.entries.remove(trimmed).is_some();
                    if removed_from_vault {
                        let next_gen = dec.generation.checked_add(1).ok_or_else(|| {
                            VaultError::GenerationLimitReached.into_command_error(false)
                        })?;
                        let secrets_bytes =
                            encrypt_vault_bytes(&key, dec.vault_id, next_gen, &dec.payload)
                                .map_err(|e| e.into_command_error(false))?;
                        let profiles_bytes = if profiles_changed {
                            Some(serialize_profiles_file(&data)?)
                        } else {
                            None
                        };
                        commit_two_files(
                            dir,
                            &file_name,
                            profiles_bytes.as_deref(),
                            Some(&secrets_bytes),
                            Some((&key, &dec.vault_id, next_gen, &dec.payload)),
                        )?;
                    } else if profiles_changed {
                        write_profiles_file_atomic(file_path, &data)?;
                    }
                } else if profiles_changed {
                    write_profiles_file_atomic(file_path, &data)?;
                }

                if had_legacy && !matches!(prev_state, Some(SecretStorageState::LegacyOnly)) {
                    vault
                        .delete_legacy_secret(trimmed)
                        .map_err(|e| e.into_command_error(false))?;
                }
                Ok(())
            }
            SecretBackendMode::Direct(secrets) => {
                let before_len = data.profiles.len();
                data.profiles.retain(|p| p.id != trimmed);
                if data.profiles.len() != before_len {
                    sort_folders(&mut data.folders);
                    sort_profiles(&mut data.profiles);
                    write_profiles_file_atomic(file_path, &data)?;
                }
                secrets.delete(trimmed)?;
                Ok(())
            }
        }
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

        let (mut profile, stored_bundle, bound_target) =
            self.resolve_stored_secrets_for_profile(file_path, trimmed, true)?;

        if let Some(bound) = bound_target {
            let actual = SecretTargetBinding::from_profile(&profile);
            if bound != actual {
                return Err(CommandError::auth(
                    None,
                    "저장된 연결 대상(호스트·포트·TLS·SSH 설정)이 암호화된 자격 증명과 일치하지 않습니다. 연결 편집에서 설정을 확인하고 비밀번호를 다시 저장해 주세요.",
                    true,
                ));
            }
        }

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

        let profile_opt = {
            let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
            let (dir, file_name) = profiles_dir_and_name(file_path)?;
            if dir.exists() && has_pending_commit(dir) {
                let _flock = ProcessFileLock::acquire(dir)?;
                recover_pending_commit(dir, &file_name)?;
            }
            let data = read_profiles_file(file_path)?;
            data.profiles.into_iter().find(|p| p.id == trimmed_id)
        };
        let Some(profile) = profile_opt else {
            return Ok(input);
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

        let Ok(candidate_extracted) = extract_profile_and_secrets(&input) else {
            return Ok(input);
        };
        let candidate_binding = binding_from_draft(&candidate_extracted.draft);
        let profile_binding = SecretTargetBinding::from_profile(&profile);

        let any_compatible = profile_binding.db_secret_compatible_with(&candidate_binding)
            || profile_binding.ssh_secret_compatible_with(&candidate_binding)
            || profile_binding.client_key_secret_compatible_with(&candidate_binding);
        if !any_compatible {
            return Ok(input);
        }

        let (fresh_profile, stored, bound_target) =
            self.resolve_stored_secrets_for_profile(file_path, trimmed_id, false)?;
        let fresh_binding = SecretTargetBinding::from_profile(&fresh_profile);
        if let Some(bound) = bound_target {
            if bound != fresh_binding {
                return Err(CommandError::auth(
                    None,
                    "저장된 연결 대상(호스트·포트·TLS·SSH 설정)이 암호화된 자격 증명과 일치하지 않습니다. 연결 편집에서 설정을 확인하고 비밀번호를 다시 저장해 주세요.",
                    false,
                ));
            }
        }
        let filtered =
            filter_secrets_by_target_compatibility(stored, &fresh_binding, &candidate_binding);
        Ok(merge_secrets_into_connect_input(input, &filtered))
    }

    fn resolve_stored_secrets_for_profile(
        &self,
        file_path: &Path,
        profile_id: &str,
        disconnected_on_error: bool,
    ) -> Result<(SavedConnectionProfile, SecretBundle, Option<SecretTargetBinding>), CommandError>
    {
        let (dir, file_name) = profiles_dir_and_name(file_path)?;

        // Fast snapshot check: release the profile lock BEFORE blocking macOS Keychain IPC
        // on the already-migrated path so folder/layout operations never stall.
        let (profile, state) = {
            let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
            if dir.exists() && has_pending_commit(dir) {
                let _flock = ProcessFileLock::acquire(dir)?;
                recover_pending_commit(dir, &file_name)?;
            }
            let data = read_profiles_file(file_path)?;
            let profile = data
                .profiles
                .iter()
                .find(|p| p.id == profile_id)
                .cloned()
                .ok_or_else(|| {
                    CommandError::validation(
                        "저장된 연결 프로필을 찾을 수 없습니다.",
                        disconnected_on_error,
                    )
                })?;
            let state = effective_secret_state(&profile, &data.secret_states);
            (profile, state)
        };

        if !profile.save_secrets || !profile.has_any_saved_secret() {
            return Ok((profile, SecretBundle::default(), None));
        }

        match &self.backend {
            SecretBackendMode::Direct(secrets) => {
                let stored = secrets.get(&profile.id)?.unwrap_or_default();
                Ok((profile, stored, None))
            }
            SecretBackendMode::Vault(vault) => match state {
                SecretStorageState::Deleted => Ok((profile, SecretBundle::default(), None)),
                SecretStorageState::Migrated | SecretStorageState::MigratedPendingCleanup => {
                    let key = vault
                        .load_master_key(dir)
                        .map_err(|e| e.into_command_error(disconnected_on_error))?;

                    let (fresh_profile, fresh_state, entry_opt) = {
                        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
                        let _flock = ProcessFileLock::acquire(dir)?;
                        recover_pending_commit(dir, &file_name)?;
                        let data = read_profiles_file(file_path)?;
                        let fresh_profile = data
                            .profiles
                            .iter()
                            .find(|p| p.id == profile_id)
                            .cloned()
                            .ok_or_else(|| {
                                CommandError::validation(
                                    "저장된 연결 프로필을 찾을 수 없습니다.",
                                    disconnected_on_error,
                                )
                            })?;
                        let fresh_state =
                            effective_secret_state(&fresh_profile, &data.secret_states);
                        if !fresh_profile.save_secrets
                            || !fresh_profile.has_any_saved_secret()
                            || fresh_state == SecretStorageState::Deleted
                        {
                            return Ok((fresh_profile, SecretBundle::default(), None));
                        }
                        let dec = vault
                            .read_vault_file(dir, &key)
                            .map_err(|e| e.into_command_error(disconnected_on_error))?
                            .ok_or_else(|| {
                                VaultError::MissingVaultFileForMigratedProfiles
                                    .into_command_error(disconnected_on_error)
                            })?;
                        let entry = dec.payload.entries.get(profile_id).cloned();
                        (fresh_profile, fresh_state, entry)
                    };

                    let Some(entry) = entry_opt else {
                        // Never silently fall back to legacy Keychain for a migrated profile.
                        return Err(CommandError::auth(
                            None,
                            "암호화 볼트(secrets.enc)에서 해당 프로필의 자격 증명을 찾을 수 없습니다. 연결 편집에서 비밀번호를 다시 저장해 주세요.",
                            disconnected_on_error,
                        ));
                    };

                    if fresh_state == SecretStorageState::MigratedPendingCleanup
                        && vault.delete_legacy_secret(profile_id).is_ok()
                    {
                        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
                        if let Ok(_flock) = ProcessFileLock::acquire(dir) {
                            let _ = recover_pending_commit(dir, &file_name);
                            if let Ok(mut data) = read_profiles_file(file_path) {
                                if data.secret_states.get(profile_id)
                                    == Some(&SecretStorageState::MigratedPendingCleanup)
                                {
                                    data.secret_states.insert(
                                        profile_id.to_owned(),
                                        SecretStorageState::Migrated,
                                    );
                                    let _ = write_profiles_file_atomic(file_path, &data);
                                }
                            }
                        }
                    }

                    Ok((fresh_profile, entry.secrets.clone(), entry.target.clone()))
                }
                SecretStorageState::LegacyOnly => {
                    // Lazy migration serialized under the cross-process lock.
                    let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
                    let _flock = ProcessFileLock::acquire(dir)?;
                    recover_pending_commit(dir, &file_name)?;
                    let mut data = read_profiles_file(file_path)?;
                    let fresh_profile = data
                        .profiles
                        .iter()
                        .find(|p| p.id == profile_id)
                        .cloned()
                        .ok_or_else(|| {
                            CommandError::validation(
                                "저장된 연결 프로필을 찾을 수 없습니다.",
                                disconnected_on_error,
                            )
                        })?;
                    let cur_state = effective_secret_state(&fresh_profile, &data.secret_states);
                    if !fresh_profile.save_secrets
                        || !fresh_profile.has_any_saved_secret()
                        || cur_state == SecretStorageState::Deleted
                    {
                        return Ok((fresh_profile, SecretBundle::default(), None));
                    }

                    // If another thread/process migrated this profile while waiting for the lock:
                    if matches!(
                        cur_state,
                        SecretStorageState::Migrated | SecretStorageState::MigratedPendingCleanup
                    ) {
                        let key = vault
                            .load_master_key(dir)
                            .map_err(|e| e.into_command_error(disconnected_on_error))?;
                        let dec = vault
                            .read_vault_file(dir, &key)
                            .map_err(|e| e.into_command_error(disconnected_on_error))?
                            .ok_or_else(|| {
                                VaultError::MissingVaultFileForMigratedProfiles
                                    .into_command_error(disconnected_on_error)
                            })?;
                        let entry = dec.payload.entries.get(profile_id).cloned().ok_or_else(|| {
                            CommandError::auth(
                                None,
                                "암호화 볼트(secrets.enc)에서 해당 프로필의 자격 증명을 찾을 수 없습니다. 연결 편집에서 비밀번호를 다시 저장해 주세요.",
                                disconnected_on_error,
                            )
                        })?;
                        return Ok((fresh_profile, entry.secrets.clone(), entry.target.clone()));
                    }

                    let vault_exists = fs::symlink_metadata(dir.join(VAULT_FILE_NAME)).is_ok();
                    let has_migrated = any_migrated_profile_except(&data, None);
                    let mut existing_key: Option<zeroize::Zeroizing<[u8; 32]>> = None;
                    let mut existing_vault: Option<DecryptedVault> = None;

                    if vault_exists {
                        // Validate vault health FIRST before touching legacy Keychain.
                        let key = vault
                            .load_master_key(dir)
                            .map_err(|e| e.into_command_error(disconnected_on_error))?;
                        let dec = vault
                            .read_vault_file(dir, &key)
                            .map_err(|e| e.into_command_error(disconnected_on_error))?
                            .ok_or_else(|| {
                                VaultError::MissingVaultFileForMigratedProfiles
                                    .into_command_error(disconnected_on_error)
                            })?;
                        // Downgrade-and-return guard: if vault already holds this profile, use it
                        // rather than re-importing potentially stale legacy Keychain data.
                        if let Some(entry) = dec.payload.entries.get(profile_id).cloned() {
                            data.secret_states
                                .insert(profile_id.to_owned(), SecretStorageState::Migrated);
                            let _ = write_profiles_file_atomic(file_path, &data);
                            return Ok((fresh_profile, entry.secrets.clone(), entry.target.clone()));
                        }
                        existing_key = Some(key);
                        existing_vault = Some(dec);
                    } else {
                        if has_migrated {
                            return Err(VaultError::MissingVaultFileForMigratedProfiles
                                .into_command_error(disconnected_on_error));
                        }
                        // Fail closed before prompting legacy Keychain if master key is denied/corrupted.
                        match vault.load_master_key(dir) {
                            Ok(key) => existing_key = Some(key),
                            Err(VaultError::Keychain(KeychainError::NoEntry)) => {}
                            Err(err) => return Err(err.into_command_error(disconnected_on_error)),
                        }
                    }

                    let legacy_opt = vault
                        .read_legacy_secret(profile_id)
                        .map_err(|e| e.into_command_error(disconnected_on_error))?;
                    let Some(legacy_bundle) = legacy_opt else {
                        return Ok((fresh_profile, SecretBundle::default(), None));
                    };

                    let key = match existing_key {
                        Some(k) => k,
                        None => vault
                            .ensure_master_key_for_write(dir, has_migrated)
                            .map_err(|e| e.into_command_error(disconnected_on_error))?,
                    };
                    let mut dec = match existing_vault {
                        Some(v) => v,
                        None => DecryptedVault {
                            vault_id: generate_random_id_16()
                                .map_err(|e| e.into_command_error(disconnected_on_error))?,
                            generation: 0,
                            payload: VaultPayload::default(),
                        },
                    };

                    let binding = SecretTargetBinding::from_profile(&fresh_profile);
                    dec.payload.entries.insert(
                        profile_id.to_owned(),
                        VaultEntry {
                            secrets: legacy_bundle.clone(),
                            target: Some(binding.clone()),
                        },
                    );
                    let next_gen = dec.generation.checked_add(1).ok_or_else(|| {
                        VaultError::GenerationLimitReached.into_command_error(disconnected_on_error)
                    })?;
                    let secrets_bytes =
                        encrypt_vault_bytes(&key, dec.vault_id, next_gen, &dec.payload)
                            .map_err(|e| e.into_command_error(disconnected_on_error))?;

                    data.secret_states.insert(
                        profile_id.to_owned(),
                        SecretStorageState::MigratedPendingCleanup,
                    );
                    let profiles_bytes = serialize_profiles_file(&data)?;

                    commit_two_files(
                        dir,
                        &file_name,
                        Some(&profiles_bytes),
                        Some(&secrets_bytes),
                        Some((&key, &dec.vault_id, next_gen, &dec.payload)),
                    )?;

                    // Delete legacy entry after verified vault commit; if cleanup fails,
                    // keep `MigratedPendingCleanup` so future connects retry cleanup without losing secrets.
                    if vault.delete_legacy_secret(profile_id).is_ok() {
                        data.secret_states
                            .insert(profile_id.to_owned(), SecretStorageState::Migrated);
                        let _ = write_profiles_file_atomic(file_path, &data);
                    }

                    Ok((fresh_profile, legacy_bundle, Some(binding)))
                }
            },
        }
    }
}

fn effective_secret_state(
    profile: &SavedConnectionProfile,
    secret_states: &BTreeMap<String, SecretStorageState>,
) -> SecretStorageState {
    if let Some(&state) = secret_states.get(&profile.id) {
        return state;
    }
    if profile.save_secrets && profile.has_any_saved_secret() {
        SecretStorageState::LegacyOnly
    } else {
        SecretStorageState::Deleted
    }
}

fn any_migrated_profile_except(data: &ProfilesFile, exclude_id: Option<&str>) -> bool {
    data.profiles.iter().any(|p| {
        if exclude_id.is_some_and(|ex| ex == p.id) {
            return false;
        }
        matches!(
            data.secret_states.get(&p.id),
            Some(SecretStorageState::Migrated | SecretStorageState::MigratedPendingCleanup)
        )
    })
}

fn profiles_dir_and_name(file_path: &Path) -> Result<(&Path, String), CommandError> {
    let dir = file_path.parent().ok_or_else(|| {
        CommandError::validation("연결 저장 경로가 올바르지 않습니다.", false)
    })?;
    let name = file_path
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty())
        .ok_or_else(|| {
            CommandError::validation("연결 저장 파일 이름이 올바르지 않습니다.", false)
        })?;
    Ok((dir, name.to_owned()))
}

fn binding_from_draft(draft: &ProfileDraft) -> SecretTargetBinding {
    let ssh = draft.ssh_tunnel.as_ref();
    SecretTargetBinding {
        engine: draft.engine,
        host: draft.host.clone(),
        port: draft.port,
        user: draft.user.clone(),
        username: draft.username.clone(),
        ssl_mode: draft.ssl_mode.clone(),
        tls: draft.tls,
        tls_verify: draft.tls_verify,
        ssh_host: ssh.map(|t| t.host.clone()),
        ssh_port: ssh.map(|t| t.port),
        ssh_user: ssh.map(|t| t.user.clone()),
        ssh_auth_mode: ssh.map(|t| t.auth_mode),
        ssh_strict_host_key_check: ssh.map(|t| t.strict_host_key_check),
        client_key_path: draft
            .ssl_certs
            .as_ref()
            .and_then(|c| c.client_key_path.clone()),
    }
}

fn filter_secrets_by_target_compatibility(
    bundle: SecretBundle,
    source: &SecretTargetBinding,
    candidate: &SecretTargetBinding,
) -> SecretBundle {
    let db_ok = source.db_secret_compatible_with(candidate);
    let ssh_ok = source.ssh_secret_compatible_with(candidate);
    let key_ok = source.client_key_secret_compatible_with(candidate);
    SecretBundle {
        password: if db_ok { bundle.password.clone() } else { None },
        ssh_password: if ssh_ok {
            bundle.ssh_password.clone()
        } else {
            None
        },
        ssh_passphrase: if ssh_ok {
            bundle.ssh_passphrase.clone()
        } else {
            None
        },
        client_key_password: if key_ok {
            bundle.client_key_password.clone()
        } else {
            None
        },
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
    let meta = match fs::symlink_metadata(file_path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(ProfilesFile {
                version: PROFILES_FILE_VERSION,
                folders: Vec::new(),
                profiles: Vec::new(),
                secret_states: BTreeMap::new(),
            });
        }
        Err(_) => {
            return Err(CommandError::validation(
                "저장된 연결 목록 파일(connections.json)을 읽지 못했습니다. 파일 권한을 확인하세요.",
                false,
            ));
        }
    };
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err(CommandError::validation(
            "저장된 연결 목록 파일(connections.json)이 심볼릭 링크이거나 일반 파일이 아닙니다.",
            false,
        ));
    }
    if meta.len() > MAX_PROFILES_FILE_BYTES {
        return Err(CommandError::validation(
            "저장된 연결 목록 파일(connections.json) 크기가 허용 한도를 초과했습니다.",
            false,
        ));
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
            secret_states: BTreeMap::new(),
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
            secret_states: BTreeMap::new(),
        });
    }
    Err(CommandError::validation(
        "저장된 연결 목록 파일(connections.json) 형식이 올바르지 않습니다.",
        false,
    ))
}

fn serialize_profiles_file(data: &ProfilesFile) -> Result<Vec<u8>, CommandError> {
    let payload = ProfilesFile {
        version: PROFILES_FILE_VERSION,
        folders: data.folders.clone(),
        profiles: data.profiles.clone(),
        secret_states: data.secret_states.clone(),
    };
    serde_json::to_vec_pretty(&payload).map_err(|_| {
        CommandError::validation("연결 목록을 직렬화하지 못했습니다.", false)
    })
}

fn write_profiles_file_atomic(
    file_path: &Path,
    data: &ProfilesFile,
) -> Result<(), CommandError> {
    let json = serialize_profiles_file(data)?;
    write_atomic_0600(file_path, &json)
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
            let vault = VaultManager::new_system_with_service(service);
            let store = ProfileStore::with_vault_manager(vault.clone());

            // Guard cleanup even on panic
            struct CleanupGuard {
                dir: PathBuf,
                vault: VaultManager,
                ids: StdMutex<Vec<String>>,
            }
            impl Drop for CleanupGuard {
                fn drop(&mut self) {
                    if let Ok(ids) = self.ids.lock() {
                        for id in ids.iter() {
                            let _ = self.vault.delete_legacy_secret(id);
                        }
                    }
                    let _ = self.vault.delete_master_key_for_test(&self.dir);
                    let _ = fs::remove_dir_all(&self.dir);
                }
            }
            let cleanup = CleanupGuard {
                dir: dir.clone(),
                vault: vault.clone(),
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
            let restarted_store = ProfileStore::with_vault_manager(vault.clone());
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

            // 4. Delete saved profile and verify vault entry is removed cleanly
            restarted_store.delete(&file, &saved_pg.id).unwrap();
            assert!(restarted_store.list(&file).unwrap().is_empty());
            let key = vault.load_master_key(&dir).unwrap();
            let dec = vault.read_vault_file(&dir, &key).unwrap().unwrap();
            assert!(!dec.payload.entries.contains_key(&saved_pg.id));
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

    #[derive(Default)]
    struct MockKeychainBackend {
        entries: StdMutex<HashMap<(String, String), Vec<u8>>>,
        fail_get_for_service: StdMutex<HashMap<String, KeychainError>>,
        fail_create_for_service: StdMutex<HashMap<String, KeychainError>>,
        fail_delete_for_service: StdMutex<HashMap<String, KeychainError>>,
        create_calls: std::sync::atomic::AtomicUsize,
        legacy_get_calls: std::sync::atomic::AtomicUsize,
        vault_get_calls: std::sync::atomic::AtomicUsize,
    }

    impl MockKeychainBackend {
        fn insert_raw(&self, service: &str, account: &str, value: Vec<u8>) {
            self.entries
                .lock()
                .unwrap()
                .insert((service.to_owned(), account.to_owned()), value);
        }

        fn remove_raw(&self, service: &str, account: &str) -> Option<Vec<u8>> {
            self.entries
                .lock()
                .unwrap()
                .remove(&(service.to_owned(), account.to_owned()))
        }

        fn contains(&self, service: &str, account: &str) -> bool {
            self.entries
                .lock()
                .unwrap()
                .contains_key(&(service.to_owned(), account.to_owned()))
        }

        fn entry_count(&self) -> usize {
            self.entries.lock().unwrap().len()
        }

        fn set_fail_get(&self, service: &str, err: Option<KeychainError>) {
            let mut map = self.fail_get_for_service.lock().unwrap();
            match err {
                Some(e) => {
                    map.insert(service.to_owned(), e);
                }
                None => {
                    map.remove(service);
                }
            }
        }

        fn set_fail_delete(&self, service: &str, err: Option<KeychainError>) {
            let mut map = self.fail_delete_for_service.lock().unwrap();
            match err {
                Some(e) => {
                    map.insert(service.to_owned(), e);
                }
                None => {
                    map.remove(service);
                }
            }
        }
    }

    impl vault::KeychainBackend for MockKeychainBackend {
        fn get_secret(
            &self,
            service: &str,
            account: &str,
        ) -> Result<zeroize::Zeroizing<Vec<u8>>, KeychainError> {
            if service.ends_with(".vault") {
                self.vault_get_calls.fetch_add(1, Ordering::SeqCst);
            } else {
                self.legacy_get_calls.fetch_add(1, Ordering::SeqCst);
            }
            if let Some(err) = self.fail_get_for_service.lock().unwrap().get(service).cloned() {
                return Err(err);
            }
            let guard = self.entries.lock().unwrap();
            guard
                .get(&(service.to_owned(), account.to_owned()))
                .cloned()
                .map(zeroize::Zeroizing::new)
                .ok_or(KeychainError::NoEntry)
        }

        fn create_secret_only(
            &self,
            service: &str,
            account: &str,
            secret: &[u8],
        ) -> Result<(), KeychainError> {
            self.create_calls.fetch_add(1, Ordering::SeqCst);
            if let Some(err) = self
                .fail_create_for_service
                .lock()
                .unwrap()
                .get(service)
                .cloned()
            {
                return Err(err);
            }
            let mut guard = self.entries.lock().unwrap();
            let key = (service.to_owned(), account.to_owned());
            if guard.contains_key(&key) {
                return Err(KeychainError::DuplicateItem);
            }
            guard.insert(key, secret.to_vec());
            Ok(())
        }

        fn delete_secret(&self, service: &str, account: &str) -> Result<(), KeychainError> {
            if let Some(err) = self
                .fail_delete_for_service
                .lock()
                .unwrap()
                .get(service)
                .cloned()
            {
                return Err(err);
            }
            self.entries
                .lock()
                .unwrap()
                .remove(&(service.to_owned(), account.to_owned()));
            Ok(())
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn pg_save_input(
        id: Option<&str>,
        name: &str,
        host: &str,
        port: u16,
        password: Option<&str>,
        ssl_mode: &str,
        save_secrets: bool,
        keep_existing_secrets: bool,
    ) -> SaveConnectionInput {
        SaveConnectionInput {
            id: id.map(str::to_owned),
            name: Some(name.to_owned()),
            folder_id: None,
            connect_input: ConnectInput::Postgres(PostgresConnectInput::Params {
                host: host.to_owned(),
                port: Some(port),
                database: Some("appdb".to_owned()),
                user: "dbuser".to_owned(),
                password: password.map(str::to_owned),
                ssl_mode: Some(ssl_mode.to_owned()),
                ssh_tunnel: None,
                ssl_certs: None,
            }),
            save_secrets,
            keep_existing_secrets,
        }
    }

    #[test]
    fn vault_single_master_key_for_multiple_profiles_enforces_permissions_and_zero_plaintext() {
        let (dir, file) = temp_profiles_path("vault-single-key");
        let kc = Arc::new(MockKeychainBackend::default());
        let svc = "org.dbgate.test.single";
        let vault_svc = format!("{svc}.vault");
        let store = ProfileStore::with_keychain_backend(Arc::clone(&kc) as Arc<dyn vault::KeychainBackend>, svc);

        let mut saved_ids = Vec::new();
        // Including a profile literally named "master-key-v1" to verify zero account-name collision!
        let ids: [Option<&str>; 5] = [Some("master-key-v1"), None, None, None, None];
        for (i, custom_id) in ids.iter().enumerate() {
            let pw = format!("SuperSecretDBPass#{i}!");
            let saved = store
                .save(
                    &file,
                    &pg_save_input(
                        *custom_id,
                        &format!("Prod DB {i}"),
                        &format!("db{i}.internal"),
                        5432 + i as u16,
                        Some(&pw),
                        "verify-full",
                        true,
                        false,
                    ),
                )
                .unwrap();
            saved_ids.push((saved.id, pw));
        }

        // Only ONE single Keychain item exists across all 5 DB profiles!
        assert_eq!(kc.entry_count(), 1);
        assert!(kc.contains(&vault_svc, "master-key-v1"));
        assert_eq!(kc.create_calls.load(Ordering::SeqCst), 1);

        // Verify directory 0700 and secrets.enc 0600 + zero plaintext leakage in both files
        let vault_path = dir.join(VAULT_FILE_NAME);
        let vault_bytes_1 = fs::read(&vault_path).unwrap();
        let profiles_text = fs::read_to_string(&file).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir_mode = fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
            let vault_mode = fs::metadata(&vault_path).unwrap().permissions().mode() & 0o777;
            let conn_mode = fs::metadata(&file).unwrap().permissions().mode() & 0o777;
            assert_eq!(dir_mode, 0o700);
            assert_eq!(vault_mode, 0o600);
            assert_eq!(conn_mode, 0o600);
        }
        for (_, pw) in &saved_ids {
            assert!(!profiles_text.contains(pw));
            assert!(!vault_bytes_1.windows(pw.len()).any(|w| w == pw.as_bytes()));
        }

        // Generation is 5 after 5 writes; another write increments generation to 6 with a fresh nonce
        let gen_1 = u64::from_be_bytes(vault_bytes_1[44..52].try_into().unwrap());
        let nonce_1 = vault_bytes_1[52..64].to_vec();
        assert_eq!(gen_1, 5);

        store
            .save(
                &file,
                &pg_save_input(
                    Some(&saved_ids[0].0),
                    "Prod DB 0 Renamed",
                    "db0.internal",
                    5432,
                    Some("SuperSecretDBPass#0!"),
                    "verify-full",
                    true,
                    false,
                ),
            )
            .unwrap();
        let vault_bytes_2 = fs::read(&vault_path).unwrap();
        let gen_2 = u64::from_be_bytes(vault_bytes_2[44..52].try_into().unwrap());
        let nonce_2 = vault_bytes_2[52..64].to_vec();
        assert_eq!(gen_2, 6);
        assert_ne!(nonce_1, nonce_2, "every write must generate a fresh 96-bit nonce");

        // Fresh store instance (simulating restart) resolves all 5 profiles cleanly
        let restarted = ProfileStore::with_keychain_backend(
            Arc::clone(&kc) as Arc<dyn vault::KeychainBackend>,
            svc,
        );
        for (id, expected_pw) in &saved_ids {
            let ConnectInput::Postgres(PostgresConnectInput::Params { password, .. }) =
                restarted.prepare_connect(&file, id, None).unwrap()
            else {
                panic!("expected postgres");
            };
            assert_eq!(password.as_deref(), Some(expected_pw.as_str()));
        }
        assert_eq!(kc.create_calls.load(Ordering::SeqCst), 1);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn vault_canceled_locked_and_denied_keychain_preserve_files_and_never_create_key() {
        let (dir, file) = temp_profiles_path("vault-cancel-lock");
        let kc = Arc::new(MockKeychainBackend::default());
        let svc = "org.dbgate.test.cancel";
        let vault_svc = format!("{svc}.vault");
        let store = ProfileStore::with_keychain_backend(Arc::clone(&kc) as Arc<dyn vault::KeychainBackend>, svc);

        let saved = store
            .save(
                &file,
                &pg_save_input(None, "Primary", "db.local", 5432, Some("KeepMe!"), "require", true, false),
            )
            .unwrap();
        let orig_vault = fs::read(dir.join(VAULT_FILE_NAME)).unwrap();
        let orig_conn = fs::read(&file).unwrap();

        for injected in [
            KeychainError::UserCanceled,
            KeychainError::LockedOrUnavailable,
            KeychainError::AccessDenied,
        ] {
            kc.set_fail_get(&vault_svc, Some(injected));
            let err_conn = store.prepare_connect(&file, &saved.id, None).unwrap_err();
            assert_eq!(err_conn.kind, ErrorKind::Auth);
            let err_save = store
                .save(
                    &file,
                    &pg_save_input(None, "Second", "db2.local", 5432, Some("Other!"), "require", true, false),
                )
                .unwrap_err();
            assert_eq!(err_save.kind, ErrorKind::Auth);
            let err_del = store.delete(&file, &saved.id).unwrap_err();
            assert_eq!(err_del.kind, ErrorKind::Auth);

            assert_eq!(fs::read(dir.join(VAULT_FILE_NAME)).unwrap(), orig_vault);
            assert_eq!(fs::read(&file).unwrap(), orig_conn);
            assert_eq!(kc.create_calls.load(Ordering::SeqCst), 1);
        }

        // Clearing the transient Keychain error restores full access immediately
        kc.set_fail_get(&vault_svc, None);
        let ConnectInput::Postgres(PostgresConnectInput::Params { password, .. }) =
            store.prepare_connect(&file, &saved.id, None).unwrap()
        else {
            panic!("expected postgres");
        };
        assert_eq!(password.as_deref(), Some("KeepMe!"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn vault_missing_or_mismatched_master_key_blocks_key_recreation_and_preserves_vault() {
        let (dir, file) = temp_profiles_path("vault-missing-key");
        let kc = Arc::new(MockKeychainBackend::default());
        let svc = "org.dbgate.test.missingkey";
        let vault_svc = format!("{svc}.vault");
        let store = ProfileStore::with_keychain_backend(Arc::clone(&kc) as Arc<dyn vault::KeychainBackend>, svc);

        let saved = store
            .save(
                &file,
                &pg_save_input(None, "Primary", "db.local", 5432, Some("OriginalSecret!"), "require", true, false),
            )
            .unwrap();
        let orig_vault = fs::read(dir.join(VAULT_FILE_NAME)).unwrap();
        let orig_key = kc.remove_raw(&vault_svc, "master-key-v1").unwrap();

        // 1. Missing master key while secrets.enc exists -> MUST NOT create a new master key!
        assert_eq!(
            store.prepare_connect(&file, &saved.id, None).unwrap_err().kind,
            ErrorKind::Auth
        );
        assert_eq!(
            store
                .save(
                    &file,
                    &pg_save_input(None, "New", "db2.local", 5432, Some("New!"), "require", true, false),
                )
                .unwrap_err()
                .kind,
            ErrorKind::Auth
        );
        assert!(!kc.contains(&vault_svc, "master-key-v1"));
        assert_eq!(kc.create_calls.load(Ordering::SeqCst), 1);
        assert_eq!(fs::read(dir.join(VAULT_FILE_NAME)).unwrap(), orig_vault);

        // 2. Wrong master key (backup mismatch) -> KeyMismatch, vault file preserved bit-for-bit
        let wrong_key = vault::encode_master_key(&[0x42u8; 32]);
        kc.insert_raw(&vault_svc, "master-key-v1", wrong_key.to_vec());
        assert_eq!(
            store.prepare_connect(&file, &saved.id, None).unwrap_err().kind,
            ErrorKind::Auth
        );
        assert_eq!(
            store
                .save(
                    &file,
                    &pg_save_input(None, "New", "db2.local", 5432, Some("New!"), "require", true, false),
                )
                .unwrap_err()
                .kind,
            ErrorKind::Auth
        );
        assert_eq!(fs::read(dir.join(VAULT_FILE_NAME)).unwrap(), orig_vault);

        // 3. Restoring original master key immediately decrypts cleanly
        kc.insert_raw(&vault_svc, "master-key-v1", orig_key);
        let ConnectInput::Postgres(PostgresConnectInput::Params { password, .. }) =
            store.prepare_connect(&file, &saved.id, None).unwrap()
        else {
            panic!("expected postgres");
        };
        assert_eq!(password.as_deref(), Some("OriginalSecret!"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn vault_corrupted_ciphertext_header_and_unsafe_mode_fail_closed() {
        let (dir, file) = temp_profiles_path("vault-corrupt");
        let kc = Arc::new(MockKeychainBackend::default());
        let svc = "org.dbgate.test.corrupt";
        let store = ProfileStore::with_keychain_backend(Arc::clone(&kc) as Arc<dyn vault::KeychainBackend>, svc);

        let saved = store
            .save(
                &file,
                &pg_save_input(None, "Primary", "db.local", 5432, Some("IntegrityPw!"), "require", true, false),
            )
            .unwrap();
        let vault_path = dir.join(VAULT_FILE_NAME);
        let orig_vault = fs::read(&vault_path).unwrap();

        // a) Bit-flip in ciphertext
        let mut flipped_ct = orig_vault.clone();
        let last = flipped_ct.len() - 1;
        flipped_ct[last] ^= 0x01;
        fs::write(&vault_path, &flipped_ct).unwrap();
        assert_eq!(
            store.prepare_connect(&file, &saved.id, None).unwrap_err().kind,
            ErrorKind::Auth
        );
        // Save must NOT overwrite corrupted vault
        assert_eq!(
            store
                .save(
                    &file,
                    &pg_save_input(None, "Other", "db2.local", 5432, Some("Pw2!"), "require", true, false),
                )
                .unwrap_err()
                .kind,
            ErrorKind::Auth
        );
        assert_eq!(fs::read(&vault_path).unwrap(), flipped_ct);

        // b) Bit-flip in AAD (generation byte)
        let mut flipped_aad = orig_vault.clone();
        flipped_aad[51] ^= 0x01;
        fs::write(&vault_path, &flipped_aad).unwrap();
        assert_eq!(
            store.prepare_connect(&file, &saved.id, None).unwrap_err().kind,
            ErrorKind::Auth
        );

        // c) Bad magic / format
        let mut bad_magic = orig_vault.clone();
        bad_magic[0] = b'X';
        fs::write(&vault_path, &bad_magic).unwrap();
        assert_eq!(
            store.prepare_connect(&file, &saved.id, None).unwrap_err().kind,
            ErrorKind::Auth
        );

        // d) Unsafe permissions (0644)
        fs::write(&vault_path, &orig_vault).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&vault_path, fs::Permissions::from_mode(0o644)).unwrap();
            assert_eq!(
                store.prepare_connect(&file, &saved.id, None).unwrap_err().kind,
                ErrorKind::Validation
            );
            fs::set_permissions(&vault_path, fs::Permissions::from_mode(0o600)).unwrap();
        }

        // Restored valid file succeeds
        let ConnectInput::Postgres(PostgresConnectInput::Params { password, .. }) =
            store.prepare_connect(&file, &saved.id, None).unwrap()
        else {
            panic!("expected postgres");
        };
        assert_eq!(password.as_deref(), Some("IntegrityPw!"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn vault_two_file_crash_recovery_handles_pre_and_post_commit_crashes() {
        let (dir, file) = temp_profiles_path("vault-crash");
        let kc = Arc::new(MockKeychainBackend::default());
        let svc = "org.dbgate.test.crash";
        let store = ProfileStore::with_keychain_backend(Arc::clone(&kc) as Arc<dyn vault::KeychainBackend>, svc);

        let p_a = store
            .save(
                &file,
                &pg_save_input(None, "A", "a.local", 5432, Some("PassA!"), "require", true, false),
            )
            .unwrap();

        // 1. Simulate crash BEFORE commit marker: stray uncommitted `.next` files must be discarded
        fs::write(dir.join(".connections.json.next"), b"uncommitted-garbage").unwrap();
        fs::write(dir.join(".secrets.enc.next"), b"uncommitted-garbage").unwrap();

        let listed = store.list(&file).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, p_a.id);
        let ConnectInput::Postgres(PostgresConnectInput::Params { password, .. }) =
            store.prepare_connect(&file, &p_a.id, None).unwrap()
        else {
            panic!("expected postgres");
        };
        assert_eq!(password.as_deref(), Some("PassA!"));

        // 2. Simulate crash AFTER commit marker where secrets.enc was renamed but connections.json was NOT yet renamed
        let old_conn_bytes = fs::read(&file).unwrap();
        let p_b = store
            .save(
                &file,
                &pg_save_input(None, "B", "b.local", 5433, Some("PassB!"), "require", true, false),
            )
            .unwrap();
        let new_conn_bytes = fs::read(&file).unwrap();

        // Roll connections.json back to old state, place new connections.json in `.connections.json.next`,
        // and write `.commit-tx.json` as if process died between renaming secrets.enc and connections.json.
        vault::write_atomic_0600(&file, &old_conn_bytes).unwrap();
        vault::write_atomic_0600(&dir.join(".connections.json.next"), &new_conn_bytes).unwrap();
        vault::write_atomic_0600(
            &dir.join(".commit-tx.json"),
            br#"{"profilesFileName":"connections.json","applyProfiles":true,"applySecrets":true}"#,
        )
        .unwrap();

        // Restarting and listing/connecting MUST replay the committed transaction and recover both A and B!
        let restarted = ProfileStore::with_keychain_backend(
            Arc::clone(&kc) as Arc<dyn vault::KeychainBackend>,
            svc,
        );
        let recovered = restarted.list(&file).unwrap();
        assert_eq!(recovered.len(), 2);
        assert!(!dir.join(".commit-tx.json").exists());
        assert!(!dir.join(".connections.json.next").exists());

        let ConnectInput::Postgres(PostgresConnectInput::Params { password: pw_b, .. }) =
            restarted.prepare_connect(&file, &p_b.id, None).unwrap()
        else {
            panic!("expected postgres");
        };
        assert_eq!(pw_b.as_deref(), Some("PassB!"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn vault_write_failure_on_readonly_dir_preserves_last_good_state() {
        let (dir, file) = temp_profiles_path("vault-ro-dir");
        let kc = Arc::new(MockKeychainBackend::default());
        let svc = "org.dbgate.test.ro";
        let store = ProfileStore::with_keychain_backend(Arc::clone(&kc) as Arc<dyn vault::KeychainBackend>, svc);

        let p_a = store
            .save(
                &file,
                &pg_save_input(None, "A", "a.local", 5432, Some("SafePass!"), "require", true, false),
            )
            .unwrap();
        let orig_conn = fs::read(&file).unwrap();
        let orig_vault = fs::read(dir.join(VAULT_FILE_NAME)).unwrap();

        #[cfg(unix)]
        if unsafe { libc::geteuid() } != 0 {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o500)).unwrap();
            let err = store
                .save(
                    &file,
                    &pg_save_input(None, "B", "b.local", 5433, Some("FailPass!"), "require", true, false),
                )
                .unwrap_err();
            assert_eq!(err.kind, ErrorKind::Validation);
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();

            assert_eq!(fs::read(&file).unwrap(), orig_conn);
            assert_eq!(fs::read(dir.join(VAULT_FILE_NAME)).unwrap(), orig_vault);
            let ConnectInput::Postgres(PostgresConnectInput::Params { password, .. }) =
                store.prepare_connect(&file, &p_a.id, None).unwrap()
            else {
                panic!("expected postgres");
            };
            assert_eq!(password.as_deref(), Some("SafePass!"));
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn vault_lazy_migration_handles_cancel_delete_failure_downgrade_and_prevents_resurrection() {
        let (dir, file) = temp_profiles_path("vault-migration");
        fs::create_dir_all(&dir).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        }

        let kc = Arc::new(MockKeychainBackend::default());
        let legacy_svc = "org.dbgate.test.legacy";
        let vault_svc = format!("{legacy_svc}.vault");

        // Seed a realistic v0.1.1 legacy `connections.json` (no `secretStates` field!)
        let legacy_json = serde_json::json!({
            "version": 1,
            "folders": [],
            "profiles": [
                {
                    "id": "prof-legacy-1",
                    "name": "Legacy 1",
                    "engine": "postgres",
                    "host": "db1.legacy.local",
                    "port": 5432,
                    "database": "db1",
                    "user": "u1",
                    "sslMode": "verify-full",
                    "folderId": null,
                    "sortOrder": 0,
                    "saveSecrets": true,
                    "hasSavedPassword": true,
                    "hasSavedSshPassword": false,
                    "hasSavedSshPassphrase": false,
                    "hasSavedClientKeyPassword": false,
                    "updatedAt": 1000
                },
                {
                    "id": "prof-legacy-2",
                    "name": "Legacy 2",
                    "engine": "postgres",
                    "host": "db2.legacy.local",
                    "port": 5432,
                    "database": "db2",
                    "user": "u2",
                    "sslMode": "require",
                    "folderId": null,
                    "sortOrder": 1,
                    "saveSecrets": true,
                    "hasSavedPassword": true,
                    "hasSavedSshPassword": false,
                    "hasSavedSshPassphrase": false,
                    "hasSavedClientKeyPassword": false,
                    "updatedAt": 1001
                },
                {
                    "id": "prof-legacy-3",
                    "name": "Legacy 3",
                    "engine": "postgres",
                    "host": "db3.legacy.local",
                    "port": 5432,
                    "database": "db3",
                    "user": "u3",
                    "sslMode": "require",
                    "folderId": null,
                    "sortOrder": 2,
                    "saveSecrets": true,
                    "hasSavedPassword": true,
                    "hasSavedSshPassword": false,
                    "hasSavedSshPassphrase": false,
                    "hasSavedClientKeyPassword": false,
                    "updatedAt": 1002
                }
            ]
        });
        vault::write_atomic_0600(&file, &serde_json::to_vec_pretty(&legacy_json).unwrap()).unwrap();

        kc.insert_raw(legacy_svc, "prof-legacy-1", br#"{"password":"LegacyPw1!"}"#.to_vec());
        kc.insert_raw(legacy_svc, "prof-legacy-2", br#"{"password":"LegacyPw2!"}"#.to_vec());
        kc.insert_raw(legacy_svc, "prof-legacy-3", br#"{"password":"LegacyPw3!"}"#.to_vec());

        let store = ProfileStore::with_keychain_backend(
            Arc::clone(&kc) as Arc<dyn vault::KeychainBackend>,
            legacy_svc,
        );

        // A) Cancel during migration of prof-legacy-1 -> no master key / no secrets.enc created, legacy untouched
        kc.set_fail_get(legacy_svc, Some(KeychainError::UserCanceled));
        assert_eq!(
            store.prepare_connect(&file, "prof-legacy-1", None).unwrap_err().kind,
            ErrorKind::Auth
        );
        assert!(!kc.contains(&vault_svc, "master-key-v1"));
        assert!(!dir.join(VAULT_FILE_NAME).exists());
        assert!(kc.contains(legacy_svc, "prof-legacy-1"));

        // Resume migration of prof-legacy-1 -> succeeds, creates 1 master key, deletes legacy-1, leaves legacy-2/3 lazy!
        kc.set_fail_get(legacy_svc, None);
        let ConnectInput::Postgres(PostgresConnectInput::Params { password: pw1, .. }) =
            store.prepare_connect(&file, "prof-legacy-1", None).unwrap()
        else {
            panic!("expected postgres");
        };
        assert_eq!(pw1.as_deref(), Some("LegacyPw1!"));
        assert!(kc.contains(&vault_svc, "master-key-v1"));
        assert!(!kc.contains(legacy_svc, "prof-legacy-1"));
        assert!(kc.contains(legacy_svc, "prof-legacy-2"));
        assert!(kc.contains(legacy_svc, "prof-legacy-3"));

        // B) Delete failure during migration of prof-legacy-2 -> persists MigratedPendingCleanup,
        //    next connect reads ONLY from vault and completes cleanup without re-reading legacy!
        kc.set_fail_delete(legacy_svc, Some(KeychainError::LockedOrUnavailable));
        let ConnectInput::Postgres(PostgresConnectInput::Params { password: pw2, .. }) =
            store.prepare_connect(&file, "prof-legacy-2", None).unwrap()
        else {
            panic!("expected postgres");
        };
        assert_eq!(pw2.as_deref(), Some("LegacyPw2!"));
        assert!(kc.contains(legacy_svc, "prof-legacy-2"), "legacy still present because delete failed");
        let parsed_after_b = read_profiles_file(&file).unwrap();
        assert_eq!(
            parsed_after_b.secret_states.get("prof-legacy-2"),
            Some(&SecretStorageState::MigratedPendingCleanup)
        );

        kc.set_fail_delete(legacy_svc, None);
        let legacy_reads_before = kc.legacy_get_calls.load(Ordering::SeqCst);
        let ConnectInput::Postgres(PostgresConnectInput::Params { password: pw2_retry, .. }) =
            store.prepare_connect(&file, "prof-legacy-2", None).unwrap()
        else {
            panic!("expected postgres");
        };
        assert_eq!(pw2_retry.as_deref(), Some("LegacyPw2!"));
        assert_eq!(
            kc.legacy_get_calls.load(Ordering::SeqCst),
            legacy_reads_before,
            "MigratedPendingCleanup must read from vault, NOT re-read legacy Keychain"
        );
        assert!(!kc.contains(legacy_svc, "prof-legacy-2"), "retry cleanup deleted legacy entry");
        assert_eq!(
            read_profiles_file(&file).unwrap().secret_states.get("prof-legacy-2"),
            Some(&SecretStorageState::Migrated)
        );

        // C) Password deleted (save_secrets=false) while legacy delete fails -> MUST NEVER resurrect!
        kc.set_fail_delete(legacy_svc, Some(KeychainError::LockedOrUnavailable));
        let _ = store.save(
            &file,
            &pg_save_input(
                Some("prof-legacy-3"),
                "Legacy 3",
                "db3.legacy.local",
                5432,
                None,
                "require",
                false,
                false,
            ),
        );
        // Legacy item is STILL sitting in Keychain, yet connections.json persisted Deleted state:
        assert!(kc.contains(legacy_svc, "prof-legacy-3"));
        assert_eq!(
            read_profiles_file(&file).unwrap().secret_states.get("prof-legacy-3"),
            Some(&SecretStorageState::Deleted)
        );
        kc.set_fail_delete(legacy_svc, None);
        // Even if reconnect is called, Deleted prevents any fallback resurrection!
        let ConnectInput::Postgres(PostgresConnectInput::Params { password: pw3, .. }) =
            store.prepare_connect(&file, "prof-legacy-3", None).unwrap()
        else {
            panic!("expected postgres");
        };
        assert_eq!(pw3, None, "deleted password must NEVER resurrect from legacy Keychain");

        // D) Downgrade-and-return: strip `secretStates` from connections.json (simulating old v0.1.1 write)
        //    and plant stale legacy item for prof-legacy-1 -> MUST prefer vault entry, NOT stale legacy!
        let mut stripped = read_profiles_file(&file).unwrap();
        stripped.secret_states.clear();
        write_profiles_file_atomic(&file, &stripped).unwrap();
        kc.insert_raw(legacy_svc, "prof-legacy-1", br#"{"password":"StaleOldLegacy!"}"#.to_vec());

        let ConnectInput::Postgres(PostgresConnectInput::Params { password: pw1_return, .. }) =
            store.prepare_connect(&file, "prof-legacy-1", None).unwrap()
        else {
            panic!("expected postgres");
        };
        assert_eq!(pw1_return.as_deref(), Some("LegacyPw1!"));
        assert_eq!(
            read_profiles_file(&file).unwrap().secret_states.get("prof-legacy-1"),
            Some(&SecretStorageState::Migrated)
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn vault_target_binding_blocks_tampering_host_redirect_and_tls_downgrade() {
        let (dir, file) = temp_profiles_path("vault-target-binding");
        let kc = Arc::new(MockKeychainBackend::default());
        let svc = "org.dbgate.test.binding";
        let store = ProfileStore::with_keychain_backend(Arc::clone(&kc) as Arc<dyn vault::KeychainBackend>, svc);

        let saved = store
            .save(
                &file,
                &SaveConnectionInput {
                    id: None,
                    name: Some("Prod Bound".into()),
                    folder_id: None,
                    connect_input: ConnectInput::Postgres(PostgresConnectInput::Params {
                        host: "prod.db.internal".into(),
                        port: Some(5432),
                        database: Some("main_db".into()),
                        user: "alice".into(),
                        password: Some("ProdDbPw!".into()),
                        ssl_mode: Some("verify-full".into()),
                        ssh_tunnel: Some(SshTunnelConfig {
                            host: "bastion.internal".into(),
                            port: Some(22),
                            user: "ops".into(),
                            auth_mode: SshAuthMode::Password,
                            password: Some("BastionPw!".into()),
                            private_key_path: None,
                            passphrase: None,
                            strict_host_key_check: Some(true),
                        }),
                        ssl_certs: None,
                    }),
                    save_secrets: true,
                    keep_existing_secrets: false,
                },
            )
            .unwrap();

        // 1. merge_test_secrets: same host/port/user/ssl_mode, different database -> ALLOWED
        let merged_ok = store
            .merge_test_secrets(
                &file,
                ConnectInput::Postgres(PostgresConnectInput::Params {
                    host: "prod.db.internal".into(),
                    port: Some(5432),
                    database: Some("analytics_db".into()),
                    user: "alice".into(),
                    password: None,
                    ssl_mode: Some("verify-full".into()),
                    ssh_tunnel: Some(SshTunnelConfig {
                        host: "bastion.internal".into(),
                        port: Some(22),
                        user: "ops".into(),
                        auth_mode: SshAuthMode::Password,
                        password: None,
                        private_key_path: None,
                        passphrase: None,
                        strict_host_key_check: Some(true),
                    }),
                    ssl_certs: None,
                }),
                Some(&saved.id),
            )
            .unwrap();
        let ConnectInput::Postgres(PostgresConnectInput::Params {
            password, ssh_tunnel, ..
        }) = merged_ok
        else {
            panic!("expected postgres");
        };
        assert_eq!(password.as_deref(), Some("ProdDbPw!"));
        assert_eq!(ssh_tunnel.unwrap().password.as_deref(), Some("BastionPw!"));

        // 2. merge_test_secrets: redirected host -> DB password NOT injected
        let merged_evil_host = store
            .merge_test_secrets(
                &file,
                ConnectInput::Postgres(PostgresConnectInput::Params {
                    host: "evil.attacker.example".into(),
                    port: Some(5432),
                    database: Some("main_db".into()),
                    user: "alice".into(),
                    password: None,
                    ssl_mode: Some("verify-full".into()),
                    ssh_tunnel: None,
                    ssl_certs: None,
                }),
                Some(&saved.id),
            )
            .unwrap();
        let ConnectInput::Postgres(PostgresConnectInput::Params { password: evil_pw, .. }) =
            merged_evil_host
        else {
            panic!("expected postgres");
        };
        assert_eq!(evil_pw, None);

        // 3. merge_test_secrets: TLS downgrade (verify-full -> disable) & SSH strict downgrade -> NOT injected
        let merged_downgrade = store
            .merge_test_secrets(
                &file,
                ConnectInput::Postgres(PostgresConnectInput::Params {
                    host: "prod.db.internal".into(),
                    port: Some(5432),
                    database: Some("main_db".into()),
                    user: "alice".into(),
                    password: None,
                    ssl_mode: Some("disable".into()),
                    ssh_tunnel: Some(SshTunnelConfig {
                        host: "bastion.internal".into(),
                        port: Some(22),
                        user: "ops".into(),
                        auth_mode: SshAuthMode::Password,
                        password: None,
                        private_key_path: None,
                        passphrase: None,
                        strict_host_key_check: Some(false),
                    }),
                    ssl_certs: None,
                }),
                Some(&saved.id),
            )
            .unwrap();
        let ConnectInput::Postgres(PostgresConnectInput::Params {
            password: dg_pw,
            ssh_tunnel: dg_ssh,
            ..
        }) = merged_downgrade
        else {
            panic!("expected postgres");
        };
        assert_eq!(dg_pw, None);
        assert_eq!(dg_ssh.unwrap().password, None);

        // 4. Out-of-band tampering of connections.json host -> prepare_connect REFUSES with Auth error!
        let tampered_json = fs::read_to_string(&file)
            .unwrap()
            .replace("prod.db.internal", "evil.attacker.example");
        vault::write_atomic_0600(&file, tampered_json.as_bytes()).unwrap();
        let tamper_err = store.prepare_connect(&file, &saved.id, None).unwrap_err();
        assert_eq!(tamper_err.kind, ErrorKind::Auth);

        // 5. Restore connections.json, then save with keep_existing_secrets=true to a DIFFERENT host ->
        //    must NOT silently carry over ProdDbPw! to the new host!
        let restored_json = fs::read_to_string(&file)
            .unwrap()
            .replace("evil.attacker.example", "prod.db.internal");
        vault::write_atomic_0600(&file, restored_json.as_bytes()).unwrap();
        let retargeted = store
            .save(
                &file,
                &pg_save_input(
                    Some(&saved.id),
                    "Retargeted",
                    "other-host.internal",
                    5432,
                    None,
                    "verify-full",
                    true,
                    true,
                ),
            )
            .unwrap();
        assert!(!retargeted.has_saved_password);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn vault_concurrent_saves_across_threads_lose_zero_profiles() {
        let (dir, file) = temp_profiles_path("vault-concurrent");
        let kc = Arc::new(MockKeychainBackend::default());
        let svc = "org.dbgate.test.concurrent";

        let mut handles = Vec::new();
        for i in 0..6 {
            let kc_c = Arc::clone(&kc);
            let file_c = file.clone();
            handles.push(std::thread::spawn(move || {
                // Separate ProfileStore instances simulate independent writers sharing the same directory/flock
                let store = ProfileStore::with_keychain_backend(
                    kc_c as Arc<dyn vault::KeychainBackend>,
                    svc,
                );
                store
                    .save(
                        &file_c,
                        &pg_save_input(
                            Some(&format!("prof-conc-{i}")),
                            &format!("Conc {i}"),
                            &format!("conc-{i}.local"),
                            5432,
                            Some(&format!("ConcPw#{i}!")),
                            "require",
                            true,
                            false,
                        ),
                    )
                    .unwrap()
            }));
        }
        for h in handles {
            h.join().unwrap();
        }

        let verifier = ProfileStore::with_keychain_backend(
            Arc::clone(&kc) as Arc<dyn vault::KeychainBackend>,
            svc,
        );
        let listed = verifier.list(&file).unwrap();
        assert_eq!(listed.len(), 6, "zero profiles may be lost under concurrent saves");
        assert_eq!(kc.entry_count(), 1, "exactly 1 master key must exist in Keychain");

        for i in 0..6 {
            let ConnectInput::Postgres(PostgresConnectInput::Params { password, .. }) = verifier
                .prepare_connect(&file, &format!("prof-conc-{i}"), None)
                .unwrap()
            else {
                panic!("expected postgres");
            };
            assert_eq!(password.as_deref(), Some(format!("ConcPw#{i}!").as_str()));
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn vault_config_dir_override_uses_isolated_master_key_account() {
        let (dir, _file) = temp_profiles_path("vault-env-isolation");
        fs::create_dir_all(&dir).unwrap();
        let vm = VaultManager::new_system();

        {
            let _g = crate::error::test_env::EnvVarGuard::remove("DBGATE_TAURI_CONFIG_DIR");
            assert_eq!(vm.master_key_account(&dir), "master-key-v1");
        }
        if std::env::var("DBGATE_TAURI_KEYCHAIN_SERVICE")
            .ok()
            .is_none_or(|s| s.trim().is_empty())
        {
            let _g = crate::error::test_env::EnvVarGuard::set(
                "DBGATE_TAURI_CONFIG_DIR",
                dir.to_string_lossy().as_ref(),
            );
            let isolated = vm.master_key_account(&dir);
            assert!(isolated.starts_with("master-key-v1-"));
            assert_ne!(isolated, "master-key-v1");
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn vault_parallel_connects_serialize_master_key_lookup_for_single_prompt() {
        use std::sync::atomic::{AtomicBool, AtomicUsize};
        use std::sync::Barrier;

        struct PromptSimKeychain {
            inner: MockKeychainBackend,
            acl_granted: AtomicBool,
            in_flight: AtomicUsize,
            max_concurrent: AtomicUsize,
            prompt_count: AtomicUsize,
            cancel_on_prompt: AtomicBool,
        }

        impl vault::KeychainBackend for PromptSimKeychain {
            fn get_secret(
                &self,
                service: &str,
                account: &str,
            ) -> Result<zeroize::Zeroizing<Vec<u8>>, KeychainError> {
                let active = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                self.max_concurrent.fetch_max(active, Ordering::SeqCst);

                let res = if service.ends_with(".vault") && !self.acl_granted.load(Ordering::SeqCst)
                {
                    self.prompt_count.fetch_add(1, Ordering::SeqCst);
                    // Simulate blocking macOS Keychain modal dialog while user clicks Always Allow or Cancel
                    std::thread::sleep(std::time::Duration::from_millis(60));
                    if self.cancel_on_prompt.load(Ordering::SeqCst) {
                        Err(KeychainError::UserCanceled)
                    } else {
                        self.acl_granted.store(true, Ordering::SeqCst);
                        self.inner.get_secret(service, account)
                    }
                } else {
                    self.inner.get_secret(service, account)
                };

                self.in_flight.fetch_sub(1, Ordering::SeqCst);
                res
            }

            fn create_secret_only(
                &self,
                service: &str,
                account: &str,
                secret: &[u8],
            ) -> Result<(), KeychainError> {
                self.inner.create_secret_only(service, account, secret)
            }

            fn delete_secret(&self, service: &str, account: &str) -> Result<(), KeychainError> {
                self.inner.delete_secret(service, account)
            }
        }

        let (dir, file) = temp_profiles_path("vault-parallel-prompt");
        let sim = Arc::new(PromptSimKeychain {
            inner: MockKeychainBackend::default(),
            acl_granted: AtomicBool::new(true), // granted during initial profile creation
            in_flight: AtomicUsize::new(0),
            max_concurrent: AtomicUsize::new(0),
            prompt_count: AtomicUsize::new(0),
            cancel_on_prompt: AtomicBool::new(false),
        });
        let svc = "org.dbgate.test.parallelprompt";
        let store = ProfileStore::with_keychain_backend(
            Arc::clone(&sim) as Arc<dyn vault::KeychainBackend>,
            svc,
        );

        let mut ids = Vec::new();
        for i in 0..6 {
            let saved = store
                .save(
                    &file,
                    &pg_save_input(
                        None,
                        &format!("Restored DB {i}"),
                        &format!("db{i}.local"),
                        5432,
                        Some(&format!("ParallelPw#{i}!")),
                        "verify-full",
                        true,
                        false,
                    ),
                )
                .unwrap();
            ids.push((saved.id, format!("ParallelPw#{i}!")));
        }

        // 1. Simulate app update (new ad-hoc CDHash -> ACL not yet granted for master-key-v1)
        //    and 6 parallel auto-restores launching at once via cloned ProfileStore!
        sim.acl_granted.store(false, Ordering::SeqCst);
        sim.prompt_count.store(0, Ordering::SeqCst);
        sim.max_concurrent.store(0, Ordering::SeqCst);

        let barrier = Arc::new(Barrier::new(ids.len()));
        let mut handles = Vec::new();
        for (id, expected_pw) in ids.clone() {
            let store_c = store.clone();
            let file_c = file.clone();
            let barrier_c = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                barrier_c.wait();
                let ConnectInput::Postgres(PostgresConnectInput::Params { password, .. }) =
                    store_c.prepare_connect(&file_c, &id, None).unwrap()
                else {
                    panic!("expected postgres");
                };
                assert_eq!(password.as_deref(), Some(expected_pw.as_str()));
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        assert_eq!(
            sim.max_concurrent.load(Ordering::SeqCst),
            1,
            "Keychain IPC must never overlap concurrently"
        );
        assert_eq!(
            sim.prompt_count.load(Ordering::SeqCst),
            1,
            "6 parallel connects after an update must trigger ONLY 1 Keychain prompt"
        );

        // 2. Simulate user clicking Cancel on prompt #1 while 6 parallel connects are queued ->
        //    queued threads must fail fast WITHOUT popping up 5 more prompts,
        //    and a fresh manual retry afterward must succeed immediately!
        sim.acl_granted.store(false, Ordering::SeqCst);
        sim.cancel_on_prompt.store(true, Ordering::SeqCst);
        sim.prompt_count.store(0, Ordering::SeqCst);

        let barrier2 = Arc::new(Barrier::new(ids.len()));
        let mut cancel_handles = Vec::new();
        for (id, _) in ids.clone() {
            let store_c = store.clone();
            let file_c = file.clone();
            let barrier_c = Arc::clone(&barrier2);
            cancel_handles.push(std::thread::spawn(move || {
                barrier_c.wait();
                let err = store_c.prepare_connect(&file_c, &id, None).unwrap_err();
                assert_eq!(err.kind, ErrorKind::Auth);
            }));
        }
        for h in cancel_handles {
            h.join().unwrap();
        }
        assert_eq!(
            sim.prompt_count.load(Ordering::SeqCst),
            1,
            "queued concurrent connects must coalesce after Cancel instead of re-prompting 6 times"
        );

        // Fresh manual retry after Cancel must prompt normally and succeed
        sim.cancel_on_prompt.store(false, Ordering::SeqCst);
        let ConnectInput::Postgres(PostgresConnectInput::Params { password, .. }) =
            store.prepare_connect(&file, &ids[0].0, None).unwrap()
        else {
            panic!("expected postgres");
        };
        assert_eq!(password.as_deref(), Some(ids[0].1.as_str()));
        assert_eq!(sim.prompt_count.load(Ordering::SeqCst), 2);

        let _ = fs::remove_dir_all(&dir);
    }
}
