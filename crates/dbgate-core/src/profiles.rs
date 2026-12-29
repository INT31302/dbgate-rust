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
    if let Some(s) = secret {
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
    pub pg_options: Option<BTreeMap<String, String>>,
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pending_legacy_deletes: Vec<String>,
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
        if let SecretBackendMode::Vault(vault) = &self.backend
            && !data.pending_legacy_deletes.is_empty()
        {
            if let Ok(_flock) = ProcessFileLock::acquire(dir) {
                drain_pending_legacy_deletes(file_path, &mut data, vault);
            }
        }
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
        if let SecretBackendMode::Vault(vault) = &self.backend
            && !data.pending_legacy_deletes.is_empty()
        {
            if let Ok(_flock) = ProcessFileLock::acquire(dir) {
                drain_pending_legacy_deletes(file_path, &mut data, vault);
            }
        }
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

        let preserved_pg_options = extracted.draft.pg_options.or_else(|| {
            if same_engine {
                existing_profile.as_ref().and_then(|p| p.pg_options.clone())
            } else {
                None
            }
        });
        let mut saved = SavedConnectionProfile {
            id: profile_id.clone(),
            name,
            engine: extracted.draft.engine,
            host: extracted.draft.host,
            port: extracted.draft.port,
            database: extracted.draft.database,
            user: extracted.draft.user,
            ssl_mode: extracted.draft.ssl_mode,
            pg_options: preserved_pg_options,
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
                let mut vault_bound_target: Option<SecretTargetBinding> = None;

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
                            let (found, found_target) = dec
                                .payload
                                .entries
                                .get(&profile_id)
                                .map(|e| (e.secrets.clone(), e.target.clone()))
                                .unwrap_or_else(|| (SecretBundle::default(), None));
                            vault_bound_target = found_target;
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
                                    .map(|e| (e.secrets.clone(), e.target.clone()));
                                loaded_key = Some(key);
                                loaded_vault = Some(dec);
                                match from_vault {
                                    Some((b, target)) => {
                                        vault_bound_target = target;
                                        b
                                    }
                                    None => vault
                                        .read_legacy_secret(&profile_id)
                                        .map_err(|e| e.into_command_error(false))?
                                        .unwrap_or_default(),
                                }
                            } else {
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

                // If the encrypted vault recorded a bound target, verify it against the existing
                // on-disk profile before reusing secrets: if profiles.json was tampered to point
                // elsewhere, refuse to carry over vaulted credentials into the edited profile.
                let compatible_existing = match (vault_bound_target.as_ref(), old_binding.as_ref())
                {
                    (Some(bound), Some(ob)) if bound != ob => SecretBundle::default(),
                    (Some(bound), _) => filter_secrets_by_target_compatibility(
                        existing_bundle,
                        bound,
                        &new_binding,
                    ),
                    (None, Some(ob)) => filter_secrets_by_target_compatibility(
                        existing_bundle,
                        ob,
                        &new_binding,
                    ),
                    (None, None) => SecretBundle::default(),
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
                    if had_legacy_entry && !data.pending_legacy_deletes.contains(&profile_id) {
                        data.pending_legacy_deletes.push(profile_id.clone());
                    }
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
                        vault
                            .delete_legacy_secret(&profile_id)
                            .map_err(|e| e.into_command_error(false))?;
                        data.pending_legacy_deletes.retain(|id| id != &profile_id);
                        let _ = write_profiles_file_atomic(file_path, &data);
                    }
                }

                drain_pending_legacy_deletes(file_path, &mut data, vault);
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
                    vault
                        .delete_legacy_secret(trimmed)
                        .map_err(|e| e.into_command_error(false))?;
                }

                let before_len = data.profiles.len();
                data.profiles.retain(|p| p.id != trimmed);
                let state_removed = data.secret_states.remove(trimmed).is_some();
                let track_pending_legacy = had_legacy
                    && !matches!(prev_state, Some(SecretStorageState::LegacyOnly));
                let added_pending_delete = track_pending_legacy
                    && !data.pending_legacy_deletes.iter().any(|id| id == trimmed);
                if added_pending_delete {
                    data.pending_legacy_deletes.push(trimmed.to_owned());
                }
                let profiles_changed =
                    data.profiles.len() != before_len || state_removed || added_pending_delete;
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

                if track_pending_legacy {
                    vault
                        .delete_legacy_secret(trimmed)
                        .map_err(|e| e.into_command_error(false))?;
                    data.pending_legacy_deletes.retain(|id| id != trimmed);
                    let _ = write_profiles_file_atomic(file_path, &data);
                }
                drain_pending_legacy_deletes(file_path, &mut data, vault);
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
        ca_cert_path: draft
            .ssl_certs
            .as_ref()
            .and_then(|c| c.ca_cert_path.clone()),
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
    pg_options: Option<BTreeMap<String, String>>,
    ssh_tunnel: Option<SavedSshTunnelProfile>,
    db: Option<i64>,
    username: Option<String>,
    tls: Option<bool>,
    tls_verify: Option<bool>,
    ssl_certs: Option<SslCertSummary>,
}

fn drain_pending_legacy_deletes(
    file_path: &Path,
    data: &mut ProfilesFile,
    vault: &VaultManager,
) {
    if data.pending_legacy_deletes.is_empty() {
        return;
    }
    let before = data.pending_legacy_deletes.len();
    data.pending_legacy_deletes
        .retain(|id| vault.delete_legacy_secret(id).is_err());
    if data.pending_legacy_deletes.len() != before {
        let _ = write_profiles_file_atomic(file_path, data);
    }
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
                pg_options: parts.pg_options,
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
                pg_options: None,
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

            if let Some(pg_opts) = profile.pg_options.as_ref().filter(|m| !m.is_empty())
                && let Ok(mut url) = url::Url::parse("postgresql://localhost")
            {
                let host_ok = if profile.host.contains(':') && !profile.host.starts_with('[') {
                    url.set_host(Some(&format!("[{}]", profile.host))).is_ok()
                } else {
                    url.set_host(Some(&profile.host)).is_ok()
                };
                if host_ok
                    && url.set_port(Some(profile.port)).is_ok()
                    && url
                        .set_username(profile.user.as_deref().unwrap_or_default())
                        .is_ok()
                    && url.set_password(secrets.password.as_deref()).is_ok()
                {
                    if let Some(ref db) = profile.database {
                        if let Ok(mut segs) = url.path_segments_mut() {
                            segs.clear().push(db);
                        }
                    }
                    {
                        let mut qp = url.query_pairs_mut();
                        if let Some(ref ssl) = profile.ssl_mode {
                            qp.append_pair("sslmode", ssl);
                        }
                        for (k, v) in pg_opts {
                            if k != "sslmode" {
                                qp.append_pair(k, v);
                            }
                        }
                    }
                    return ConnectInput::Postgres(PostgresConnectInput::Uri {
                        uri: url.into(),
                        ssh_tunnel,
                        ssl_certs,
                    });
                }
            }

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
                pending_legacy_deletes: Vec::new(),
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
            pending_legacy_deletes: Vec::new(),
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
            pending_legacy_deletes: Vec::new(),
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
        pending_legacy_deletes: data.pending_legacy_deletes.clone(),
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
mod tests;
