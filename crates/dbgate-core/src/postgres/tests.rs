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

    assert!(should_fallback_database(&CommandError::connection(
        Some("3D000".into()),
        "missing db"
    )));
    assert!(should_fallback_database(&CommandError::connection(
        Some("42501".into()),
        "permission denied"
    )));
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

        let endless = "SELECT a.id, b.id, 'x' AS id, plus_one(a.id)
             FROM small a, small b, small c, small d; -- note";
        let started = std::time::Instant::now();
        let res = db.execute(endless).await.unwrap();
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(res.columns, ["id", "id", "id", "plus_one"]);
        assert_eq!(res.rows.len(), MAX_PREVIEW_ROWS);
        assert_eq!(res.truncation_reason, Some(TruncationReason::Rows));
        assert_eq!(res.count, MAX_PREVIEW_ROWS as u64);
        assert_eq!(res.statement_count, 1);

        let exact = db
            .execute("SELECT id FROM small WHERE id <= 500 ORDER BY id DESC")
            .await
            .unwrap();
        assert_eq!((exact.rows.len(), exact.count, exact.truncated), (500, 500, false));
        assert_eq!(cell(&exact), "500");
        assert_eq!(exact.rows[499][0].as_deref(), Some("1"));

        let touched = db.execute("SELECT touch(id) FROM small").await.unwrap();
        assert_eq!((touched.rows.len(), touched.count, touched.truncated), (500, 600, true));
        assert_eq!(cell(&db.execute("SELECT count(*) FROM log").await.unwrap()), "600");
        let written = db
            .execute("WITH d AS (DELETE FROM log RETURNING id) SELECT * FROM d")
            .await
            .unwrap();
        assert_eq!(written.count, 600);
        assert_eq!(cell(&db.execute("SELECT count(*) FROM log").await.unwrap()), "0");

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

        if sw_dbs.iter().any(|d| d == "mvp_secondary") {
            let (sec_info, sec_rels, _) =
                omitted_db.switch_database("mvp_secondary").await.unwrap();
            assert_eq!(sec_info.database, "mvp_secondary");
            assert!(sec_rels.iter().any(|r| r.name == "secondary_only_table"));
        }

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

        if let Ok(ca_cert_path) = std::env::var("DBGATE_TEST_CA_CERT") {
            let _guard = EnvVarGuard::remove("SSL_CERT_FILE");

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
            if ca_db.databases().await.iter().any(|d| d == "mvp_secondary") {
                let (sw_info, _, _) = ca_db.switch_database("mvp_secondary").await.unwrap();
                assert_eq!(sw_info.database, "mvp_secondary");
                assert_eq!(
                    sw_info.ssl_certs.as_ref().and_then(|s| s.ca_cert_path.as_deref()),
                    Some(ca_cert_path.as_str())
                );
            }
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

            if let (Ok(client_cert_path), Ok(client_key_path)) = (
                std::env::var("DBGATE_TEST_CLIENT_CERT"),
                std::env::var("DBGATE_TEST_CLIENT_KEY"),
            ) {
                let key_pass = std::env::var("DBGATE_TEST_CLIENT_KEY_PASS").ok();
                let mtls_user = std::env::var("DBGATE_TEST_MTLS_USER")
                    .unwrap_or_else(|_| decoded_user.clone());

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

        if let Ok(ssh_port_str) = std::env::var("DBGATE_SSH_TEST_PORT") {
            let ssh_port: u16 = ssh_port_str.parse().unwrap();
            let ssh_user = std::env::var("DBGATE_SSH_TEST_USER")
                .expect("Set DBGATE_SSH_TEST_USER for SSH tunnel tests");
            let ssh_password = || {
                std::env::var("DBGATE_SSH_TEST_PASS")
                    .expect("Set DBGATE_SSH_TEST_PASS for SSH password authentication")
            };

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

#[test]
fn pg_version_parsing_and_catalog_badge_cover_all_postgresql_formats() {
    assert_eq!(parse_pg_version_num("16.4"), Some(160_004));
    assert_eq!(
        parse_pg_version_num("16.4 (Debian 16.4-1.pgdg120+1)"),
        Some(160_004)
    );
    assert_eq!(
        parse_pg_version_num("PostgreSQL 16.4 (Mock)"),
        Some(160_004)
    );
    assert_eq!(parse_pg_version_num("18beta1"), Some(180_000));
    assert_eq!(parse_pg_version_num("15"), Some(150_000));
    assert_eq!(parse_pg_version_num("9.6.24"), Some(90_624));
    assert_eq!(parse_pg_version_num("unknown"), None);
    assert_eq!(parse_pg_version_num("   "), None);

    assert_eq!(parse_pg_major_version("14.12 (Ubuntu)"), Some(14));
    assert_eq!(parse_pg_major_version("9.6.24"), Some(9));

    let cat16 = PgSchemaCatalog {
        server_version: Some("16.4 (Debian)".into()),
        server_version_num: Some(160_004),
        ..Default::default()
    };
    assert_eq!(cat16.pg_major_version(), Some(16));
    assert_eq!(cat16.version_badge().as_deref(), Some("PG 16.4"));

    let cat18 = PgSchemaCatalog {
        server_version: Some("18beta1".into()),
        server_version_num: None,
        ..Default::default()
    };
    assert_eq!(cat18.pg_major_version(), Some(18));
    assert_eq!(cat18.version_badge().as_deref(), Some("PG 18"));

    let cat96 = PgSchemaCatalog {
        server_version: None,
        server_version_num: Some(90_624),
        ..Default::default()
    };
    assert_eq!(cat96.pg_major_version(), Some(9));
    assert_eq!(cat96.version_badge().as_deref(), Some("PG 9.6.24"));
}
