use crate::assets::engine_icon;
use crate::backend::{
    APPEARANCE_COLORS, CommandError, ConnectInput, ConnectSecretsOverride, ConnectSession,
    DbGateBackend, EngineKind, PostgresConnectInput, ProfileAppearance, RedisConnectInput,
    SaveConnectionInput, SavedFolder, SavedProfile, SshAuthMode, SshTunnelConfig, SslCertConfig,
    TestConnectionResponse, default_accent_for_engine, format_server_version,
};
use crate::export_flow::pick_file_with_dialog;
use crate::theme::DbGatePalette;
use crate::tokio_bridge::TokioBridge;
use dbgate_core::{default_ssh_key_dir, default_ssl_file_start_dir, resolve_ssl_file_dialog_title};
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputState};
use gpui_component::{ActiveTheme, Disableable, Sizable, h_flex, v_flex};
use std::sync::Arc;

#[derive(Clone, Debug)]
pub enum ConnectModalEvent {
    Close,
    Saved {
        profile: Box<SavedProfile>,
    },
    ProfilePersisted {
        profile_id: String,
    },
    Connected {
        session: Box<ConnectSession>,
        reload_layout: bool,
        temporary: bool,
    },
}

#[derive(Clone, Debug)]
pub struct ConnectFormData {
    pub uri: Option<String>,
    pub editing_profile_id: Option<String>,
    pub name: String,
    pub engine: EngineKind,
    pub host: String,
    pub port: String,
    pub database: String,
    pub pg_user: String,
    pub redis_db: String,
    pub redis_username: String,
    pub password: String,
    pub folder_id: Option<String>,
    pub is_production: bool,
    pub accent_hex: u32,
    pub save_secrets: bool,
    pub ssl_mode: String,
    pub redis_tls: bool,
    pub redis_tls_verify: bool,
    pub ca_cert_path: String,
    pub client_cert_path: String,
    pub client_key_path: String,
    pub client_key_password: String,
    pub ssh_enabled: bool,
    pub ssh_host: String,
    pub ssh_port: String,
    pub ssh_user: String,
    pub ssh_auth_mode: SshAuthMode,
    pub ssh_private_key_path: String,
    pub ssh_password: String,
    pub ssh_passphrase: String,
    pub ssh_strict_host_key: bool,
}

fn non_empty_opt(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

pub fn non_empty_secret(raw: &str) -> Option<String> {
    if raw.is_empty() {
        None
    } else {
        Some(raw.to_owned())
    }
}

pub fn initial_database_input_value(editing: Option<&SavedProfile>) -> String {
    match editing {
        Some(profile) => profile.profile.database.clone().unwrap_or_default(),
        None => "postgres".into(),
    }
}

fn build_ssl_certs(form: &ConnectFormData) -> Option<SslCertConfig> {
    let ca_cert_path = non_empty_opt(&form.ca_cert_path);
    let client_cert_path = non_empty_opt(&form.client_cert_path);
    let client_key_path = non_empty_opt(&form.client_key_path);
    let client_key_password = non_empty_secret(&form.client_key_password);
    if ca_cert_path.is_none()
        && client_cert_path.is_none()
        && client_key_path.is_none()
        && client_key_password.is_none()
    {
        None
    } else {
        Some(SslCertConfig {
            ca_cert_path,
            client_cert_path,
            client_key_path,
            client_key_password,
        })
    }
}

fn build_ssh_tunnel(form: &ConnectFormData) -> Result<Option<SshTunnelConfig>, String> {
    if !form.ssh_enabled {
        return Ok(None);
    }
    let host = form.ssh_host.trim();
    if host.is_empty() {
        return Err(tr!("SSH 터널 호스트를 입력하세요.", "Enter the SSH host.").into());
    }
    let user = form.ssh_user.trim();
    if user.is_empty() {
        return Err(tr!("SSH 터널 사용자를 입력하세요.", "Enter the SSH user.").into());
    }
    let port = if form.ssh_port.trim().is_empty() {
        Some(22)
    } else {
        let p = form.ssh_port.trim().parse::<u16>().map_err(|_| {
            tr!(
                "SSH 포트는 1~65535 범위의 숫자여야 합니다.",
                "Enter an SSH port from 1 to 65535."
            )
            .to_string()
        })?;
        if p == 0 {
            return Err(tr!(
                "SSH 포트는 1~65535 범위의 숫자여야 합니다.",
                "Enter an SSH port from 1 to 65535."
            )
            .into());
        }
        Some(p)
    };
    Ok(Some(SshTunnelConfig {
        host: host.to_owned(),
        port,
        user: user.to_owned(),
        auth_mode: form.ssh_auth_mode,
        password: non_empty_secret(&form.ssh_password),
        private_key_path: non_empty_opt(&form.ssh_private_key_path),
        passphrase: non_empty_secret(&form.ssh_passphrase),
        strict_host_key_check: Some(form.ssh_strict_host_key),
    }))
}

pub fn build_connect_input(form: &ConnectFormData) -> Result<ConnectInput, String> {
    if let Some(uri) = &form.uri {
        let uri = uri.trim().to_owned();
        if uri.is_empty() {
            return Err(tr!("연결 문자열을 입력하세요.", "Enter a connection URI.").into());
        }
        let ssh_tunnel = build_ssh_tunnel(form)?;
        let ssl_certs = build_ssl_certs(form);
        return Ok(match form.engine {
            EngineKind::Postgres => ConnectInput::Postgres(PostgresConnectInput::Uri {
                uri,
                ssh_tunnel,
                ssl_certs,
            }),
            EngineKind::Redis => ConnectInput::Redis(RedisConnectInput::Uri {
                uri,
                ssh_tunnel,
                ssl_certs,
                tls_verify: Some(form.redis_tls_verify),
            }),
        });
    }
    let host = form.host.trim();
    if host.is_empty() {
        return Err(tr!("호스트 주소를 입력하세요.", "Enter the host.").into());
    }
    let default_port = match form.engine {
        EngineKind::Postgres => 5432u16,
        EngineKind::Redis => 6379u16,
    };
    let port = if form.port.trim().is_empty() {
        default_port
    } else {
        let p = form.port.trim().parse::<u16>().map_err(|_| {
            tr!(
                "포트는 1~65535 범위의 숫자여야 합니다.",
                "Enter a port from 1 to 65535."
            )
            .to_string()
        })?;
        if p == 0 {
            return Err(tr!(
                "포트는 1~65535 범위의 숫자여야 합니다.",
                "Enter a port from 1 to 65535."
            )
            .into());
        }
        p
    };

    let ssh_tunnel = build_ssh_tunnel(form)?;
    let ssl_certs = build_ssl_certs(form);
    let password = non_empty_secret(&form.password);

    match form.engine {
        EngineKind::Postgres => {
            let user = form.pg_user.trim();
            if user.is_empty() {
                return Err(tr!(
                    "PostgreSQL 사용자 이름을 입력하세요.",
                    "Enter the PostgreSQL user."
                )
                .into());
            }
            Ok(ConnectInput::Postgres(PostgresConnectInput::Params {
                host: host.to_owned(),
                port: Some(port),
                database: non_empty_opt(&form.database),
                user: user.to_owned(),
                password,
                ssl_mode: non_empty_opt(&form.ssl_mode).or_else(|| Some("prefer".into())),
                ssh_tunnel,
                ssl_certs,
            }))
        }
        EngineKind::Redis => {
            let db = if form.redis_db.trim().is_empty() {
                0
            } else {
                let idx = form.redis_db.trim().parse::<i64>().map_err(|_| {
                    tr!(
                        "Redis DB 번호는 0 이상의 정수여야 합니다.",
                        "Enter a nonnegative Redis database number."
                    )
                    .to_string()
                })?;
                if idx < 0 {
                    return Err(tr!(
                        "Redis DB 번호는 0 이상의 정수여야 합니다.",
                        "Enter a nonnegative Redis database number."
                    )
                    .into());
                }
                idx
            };
            Ok(ConnectInput::Redis(RedisConnectInput::Params {
                host: host.to_owned(),
                port: Some(port),
                db: Some(db),
                username: non_empty_opt(&form.redis_username),
                password,
                tls: Some(form.redis_tls),
                tls_verify: Some(form.redis_tls_verify),
                ssl_certs,
                ssh_tunnel,
            }))
        }
    }
}

pub fn build_connect_secrets_override(form: &ConnectFormData) -> Option<ConnectSecretsOverride> {
    let password = non_empty_secret(&form.password);
    let ssh_password = if form.ssh_enabled {
        non_empty_secret(&form.ssh_password)
    } else {
        None
    };
    let ssh_passphrase = if form.ssh_enabled {
        non_empty_secret(&form.ssh_passphrase)
    } else {
        None
    };
    let client_key_password = non_empty_secret(&form.client_key_password);
    if password.is_none()
        && ssh_password.is_none()
        && ssh_passphrase.is_none()
        && client_key_password.is_none()
    {
        None
    } else {
        Some(ConnectSecretsOverride {
            password,
            ssh_password,
            ssh_passphrase,
            client_key_password,
        })
    }
}

pub fn build_save_connection_input(form: &ConnectFormData) -> Result<SaveConnectionInput, String> {
    let connect_input = build_connect_input(form)?;
    let keep_existing_secrets = form.editing_profile_id.is_some();
    Ok(SaveConnectionInput {
        id: form.editing_profile_id.clone(),
        name: non_empty_opt(&form.name),
        connect_input,
        folder_id: form.folder_id.clone(),
        save_secrets: form.save_secrets,
        keep_existing_secrets,
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConnectedSessionBannerInfo {
    pub engine: EngineKind,
    pub server_version: String,
    pub database_label: String,
    pub tls_active: bool,
    pub ssh_active: bool,
    pub reconnect_required: bool,
}

impl ConnectedSessionBannerInfo {
    pub fn from_session(session: &ConnectSession) -> Self {
        Self {
            engine: session.engine(),
            server_version: session.server_version().to_owned(),
            database_label: session.db_label(),
            tls_active: session.tls_active(),
            ssh_active: session.ssh_tunnel(),
            reconnect_required: session.reconnect_required(),
        }
    }
}

pub struct ConnectModal {
    backend: Arc<dyn DbGateBackend>,
    folders: Vec<SavedFolder>,
    editing_profile_id: Option<String>,
    connected_session: Option<ConnectedSessionBannerInfo>,
    has_saved_password: bool,
    engine: EngineKind,
    folder_id: Option<String>,
    is_production: bool,
    accent_hex: u32,
    save_secrets: bool,
    save_on_connect: bool,

    uri_mode: bool,
    uri_input: Entity<InputState>,
    name_input: Entity<InputState>,
    host_input: Entity<InputState>,
    port_input: Entity<InputState>,
    database_input: Entity<InputState>,
    pg_user_input: Entity<InputState>,
    redis_db_input: Entity<InputState>,
    redis_username_input: Entity<InputState>,
    password_input: Entity<InputState>,

    ssl_expanded: bool,
    ssl_mode: String,
    redis_tls: bool,
    redis_tls_verify: bool,
    ca_cert_input: Entity<InputState>,
    client_cert_input: Entity<InputState>,
    client_key_input: Entity<InputState>,
    client_key_pass_input: Entity<InputState>,

    ssh_enabled: bool,
    ssh_host_input: Entity<InputState>,
    ssh_port_input: Entity<InputState>,
    ssh_user_input: Entity<InputState>,
    ssh_auth_mode: SshAuthMode,
    ssh_key_path_input: Entity<InputState>,
    ssh_password_input: Entity<InputState>,
    ssh_passphrase_input: Entity<InputState>,
    ssh_strict_host_key: bool,

    busy: bool,
    test_result: Option<Result<TestConnectionResponse, String>>,
    error_message: Option<String>,
    focus_handle: FocusHandle,
}

impl EventEmitter<ConnectModalEvent> for ConnectModal {}

impl ConnectModal {
    pub fn new(
        backend: Arc<dyn DbGateBackend>,
        folders: Vec<SavedFolder>,
        editing: Option<SavedProfile>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let engine = editing
            .as_ref()
            .map(|p| p.profile.engine)
            .unwrap_or(EngineKind::Postgres);
        let default_port = match engine {
            EngineKind::Postgres => "5432".to_string(),
            EngineKind::Redis => "6379".to_string(),
        };

        let init_name = editing
            .as_ref()
            .map(|p| p.profile.name.clone())
            .unwrap_or_default();
        let init_host = editing
            .as_ref()
            .map(|p| p.profile.host.clone())
            .unwrap_or_else(|| "localhost".into());
        let init_port = editing
            .as_ref()
            .map(|p| p.profile.port.to_string())
            .unwrap_or(default_port);
        let init_db = initial_database_input_value(editing.as_ref());
        let init_pg_user = editing
            .as_ref()
            .and_then(|p| p.profile.user.clone())
            .unwrap_or_else(|| "postgres".into());
        let init_redis_db = editing
            .as_ref()
            .and_then(|p| p.profile.db)
            .map(|d| d.to_string())
            .unwrap_or_else(|| "0".into());
        let init_redis_user = editing
            .as_ref()
            .and_then(|p| p.profile.username.clone())
            .unwrap_or_default();

        let ssl_mode = editing
            .as_ref()
            .and_then(|p| p.profile.ssl_mode.clone())
            .unwrap_or_else(|| "prefer".into());
        let redis_tls = editing
            .as_ref()
            .and_then(|p| p.profile.tls)
            .unwrap_or(false);
        let redis_tls_verify = editing
            .as_ref()
            .and_then(|p| p.profile.tls_verify)
            .unwrap_or(true);
        let ssl_certs = editing.as_ref().and_then(|p| p.profile.ssl_certs.clone());
        let ssl_expanded = ssl_certs.is_some()
            || matches!(ssl_mode.as_str(), "require" | "verify-ca" | "verify-full")
            || redis_tls;

        let ssh = editing.as_ref().and_then(|p| p.profile.ssh_tunnel.clone());
        let ssh_enabled = ssh.is_some();
        let ssh_auth_mode = ssh
            .as_ref()
            .map(|s| s.auth_mode)
            .unwrap_or(SshAuthMode::KeyFile);
        let ssh_strict_host_key = ssh.as_ref().is_some_and(|s| s.strict_host_key_check);

        let is_production = editing.as_ref().is_some_and(|p| p.is_production);
        let accent_hex = editing
            .as_ref()
            .map(|p| p.accent_hex)
            .unwrap_or_else(|| default_accent_for_engine(engine, is_production));
        let folder_id = editing.as_ref().and_then(|p| p.profile.folder_id.clone());
        let save_secrets = editing
            .as_ref()
            .map(|p| p.profile.save_secrets)
            .unwrap_or(true);
        let has_saved_password = editing
            .as_ref()
            .is_some_and(|p| p.profile.has_saved_password);
        let editing_profile_id = editing.as_ref().map(|p| p.profile.id.clone());

        let name_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr!("예: Production Shop DB", "e.g. Production Shop DB"))
                .default_value(init_name)
        });
        let host_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr!("localhost 또는 IP/도메인", "localhost, IP or domain"))
                .default_value(init_host)
        });
        let port_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("5432")
                .default_value(init_port)
        });
        let database_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("postgres")
                .default_value(init_db)
        });
        let pg_user_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("postgres")
                .default_value(init_pg_user)
        });
        let redis_db_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("0")
                .default_value(init_redis_db)
        });
        let redis_username_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr!("선택 (ACL 사용자)", "Optional ACL user"))
                .default_value(init_redis_user)
        });
        let password_placeholder = if has_saved_password {
            tr!(
                "키체인에 저장됨 (변경 시에만 입력)",
                "Stored in Keychain (enter to change)"
            )
        } else {
            tr!("비밀번호 (선택)", "Password (optional)")
        };
        let password_input = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder(password_placeholder)
        });

        let ca_cert_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr!(
                    "CA 인증서 PEM 경로 (선택)",
                    "CA certificate PEM path (optional)"
                ))
                .default_value(
                    ssl_certs
                        .as_ref()
                        .and_then(|c| c.ca_cert_path.clone())
                        .unwrap_or_default(),
                )
        });
        let client_cert_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr!(
                    "클라이언트 인증서 PEM 경로 (mTLS)",
                    "Client certificate PEM path (mTLS)"
                ))
                .default_value(
                    ssl_certs
                        .as_ref()
                        .and_then(|c| c.client_cert_path.clone())
                        .unwrap_or_default(),
                )
        });
        let client_key_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr!(
                    "클라이언트 개인 키 PEM 경로 (mTLS)",
                    "Client private key PEM path (mTLS)"
                ))
                .default_value(
                    ssl_certs
                        .as_ref()
                        .and_then(|c| c.client_key_path.clone())
                        .unwrap_or_default(),
                )
        });
        let client_key_pass_input = cx.new(|cx| {
            InputState::new(window, cx).masked(true).placeholder(tr!(
                "클라이언트 키 암호 (선택)",
                "Client key password (optional)"
            ))
        });

        let ssh_host_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("bastion.example.com")
                .default_value(ssh.as_ref().map(|s| s.host.clone()).unwrap_or_default())
        });
        let ssh_port_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("22").default_value(
                ssh.as_ref()
                    .map(|s| s.port.to_string())
                    .unwrap_or_else(|| "22".into()),
            )
        });
        let ssh_user_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("ubuntu / ec2-user")
                .default_value(ssh.as_ref().map(|s| s.user.clone()).unwrap_or_default())
        });
        let ssh_key_path_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("~/.ssh/id_ed25519")
                .default_value(
                    ssh.as_ref()
                        .and_then(|s| s.private_key_path.clone())
                        .unwrap_or_default(),
                )
        });
        let ssh_password_input = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder(tr!("SSH 비밀번호", "SSH password"))
        });
        let ssh_passphrase_input = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder(tr!("키 암호문 (선택)", "Key passphrase (optional)"))
        });

        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle, cx);

        Self {
            backend,
            folders,
            editing_profile_id,
            connected_session: None,
            has_saved_password,
            engine,
            folder_id,
            is_production,
            accent_hex,
            save_secrets,
            save_on_connect: true,
            uri_mode: false,
            uri_input: cx.new(|cx| {
                InputState::new(window, cx)
                    .masked(true)
                    .placeholder("postgresql://…  /  redis://…  /  rediss://…")
            }),
            name_input,
            host_input,
            port_input,
            database_input,
            pg_user_input,
            redis_db_input,
            redis_username_input,
            password_input,
            ssl_expanded,
            ssl_mode,
            redis_tls,
            redis_tls_verify,
            ca_cert_input,
            client_cert_input,
            client_key_input,
            client_key_pass_input,
            ssh_enabled,
            ssh_host_input,
            ssh_port_input,
            ssh_user_input,
            ssh_auth_mode,
            ssh_key_path_input,
            ssh_password_input,
            ssh_passphrase_input,
            ssh_strict_host_key,
            busy: false,
            test_result: None,
            error_message: None,
            focus_handle,
        }
    }

    pub fn is_busy(&self) -> bool {
        self.busy
    }

    pub fn editing_profile_id(&self) -> Option<&str> {
        self.editing_profile_id.as_deref()
    }

    pub fn with_connected_session(mut self, session: Option<ConnectedSessionBannerInfo>) -> Self {
        self.connected_session = session;
        self
    }

    pub fn set_connected_session(
        &mut self,
        session: Option<ConnectedSessionBannerInfo>,
        cx: &mut Context<Self>,
    ) {
        if self.connected_session != session {
            self.connected_session = session;
            cx.notify();
        }
    }

    pub fn connected_session(&self) -> Option<&ConnectedSessionBannerInfo> {
        self.connected_session.as_ref()
    }

    pub(super) fn prompt_credentials(
        &mut self,
        error: CommandError,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = match error.kind {
            dbgate_core::ErrorKind::SshAuth if self.ssh_enabled => {
                if self.ssh_auth_mode == SshAuthMode::Password {
                    &self.ssh_password_input
                } else {
                    &self.ssh_passphrase_input
                }
            }
            dbgate_core::ErrorKind::TlsCertificate => {
                self.ssl_expanded = true;
                &self.client_key_pass_input
            }
            _ => &self.password_input,
        };
        self.error_message = Some(error.message);
        input.update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    pub fn error_message(&self) -> Option<&str> {
        self.error_message.as_deref()
    }

    pub fn submit_save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.run_save(window, cx);
    }

    pub fn submit_connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.run_connect(window, cx);
    }

    pub fn current_form_data(&self, cx: &App) -> ConnectFormData {
        self.snapshot_form(cx)
    }

    pub fn set_is_production(&mut self, is_production: bool, cx: &mut Context<Self>) {
        self.is_production = is_production;
        if is_production {
            self.accent_hex = 0xff8585;
        }
        cx.notify();
    }

    pub fn set_accent_hex(&mut self, accent_hex: u32, cx: &mut Context<Self>) {
        self.accent_hex = accent_hex;
        cx.notify();
    }

    pub fn set_name(
        &mut self,
        name: impl Into<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let value = name.into();
        self.name_input
            .update(cx, |input, cx| input.set_value(value, window, cx));
        cx.notify();
    }

    pub fn set_host(
        &mut self,
        host: impl Into<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let value = host.into();
        self.host_input
            .update(cx, |input, cx| input.set_value(value, window, cx));
        cx.notify();
    }

    pub fn set_database(
        &mut self,
        database: impl Into<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let value = database.into();
        self.database_input
            .update(cx, |input, cx| input.set_value(value, window, cx));
        cx.notify();
    }

    pub fn set_redis_db(
        &mut self,
        db: impl Into<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let value = db.into();
        self.redis_db_input
            .update(cx, |input, cx| input.set_value(value, window, cx));
        cx.notify();
    }

    pub fn has_active_ime_composition(&self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let inputs = [
            &self.name_input,
            &self.host_input,
            &self.port_input,
            &self.database_input,
            &self.pg_user_input,
            &self.redis_db_input,
            &self.redis_username_input,
            &self.uri_input,
            &self.password_input,
            &self.ca_cert_input,
            &self.client_cert_input,
            &self.client_key_input,
            &self.client_key_pass_input,
            &self.ssh_host_input,
            &self.ssh_port_input,
            &self.ssh_user_input,
            &self.ssh_key_path_input,
            &self.ssh_password_input,
            &self.ssh_passphrase_input,
        ];
        inputs
            .iter()
            .any(|input| input.update(cx, |s, cx| s.marked_text_range(window, cx).is_some()))
    }

    fn snapshot_form(&self, cx: &App) -> ConnectFormData {
        ConnectFormData {
            uri: self
                .uri_mode
                .then(|| self.uri_input.read(cx).value().to_string()),
            editing_profile_id: self.editing_profile_id.clone(),
            name: self.name_input.read(cx).value().to_string(),
            engine: self.engine,
            host: self.host_input.read(cx).value().to_string(),
            port: self.port_input.read(cx).value().to_string(),
            database: self.database_input.read(cx).value().to_string(),
            pg_user: self.pg_user_input.read(cx).value().to_string(),
            redis_db: self.redis_db_input.read(cx).value().to_string(),
            redis_username: self.redis_username_input.read(cx).value().to_string(),
            password: if self.uri_mode {
                String::new()
            } else {
                self.password_input.read(cx).value().to_string()
            },
            folder_id: self.folder_id.clone(),
            is_production: self.is_production,
            accent_hex: self.accent_hex,
            save_secrets: self.save_secrets,
            ssl_mode: self.ssl_mode.clone(),
            redis_tls: self.redis_tls,
            redis_tls_verify: self.redis_tls_verify,
            ca_cert_path: self.ca_cert_input.read(cx).value().to_string(),
            client_cert_path: self.client_cert_input.read(cx).value().to_string(),
            client_key_path: self.client_key_input.read(cx).value().to_string(),
            client_key_password: self.client_key_pass_input.read(cx).value().to_string(),
            ssh_enabled: self.ssh_enabled,
            ssh_host: self.ssh_host_input.read(cx).value().to_string(),
            ssh_port: self.ssh_port_input.read(cx).value().to_string(),
            ssh_user: self.ssh_user_input.read(cx).value().to_string(),
            ssh_auth_mode: self.ssh_auth_mode,
            ssh_private_key_path: self.ssh_key_path_input.read(cx).value().to_string(),
            ssh_password: self.ssh_password_input.read(cx).value().to_string(),
            ssh_passphrase: self.ssh_passphrase_input.read(cx).value().to_string(),
            ssh_strict_host_key: self.ssh_strict_host_key,
        }
    }

    fn switch_engine(&mut self, next: EngineKind, window: &mut Window, cx: &mut Context<Self>) {
        if self.engine == next {
            return;
        }
        let current_port = self.port_input.read(cx).value().trim().to_string();
        if (self.engine == EngineKind::Postgres && current_port == "5432")
            || (self.engine == EngineKind::Redis && current_port == "6379")
            || current_port.is_empty()
        {
            let next_port = match next {
                EngineKind::Postgres => "5432",
                EngineKind::Redis => "6379",
            };
            self.port_input.update(cx, |input, cx| {
                input.set_value(next_port, window, cx);
            });
        }
        self.uri_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.engine = next;
        if !self.is_production {
            self.accent_hex = default_accent_for_engine(next, false);
        }
        self.test_result = None;
        self.error_message = None;
        cx.notify();
    }

    fn pick_path_into(
        &mut self,
        target: Entity<InputState>,
        title: String,
        start_dir: Option<std::path::PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let task = TokioBridge::spawn_value(cx, pick_file_with_dialog(title, start_dir));
        cx.spawn_in(window, async move |_, cx| {
            if let Some(Some(path)) = task.await {
                let _ = cx.update(|window, cx| {
                    target.update(cx, |input, cx| {
                        input.set_value(path, window, cx);
                    });
                });
            }
        })
        .detach();
    }

    fn run_test(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let form = self.snapshot_form(cx);
        let connect_input = match build_connect_input(&form) {
            Ok(i) => i,
            Err(msg) => {
                self.error_message = Some(msg);
                cx.notify();
                return;
            }
        };
        self.busy = true;
        self.error_message = None;
        self.test_result = None;

        let backend = self.backend.clone();
        let profile_id = self.editing_profile_id.clone();
        let task = TokioBridge::spawn(cx, async move {
            backend
                .test_connection(connect_input, profile_id.as_deref())
                .await
        });

        cx.spawn_in(window, async move |this, cx| {
            let res = task.await;
            let _ = this.update_in(cx, |modal, _, cx| {
                modal.busy = false;
                match res {
                    Ok(ok) => {
                        modal.test_result = Some(Ok(ok));
                        modal.error_message = None;
                    }
                    Err(err) => {
                        modal.test_result = Some(Err(err.message));
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn run_save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let form = self.snapshot_form(cx);
        let save_input = match build_save_connection_input(&form) {
            Ok(i) => i,
            Err(msg) => {
                self.error_message = Some(msg);
                cx.notify();
                return;
            }
        };
        let appearance = ProfileAppearance {
            is_production: form.is_production,
            accent_hex: form.accent_hex,
        };
        let saved_pw_flag = form.save_secrets && !form.password.is_empty();
        self.busy = true;
        self.error_message = None;

        enum SaveOutcome {
            Saved(Box<SavedProfile>),
            SavedButAppearanceFailed {
                profile: Box<SavedProfile>,
                error: CommandError,
            },
        }

        let backend = self.backend.clone();
        let task = TokioBridge::spawn(cx, async move {
            let mut saved = backend.save_connection(save_input).await?;
            match backend
                .set_profile_appearance(&saved.profile.id, appearance)
                .await
            {
                Ok(()) => {
                    saved.is_production = appearance.is_production;
                    saved.accent_hex = appearance.accent_hex;
                    Ok(SaveOutcome::Saved(Box::new(saved)))
                }
                Err(error) => Ok(SaveOutcome::SavedButAppearanceFailed {
                    profile: Box::new(saved),
                    error,
                }),
            }
        });

        cx.spawn_in(window, async move |this, cx| {
            let res = task.await;
            let _ = this.update_in(cx, |modal, _, cx| {
                modal.busy = false;
                match res {
                    Ok(SaveOutcome::Saved(profile)) => {
                        cx.emit(ConnectModalEvent::Saved { profile });
                    }
                    Ok(SaveOutcome::SavedButAppearanceFailed { profile, error }) => {
                        let profile_id = profile.profile.id.clone();
                        modal.editing_profile_id = Some(profile_id.clone());
                        if saved_pw_flag {
                            modal.has_saved_password = true;
                        }
                        modal.error_message = Some(tr_fmt!(
                            "연결 프로필 '{}'은(는) 저장되었지만 표시 설정 저장에 실패했습니다: {}",
                            "Saved profile '{}', but appearance could not be saved. {}",
                            profile.name(),
                            error.message
                        ));
                        cx.emit(ConnectModalEvent::ProfilePersisted { profile_id });
                    }
                    Err(err) => {
                        modal.error_message = Some(err.message);
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn run_connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let mut form = self.snapshot_form(cx);
        if self.uri_mode {
            match build_connect_input(&form)
                .and_then(|input| input.uri_password().map_err(|err| err.message))
            {
                Ok(password) => form.password = password.unwrap_or_default(),
                Err(msg) => {
                    self.error_message = Some(msg);
                    cx.notify();
                    return;
                }
            }
        }
        let appearance = ProfileAppearance {
            is_production: form.is_production,
            accent_hex: form.accent_hex,
        };
        let should_save = self.editing_profile_id.is_some() || self.save_on_connect;

        self.busy = true;
        self.error_message = None;

        let backend = self.backend.clone();
        if should_save {
            let save_input = match build_save_connection_input(&form) {
                Ok(i) => i,
                Err(msg) => {
                    self.busy = false;
                    self.error_message = Some(msg);
                    cx.notify();
                    return;
                }
            };
            let secrets_override = build_connect_secrets_override(&form);
            let temporary = !form.save_secrets && secrets_override.is_some();
            let saved_pw_flag = form.save_secrets && !form.password.is_empty();

            enum SaveConnectOutcome {
                Connected(Box<ConnectSession>),
                SavedButAppearanceFailed {
                    profile: Box<SavedProfile>,
                    error: CommandError,
                },
                SavedButConnectFailed {
                    profile_id: String,
                    error: CommandError,
                },
            }

            let task = TokioBridge::spawn(cx, async move {
                let saved = backend.save_connection(save_input).await?;
                if let Err(error) = backend
                    .set_profile_appearance(&saved.profile.id, appearance)
                    .await
                {
                    return Ok(SaveConnectOutcome::SavedButAppearanceFailed {
                        profile: Box::new(saved),
                        error,
                    });
                }
                let saved_id = saved.profile.id.clone();
                match backend
                    .connect_saved_connection(&saved_id, secrets_override, None)
                    .await
                {
                    Ok(session) => Ok(SaveConnectOutcome::Connected(Box::new(session))),
                    Err(error) => Ok(SaveConnectOutcome::SavedButConnectFailed {
                        profile_id: saved_id,
                        error,
                    }),
                }
            });

            cx.spawn_in(window, async move |this, cx| {
                let res = task.await;
                let _ = this.update_in(cx, |modal, _, cx| {
                    modal.busy = false;
                    match res {
                        Ok(SaveConnectOutcome::Connected(session)) => {
                            cx.emit(ConnectModalEvent::Connected {
                                session,
                                reload_layout: true,
                                temporary,
                            });
                        }
                        Ok(SaveConnectOutcome::SavedButAppearanceFailed { profile, error }) => {
                            let profile_id = profile.profile.id.clone();
                            modal.editing_profile_id = Some(profile_id.clone());
                            if saved_pw_flag {
                                modal.has_saved_password = true;
                            }
                            modal.error_message = Some(tr_fmt!("연결 프로필 '{}'은(는) 저장되었지만 표시 설정 저장에 실패했습니다: {}", "Saved profile '{}', but appearance could not be saved. {}",
                                profile.name(),
                                error.message
                            ));
                            cx.emit(ConnectModalEvent::ProfilePersisted { profile_id });
                        }
                        Ok(SaveConnectOutcome::SavedButConnectFailed { profile_id, error }) => {
                            modal.editing_profile_id = Some(profile_id.clone());
                            if saved_pw_flag {
                                modal.has_saved_password = true;
                            }
                            modal.error_message = Some(error.message);
                            cx.emit(ConnectModalEvent::ProfilePersisted { profile_id });
                        }
                        Err(err) => {
                            modal.error_message = Some(err.message);
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
        } else {
            let connect_input = match build_connect_input(&form) {
                Ok(i) => i,
                Err(msg) => {
                    self.busy = false;
                    self.error_message = Some(msg);
                    cx.notify();
                    return;
                }
            };
            let label = non_empty_opt(&form.name);
            let task = TokioBridge::spawn(cx, async move {
                let session = backend
                    .connect(connect_input, label, Some(appearance))
                    .await?;
                Ok((session, false))
            });

            cx.spawn_in(window, async move |this, cx| {
                let res = task.await;
                let _ = this.update_in(cx, |modal, _, cx| {
                    modal.busy = false;
                    match res {
                        Ok((session, reload_layout)) => {
                            cx.emit(ConnectModalEvent::Connected {
                                session: Box::new(session),
                                reload_layout,
                                temporary: true,
                            });
                        }
                        Err(err) => {
                            modal.error_message = Some(err.message);
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
        }
        cx.notify();
    }

    fn field_label(label: &'static str, palette: DbGatePalette) -> Div {
        div()
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .text_color(palette.text_secondary)
            .child(label)
    }
}

impl Render for ConnectModal {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = DbGatePalette::for_cx(cx);
        let is_editing = self.editing_profile_id.is_some();
        let is_pg = self.engine == EngineKind::Postgres;

        let ssl_modes = ["disable", "prefer", "require", "verify-ca", "verify-full"];

        div()
            .id("connect-modal-backdrop")
            .track_focus(&self.focus_handle)
            .absolute()
            .inset_0()
            .bg(Hsla::black().opacity(0.6))
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if !this.busy {
                        cx.emit(ConnectModalEvent::Close);
                    }
                }),
            )
            .child(
                v_flex()
                    .w(px(620.))
                    .max_h(px(760.))
                    .rounded(px(10.))
                    .bg(palette.panel)
                    .border_1()
                    .border_color(palette.line)
                    .shadow_lg()
                    .overflow_hidden()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .child(
                        h_flex()
                            .px_4()
                            .py_3()
                            .items_center()
                            .justify_between()
                            .border_b_1()
                            .border_color(palette.line)
                            .child(
                                v_flex()
                                    .gap(px(2.))
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(palette.text)
                                            .child(if is_editing {
                                                tr!("연결 프로필 편집", "Edit connection")
                                            } else {
                                                tr!("새 데이터베이스 연결", "New database connection")
                                            }),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.))
                                            .text_color(palette.text_muted)
                                            .child(if self.save_secrets { tr!("비밀번호는 macOS 키체인에 안전하게 분리 저장됩니다.", "Passwords are stored separately in macOS Keychain.") } else { tr!("비밀번호를 키체인에 저장하지 않습니다.", "Passwords will not be saved in Keychain.") }),
                                    ),
                            )
                            .child(
                                Button::new("connect-modal-close")
                                    .label("×")
                                    .xsmall()
                                    .ghost()
                                    .disabled(self.busy)
                                    .on_click(cx.listener(|_, _, _, cx| {
                                        cx.emit(ConnectModalEvent::Close);
                                    })),
                            ),
                    )
                    .when_some(self.connected_session.clone(), |modal, info| {
                        let version_text = format_server_version(info.engine, &info.server_version)
                            .unwrap_or_else(|| {
                                tr!("버전 확인 불가", "Version unavailable").to_owned()
                            });
                        let (bg, fg, border, status_label) = if info.reconnect_required {
                            (
                                palette.dirty_bg,
                                palette.dirty_fg,
                                palette.dirty_border,
                                tr!(
                                    "이전 세션 연결 중 (재연결 필요)",
                                    "Previous session (reconnect required)"
                                ),
                            )
                        } else {
                            (
                                palette.success_bg,
                                palette.success_fg,
                                palette.line,
                                tr!("현재 연결됨", "Connected"),
                            )
                        };
                        modal.child(
                            h_flex()
                                .id("connect-modal-connected-version")
                                .w_full()
                                .px_4()
                                .py_2()
                                .gap_2()
                                .items_center()
                                .justify_between()
                                .bg(bg)
                                .border_b_1()
                                .border_color(border)
                                .child(
                                    h_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .items_center()
                                        .gap(px(6.))
                                        .child(
                                            div()
                                                .w(px(7.))
                                                .h(px(7.))
                                                .flex_shrink_0()
                                                .rounded(px(999.))
                                                .bg(fg),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(fg)
                                                .flex_shrink_0()
                                                .child(status_label),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(fg.opacity(0.65))
                                                .flex_shrink_0()
                                                .child("·"),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .font_family(cx.theme().mono_font_family.clone())
                                                .text_xs()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(fg)
                                                .child(version_text),
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap(px(5.))
                                        .flex_shrink_0()
                                        .child(
                                            div()
                                                .px(px(6.))
                                                .py(px(1.))
                                                .rounded(px(4.))
                                                .bg(palette.panel.opacity(0.65))
                                                .font_family(cx.theme().mono_font_family.clone())
                                                .text_size(px(10.5))
                                                .text_color(fg)
                                                .child(info.database_label),
                                        )
                                        .when(info.tls_active, |row| {
                                            row.child(
                                                div()
                                                    .px(px(5.))
                                                    .py(px(1.))
                                                    .rounded(px(4.))
                                                    .bg(palette.panel.opacity(0.65))
                                                    .text_size(px(10.))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(fg)
                                                    .child("TLS"),
                                            )
                                        })
                                        .when(info.ssh_active, |row| {
                                            row.child(
                                                div()
                                                    .px(px(5.))
                                                    .py(px(1.))
                                                    .rounded(px(4.))
                                                    .bg(palette.ssh_bg)
                                                    .text_size(px(10.))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(palette.ssh_fg)
                                                    .child("SSH"),
                                            )
                                        }),
                                ),
                        )
                    })
                    .child(
                        div()
                            .id("connect-modal-body")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .p_4()
                            .child(
                                v_flex()
                                    .gap_3()
                                    .child(
                                        h_flex()
                                            .gap_2()
                                            .items_end()
                                            .child(
                                                v_flex()
                                                    .gap_1()
                                                    .child(Self::field_label(tr!("엔진", "Engine"), palette))
                                                    .child(
                                                        h_flex()
                                                            .p(px(2.))
                                                            .rounded(px(6.))
                                                            .bg(palette.canvas)
                                                            .border_1()
                                                            .border_color(palette.line)
                                                            .gap(px(2.))
                                                            .child(
                                                                h_flex()
                                                                    .id("eng-pg")
                                                                    .px_2p5()
                                                                    .py_1()
                                                                    .gap_1p5()
                                                                    .items_center()
                                                                    .rounded(px(5.))
                                                                    .bg(if is_pg {
                                                                        palette.control
                                                                    } else {
                                                                        Hsla::transparent_black()
                                                                    })
                                                                    .text_xs()
                                                                    .font_weight(FontWeight::SEMIBOLD)
                                                                    .text_color(if is_pg {
                                                                        palette.text
                                                                    } else {
                                                                        palette.text_muted
                                                                    })
                                                                    .when(!is_editing, |d| {
                                                                        d.cursor_pointer()
                                                                    })
                                                                    .when(is_editing, |d| {
                                                                        d.opacity(0.55)
                                                                    })
                                                                    .child(engine_icon(
                                                                        EngineKind::Postgres,
                                                                        15.,
                                                                    ))
                                                                    .child("PostgreSQL")
                                                                    .on_mouse_down(
                                                                        MouseButton::Left,
                                                                        cx.listener(
                                                                            move |this, _, window, cx| {
                                                                                if !is_editing {
                                                                                    this.switch_engine(
                                                                                        EngineKind::Postgres,
                                                                                        window,
                                                                                        cx,
                                                                                    );
                                                                                }
                                                                            },
                                                                        ),
                                                                    ),
                                                            )
                                                            .child(
                                                                h_flex()
                                                                    .id("eng-redis")
                                                                    .px_2p5()
                                                                    .py_1()
                                                                    .gap_1p5()
                                                                    .items_center()
                                                                    .rounded(px(5.))
                                                                    .bg(if !is_pg {
                                                                        palette.control
                                                                    } else {
                                                                        Hsla::transparent_black()
                                                                    })
                                                                    .text_xs()
                                                                    .font_weight(FontWeight::SEMIBOLD)
                                                                    .text_color(if !is_pg {
                                                                        palette.text
                                                                    } else {
                                                                        palette.text_muted
                                                                    })
                                                                    .when(!is_editing, |d| {
                                                                        d.cursor_pointer()
                                                                    })
                                                                    .when(is_editing, |d| {
                                                                        d.opacity(0.55)
                                                                    })
                                                                    .child(engine_icon(
                                                                        EngineKind::Redis,
                                                                        15.,
                                                                    ))
                                                                    .child("Redis")
                                                                    .on_mouse_down(
                                                                        MouseButton::Left,
                                                                        cx.listener(
                                                                            move |this, _, window, cx| {
                                                                                if !is_editing {
                                                                                    this.switch_engine(
                                                                                        EngineKind::Redis,
                                                                                        window,
                                                                                        cx,
                                                                                    );
                                                                                }
                                                                            },
                                                                        ),
                                                                    ),
                                                            ),
                                                    ),
                                            )
                                            .child(
                                                v_flex()
                                                    .flex_1()
                                                    .gap_1()
                                                    .child(Self::field_label(tr!("연결 이름", "Connection name"), palette))
                                                    .child(Input::new(&self.name_input).small()),
                                            ),
                                    )
                                    .child(h_flex().gap_2()
                                        .child(Button::new("params-mode").small().label(tr!("개별 입력", "Parameters")).disabled(self.busy || !self.uri_mode)
                                            .on_click(cx.listener(|s,_,_,cx|{s.uri_mode=false;s.error_message=None;cx.notify();})))
                                        .child(Button::new("uri-mode").small().label(tr!("연결 문자열 (URI)", "Connection URI")).disabled(self.busy || self.uri_mode)
                                            .on_click(cx.listener(|s,_,w,cx|{s.uri_mode=true;s.error_message=None;s.uri_input.update(cx,|i,cx|i.focus(w,cx));cx.notify();}))))
                                    .when(self.uri_mode,|body|body.child(Input::new(&self.uri_input).small().mask_toggle()))
                                    .when(!self.uri_mode,|body|body
                                    .child(
                                        h_flex()
                                            .gap_2()
                                            .child(
                                                v_flex()
                                                    .flex_1()
                                                    .gap_1()
                                                    .child(Self::field_label(tr!("호스트", "Host"), palette))
                                                    .child(Input::new(&self.host_input).small()),
                                            )
                                            .child(
                                                v_flex()
                                                    .w(px(110.))
                                                    .gap_1()
                                                    .child(Self::field_label(tr!("포트", "Port"), palette))
                                                    .child(Input::new(&self.port_input).small()),
                                            ),
                                    )
                                    .when(is_pg, |body| {
                                        body.child(
                                            h_flex()
                                                .gap_2()
                                                .child(
                                                    v_flex()
                                                        .flex_1()
                                                        .gap_1()
                                                        .child(Self::field_label(tr!("데이터베이스", "Database"), palette))
                                                        .child(Input::new(&self.database_input).small()),
                                                )
                                                .child(
                                                    v_flex()
                                                        .flex_1()
                                                        .gap_1()
                                                        .child(Self::field_label(tr!("사용자", "User"), palette))
                                                        .child(Input::new(&self.pg_user_input).small()),
                                                ),
                                        )
                                    })
                                    .when(!is_pg, |body| {
                                        body.child(
                                            h_flex()
                                                .gap_2()
                                                .child(
                                                    v_flex()
                                                        .w(px(120.))
                                                        .gap_1()
                                                        .child(Self::field_label(tr!("DB 번호", "DB number"), palette))
                                                        .child(Input::new(&self.redis_db_input).small()),
                                                )
                                                .child(
                                                    v_flex()
                                                        .flex_1()
                                                        .gap_1()
                                                        .child(Self::field_label(tr!("사용자 (ACL)", "ACL user"), palette))
                                                        .child(
                                                            Input::new(&self.redis_username_input)
                                                                .small(),
                                                        ),
                                                ),
                                        )
                                    })
                                    .child(
                                        v_flex()
                                            .gap_1()
                                            .child(
                                                h_flex()
                                                    .justify_between()
                                                    .items_center()
                                                    .child(Self::field_label(tr!("비밀번호", "Password"), palette))
                                                    .when(self.has_saved_password, |r| {
                                                        r.child(
                                                            div()
                                                                .text_size(px(10.5))
                                                                .text_color(palette.success_fg)
                                                                .child(tr!("키체인 자격 증명 보관 중", "Credentials in Keychain")),
                                                        )
                                                    }),
                                            )
                                            .child(
                                                Input::new(&self.password_input)
                                                    .small()
                                                    .mask_toggle(),
                                            ),
                                    )
                                    )
                                    .child(
                                        v_flex()
                                            .gap_1()
                                            .child(Self::field_label(tr!("폴더", "Folder"), palette))
                                            .child(
                                                h_flex()
                                                    .gap_1()
                                                    .flex_wrap()
                                                    .child({
                                                        let active = self.folder_id.is_none();
                                                        Button::new("modal-folder-root")
                                                            .label(tr!("루트 (없음)", "Root"))
                                                            .xsmall()
                                                            .when(active, |b| b.primary())
                                                            .when(!active, |b| b.ghost())
                                                            .on_click(cx.listener(|this, _, _, cx| {
                                                                this.folder_id = None;
                                                                cx.notify();
                                                            }))
                                                    })
                                                    .children(self.folders.iter().map(|f| {
                                                        let fid = f.id.clone();
                                                        let active =
                                                            self.folder_id.as_deref() == Some(fid.as_str());
                                                        Button::new(SharedString::from(format!(
                                                            "modal-folder-{fid}"
                                                        )))
                                                        .label(f.name.clone())
                                                        .xsmall()
                                                        .when(active, |b| b.primary())
                                                        .when(!active, |b| b.ghost())
                                                        .on_click(cx.listener(
                                                            move |this, _, _, cx| {
                                                                this.folder_id = Some(fid.clone());
                                                                cx.notify();
                                                            },
                                                        ))
                                                    })),
                                            ),
                                    )
                                    .child(
                                        h_flex()
                                            .p_2()
                                            .rounded(px(6.))
                                            .bg(palette.canvas)
                                            .border_1()
                                            .border_color(palette.line_subtle)
                                            .items_center()
                                            .justify_between()
                                            .gap_2()
                                            .child(
                                                h_flex()
                                                    .items_center()
                                                    .gap_1p5()
                                                    .child(Self::field_label(tr!("색상", "Color"), palette))
                                                    .children(APPEARANCE_COLORS.iter().enumerate().map(
                                                        |(ix, &hex)| {
                                                            let selected = self.accent_hex == hex;
                                                            div()
                                                                .id(("swatch", ix))
                                                                .w(px(18.))
                                                                .h(px(18.))
                                                                .rounded(px(99.))
                                                                .bg(rgb(hex))
                                                                .cursor_pointer()
                                                                .when(selected, |s| {
                                                                    s.border_2()
                                                                        .border_color(palette.text)
                                                                })
                                                                .on_mouse_down(
                                                                    MouseButton::Left,
                                                                    cx.listener(
                                                                        move |this, _, _, cx| {
                                                                            this.accent_hex = hex;
                                                                            cx.notify();
                                                                        },
                                                                    ),
                                                                )
                                                        },
                                                    )),
                                            )
                                            .child(
                                                h_flex()
                                                    .gap_1p5()
                                                    .child(
                                                        Button::new("toggle-prod-badge")
                                                            .label(if self.is_production {
                                                                tr!("✓ ▲ 운영 배지", "✓ ▲ Production")
                                                            } else {
                                                                tr!("▲ 운영 배지", "▲ Production")
                                                            })
                                                            .xsmall()
                                                            .when(self.is_production, |b| b.primary())
                                                            .when(!self.is_production, |b| b.ghost())
                                                            .on_click(cx.listener(|this, _, _, cx| {
                                                                this.is_production =
                                                                    !this.is_production;
                                                                if this.is_production {
                                                                    this.accent_hex = 0xff8585;
                                                                }
                                                                cx.notify();
                                                            })),
                                                    )
                                                    .child(
                                                        Button::new("toggle-save-secrets")
                                                            .label(if self.save_secrets {
                                                                tr!("✓ 키체인 저장", "✓ Save to Keychain")
                                                            } else {
                                                                tr!("키체인 저장 안 함", "Do not save to Keychain")
                                                            })
                                                            .xsmall()
                                                            .when(self.save_secrets, |b| b.primary())
                                                            .when(!self.save_secrets, |b| b.ghost())
                                                            .on_click(cx.listener(|this, _, _, cx| {
                                                                this.save_secrets =
                                                                    !this.save_secrets;
                                                                cx.notify();
                                                            })),
                                                    ),
                                            ),
                                    )
                                    .child(
                                        v_flex()
                                            .rounded(px(6.))
                                            .bg(palette.canvas)
                                            .border_1()
                                            .border_color(palette.line)
                                            .child(
                                                h_flex()
                                                    .id("toggle-ssl-section")
                                                    .px_3()
                                                    .py_2()
                                                    .justify_between()
                                                    .items_center()
                                                    .cursor_pointer()
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        cx.listener(|this, _, _, cx| {
                                                            this.ssl_expanded = !this.ssl_expanded;
                                                            cx.notify();
                                                        }),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_xs()
                                                            .font_weight(FontWeight::SEMIBOLD)
                                                            .text_color(palette.text)
                                                            .child(if self.ssl_expanded {
                                                                tr!("▾ SSL / TLS 인증서 설정", "▾ SSL / TLS certificates")
                                                            } else {
                                                                tr!("▸ SSL / TLS 인증서 설정", "▸ SSL / TLS certificates")
                                                            }),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_size(px(11.))
                                                            .text_color(palette.text_muted)
                                                            .child(if is_pg {
                                                                format!("mode: {}", self.ssl_mode)
                                                            } else if self.redis_tls {
                                                                if self.redis_tls_verify {
                                                                    tr!("TLS (검증)", "TLS (verified)").into()
                                                                } else {
                                                                    tr!("TLS (비검증)", "TLS (unverified)").into()
                                                                }
                                                            } else {
                                                                tr!("평문", "Plaintext").into()
                                                            }),
                                                    ),
                                            )
                                            .when(self.ssl_expanded, |sec| {
                                                let ca_target = self.ca_cert_input.clone();
                                                let cc_target = self.client_cert_input.clone();
                                                let ck_target = self.client_key_input.clone();
                                                sec.child(
                                                    v_flex()
                                                        .px_3()
                                                        .pb_3()
                                                        .gap_2()
                                                        .border_t_1()
                                                        .border_color(palette.line_subtle)
                                                        .when(is_pg, |inner| {
                                                            inner.child(
                                                                h_flex()
                                                                    .pt_2()
                                                                    .gap_1()
                                                                    .flex_wrap()
                                                                    .items_center()
                                                                    .child(Self::field_label(
                                                                        "SSL Mode", palette,
                                                                    ))
                                                                    .children(ssl_modes.iter().map(
                                                                        |&mode| {
                                                                            let active =
                                                                                self.ssl_mode == mode;
                                                                            Button::new(
                                                                                SharedString::from(
                                                                                    format!(
                                                                                        "ssl-m-{mode}"
                                                                                    ),
                                                                                ),
                                                                            )
                                                                            .label(mode)
                                                                            .xsmall()
                                                                            .when(active, |b| {
                                                                                b.primary()
                                                                            })
                                                                            .when(!active, |b| {
                                                                                b.ghost()
                                                                            })
                                                                            .on_click(cx.listener(
                                                                                move |this, _, _, cx| {
                                                                                    this.ssl_mode =
                                                                                        mode.into();
                                                                                    cx.notify();
                                                                                },
                                                                            ))
                                                                        },
                                                                    )),
                                                            )
                                                        })
                                                        .when(!is_pg, |inner| {
                                                            inner.child(
                                                                h_flex()
                                                                    .pt_2()
                                                                    .gap_2()
                                                                    .child(
                                                                        Button::new("redis-tls-btn")
                                                                            .label(if self.redis_tls {
                                                                                tr!("✓ TLS 활성화", "✓ Enable TLS")
                                                                            } else {
                                                                                tr!("TLS 활성화", "Enable TLS")
                                                                            })
                                                                            .xsmall()
                                                                            .when(self.redis_tls, |b| {
                                                                                b.primary()
                                                                            })
                                                                            .when(!self.redis_tls, |b| {
                                                                                b.ghost()
                                                                            })
                                                                            .on_click(cx.listener(
                                                                                |this, _, _, cx| {
                                                                                    this.redis_tls =
                                                                                        !this.redis_tls;
                                                                                    cx.notify();
                                                                                },
                                                                            )),
                                                                    )
                                                                    .when(self.redis_tls, |r| {
                                                                        r.child(
                                                                            Button::new(
                                                                                "redis-tls-verify-btn",
                                                                            )
                                                                            .label(
                                                                                if self.redis_tls_verify {
                                                                                    tr!("✓ 인증서 검증", "✓ Verify certificate")
                                                                                } else {
                                                                                    tr!("인증서 검증 안 함", "Skip certificate verification")
                                                                                },
                                                                            )
                                                                            .xsmall()
                                                                            .when(
                                                                                self.redis_tls_verify,
                                                                                |b| b.primary(),
                                                                            )
                                                                            .when(
                                                                                !self.redis_tls_verify,
                                                                                |b| b.ghost(),
                                                                            )
                                                                            .on_click(cx.listener(
                                                                                |this, _, _, cx| {
                                                                                    this.redis_tls_verify =
                                                                                        !this.redis_tls_verify;
                                                                                    cx.notify();
                                                                                },
                                                                            )),
                                                                        )
                                                                    }),
                                                            )
                                                        })
                                                        .child(
                                                            h_flex()
                                                                .gap_1p5()
                                                                .items_center()
                                                                .child(
                                                                    div().flex_1().child(
                                                                        Input::new(&self.ca_cert_input)
                                                                            .small(),
                                                                    ),
                                                                )
                                                                .child(
                                                                    Button::new("pick-ca-cert")
                                                                        .label(tr!("CA 선택", "Choose CA"))
                                                                        .xsmall()
                                                                        .on_click(cx.listener(
                                                                            move |this, _, window, cx| {
                                                                                let title = resolve_ssl_file_dialog_title(Some("ca"), None);
                                                                                let dir = default_ssl_file_start_dir(None);
                                                                                this.pick_path_into(
                                                                                    ca_target.clone(),
                                                                                    title,
                                                                                    dir,
                                                                                    window,
                                                                                    cx,
                                                                                );
                                                                            },
                                                                        )),
                                                                ),
                                                        )
                                                        .child(
                                                            h_flex()
                                                                .gap_1p5()
                                                                .items_center()
                                                                .child(
                                                                    div().flex_1().child(
                                                                        Input::new(
                                                                            &self.client_cert_input,
                                                                        )
                                                                        .small(),
                                                                    ),
                                                                )
                                                                .child(
                                                                    Button::new("pick-client-cert")
                                                                        .label(tr!("인증서 선택", "Choose certificate"))
                                                                        .xsmall()
                                                                        .on_click(cx.listener(
                                                                            move |this, _, window, cx| {
                                                                                let title = resolve_ssl_file_dialog_title(Some("clientCert"), None);
                                                                                let dir = default_ssl_file_start_dir(None);
                                                                                this.pick_path_into(
                                                                                    cc_target.clone(),
                                                                                    title,
                                                                                    dir,
                                                                                    window,
                                                                                    cx,
                                                                                );
                                                                            },
                                                                        )),
                                                                ),
                                                        )
                                                        .child(
                                                            h_flex()
                                                                .gap_1p5()
                                                                .items_center()
                                                                .child(
                                                                    div().flex_1().child(
                                                                        Input::new(
                                                                            &self.client_key_input,
                                                                        )
                                                                        .small(),
                                                                    ),
                                                                )
                                                                .child(
                                                                    Button::new("pick-client-key")
                                                                        .label(tr!("키 선택", "Choose key"))
                                                                        .xsmall()
                                                                        .on_click(cx.listener(
                                                                            move |this, _, window, cx| {
                                                                                let title = resolve_ssl_file_dialog_title(Some("clientKey"), None);
                                                                                let dir = default_ssl_file_start_dir(None);
                                                                                this.pick_path_into(
                                                                                    ck_target.clone(),
                                                                                    title,
                                                                                    dir,
                                                                                    window,
                                                                                    cx,
                                                                                );
                                                                            },
                                                                        )),
                                                                ),
                                                        )
                                                        .child(
                                                            Input::new(&self.client_key_pass_input)
                                                                .small()
                                                                .mask_toggle(),
                                                        ),
                                                )
                                            }),
                                    )
                                    .child(
                                        v_flex()
                                            .rounded(px(6.))
                                            .bg(palette.canvas)
                                            .border_1()
                                            .border_color(palette.line)
                                            .child(
                                                h_flex()
                                                    .px_3()
                                                    .py_2()
                                                    .justify_between()
                                                    .items_center()
                                                    .child(
                                                        div()
                                                            .text_xs()
                                                            .font_weight(FontWeight::SEMIBOLD)
                                                            .text_color(palette.text)
                                                            .child(tr!("SSH 터널 (Bastion)", "SSH tunnel (bastion)")),
                                                    )
                                                    .child(
                                                        Button::new("toggle-ssh-enabled")
                                                            .label(if self.ssh_enabled {
                                                                tr!("✓ SSH 사용", "✓ Use SSH")
                                                            } else {
                                                                tr!("사용 안 함", "Disabled")
                                                            })
                                                            .xsmall()
                                                            .when(self.ssh_enabled, |b| b.primary())
                                                            .when(!self.ssh_enabled, |b| b.ghost())
                                                            .on_click(cx.listener(
                                                                |this, _, _, cx| {
                                                                    this.ssh_enabled =
                                                                        !this.ssh_enabled;
                                                                    cx.notify();
                                                                },
                                                            )),
                                                    ),
                                            )
                                            .when(self.ssh_enabled, |sec| {
                                                let ssh_key_target = self.ssh_key_path_input.clone();
                                                let is_key =
                                                    self.ssh_auth_mode == SshAuthMode::KeyFile;
                                                sec.child(
                                                    v_flex()
                                                        .px_3()
                                                        .pb_3()
                                                        .pt_2()
                                                        .gap_2()
                                                        .border_t_1()
                                                        .border_color(palette.line_subtle)
                                                        .child(
                                                            h_flex()
                                                                .gap_2()
                                                                .child(
                                                                    v_flex()
                                                                        .flex_1()
                                                                        .gap_1()
                                                                        .child(Self::field_label(
                                                                            tr!("SSH 호스트", "SSH host"),
                                                                            palette,
                                                                        ))
                                                                        .child(
                                                                            Input::new(
                                                                                &self.ssh_host_input,
                                                                            )
                                                                            .small(),
                                                                        ),
                                                                )
                                                                .child(
                                                                    v_flex()
                                                                        .w(px(90.))
                                                                        .gap_1()
                                                                        .child(Self::field_label(
                                                                            tr!("포트", "Port"),
                                                                            palette,
                                                                        ))
                                                                        .child(
                                                                            Input::new(
                                                                                &self.ssh_port_input,
                                                                            )
                                                                            .small(),
                                                                        ),
                                                                )
                                                                .child(
                                                                    v_flex()
                                                                        .w(px(140.))
                                                                        .gap_1()
                                                                        .child(Self::field_label(
                                                                            tr!("SSH 사용자", "SSH user"),
                                                                            palette,
                                                                        ))
                                                                        .child(
                                                                            Input::new(
                                                                                &self.ssh_user_input,
                                                                            )
                                                                            .small(),
                                                                        ),
                                                                ),
                                                        )
                                                        .child(
                                                            h_flex()
                                                                .gap_1p5()
                                                                .items_center()
                                                                .justify_between()
                                                                .child(
                                                                    h_flex()
                                                                        .gap_1()
                                                                        .child(
                                                                            Button::new("ssh-auth-key")
                                                                                .label(tr!("키 파일", "Key file"))
                                                                                .xsmall()
                                                                                .when(is_key, |b| {
                                                                                    b.primary()
                                                                                })
                                                                                .when(!is_key, |b| {
                                                                                    b.ghost()
                                                                                })
                                                                                .on_click(
                                                                                    cx.listener(
                                                                                        |this, _, _, cx| {
                                                                                            this.ssh_auth_mode = SshAuthMode::KeyFile;
                                                                                            cx.notify();
                                                                                        },
                                                                                    ),
                                                                                ),
                                                                        )
                                                                        .child(
                                                                            Button::new("ssh-auth-pw")
                                                                                .label(tr!("비밀번호", "Password"))
                                                                                .xsmall()
                                                                                .when(!is_key, |b| {
                                                                                    b.primary()
                                                                                })
                                                                                .when(is_key, |b| {
                                                                                    b.ghost()
                                                                                })
                                                                                .on_click(
                                                                                    cx.listener(
                                                                                        |this, _, _, cx| {
                                                                                            this.ssh_auth_mode = SshAuthMode::Password;
                                                                                            cx.notify();
                                                                                        },
                                                                                    ),
                                                                                ),
                                                                        ),
                                                                )
                                                                .child(
                                                                    Button::new("ssh-strict-hk")
                                                                        .label(
                                                                            if self.ssh_strict_host_key {
                                                                                tr!("✓ known_hosts 엄격 검사", "✓ Strict known_hosts check")
                                                                            } else {
                                                                                tr!("known_hosts 엄격 검사", "Strict known_hosts check")
                                                                            },
                                                                        )
                                                                        .xsmall()
                                                                        .when(
                                                                            self.ssh_strict_host_key,
                                                                            |b| b.primary(),
                                                                        )
                                                                        .when(
                                                                            !self.ssh_strict_host_key,
                                                                            |b| b.ghost(),
                                                                        )
                                                                        .on_click(cx.listener(
                                                                            |this, _, _, cx| {
                                                                                this.ssh_strict_host_key =
                                                                                    !this.ssh_strict_host_key;
                                                                                cx.notify();
                                                                            },
                                                                        )),
                                                                ),
                                                        )
                                                        .when(is_key, |inner| {
                                                            inner
                                                                .child(
                                                                    h_flex()
                                                                        .gap_1p5()
                                                                        .items_center()
                                                                        .child(
                                                                            div().flex_1().child(
                                                                                Input::new(
                                                                                    &self.ssh_key_path_input,
                                                                                )
                                                                                .small(),
                                                                            ),
                                                                        )
                                                                        .child(
                                                                            Button::new("pick-ssh-key")
                                                                                .label(tr!("키 선택", "Choose key"))
                                                                                .xsmall()
                                                                                .on_click(
                                                                                    cx.listener(
                                                                                        move |this, _, window, cx| {
                                                                                            let dir = default_ssh_key_dir();
                                                                                            this.pick_path_into(
                                                                                                ssh_key_target.clone(),
                                                                                                tr!("SSH 개인 키 선택", "Choose SSH private key").into(),
                                                                                                dir,
                                                                                                window,
                                                                                                cx,
                                                                                            );
                                                                                        },
                                                                                    ),
                                                                                ),
                                                                        ),
                                                                )
                                                                .child(
                                                                    Input::new(
                                                                        &self.ssh_passphrase_input,
                                                                    )
                                                                    .small()
                                                                    .mask_toggle(),
                                                                )
                                                        })
                                                        .when(!is_key, |inner| {
                                                            inner.child(
                                                                Input::new(&self.ssh_password_input)
                                                                    .small()
                                                                    .mask_toggle(),
                                                            )
                                                        }),
                                                )
                                            }),
                                    )
                                    .when_some(self.test_result.clone(), |body, res| match res {
                                        Ok(ok) => {
                                            let version_text = format_server_version(
                                                ok.engine,
                                                &ok.server_version,
                                            )
                                            .unwrap_or_else(|| {
                                                tr!("버전 확인 불가", "Version unavailable")
                                                    .to_owned()
                                            });
                                            body.child(
                                                h_flex()
                                                    .px_3()
                                                    .py_2()
                                                    .rounded(px(6.))
                                                    .bg(palette.success_bg)
                                                    .text_color(palette.success_fg)
                                                    .text_xs()
                                                    .justify_between()
                                                    .child(tr_fmt!(
                                                        "연결 성공 · {} ({} ms)",
                                                        "Connected · {} ({} ms)",
                                                        version_text,
                                                        ok.elapsed_ms
                                                    ))
                                                    .child(format!(
                                                        "{}{}",
                                                        if ok.tls_active { "TLS " } else { "" },
                                                        if ok.ssh_active { "SSH" } else { "" }
                                                    )),
                                            )
                                        }
                                        Err(msg) => body.child(
                                            div()
                                                .px_3()
                                                .py_2()
                                                .rounded(px(6.))
                                                .bg(palette.prod_bg)
                                                .text_color(palette.prod_fg)
                                                .text_xs()
                                                .child(tr_fmt!("연결 테스트 실패: {msg}", "Connection test failed. {msg}")),
                                        ),
                                    })
                                    .when_some(self.error_message.clone(), |body, msg| {
                                        body.child(
                                            div()
                                                .px_3()
                                                .py_2()
                                                .rounded(px(6.))
                                                .bg(palette.prod_bg)
                                                .text_color(palette.prod_fg)
                                                .text_xs()
                                                .child(msg),
                                        )
                                    }),
                            ),
                    )
                    .child(
                        h_flex()
                            .px_4()
                            .py_3()
                            .items_center()
                            .justify_between()
                            .border_t_1()
                            .border_color(palette.line)
                            .bg(palette.canvas)
                            .child(
                                h_flex()
                                    .gap_2()
                                    .items_center()
                                    .child(
                                        Button::new("modal-test-btn")
                                            .label(if self.busy {
                                                tr!("확인 중...", "Checking...")
                                            } else {
                                                tr!("연결 테스트", "Test connection")
                                            })
                                            .small()
                                            .disabled(self.busy)
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.run_test(window, cx);
                                            })),
                                    )
                                    .when(!is_editing, |row| {
                                        row.child(
                                            Button::new("toggle-save-on-connect")
                                                .label(if self.save_on_connect {
                                                    tr!("✓ 연결 시 저장", "✓ Save on connect")
                                                } else {
                                                    tr!("임시 연결", "Temporary connection")
                                                })
                                                .xsmall()
                                                .ghost()
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.save_on_connect = !this.save_on_connect;
                                                    cx.notify();
                                                })),
                                        )
                                    }),
                            )
                            .child(
                                h_flex()
                                    .gap_2()
                                    .child(
                                        Button::new("modal-cancel-btn")
                                            .label(tr!("취소", "Cancel"))
                                            .small()
                                            .ghost()
                                            .disabled(self.busy)
                                            .on_click(cx.listener(|_, _, _, cx| {
                                                cx.emit(ConnectModalEvent::Close);
                                            })),
                                    )
                                    .child(
                                        Button::new("modal-save-btn")
                                            .label(tr!("저장", "Save"))
                                            .small()
                                            .disabled(self.busy)
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.run_save(window, cx);
                                            })),
                                    )
                                    .child(
                                        Button::new("modal-connect-btn")
                                            .label(if self.busy {
                                                tr!("연결 중...", "Connecting...")
                                            } else {
                                                tr!("연결", "Connect")
                                            })
                                            .small()
                                            .primary()
                                            .disabled(self.busy)
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.run_connect(window, cx);
                                            })),
                                    ),
                            ),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::ConnectModal;
    use crate::backend::DbGateBackend;
    use crate::backend::mock::MockBackend;
    use gpui::EntityInputHandler as _;
    use std::sync::Arc;

    #[gpui::test]
    fn has_active_ime_composition_detects_preedit_on_modal_inputs(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        let backend: Arc<dyn DbGateBackend> = Arc::new(MockBackend::new());
        let (modal, vcx) = cx.add_window_view(|window, cx| {
            ConnectModal::new(backend, Vec::new(), None, window, cx)
        });

        assert!(!vcx.update(|window, cx| modal.update(cx, |m, cx| m.has_active_ime_composition(window, cx))));

        vcx.update(|window, cx| {
            let input = modal.read(cx).name_input.clone();
            input.update(cx, |state, cx| {
                state.replace_and_mark_text_in_range(None, "ㅎ", None, window, cx);
            });
        });
        assert!(vcx.update(|window, cx| modal.update(cx, |m, cx| m.has_active_ime_composition(window, cx))));

        vcx.update(|window, cx| {
            let input = modal.read(cx).name_input.clone();
            input.update(cx, |state, cx| {
                state.replace_text_in_range(None, "한", window, cx);
            });
        });
        assert!(!vcx.update(|window, cx| modal.update(cx, |m, cx| m.has_active_ime_composition(window, cx))));
    }
}
