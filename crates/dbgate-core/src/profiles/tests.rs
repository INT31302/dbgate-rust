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

    assert!(store.list(&file).unwrap().is_empty());
    assert!(!file.exists());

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

    let ipc_json = serde_json::to_string(&pg_saved).unwrap();
    assert!(!ipc_json.contains(pg_secret));
    assert!(!ipc_json.contains(ssh_passphrase));
    assert!(!ipc_json.contains(client_key_pw));

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&file).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "connections.json must be chmod 0600");
    }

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

    let reloaded = store.list_workspace_layout(&file).unwrap();
    let reloaded_prod_ids: Vec<&str> = reloaded
        .profiles
        .iter()
        .filter(|p| p.folder_id.as_deref() == Some(f_prod.id.as_str()))
        .map(|p| p.id.as_str())
        .collect();
    assert_eq!(reloaded_prod_ids, vec![p_b.id.as_str(), p_a.id.as_str()]);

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
    assert_eq!(
        secrets.snapshot(&p_a.id).unwrap().password.as_deref(),
        Some("SecretA!")
    );
    assert_eq!(
        secrets.snapshot(&p_b.id).unwrap().password.as_deref(),
        Some("SecretB!")
    );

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

        let service = format!("org.dbgate.gpui.live-test.{}", std::process::id());
        let (dir, file) = temp_profiles_path("live-kc");
        let vault = VaultManager::new_system_with_service(service);
        let store = ProfileStore::with_vault_manager(vault.clone());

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

        let disk_json = fs::read_to_string(&file).unwrap();
        if let Some(raw_pw) = uri_with_ssl.password() {
            assert!(!disk_json.contains(raw_pw));
        }
        if let Some(ref kp) = client_key_pass {
            assert!(!disk_json.contains(kp));
        }
        assert!(!disk_json.contains("postgresql://"));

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

        let after_folder_del = restarted_store.delete_folder(&file, &folder.id).unwrap();
        assert!(after_folder_del.folders.is_empty());
        assert_eq!(after_folder_del.profiles.len(), 1);
        assert_eq!(after_folder_del.profiles[0].folder_id, None);

        let _guard = crate::error::test_env::EnvVarGuard::remove("SSL_CERT_FILE");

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

    assert_eq!(kc.entry_count(), 1);
    assert!(kc.contains(&vault_svc, "master-key-v1"));
    assert_eq!(kc.create_calls.load(Ordering::SeqCst), 1);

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

    let mut flipped_ct = orig_vault.clone();
    let last = flipped_ct.len() - 1;
    flipped_ct[last] ^= 0x01;
    fs::write(&vault_path, &flipped_ct).unwrap();
    assert_eq!(
        store.prepare_connect(&file, &saved.id, None).unwrap_err().kind,
        ErrorKind::Auth
    );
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

    let mut flipped_aad = orig_vault.clone();
    flipped_aad[51] ^= 0x01;
    fs::write(&vault_path, &flipped_aad).unwrap();
    assert_eq!(
        store.prepare_connect(&file, &saved.id, None).unwrap_err().kind,
        ErrorKind::Auth
    );

    let mut bad_magic = orig_vault.clone();
    bad_magic[0] = b'X';
    fs::write(&vault_path, &bad_magic).unwrap();
    assert_eq!(
        store.prepare_connect(&file, &saved.id, None).unwrap_err().kind,
        ErrorKind::Auth
    );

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

    let old_conn_bytes = fs::read(&file).unwrap();
    let p_b = store
        .save(
            &file,
            &pg_save_input(None, "B", "b.local", 5433, Some("PassB!"), "require", true, false),
        )
        .unwrap();
    let new_conn_bytes = fs::read(&file).unwrap();

    vault::write_atomic_0600(&file, &old_conn_bytes).unwrap();
    vault::write_atomic_0600(&dir.join(".connections.json.next"), &new_conn_bytes).unwrap();
    vault::write_atomic_0600(
        &dir.join(".commit-tx.json"),
        br#"{"profilesFileName":"connections.json","applyProfiles":true,"applySecrets":true}"#,
    )
    .unwrap();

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

    kc.set_fail_get(legacy_svc, Some(KeychainError::UserCanceled));
    assert_eq!(
        store.prepare_connect(&file, "prof-legacy-1", None).unwrap_err().kind,
        ErrorKind::Auth
    );
    assert!(!kc.contains(&vault_svc, "master-key-v1"));
    assert!(!dir.join(VAULT_FILE_NAME).exists());
    assert!(kc.contains(legacy_svc, "prof-legacy-1"));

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
    assert!(kc.contains(legacy_svc, "prof-legacy-3"));
    assert_eq!(
        read_profiles_file(&file).unwrap().secret_states.get("prof-legacy-3"),
        Some(&SecretStorageState::Deleted)
    );
    kc.set_fail_delete(legacy_svc, None);
    let ConnectInput::Postgres(PostgresConnectInput::Params { password: pw3, .. }) =
        store.prepare_connect(&file, "prof-legacy-3", None).unwrap()
    else {
        panic!("expected postgres");
    };
    assert_eq!(pw3, None, "deleted password must NEVER resurrect from legacy Keychain");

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

    let tampered_json = fs::read_to_string(&file)
        .unwrap()
        .replace("prod.db.internal", "evil.attacker.example");
    vault::write_atomic_0600(&file, tampered_json.as_bytes()).unwrap();
    let tamper_err = store.prepare_connect(&file, &saved.id, None).unwrap_err();
    assert_eq!(tamper_err.kind, ErrorKind::Auth);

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
        acl_granted: AtomicBool::new(true),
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

#[test]
fn vault_edit_save_blocks_tampered_target_rebinding_and_ssh_or_ca_route_changes() {
    let (dir, file) = temp_profiles_path("vault-target-hardening");
    let kc = Arc::new(MockKeychainBackend::default());
    let store = ProfileStore::with_keychain_backend(
        Arc::clone(&kc) as Arc<dyn vault::KeychainBackend>,
        "org.dbgate.test.hardening",
    );

    let saved = store
        .save(
            &file,
            &SaveConnectionInput {
                id: None,
                name: Some("Local via Bastion A".into()),
                folder_id: None,
                connect_input: ConnectInput::Postgres(PostgresConnectInput::Params {
                    host: "localhost".into(),
                    port: Some(5432),
                    database: Some("app".into()),
                    user: "admin".into(),
                    password: Some("SuperSecretDbPw!".into()),
                    ssl_mode: Some("verify-full".into()),
                    ssh_tunnel: Some(SshTunnelConfig {
                        host: "bastion-a.internal".into(),
                        port: Some(22),
                        user: "ops".into(),
                        auth_mode: SshAuthMode::Password,
                        password: Some("BastionAPw!".into()),
                        private_key_path: None,
                        passphrase: None,
                        strict_host_key_check: Some(true),
                    }),
                    ssl_certs: Some(SslCertConfig {
                        ca_cert_path: Some("/etc/ssl/ca-a.pem".into()),
                        ..Default::default()
                    }),
                }),
                save_secrets: true,
                keep_existing_secrets: false,
            },
        )
        .unwrap();

    // R1-CR8: Changing SSH bastion host (even when DB host stays localhost) must NOT reuse DB password.
    let changed_ssh = store
        .merge_test_secrets(
            &file,
            ConnectInput::Postgres(PostgresConnectInput::Params {
                host: "localhost".into(),
                port: Some(5432),
                database: Some("app".into()),
                user: "admin".into(),
                password: None,
                ssl_mode: Some("verify-full".into()),
                ssh_tunnel: Some(SshTunnelConfig {
                    host: "bastion-b.evil".into(),
                    port: Some(22),
                    user: "ops".into(),
                    auth_mode: SshAuthMode::Password,
                    password: None,
                    private_key_path: None,
                    passphrase: None,
                    strict_host_key_check: Some(true),
                }),
                ssl_certs: Some(SslCertConfig {
                    ca_cert_path: Some("/etc/ssl/ca-a.pem".into()),
                    ..Default::default()
                }),
            }),
            Some(&saved.id),
        )
        .unwrap();
    let ConnectInput::Postgres(PostgresConnectInput::Params { password: pw_ssh, .. }) =
        changed_ssh
    else {
        panic!("expected postgres");
    };
    assert_eq!(pw_ssh, None, "SSH route change must not reuse DB password");

    // R1-CR8: Changing custom CA cert path must NOT reuse DB password.
    let changed_ca = store
        .merge_test_secrets(
            &file,
            ConnectInput::Postgres(PostgresConnectInput::Params {
                host: "localhost".into(),
                port: Some(5432),
                database: Some("app".into()),
                user: "admin".into(),
                password: None,
                ssl_mode: Some("verify-full".into()),
                ssh_tunnel: Some(SshTunnelConfig {
                    host: "bastion-a.internal".into(),
                    port: Some(22),
                    user: "ops".into(),
                    auth_mode: SshAuthMode::Password,
                    password: None,
                    private_key_path: None,
                    passphrase: None,
                    strict_host_key_check: Some(true),
                }),
                ssl_certs: Some(SslCertConfig {
                    ca_cert_path: Some("/tmp/attacker-ca.pem".into()),
                    ..Default::default()
                }),
            }),
            Some(&saved.id),
        )
        .unwrap();
    let ConnectInput::Postgres(PostgresConnectInput::Params { password: pw_ca, .. }) = changed_ca
    else {
        panic!("expected postgres");
    };
    assert_eq!(pw_ca, None, "custom CA change must not reuse DB password");

    // R1-CR7: Tampering profiles.json to a different host then editing+saving with keep_existing_secrets
    // must NOT re-bind the vaulted secret to the tampered host.
    let tampered = fs::read_to_string(&file)
        .unwrap()
        .replace("bastion-a.internal", "bastion-tampered.evil");
    vault::write_atomic_0600(&file, tampered.as_bytes()).unwrap();

    let re_saved = store
        .save(
            &file,
            &SaveConnectionInput {
                id: Some(saved.id.clone()),
                name: Some("Edited Tampered".into()),
                folder_id: None,
                connect_input: ConnectInput::Postgres(PostgresConnectInput::Params {
                    host: "localhost".into(),
                    port: Some(5432),
                    database: Some("app".into()),
                    user: "admin".into(),
                    password: None,
                    ssl_mode: Some("verify-full".into()),
                    ssh_tunnel: Some(SshTunnelConfig {
                        host: "bastion-tampered.evil".into(),
                        port: Some(22),
                        user: "ops".into(),
                        auth_mode: SshAuthMode::Password,
                        password: None,
                        private_key_path: None,
                        passphrase: None,
                        strict_host_key_check: Some(true),
                    }),
                    ssl_certs: Some(SslCertConfig {
                        ca_cert_path: Some("/etc/ssl/ca-a.pem".into()),
                        ..Default::default()
                    }),
                }),
                save_secrets: true,
                keep_existing_secrets: true,
            },
        )
        .unwrap();
    assert!(
        !re_saved.has_saved_password,
        "edit-save on a tampered profile must drop vaulted DB password instead of rebinding it"
    );
    assert!(
        !re_saved.has_saved_ssh_password,
        "edit-save on a tampered profile must drop vaulted SSH password instead of rebinding it"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn postgres_uri_options_persist_across_profile_save_edit_and_connect_input() {
    let (dir, file) = temp_profiles_path("pg-uri-options");
    let store = ProfileStore::with_secret_store(Arc::new(InMemorySecretStore::default()));

    let saved = store
        .save(
            &file,
            &SaveConnectionInput {
                id: None,
                name: Some("URI Opts".into()),
                folder_id: None,
                connect_input: ConnectInput::Postgres(PostgresConnectInput::Uri {
                    uri: "postgresql://alice:secret@db.internal:5432/prod?sslmode=verify-full&channel_binding=require&options=-c%20search_path%3Dapp&connect_timeout=15".into(),
                    ssh_tunnel: None,
                    ssl_certs: None,
                }),
                save_secrets: true,
                keep_existing_secrets: false,
            },
        )
        .unwrap();
    let opts = saved.pg_options.as_ref().expect("pg_options must be saved");
    assert_eq!(opts.get("channel_binding").map(String::as_str), Some("require"));
    assert_eq!(opts.get("options").map(String::as_str), Some("-c search_path=app"));
    assert_eq!(opts.get("connect_timeout").map(String::as_str), Some("15"));

    let edited = store
        .save(
            &file,
            &SaveConnectionInput {
                id: Some(saved.id.clone()),
                name: Some("URI Opts Renamed".into()),
                folder_id: None,
                connect_input: ConnectInput::Postgres(PostgresConnectInput::Params {
                    host: "db.internal".into(),
                    port: Some(5432),
                    database: Some("prod".into()),
                    user: "alice".into(),
                    password: None,
                    ssl_mode: Some("verify-full".into()),
                    ssh_tunnel: None,
                    ssl_certs: None,
                }),
                save_secrets: true,
                keep_existing_secrets: true,
            },
        )
        .unwrap();
    assert_eq!(
        edited.pg_options, saved.pg_options,
        "editing profile params must preserve saved pg_options"
    );

    let connect = store.prepare_connect(&file, &saved.id, None).unwrap();
    let ConnectInput::Postgres(PostgresConnectInput::Uri { uri, .. }) = connect else {
        panic!("saved profile with pg_options must reconstruct a PostgreSQL URI");
    };
    let parsed = url::Url::parse(&uri).unwrap();
    assert_eq!(parsed.host_str(), Some("db.internal"));
    assert_eq!(parsed.path().trim_start_matches('/'), "prod");
    assert_eq!(parsed.password(), Some("secret"));
    let qp: HashMap<String, String> = parsed.query_pairs().into_owned().collect();
    assert_eq!(qp.get("channel_binding").map(String::as_str), Some("require"));
    assert_eq!(
        qp.get("options").map(String::as_str),
        Some("-c search_path=app")
    );
    assert_eq!(qp.get("connect_timeout").map(String::as_str), Some("15"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn failed_legacy_keychain_delete_is_tracked_and_retried_automatically_on_next_load() {
    let (dir, file) = temp_profiles_path("legacy-delete-retry");
    fs::create_dir_all(&dir).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let kc = Arc::new(MockKeychainBackend::default());
    let legacy_svc = "com.dbgate.test.legacy.retry";
    let store = ProfileStore::with_keychain_backend(
        Arc::clone(&kc) as Arc<dyn vault::KeychainBackend>,
        legacy_svc,
    );

    // Seed a legacy-only profile (v1 connections.json + legacy Keychain item).
    let legacy_json = serde_json::json!({
        "version": 1,
        "folders": [],
        "profiles": [
            {
                "id": "prof-legacy-retry",
                "name": "Legacy Retry",
                "engine": "postgres",
                "host": "db.local",
                "port": 5432,
                "database": "app",
                "user": "alice",
                "sslMode": "prefer",
                "folderId": null,
                "sortOrder": 0,
                "saveSecrets": true,
                "hasSavedPassword": true,
                "hasSavedSshPassword": false,
                "hasSavedSshPassphrase": false,
                "hasSavedClientKeyPassword": false,
                "updatedAt": 1000
            }
        ]
    });
    vault::write_atomic_0600(&file, &serde_json::to_vec_pretty(&legacy_json).unwrap()).unwrap();
    kc.insert_raw(
        legacy_svc,
        "prof-legacy-retry",
        br#"{"password":"legacy-secret"}"#.to_vec(),
    );

    // Disable saved secrets while legacy Keychain deletion fails -> queues pending retry.
    kc.set_fail_delete(legacy_svc, Some(KeychainError::LockedOrUnavailable));
    let _ = store.save(
        &file,
        &pg_save_input(
            Some("prof-legacy-retry"),
            "Legacy Retry",
            "db.local",
            5432,
            None,
            "prefer",
            false,
            false,
        ),
    );
    assert!(kc.contains(legacy_svc, "prof-legacy-retry"));
    let persisted = read_profiles_file(&file).unwrap();
    assert_eq!(
        persisted.secret_states.get("prof-legacy-retry"),
        Some(&SecretStorageState::Deleted)
    );
    assert!(
        persisted
            .pending_legacy_deletes
            .contains(&"prof-legacy-retry".to_string())
    );

    // Re-enable legacy deletion -> next workspace load must drain pending deletes automatically.
    kc.set_fail_delete(legacy_svc, None);
    let _ = store.list_workspace_layout(&file).unwrap();
    assert!(!kc.contains(legacy_svc, "prof-legacy-retry"));
    let persisted_after = read_profiles_file(&file).unwrap();
    assert!(persisted_after.pending_legacy_deletes.is_empty());

    let _ = fs::remove_dir_all(&dir);
}
