use super::*;
use crate::error::test_env::EnvVarGuard;

#[test]
fn redis_uri_and_params_parsing_hide_secrets() {
    let plain = parse_redis_uri("redis://:s3cr3t%21@127.0.0.1:56379/2", None).unwrap();
    assert_eq!(plain.host, "127.0.0.1");
    assert_eq!(plain.port, 56379);
    assert_eq!(plain.db, 2);

    let no_db = parse_redis_uri("redis://:s3cr3t%21@127.0.0.1:56379", None).unwrap();
    assert_eq!(no_db.db, 0);
    let slash_only = parse_redis_uri("redis://:s3cr3t%21@127.0.0.1:56379/", None).unwrap();
    assert_eq!(slash_only.db, 0);

    assert_eq!(build_redis_database_list(Some(16), 0), (0..16).collect::<Vec<_>>());
    assert_eq!(build_redis_database_list(None, 0), (0..16).collect::<Vec<_>>());
    assert_eq!(
        build_redis_database_list(Some(128), 0).len(),
        MAX_REDIS_DATABASES as usize
    );
    assert!(build_redis_database_list(Some(16), 20).contains(&20));
    assert_eq!(plain.username, None);
    assert_eq!(plain.password.as_deref(), Some("s3cr3t!"));
    assert!(!plain.tls);
    assert!(!plain.tls_verified);

    let tls_verified =
        parse_redis_uri("rediss://acl_user:p%40ss@redis.example.com:6380/0", None).unwrap();
    assert!(tls_verified.tls);
    assert!(tls_verified.tls_verified);
    assert_eq!(tls_verified.username.as_deref(), Some("acl_user"));
    assert_eq!(tls_verified.password.as_deref(), Some("p@ss"));

    let tls_insecure_frag =
        parse_redis_uri("rediss://:pw@localhost:56380/0#insecure", None).unwrap();
    assert!(tls_insecure_frag.tls);
    assert!(!tls_insecure_frag.tls_verified);

    let tls_forced =
        parse_redis_uri("rediss://:pw@localhost:56380/0#insecure", Some(true)).unwrap();
    assert!(tls_forced.tls_verified);

    let bad_cases = [
        "http://user:TopSecretRedis!@localhost:6379/0",
        "redis://user:TopSecretRedis!@localhost:6379/notanumber",
        "redis://user:TopSecretRedis!@localhost:6379/0?unknown=1",
        "not-a-uri-TopSecretRedis!",
    ];
    for raw in bad_cases {
        let err = parse_redis_uri(raw, None).err().unwrap();
        assert_eq!(err.kind, ErrorKind::Validation);
        assert!(err.disconnected);
        assert!(!err.message.contains("TopSecretRedis!"));
        assert!(!err.message.contains(raw));
    }
}

#[test]
fn redis_command_tokenizer_handles_quotes_escapes_korean_and_multiline() {
    let cmds = parse_redis_commands(
        r#"
        # comment line
        SET "my key" "안녕하세요 \"Redis\""
        HSET user:1 'field name' '한글 값'
        GET "my key"
        "#,
    )
    .unwrap();
    assert_eq!(cmds.len(), 3);
    assert_eq!(cmds[0], vec!["SET", "my key", "안녕하세요 \"Redis\""]);
    assert_eq!(cmds[1], vec!["HSET", "user:1", "field name", "한글 값"]);
    assert_eq!(cmds[2], vec!["GET", "my key"]);

    let err = parse_redis_commands("SET \"unterminated").unwrap_err();
    assert_eq!(err.kind, ErrorKind::Validation);
    assert!(!err.disconnected);
}

#[test]
fn sanitize_redis_script_for_history_uses_canonical_tokenizer_and_fails_closed() {
    assert_eq!(sanitize_redis_script_for_history(""), "");
    assert_eq!(
        sanitize_redis_script_for_history("AUTH s3cr3t"),
        "AUTH ***"
    );
    assert_eq!(
        sanitize_redis_script_for_history("auth default s3cr3t"),
        "auth *** ***"
    );
    assert_eq!(
        sanitize_redis_script_for_history(r#"AU"TH" default secret"#),
        "AUTH *** ***"
    );
    assert_eq!(
        sanitize_redis_script_for_history("'AU''TH' secret"),
        "AUTH ***"
    );
    assert_eq!(
        sanitize_redis_script_for_history(r#"AUTH "admin user" "my \"quoted\" pass""#),
        "AUTH *** ***"
    );
    assert_eq!(
        sanitize_redis_script_for_history(r#"HELLO 3 AUTH default pass\ word"#),
        "HELLO 3 AUTH *** ***"
    );
    assert_eq!(
        sanitize_redis_script_for_history(
            r#"HELLO 3 AUTH default pass\ word SETNAME "my client""#
        ),
        r#"HELLO 3 AUTH *** *** SETNAME "my client""#
    );
    assert_eq!(
        sanitize_redis_script_for_history(
            r#"hello 3 SETNAME AUTH auth "alice" "p@ss word""#
        ),
        "hello 3 SETNAME AUTH auth *** ***"
    );
    assert_eq!(
        sanitize_redis_script_for_history("HELLO 3 AUTH onlyuser"),
        "HELLO 3 AUTH ***"
    );
    assert_eq!(sanitize_redis_script_for_history("HELLO 3"), "HELLO 3");
    assert_eq!(sanitize_redis_script_for_history("GET auth"), "GET auth");

    assert_eq!(
        sanitize_redis_script_for_history("AUTH\u{00A0}default\u{3000}topsecret"),
        "AUTH *** ***"
    );
    assert_eq!(
        sanitize_redis_script_for_history("HELLO\u{00A0}3\u{3000}AUTH\u{00A0}admin\u{3000}p@ss"),
        "HELLO 3 AUTH *** ***"
    );

    for invalid in [
        "AUTH \"unclosed topsecret",
        "AUTH 'unclosed topsecret",
        "AUTH \"secret\\",
        "AU\"TH default topsecret",
        "GET \"unclosed",
    ] {
        let redacted = sanitize_redis_script_for_history(invalid);
        assert_eq!(redacted, "<redacted: invalid command syntax>");
        assert!(!redacted.contains("topsecret"));
        assert!(!redacted.contains("secret"));
    }

    let multi = [
        "# comment line",
        "// slash comment",
        "",
        r#"AU"TH" default supersecret"#,
        "SELECT 2",
        r#"HELLO 3 AUTH admin pass\ word SETNAME cli"#,
        "AUTH \"unclosed leaked_pw",
        "GET foo",
    ]
    .join("\n");
    let sanitized = sanitize_redis_script_for_history(&multi);
    assert!(!sanitized.contains("supersecret"));
    assert!(!sanitized.contains("pass"));
    assert!(!sanitized.contains("word"));
    assert!(!sanitized.contains("leaked_pw"));
    assert_eq!(
        sanitized,
        [
            "# comment line",
            "// slash comment",
            "",
            "AUTH *** ***",
            "SELECT 2",
            "HELLO 3 AUTH *** *** SETNAME cli",
            "<redacted: invalid command syntax>",
            "GET foo",
        ]
        .join("\n")
    );
}

#[test]
fn detect_redis_db_change_and_script_may_change_handle_select_reset_quotes_and_multi() {
    assert_eq!(detect_redis_db_change_in_script("PING"), None);
    assert!(!script_may_change_redis_db("PING"));
    assert!(!script_may_change_redis_db("GET select\nSET reset 1"));
    assert!(!script_may_change_redis_db("# SELECT 3\n// RESET\nPING"));

    assert_eq!(detect_redis_db_change_in_script("SELECT 3"), Some(3));
    assert_eq!(detect_redis_db_change_in_script("select \"12\""), Some(12));
    assert_eq!(detect_redis_db_change_in_script(r#"SE"LE"CT 5"#), Some(5));
    assert_eq!(detect_redis_db_change_in_script("'SE''LE'CT 6"), Some(6));
    assert_eq!(
        detect_redis_db_change_in_script("SELECT\u{00A0}4\nSELECT\u{3000}8"),
        Some(8)
    );
    assert!(script_may_change_redis_db(r#"SE"LE"CT 5"#));
    assert!(script_may_change_redis_db("SELECT\u{3000}8"));

    assert_eq!(detect_redis_db_change_in_script("SELECT -1"), None);
    assert!(script_may_change_redis_db("SELECT -1"));

    assert_eq!(detect_redis_db_change_in_script("RESET"), Some(0));
    assert_eq!(detect_redis_db_change_in_script(r#"RE"SE"T"#), Some(0));
    assert!(script_may_change_redis_db(r#"RE"SE"T"#));
    assert_eq!(detect_redis_db_change_in_script("SELECT 3\nRESET"), Some(0));
    assert_eq!(detect_redis_db_change_in_script("RESET\nSELECT 4"), Some(4));

    assert_eq!(
        detect_redis_db_change_in_script("MULTI\nSELECT 2\nEXEC"),
        Some(2)
    );
    assert_eq!(
        detect_redis_db_change_in_script("MULTI\nSELECT 2\nDISCARD"),
        None
    );
    assert_eq!(
        detect_redis_db_change_in_script("SELECT 1\nMULTI\nSELECT 2\nDISCARD"),
        Some(1)
    );
    assert_eq!(
        detect_redis_db_change_in_script("MULTI\nSELECT 2"),
        None
    );
    assert_eq!(
        detect_redis_db_change_in_script("SELECT 1\nSET \"unclosed"),
        None
    );
}

#[test]
fn redis_script_comment_handling_is_consistent_across_parser_sanitizer_and_detectors() {
    for prefix in ["#", "//", "   #", "\t//", "\u{3000}//"] {
        let commented_select = format!("{prefix} SELECT 3\n{prefix} RESET\nPING");
        assert_eq!(
            parse_redis_commands(&commented_select).unwrap(),
            vec![vec!["PING"]],
            "prefix: {prefix:?}"
        );
        assert_eq!(
            sanitize_redis_script_for_history(&commented_select),
            commented_select,
            "prefix: {prefix:?}"
        );
        assert_eq!(
            detect_redis_db_change_in_script(&commented_select),
            None,
            "prefix: {prefix:?}"
        );
        assert!(
            !script_may_change_redis_db(&commented_select),
            "prefix: {prefix:?}"
        );

        let commented_unclosed = format!("{prefix} \"unclosed note\nSELECT 2");
        assert_eq!(
            parse_redis_commands(&commented_unclosed).unwrap(),
            vec![vec!["SELECT", "2"]],
            "prefix: {prefix:?}"
        );
        assert_eq!(
            sanitize_redis_script_for_history(&commented_unclosed),
            commented_unclosed,
            "prefix: {prefix:?}"
        );
        assert_eq!(
            detect_redis_db_change_in_script(&commented_unclosed),
            Some(2),
            "prefix: {prefix:?}"
        );
        assert!(
            script_may_change_redis_db(&commented_unclosed),
            "prefix: {prefix:?}"
        );

        let comment_only = format!("{prefix} AUTH s3cr3t\n   \n");
        assert!(
            parse_redis_commands(&comment_only).unwrap().is_empty(),
            "prefix: {prefix:?}"
        );
        assert_eq!(
            detect_redis_db_change_in_script(&comment_only),
            None,
            "prefix: {prefix:?}"
        );
        assert!(
            !script_may_change_redis_db(&comment_only),
            "prefix: {prefix:?}"
        );
    }

    assert_eq!(
        parse_redis_commands("/ foo").unwrap(),
        vec![vec!["/", "foo"]]
    );
    assert!(parse_redis_commands("/ \"unclosed").is_err());
    assert_eq!(
        sanitize_redis_script_for_history("/ \"unclosed"),
        "<redacted: invalid command syntax>"
    );
    assert_eq!(
        detect_redis_db_change_in_script("/ \"unclosed\nSELECT 2"),
        None
    );
    assert!(!script_may_change_redis_db("/ SELECT 2"));
}

#[test]
fn redis_transaction_balance_validation_and_client_info_db_parser() {
    for valid in [
        "PING",
        "UNWATCH",
        "MULTI\nSELECT 1\nEXEC",
        "MULTI\nSELECT 1\nDISCARD",
        "MULTI\nSELECT 1\nEXEC\nMULTI\nSELECT 2\nDISCARD",
        "WATCH k\nMULTI\nSET k 1\nEXEC",
        "WATCH k\nGET k\nUNWATCH",
        "WATCH k\nMULTI\nSET k 1\nDISCARD",
        "WATCH k\nRESET",
        "WATCH k\nMULTI\nUNWATCH\nEXEC",
    ] {
        let cmds = parse_redis_commands(valid).unwrap();
        assert!(
            validate_redis_transaction_balance(&cmds).is_ok(),
            "expected valid balance for:\n{valid}"
        );
    }

    for invalid in [
        "MULTI",
        "MULTI\nSELECT 1",
        "EXEC",
        "DISCARD",
        "PING\nEXEC",
        "MULTI\nMULTI\nEXEC",
        "MULTI\nSELECT 1\nEXEC\nEXEC",
        "MULTI\nSELECT 1\nEXEC\nMULTI\nSET a b",
        "WATCH k",
        "WATCH k\nGET k",
        "MULTI\nWATCH k\nEXEC",
        "MULTI\nWATCH k\nDISCARD",
        "WATCH k\nUNWATCH\nWATCH k2",
        "WATCH k\nRESET extra",
        "MULTI\nSET k 1\nEXEC\nWATCH k2",
    ] {
        let cmds = parse_redis_commands(invalid).unwrap();
        let err = validate_redis_transaction_balance(&cmds).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Validation, "case:\n{invalid}");
        assert!(!err.disconnected, "case:\n{invalid}");
    }

    assert_eq!(
        parse_redis_client_info_db(
            "id=12 addr=127.0.0.1:54321 fd=9 name= db=0 sub=0 multi=-1 cmd=client|info"
        ),
        Some(0)
    );
    assert_eq!(
        parse_redis_client_info_db("id=12 flags=N db=12 cmd=client|info\r\n"),
        Some(12)
    );
    assert_eq!(parse_redis_client_info_db("id=12 flags=N cmd=client|info"), None);
    assert_eq!(parse_redis_client_info_db("id=12 db=-1"), None);
    assert_eq!(parse_redis_client_info_db("id=12 db=notanint"), None);
}

#[test]
fn mock_redis_transaction_boundary_reset_and_client_info_resync() {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::AtomicUsize;

    fn read_resp_command(reader: &mut BufReader<std::net::TcpStream>) -> Option<Vec<String>> {
        let mut header = String::new();
        let n = reader.read_line(&mut header).ok()?;
        if n == 0 {
            return None;
        }
        let count: usize = header.trim().strip_prefix('*')?.parse().ok()?;
        let mut args = Vec::with_capacity(count);
        for _ in 0..count {
            let mut len_line = String::new();
            reader.read_line(&mut len_line).ok()?;
            let len: usize = len_line.trim().strip_prefix('$')?.parse().ok()?;
            let mut buf = vec![0u8; len + 2];
            reader.read_exact(&mut buf).ok()?;
            args.push(String::from_utf8_lossy(&buf[..len]).into_owned());
        }
        Some(args)
    }

    #[derive(Clone, Copy)]
    enum MockScenario {
        ResyncSuccess,
        ResyncFailure,
    }

    fn spawn_mock_redis(
        scenario: MockScenario,
    ) -> (u16, Arc<AtomicUsize>, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let exec_cmd_count = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&exec_cmd_count);

        let handle = std::thread::spawn(move || {
            let Ok((stream, _)) = listener.accept() else {
                return;
            };
            let mut writer = stream.try_clone().unwrap();
            let mut reader = BufReader::new(stream);
            let mut current_db: i64 = 0;
            let mut in_multi = false;
            let mut queued: Vec<Vec<String>> = Vec::new();

            while let Some(args) = read_resp_command(&mut reader) {
                let cmd = args[0].to_ascii_uppercase();
                match cmd.as_str() {
                    "INFO" => {
                        let body = "redis_version:7.4.0\r\n";
                        let _ = write!(writer, "${}\r\n{}\r\n", body.len(), body);
                    }
                    "CONFIG" => {
                        let _ = writer.write_all(b"*2\r\n$9\r\ndatabases\r\n$2\r\n16\r\n");
                    }
                    "SCAN" => {
                        let _ = writer.write_all(b"*2\r\n$1\r\n0\r\n*0\r\n");
                    }
                    "DBSIZE" => {
                        let _ = writer.write_all(b":0\r\n");
                    }
                    "CLIENT" => {
                        if args.get(1).is_some_and(|a| a.eq_ignore_ascii_case("INFO")) {
                            match scenario {
                                MockScenario::ResyncSuccess => {
                                    let body = format!("id=1 db={current_db} flags=N\n");
                                    let _ = write!(writer, "${}\r\n{}\r\n", body.len(), body);
                                }
                                MockScenario::ResyncFailure => {
                                    let _ = writer.write_all(
                                        b"-NOPERM client info restricted\r\n",
                                    );
                                }
                            }
                        } else {
                            let _ = writer.write_all(b"+OK\r\n");
                        }
                    }
                    "PING" => {
                        counter.fetch_add(1, Ordering::SeqCst);
                        if in_multi {
                            let _ = writer.write_all(b"+QUEUED\r\n");
                            queued.push(args);
                        } else {
                            let _ = writer.write_all(b"+PONG\r\n");
                        }
                    }
                    "SELECT" => {
                        counter.fetch_add(1, Ordering::SeqCst);
                        if in_multi {
                            let _ = writer.write_all(b"+QUEUED\r\n");
                            queued.push(args);
                        } else if let Some(db) = args.get(1).and_then(|s| s.parse::<i64>().ok())
                        {
                            current_db = db;
                            let _ = writer.write_all(b"+OK\r\n");
                        } else {
                            let _ = writer.write_all(b"-ERR invalid DB index\r\n");
                        }
                    }
                    "RESET" => {
                        counter.fetch_add(1, Ordering::SeqCst);
                        in_multi = false;
                        queued.clear();
                        current_db = 0;
                        let _ = writer.write_all(b"+RESET\r\n");
                    }
                    "MULTI" => {
                        counter.fetch_add(1, Ordering::SeqCst);
                        in_multi = true;
                        queued.clear();
                        let _ = writer.write_all(b"+OK\r\n");
                    }
                    "DISCARD" => {
                        counter.fetch_add(1, Ordering::SeqCst);
                        in_multi = false;
                        queued.clear();
                        let _ = writer.write_all(b"+OK\r\n");
                    }
                    "BADCMD" => {
                        counter.fetch_add(1, Ordering::SeqCst);
                        let _ = writer.write_all(b"-ERR unknown command 'BADCMD'\r\n");
                    }
                    "WEIRD_EXEC_MARKER" => {
                        counter.fetch_add(1, Ordering::SeqCst);
                        if in_multi {
                            let _ = writer.write_all(b"+QUEUED\r\n");
                            queued.push(args);
                        } else {
                            let _ = writer.write_all(b"+OK\r\n");
                        }
                    }
                    "ERR_EXEC_MARKER" => {
                        counter.fetch_add(1, Ordering::SeqCst);
                        if in_multi {
                            let _ = writer.write_all(b"+QUEUED\r\n");
                            queued.push(args);
                        } else {
                            let _ = writer.write_all(b"+OK\r\n");
                        }
                    }
                    "EXEC" => {
                        counter.fetch_add(1, Ordering::SeqCst);
                        let mut return_non_array = false;
                        let mut return_server_err = false;
                        for q in &queued {
                            if q[0].eq_ignore_ascii_case("SELECT") {
                                if let Some(db) = q.get(1).and_then(|s| s.parse::<i64>().ok()) {
                                    current_db = db;
                                }
                            } else if q[0].eq_ignore_ascii_case("WEIRD_EXEC_MARKER") {
                                return_non_array = true;
                            } else if q[0].eq_ignore_ascii_case("ERR_EXEC_MARKER") {
                                return_server_err = true;
                            }
                        }
                        in_multi = false;
                        queued.clear();
                        if return_non_array {
                            let _ = writer.write_all(b"+UNEXPECTED_NON_ARRAY\r\n");
                        } else if return_server_err {
                            let _ = writer.write_all(b"-ERR partial exec error\r\n");
                        } else {
                            let _ = writer.write_all(b"*1\r\n+OK\r\n");
                        }
                    }
                    _ => {
                        let _ = writer.write_all(b"+OK\r\n");
                    }
                }
                let _ = writer.flush();
            }
        });

        (port, exec_cmd_count, handle)
    }

    let (port1, wire_cmds1, server1) = spawn_mock_redis(MockScenario::ResyncSuccess);
    crate::block_on(async {
        let (mut session, _) = open(&RedisConnectInput::Params {
            host: "127.0.0.1".into(),
            port: Some(port1),
            db: Some(0),
            username: None,
            password: None,
            tls: Some(false),
            tls_verify: None,
            ssl_certs: None,
            ssh_tunnel: None,
        })
        .await
        .unwrap();
        assert_eq!(wire_cmds1.load(Ordering::SeqCst), 0);

        let unclosed = session.execute("MULTI\nSELECT 1").await.unwrap_err();
        assert_eq!(unclosed.kind, ErrorKind::Validation);
        assert!(!unclosed.disconnected);
        assert_eq!(wire_cmds1.load(Ordering::SeqCst), 0);
        assert_eq!(session.info().db, 0);

        let sel = session.execute("SELECT 1").await.unwrap();
        assert_eq!(sel.current_db, 1);
        assert_eq!(session.info().db, 1);

        let reset = session.execute("RESET").await.unwrap();
        assert_eq!(reset.current_db, 0);
        assert_eq!(session.info().db, 0);

        let q_err = session
            .execute("MULTI\nSELECT 5\nBADCMD\nEXEC")
            .await
            .unwrap_err();
        assert_eq!(q_err.kind, ErrorKind::RedisCommand);
        assert!(!q_err.disconnected);
        assert_eq!(session.info().db, 0);
        let ping = session.execute("PING").await.unwrap();
        assert_eq!(ping.formatted, "PONG");
        assert_eq!(ping.current_db, 0);

        let weird = session
            .execute("MULTI\nSELECT 2\nWEIRD_EXEC_MARKER\nEXEC")
            .await
            .unwrap();
        assert_eq!(weird.current_db, 2);
        assert_eq!(session.info().db, 2);
        assert!(!session.is_closed());

        let err_exec = session
            .execute("MULTI\nSELECT 3\nERR_EXEC_MARKER\nEXEC")
            .await
            .unwrap_err();
        assert_eq!(err_exec.kind, ErrorKind::RedisCommand);
        assert!(!err_exec.disconnected);
        assert_eq!(session.info().db, 3);
        assert!(!session.is_closed());

        drop(session);
    });
    let _ = server1.join();

    let (port2, _, server2) = spawn_mock_redis(MockScenario::ResyncFailure);
    crate::block_on(async {
        let (mut session, _) = open(&RedisConnectInput::Params {
            host: "127.0.0.1".into(),
            port: Some(port2),
            db: Some(0),
            username: None,
            password: None,
            tls: Some(false),
            tls_verify: None,
            ssl_certs: None,
            ssh_tunnel: None,
        })
        .await
        .unwrap();

        let resync_fail = session
            .execute("MULTI\nSELECT 4\nERR_EXEC_MARKER\nEXEC")
            .await
            .unwrap_err();
        assert!(
            resync_fail.disconnected,
            "failed CLIENT INFO resync after uncertain EXEC must disconnect session"
        );
        assert!(session.is_closed());

        drop(session);
    });
    let _ = server2.join();
}

#[test]
fn mock_redis_mutate_key_with_outcome_distinguishes_write_success_from_reload_failure() {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;

    fn read_resp_command(reader: &mut BufReader<std::net::TcpStream>) -> Option<Vec<String>> {
        let mut header = String::new();
        let n = reader.read_line(&mut header).ok()?;
        if n == 0 {
            return None;
        }
        let count: usize = header.trim().strip_prefix('*')?.parse().ok()?;
        let mut args = Vec::with_capacity(count);
        for _ in 0..count {
            let mut len_line = String::new();
            reader.read_line(&mut len_line).ok()?;
            let len: usize = len_line.trim().strip_prefix('$')?.parse().ok()?;
            let mut buf = vec![0u8; len + 2];
            reader.read_exact(&mut buf).ok()?;
            args.push(String::from_utf8_lossy(&buf[..len]).into_owned());
        }
        Some(args)
    }

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = std::thread::spawn(move || {
        let Ok((stream, _)) = listener.accept() else {
            return;
        };
        let mut writer = stream.try_clone().unwrap();
        let mut reader = BufReader::new(stream);

        while let Some(args) = read_resp_command(&mut reader) {
            let cmd = args[0].to_ascii_uppercase();
            let key = args.get(1).map(String::as_str).unwrap_or("");
            match cmd.as_str() {
                "INFO" => {
                    let body = "redis_version:7.4.0\r\n";
                    let _ = write!(writer, "${}\r\n{}\r\n", body.len(), body);
                }
                "CONFIG" => {
                    let _ = writer.write_all(b"*2\r\n$9\r\ndatabases\r\n$2\r\n16\r\n");
                }
                "SCAN" => {
                    let _ = writer.write_all(b"*2\r\n$1\r\n0\r\n*0\r\n");
                }
                "DBSIZE" => {
                    let _ = writer.write_all(b":0\r\n");
                }
                "LPUSH" => {
                    if key == "write_fail_key" {
                        let _ = writer.write_all(
                            b"-WRONGTYPE Operation against a key holding the wrong kind of value\r\n",
                        );
                    } else {
                        let _ = writer.write_all(b":2\r\n");
                    }
                }
                "TYPE" => {
                    if key == "noperm_type_list" {
                        let _ = writer.write_all(
                            b"-NOPERM User has no permissions to run the 'type' command\r\n",
                        );
                    } else if key == "noperm_lrange_list" || key == "ok_list" {
                        let _ = writer.write_all(b"+list\r\n");
                    } else if key == "noperm_ttl_str" {
                        let _ = writer.write_all(b"+string\r\n");
                    } else {
                        let _ = writer.write_all(b"+none\r\n");
                    }
                }
                "TTL" => {
                    if key == "noperm_ttl_str" {
                        let _ = writer.write_all(
                            b"-NOPERM User has no permissions to run the 'ttl' command\r\n",
                        );
                    } else {
                        let _ = writer.write_all(b":-1\r\n");
                    }
                }
                "SET" => {
                    let _ = writer.write_all(b"+OK\r\n");
                }
                "EVAL" => {
                    let _ = writer.write_all(b":1\r\n");
                }
                "LLEN" => {
                    let _ = writer.write_all(b":2\r\n");
                }
                "LRANGE" => {
                    if key == "noperm_lrange_list" {
                        let _ = writer.write_all(
                            b"-NOPERM User has no permissions to run the 'lrange' command\r\n",
                        );
                    } else {
                        let _ = writer.write_all(b"*2\r\n$3\r\nnew\r\n$3\r\nold\r\n");
                    }
                }
                _ => {
                    let _ = writer.write_all(b"+OK\r\n");
                }
            }
            let _ = writer.flush();
        }
    });

    crate::block_on(async {
        let (session, _) = open(&RedisConnectInput::Params {
            host: "127.0.0.1".into(),
            port: Some(port),
            db: Some(0),
            username: None,
            password: None,
            tls: Some(false),
            tls_verify: None,
            ssl_certs: None,
            ssh_tunnel: None,
        })
        .await
        .unwrap();

        let type_reload_err = session
            .mutate_key_with_outcome(&RedisKeyMutationInput::ListPush {
                key: "noperm_type_list".into(),
                value: "v".into(),
                position: Some(RedisListPushPosition::Head),
            })
            .await
            .unwrap();
        assert!(type_reload_err.preview.is_none());
        let reload_err = type_reload_err
            .reload_error
            .expect("reload_error must be populated when TYPE fails after LPUSH");
        assert_eq!(reload_err.kind, ErrorKind::RedisCommand);
        assert_eq!(reload_err.code.as_deref(), Some("NOPERM"));
        assert!(!reload_err.disconnected);

        let lrange_reload_err = session
            .mutate_key_with_outcome(&RedisKeyMutationInput::ListPush {
                key: "noperm_lrange_list".into(),
                value: "v".into(),
                position: Some(RedisListPushPosition::Head),
            })
            .await
            .unwrap();
        assert!(lrange_reload_err.preview.is_none());
        let reload_err = lrange_reload_err
            .reload_error
            .expect("reload_error must be populated when LRANGE fails after LPUSH");
        assert_eq!(reload_err.kind, ErrorKind::RedisCommand);
        assert_eq!(reload_err.code.as_deref(), Some("NOPERM"));
        assert!(!reload_err.disconnected);

        let compat_err = session
            .mutate_key(&RedisKeyMutationInput::ListPush {
                key: "noperm_lrange_list".into(),
                value: "v".into(),
                position: Some(RedisListPushPosition::Head),
            })
            .await
            .unwrap_err();
        assert_eq!(compat_err.code.as_deref(), Some("NOPERM"));

        let ttl_reload_err = session
            .mutate_key_with_outcome(&RedisKeyMutationInput::StringSet {
                key: "noperm_ttl_str".into(),
                value: "updated".into(),
                ttl_seconds: None,
                expected_value: None,
            })
            .await
            .unwrap();
        assert!(ttl_reload_err.preview.is_none());
        assert_eq!(
            ttl_reload_err
                .reload_error
                .as_ref()
                .and_then(|e| e.code.as_deref()),
            Some("NOPERM")
        );

        let write_err = session
            .mutate_key_with_outcome(&RedisKeyMutationInput::ListPush {
                key: "write_fail_key".into(),
                value: "v".into(),
                position: Some(RedisListPushPosition::Head),
            })
            .await
            .unwrap_err();
        assert_eq!(write_err.kind, ErrorKind::RedisCommand);
        assert_eq!(write_err.code.as_deref(), Some("WRONGTYPE"));

        let ok_outcome = session
            .mutate_key_with_outcome(&RedisKeyMutationInput::ListPush {
                key: "ok_list".into(),
                value: "new".into(),
                position: Some(RedisListPushPosition::Head),
            })
            .await
            .unwrap();
        assert!(ok_outcome.reload_error.is_none());
        let preview = ok_outcome.preview.expect("preview should be present");
        assert_eq!(preview.key_type, "list");
        assert_eq!(preview.rows, vec![vec!["0", "new"], vec!["1", "old"]]);
        assert!(!session.is_closed());

        drop(session);
    });
    let _ = server.join();
}

#[test]
fn build_string_set_preview_maps_ttl_raw_values_and_truncation() {
    let missing = build_string_set_preview("ephemeral:key", "hello", -2);
    assert_eq!(missing.key, "ephemeral:key");
    assert!(!missing.exists);
    assert_eq!(missing.key_type, "none");
    assert_eq!(missing.ttl_seconds, None);
    assert_eq!(missing.total_length, 0);
    assert!(!missing.truncated);
    assert_eq!(missing.truncation_reason, None);
    assert_eq!(missing.string_value, None);
    assert!(!missing.is_binary);
    assert!(missing.columns.is_empty());
    assert!(missing.rows.is_empty());

    let persistent = build_string_set_preview("persist:key", "hello", -1);
    assert!(persistent.exists);
    assert_eq!(persistent.key_type, "string");
    assert_eq!(persistent.ttl_seconds, None);
    assert_eq!(persistent.total_length, 5);
    assert!(!persistent.truncated);
    assert_eq!(persistent.string_value.as_deref(), Some("hello"));

    let zero_ttl = build_string_set_preview("expiring:key", "now", 0);
    assert!(zero_ttl.exists);
    assert_eq!(zero_ttl.key_type, "string");
    assert_eq!(zero_ttl.ttl_seconds, Some(0));
    assert_eq!(zero_ttl.string_value.as_deref(), Some("now"));

    let positive_ttl = build_string_set_preview("ttl:key", "cached", 60);
    assert!(positive_ttl.exists);
    assert_eq!(positive_ttl.key_type, "string");
    assert_eq!(positive_ttl.ttl_seconds, Some(60));
    assert_eq!(positive_ttl.string_value.as_deref(), Some("cached"));

    let oversized = "x".repeat(MAX_STRING_PREVIEW_BYTES + 128);
    let truncated_missing = build_string_set_preview("huge:expired", &oversized, -2);
    assert!(!truncated_missing.exists);
    assert_eq!(truncated_missing.key_type, "none");
    assert_eq!(truncated_missing.ttl_seconds, None);
    assert_eq!(truncated_missing.total_length, 0);
    assert!(!truncated_missing.truncated);
    assert_eq!(truncated_missing.truncation_reason, None);
    assert_eq!(truncated_missing.string_value, None);

    let truncated_live = build_string_set_preview("huge:live", &oversized, 45);
    assert!(truncated_live.exists);
    assert!(truncated_live.truncated);
    assert_eq!(truncated_live.truncation_reason, Some(TruncationReason::Bytes));
    assert_eq!(truncated_live.total_length, oversized.len() as u64);
    assert_eq!(truncated_live.ttl_seconds, Some(45));
}

#[test]
fn redis_ttl_minus_two_is_handled_consistently_across_string_set_get_key_and_scan() {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;

    fn read_resp_command(reader: &mut BufReader<std::net::TcpStream>) -> Option<Vec<String>> {
        let mut header = String::new();
        if reader.read_line(&mut header).ok()? == 0 {
            return None;
        }
        let count: usize = header.trim().strip_prefix('*')?.parse().ok()?;
        let mut args = Vec::with_capacity(count);
        for _ in 0..count {
            let mut len_line = String::new();
            reader.read_line(&mut len_line).ok()?;
            let len: usize = len_line.trim().strip_prefix('$')?.parse().ok()?;
            let mut buf = vec![0u8; len + 2];
            reader.read_exact(&mut buf).ok()?;
            args.push(String::from_utf8_lossy(&buf[..len]).into_owned());
        }
        Some(args)
    }

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = std::thread::spawn(move || {
        let Ok((stream, _)) = listener.accept() else {
            return;
        };
        let mut writer = stream.try_clone().unwrap();
        let mut reader = BufReader::new(stream);
        let mut scan_calls = 0usize;
        while let Some(args) = read_resp_command(&mut reader) {
            let cmd = args[0].to_ascii_uppercase();
            let key = args.get(1).map(String::as_str).unwrap_or("");
            match cmd.as_str() {
                "INFO" => {
                    let body = "redis_version:7.4.0\r\n";
                    let _ = write!(writer, "${}\r\n{}\r\n", body.len(), body);
                }
                "CONFIG" => {
                    let _ = writer.write_all(b"*2\r\n$9\r\ndatabases\r\n$2\r\n16\r\n");
                }
                "SCAN" => {
                    scan_calls += 1;
                    if scan_calls == 1 {
                        let _ = writer.write_all(b"*2\r\n$1\r\n0\r\n*0\r\n");
                    } else {
                        let _ = writer.write_all(
                            b"*2\r\n$1\r\n0\r\n*2\r\n$4\r\nlive\r\n$7\r\nexpired\r\n",
                        );
                    }
                }
                "DBSIZE" => {
                    let _ = writer.write_all(b":2\r\n");
                }
                "TYPE" => {
                    let _ = writer.write_all(b"+string\r\n");
                }
                "SET" => {
                    let _ = writer.write_all(b"+OK\r\n");
                }
                "EVAL" => {
                    let _ = writer.write_all(b":1\r\n");
                }
                "TTL" => {
                    if key == "expired" || key == "raced_string" {
                        let _ = writer.write_all(b":-2\r\n");
                    } else {
                        let _ = writer.write_all(b":30\r\n");
                    }
                }
                _ => {
                    let _ = writer.write_all(b"+OK\r\n");
                }
            }
            let _ = writer.flush();
        }
    });

    crate::block_on(async {
        let (session, _) = open(&RedisConnectInput::Params {
            host: "127.0.0.1".into(),
            port: Some(port),
            db: Some(0),
            username: None,
            password: None,
            tls: Some(false),
            tls_verify: None,
            ssl_certs: None,
            ssh_tunnel: None,
        })
        .await
        .unwrap();

        let outcome = session
            .mutate_key_with_outcome(&RedisKeyMutationInput::StringSet {
                key: "raced_string".into(),
                value: "vanished".into(),
                ttl_seconds: Some(1),
                expected_value: None,
            })
            .await
            .unwrap();
        assert!(outcome.reload_error.is_none());
        let preview = outcome.preview.expect("preview must be present");
        assert!(!preview.exists);
        assert_eq!(preview.key_type, "none");
        assert_eq!(preview.ttl_seconds, None);
        assert_eq!(preview.string_value, None);

        let got = session.get_key("expired").await.unwrap();
        assert!(!got.exists);
        assert_eq!(got.key_type, "none");
        assert_eq!(got.ttl_seconds, None);

        let scanned = session.scan(Some("*"), Some(0), Some(50)).await.unwrap();
        assert_eq!(scanned.keys.len(), 1);
        assert_eq!(scanned.keys[0].key, "live");
        assert_eq!(scanned.keys[0].ttl_seconds, Some(30));
    });

    let _ = server.join();
}

#[test]
fn redis_utf8_truncation_trims_partial_multibyte_char_without_marking_binary() {
    let sample = "한글".as_bytes();
    assert_eq!(sample.len(), 6);
    let sliced = &sample[..4];
    let (text, is_binary) = decode_redis_bytes(sliced, true);
    assert!(!is_binary);
    assert_eq!(text, "한");

    let bin = &[0xFF, 0xFE, 0x00, 0x01];
    let (hex, is_bin) = decode_redis_bytes(bin, false);
    assert!(is_bin);
    assert!(hex.contains("<binary 4 bytes>"));
}

#[test]
fn redis_array_formatting_truncates_at_500_rows() {
    let items: Vec<Value> = (0..505).map(Value::Int).collect();
    let res = format_redis_value(Value::Array(items), 1, 3).unwrap();
    assert_eq!(res.kind, RedisValueKind::Array);
    assert_eq!(res.count, 505);
    assert_eq!(res.rows.len(), MAX_PREVIEW_ROWS);
    assert!(res.truncated);
    assert_eq!(res.truncation_reason, Some(TruncationReason::Rows));
    assert_eq!(res.current_db, 3);
    let serialized = serde_json::to_value(&res).unwrap();
    assert_eq!(serialized["currentDb"], 3);
}

#[test]
fn redis_error_classification_covers_auth_tls_cert_and_command_errors() {
    let cert_err = classify_rustls_error(&rustls::Error::InvalidCertificate(
        rustls::CertificateError::UnknownIssuer,
    ));
    assert!(matches!(cert_err, RustlsFailure::Certificate(_)));

    let hostname_err = classify_rustls_error(&rustls::Error::InvalidCertificate(
        rustls::CertificateError::NotValidForName,
    ));
    assert_eq!(
        hostname_err,
        RustlsFailure::Certificate("호스트 이름 불일치".into())
    );

    let set_items: Vec<Value> = (1..=22).map(Value::Int).collect();
    let set_preview = value_to_plain_string(&Value::Set(set_items));
    assert!(set_preview.starts_with("{1, 2, "));
    assert!(set_preview.ends_with(", …}"));

    let wrongtype = RedisError::from((
        RedisErrKind::Extension,
        "WRONGTYPE",
        "Operation against a key holding the wrong kind of value".into(),
    ));
    let cmd_err = classify_redis_error(&wrongtype, false, false, false);
    assert_eq!(cmd_err.kind, ErrorKind::RedisCommand);
    assert!(!cmd_err.disconnected);
}

#[test]
fn real_redis_tls_handshake_rejects_untrusted_cert_and_honors_ssl_cert_file() {
    use openssl::asn1::Asn1Time;
    use openssl::bn::BigNum;
    use openssl::hash::MessageDigest;
    use openssl::pkey::PKey;
    use openssl::rsa::Rsa;
    use openssl::ssl::{SslAcceptor, SslMethod};
    use openssl::x509::extension::{BasicConstraints, SubjectAlternativeName};
    use openssl::x509::{X509Builder, X509NameBuilder};
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::Arc;

    let ca_rsa = Rsa::generate(2048).unwrap();
    let ca_pkey = PKey::from_rsa(ca_rsa).unwrap();
    let mut ca_name = X509NameBuilder::new().unwrap();
    ca_name.append_entry_by_text("CN", "DbGate Redis Test CA").unwrap();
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
    srv_name.append_entry_by_text("CN", "localhost").unwrap();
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
        .dns("localhost")
        .dns("cache.internal.test")
        .ip("127.0.0.1")
        .build(&srv_builder.x509v3_context(Some(&ca_cert), None))
        .unwrap();
    srv_builder.append_extension(san).unwrap();
    srv_builder.sign(&ca_pkey, MessageDigest::sha256()).unwrap();
    let srv_cert = srv_builder.build();

    let mut acceptor_builder = SslAcceptor::mozilla_intermediate_v5(SslMethod::tls()).unwrap();
    acceptor_builder.set_private_key(&srv_pkey).unwrap();
    acceptor_builder.set_certificate(&srv_cert).unwrap();
    let acceptor = Arc::new(acceptor_builder.build());

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let srv_acceptor = Arc::clone(&acceptor);
    let server = std::thread::spawn(move || {
        for _ in 0..4 {
            if let Ok((stream, _)) = listener.accept() {
                if let Ok(mut tls_stream) = srv_acceptor.accept(stream) {
                    let mut buf = [0u8; 256];
                    let _ = tls_stream.read(&mut buf);
                    let _ = tls_stream
                        .write_all(b"-WRONGPASS mock auth reached\r\n+OK\r\n+OK\r\n");
                    let _ = tls_stream.flush();
                    let _ = tls_stream.shutdown();
                }
            }
        }
    });

    let ca_path = std::env::temp_dir().join(format!(
        "dbgate-redis-tls-ca-{}.pem",
        std::process::id()
    ));
    std::fs::write(&ca_path, ca_cert.to_pem().unwrap()).unwrap();

    crate::block_on(async {
        {
            let _guard = EnvVarGuard::remove("SSL_CERT_FILE");
            let err = open(&RedisConnectInput::Params {
                ssh_tunnel: None,
                host: "127.0.0.1".into(),
                port: Some(port),
                db: Some(0),
                username: None,
                password: Some("RedisTlsSecret!".into()),
                tls: Some(true),
                tls_verify: Some(true),
                ssl_certs: None,
            })
            .await
            .err()
            .expect("untrusted Redis cert must fail");
            assert_eq!(
                err.kind,
                ErrorKind::TlsCertificate,
                "expected tls_certificate, got {:?}",
                err
            );
            assert!(err.disconnected);
            assert!(!err.message.contains("RedisTlsSecret!"));
        }

        {
            let _guard = EnvVarGuard::set(
                "SSL_CERT_FILE",
                ca_path.to_string_lossy().as_ref(),
            );
            let err = open(&RedisConnectInput::Params {
                ssh_tunnel: None,
                host: "127.0.0.1".into(),
                port: Some(port),
                db: Some(0),
                username: None,
                password: Some("RedisTlsSecret!".into()),
                tls: Some(true),
                tls_verify: Some(true),
                ssl_certs: None,
            })
            .await
            .err()
            .expect("mock server returns WRONGPASS after TLS succeeds");
            assert_eq!(
                err.kind,
                ErrorKind::Auth,
                "SSL_CERT_FILE should pass TLS verification and reach Redis AUTH, got {:?}",
                err
            );
        }

        let (ssh, task) =
            crate::ssh::tests::test_forwarder(Some(("127.0.0.1".into(), port)), true).await;
        for (host, expected) in [
            ("cache.internal.test", ErrorKind::Auth),
            ("unlisted.internal.test", ErrorKind::TlsCertificate),
        ] {
            let err = open(&RedisConnectInput::Uri {
                ssh_tunnel: Some(ssh.clone()),
                uri: format!("rediss://:mock@{host}:6380/0"),
                tls_verify: Some(true),
                ssl_certs: Some(SslCertConfig {
                    ca_cert_path: Some(ca_path.to_string_lossy().into_owned()),
                    ..Default::default()
                }),
            })
            .await
            .err()
            .expect("mock only accepts TLS, not Redis authentication");
            assert_eq!(err.kind, expected, "{host}: {err:?}");
        }
        task.abort();
    });

    let _ = server.join();
    let _ = std::fs::remove_file(&ca_path);
}

#[test]
fn real_redis_custom_ca_and_mtls_encrypted_key_handshake() {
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

    let (ca_cert, ca_key) = make_ca("DbGate Redis mTLS CA");
    let (other_ca_cert, _) = make_ca("Other Redis CA");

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
    cli_name.append_entry_by_text("CN", "redis_client").unwrap();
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

    let dir = std::env::temp_dir().join(format!("dbgate-redis-mtls-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let ca_path = dir.join("ca.crt");
    let other_ca_path = dir.join("other_ca.crt");
    let cli_cert_path = dir.join("client.crt");
    let cli_enc_key_path = dir.join("client_enc.key");
    let cli_other_key_path = dir.join("unrelated.key");
    let key_pass = "RedisMtlsPass!2026";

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
            if let Ok((stream, _)) = listener.accept() {
                if let Ok(mut tls_stream) = srv_acc.accept(stream) {
                    let mut buf = [0u8; 256];
                    let _ = tls_stream.read(&mut buf);
                    let _ = tls_stream
                        .write_all(b"-WRONGPASS mock mtls auth reached\r\n+OK\r\n+OK\r\n");
                    let _ = tls_stream.flush();
                    let _ = tls_stream.shutdown();
                }
            }
        }
    });

    crate::block_on(async {
        let unpaired = open(&RedisConnectInput::Params {
            ssh_tunnel: None,
            host: "127.0.0.1".into(),
            port: Some(port),
            db: Some(0),
            username: None,
            password: Some("RedisSecret!".into()),
            tls: Some(true),
            tls_verify: Some(true),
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

        let wrong_pass = "WrongRedisKeyPass!999";
        let bad_pw = open(&RedisConnectInput::Params {
            ssh_tunnel: None,
            host: "127.0.0.1".into(),
            port: Some(port),
            db: Some(0),
            username: None,
            password: Some("RedisSecret!".into()),
            tls: Some(true),
            tls_verify: Some(true),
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

        let mismatch = open(&RedisConnectInput::Params {
            ssh_tunnel: None,
            host: "127.0.0.1".into(),
            port: Some(port),
            db: Some(0),
            username: None,
            password: Some("RedisSecret!".into()),
            tls: Some(true),
            tls_verify: Some(true),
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

        {
            let _guard = EnvVarGuard::remove("SSL_CERT_FILE");
            let wrong_ca = open(&RedisConnectInput::Params {
                ssh_tunnel: None,
                host: "127.0.0.1".into(),
                port: Some(port),
                db: Some(0),
                username: None,
                password: Some("RedisSecret!".into()),
                tls: Some(true),
                tls_verify: Some(true),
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
        }

        {
            let _guard = EnvVarGuard::remove("SSL_CERT_FILE");
            let no_cli = open(&RedisConnectInput::Params {
                ssh_tunnel: None,
                host: "127.0.0.1".into(),
                port: Some(port),
                db: Some(0),
                username: None,
                password: Some("RedisSecret!".into()),
                tls: Some(true),
                tls_verify: Some(true),
                ssl_certs: Some(SslCertConfig {
                    ca_cert_path: Some(ca_path.to_string_lossy().into_owned()),
                    ..Default::default()
                }),
            })
            .await
            .err()
            .unwrap();
            assert!(
                matches!(no_cli.kind, ErrorKind::TlsCertificate | ErrorKind::TlsConnection),
                "expected TLS rejection when client cert is missing, got {:?}",
                no_cli
            );
        }

        {
            let _guard = EnvVarGuard::remove("SSL_CERT_FILE");
            let ok_mtls = open(&RedisConnectInput::Params {
                ssh_tunnel: None,
                host: "127.0.0.1".into(),
                port: Some(port),
                db: Some(0),
                username: None,
                password: Some("RedisSecret!".into()),
                tls: Some(true),
                tls_verify: Some(true),
                ssl_certs: Some(SslCertConfig {
                    ca_cert_path: Some(ca_path.to_string_lossy().into_owned()),
                    client_cert_path: Some(cli_cert_path.to_string_lossy().into_owned()),
                    client_key_path: Some(cli_enc_key_path.to_string_lossy().into_owned()),
                    client_key_password: Some(key_pass.into()),
                }),
            })
            .await
            .err()
            .expect("mock server returns WRONGPASS after mTLS succeeds");
            assert_eq!(
                ok_mtls.kind,
                ErrorKind::Auth,
                "custom CA + encrypted client key should pass mTLS and reach AUTH, got {:?}",
                ok_mtls
            );
        }

        {
            let _guard = EnvVarGuard::set(
                "SSL_CERT_FILE",
                other_ca_path.to_string_lossy().as_ref(),
            );
            let ok_precedence = open(&RedisConnectInput::Uri {
                ssh_tunnel: None,
                uri: format!("rediss://:RedisSecret%21@127.0.0.1:{port}/0"),
                tls_verify: Some(true),
                ssl_certs: Some(SslCertConfig {
                    ca_cert_path: Some(ca_path.to_string_lossy().into_owned()),
                    client_cert_path: Some(cli_cert_path.to_string_lossy().into_owned()),
                    client_key_path: Some(cli_enc_key_path.to_string_lossy().into_owned()),
                    client_key_password: Some(key_pass.into()),
                }),
            })
            .await
            .err()
            .expect("mock server returns WRONGPASS after URI mTLS succeeds");
            assert_eq!(
                ok_precedence.kind,
                ErrorKind::Auth,
                "explicit caCertPath must take precedence over SSL_CERT_FILE, got {:?}",
                ok_precedence
            );
        }
    });

    let _ = server.join();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn redis_reports_denied_ssh_forward_without_direct_fallback() {
    crate::block_on(async {
        let (ssh, task) = crate::ssh::tests::test_forwarder(None, false).await;
        let err = open(&RedisConnectInput::Uri {
            ssh_tunnel: Some(ssh),
            uri: "redis://cache.internal.test:6379/0".into(),
            tls_verify: None,
            ssl_certs: None,
        })
        .await
        .err()
        .expect("forward is disabled");
        assert_eq!(err.kind, ErrorKind::SshConnection, "{err:?}");
        task.abort();
    });
}

#[test]
#[ignore = "requires DBGATE_REDIS_TEST_URL for a Redis server with databases 0 and 1"]
fn live_redis_ssh() {
    crate::block_on(async {
        let uri = std::env::var("DBGATE_REDIS_TEST_URL").unwrap();
        let (ssh, task) = crate::ssh::tests::test_forwarder(None, true).await;
        let input = crate::ConnectInput::Redis(RedisConnectInput::Uri {
            ssh_tunnel: Some(ssh),
            uri,
            tls_verify: None,
            ssl_certs: None,
        });
        let test = crate::run_test_connection(&input).await.unwrap();
        assert!(test.ssh_active);
        let crate::ConnectInput::Redis(input) = input else {
            unreachable!()
        };
        let (mut session, _) = open(&input).await.unwrap();
        let tunnel = Arc::downgrade(session.ssh_tunnel.as_ref().unwrap());
        let original_info = session.info().clone();
        assert!(original_info.ssh_tunnel.is_some());
        assert_eq!(session.execute("PING").await.unwrap().formatted, "PONG");
        session.switch_database("1").await.unwrap();
        assert_eq!(session.info().db, 1);
        assert_eq!(session.info().ssh_tunnel, original_info.ssh_tunnel);
        assert!(tunnel.upgrade().is_some());
        assert_eq!(session.execute("PING").await.unwrap().formatted, "PONG");
        drop(session);
        assert!(tunnel.upgrade().is_none());
        task.abort();
    });
}

#[test]
#[ignore = "requires DBGATE_REDIS_TEST_URL pointing to a live Redis server"]
fn live_redis() {
    crate::block_on(async {
        let plain_url = std::env::var("DBGATE_REDIS_TEST_URL")
            .expect("Set DBGATE_REDIS_TEST_URL=redis://:pass@127.0.0.1:56379/0");

        let test_redis =
            crate::run_test_connection(&crate::ConnectInput::Redis(RedisConnectInput::Uri {
                ssh_tunnel: None,
                uri: plain_url.clone(),
                tls_verify: None,
                ssl_certs: None,
            },
        ))
        .await
        .expect("live test_connection for Redis should succeed");
        assert_eq!(test_redis.engine, crate::profiles::SavedEngine::Redis);
        assert!(!test_redis.tls_active);
        assert_eq!(test_redis.db, Some(0));
        assert!(!test_redis.server_version.is_empty());

        let (mut session, initial_scan) = open(&RedisConnectInput::Uri {
            ssh_tunnel: None,
            uri: plain_url.clone(),
            tls_verify: None,
            ssl_certs: None,
        })
        .await
        .expect("plain Redis URI connect should succeed");
        assert!(!session.info().tls_active);
        assert!(session.info().ssl_certs.is_none());
        assert!(!session.info().server_version.is_empty());
        assert!(!initial_scan.keys.is_empty());

        let parsed = Url::parse(&plain_url).unwrap();
        let wrong_pw = "WrongRedisSecret!999";
        let auth_err = open(&RedisConnectInput::Params {
            ssh_tunnel: None,
            host: parsed.host_str().unwrap().to_owned(),
            port: parsed.port(),
            db: Some(0),
            username: None,
            password: Some(wrong_pw.into()),
            tls: Some(false),
            tls_verify: None,
            ssl_certs: None,
        })
        .await
        .err()
        .expect("wrong Redis password must fail");
        assert_eq!(auth_err.kind, ErrorKind::Auth);
        assert!(auth_err.disconnected);
        assert!(!auth_err.message.contains(wrong_pw));

        let greeting = session.get_key("app:greeting").await.unwrap();
        assert!(greeting.exists);
        assert_eq!(greeting.key_type, "string");
        assert!(!greeting.is_binary);
        assert!(greeting.string_value.as_deref().unwrap().contains("안녕하세요"));

        let large = session.get_key("app:large_string").await.unwrap();
        assert!(large.exists);
        assert!(large.truncated);
        assert_eq!(large.truncation_reason, Some(TruncationReason::Bytes));
        assert!(!large.is_binary);

        let hash = session.get_key("user:1001").await.unwrap();
        assert_eq!(hash.key_type, "hash");
        assert_eq!(hash.columns, ["field", "value"]);
        assert!(hash.rows.iter().any(|r| r[0] == "name" && r[1] == "홍길동"));

        let big_list = session.get_key("queue:big_list").await.unwrap();
        assert_eq!(big_list.key_type, "list");
        assert_eq!(big_list.rows.len(), MAX_PREVIEW_ROWS);
        assert!(big_list.truncated);
        assert_eq!(big_list.truncation_reason, Some(TruncationReason::Rows));

        let zset = session.get_key("leaderboard:2026").await.unwrap();
        assert_eq!(zset.key_type, "zset");
        assert_eq!(zset.columns, ["member", "score"]);
        assert!(zset.rows.iter().any(|r| r[0] == "김철수"));

        let wt_err = session.execute("HGETALL app:greeting").await.unwrap_err();
        assert_eq!(wt_err.kind, ErrorKind::RedisCommand);
        assert_eq!(wt_err.code.as_deref(), Some("WRONGTYPE"));
        assert!(!wt_err.disconnected);

        let ping = session.execute("PING").await.unwrap();
        assert_eq!(ping.formatted, "PONG");
        assert_eq!(ping.current_db, 0);

        let sel1 = session.execute("SELECT 1\nPING").await.unwrap();
        assert_eq!(sel1.formatted, "PONG");
        assert_eq!(sel1.current_db, 1);
        assert_eq!(session.info().db, 1);

        let discarded = session.execute("MULTI\nSELECT 2\nDISCARD").await.unwrap();
        assert_eq!(discarded.current_db, 1);
        assert_eq!(session.info().db, 1);

        let sel0 = session.execute("SELECT 0").await.unwrap();
        assert_eq!(sel0.formatted, "OK");
        assert_eq!(sel0.current_db, 0);
        assert_eq!(session.info().db, 0);

        let mut no_db_url = parsed.clone();
        no_db_url.set_path("");
        let (mut sw_session, sw_scan0) = open(&RedisConnectInput::Uri {
            ssh_tunnel: None,
            uri: no_db_url.to_string(),
            tls_verify: None,
            ssl_certs: None,
        })
        .await
        .expect("Redis URI without /db should connect to db 0");
        assert_eq!(sw_session.info().db, 0);
        assert!(sw_session.databases().contains(&0));
        assert!(sw_session.databases().contains(&1));
        assert!(sw_scan0.keys.iter().any(|k| k.key == "app:greeting"));

        let sw_scan1 = sw_session.switch_database("1").await.unwrap();
        assert_eq!(sw_session.info().db, 1);
        assert!(sw_scan1.keys.iter().any(|k| k.key == "db1:only_key"));

        let bad_fmt = sw_session.switch_database("not-a-db").await.unwrap_err();
        assert_eq!(bad_fmt.kind, ErrorKind::Validation);
        assert!(!bad_fmt.disconnected);
        assert!(!sw_session.is_closed());

        let out_of_range = sw_session.switch_database("999").await.unwrap_err();
        assert_eq!(out_of_range.kind, ErrorKind::RedisCommand);
        assert!(!out_of_range.disconnected);
        assert!(!sw_session.is_closed());
        assert_eq!(sw_session.info().db, 1);
        assert_eq!(sw_session.execute("PING").await.unwrap().formatted, "PONG");

        let sw_back = sw_session.switch_database("0").await.unwrap();
        assert_eq!(sw_session.info().db, 0);
        assert!(sw_back.keys.iter().any(|k| k.key == "app:greeting"));
        drop(sw_session);

        if let Ok(tls_url) = std::env::var("DBGATE_REDIS_TLS_TEST_URL") {
            {
                let _guard = EnvVarGuard::remove("SSL_CERT_FILE");
                let cert_err = open(&RedisConnectInput::Uri {
                    ssh_tunnel: None,
                    uri: tls_url.clone(),
                    tls_verify: Some(true),
                    ssl_certs: None,
                })
                .await
                .err()
                .expect("untrusted Redis TLS cert must fail");
                assert_eq!(
                    cert_err.kind,
                    ErrorKind::TlsCertificate,
                    "expected tls_certificate, got {:?}",
                    cert_err
                );
                assert!(cert_err.disconnected);
            }

            if std::env::var("SSL_CERT_FILE").is_ok() {
                let (tls_session, _) = open(&RedisConnectInput::Uri {
                    ssh_tunnel: None,
                    uri: tls_url.clone(),
                    tls_verify: Some(true),
                    ssl_certs: None,
                })
                .await
                .expect("trusted Redis TLS with SSL_CERT_FILE should succeed");
                assert!(tls_session.info().tls_active);
                assert!(tls_session.info().tls_verified);
            }

            if let Ok(ca_cert_path) = std::env::var("DBGATE_TEST_CA_CERT") {
                let _guard = EnvVarGuard::remove("SSL_CERT_FILE");

                let (mut ca_session, _) = open(&RedisConnectInput::Uri {
                    ssh_tunnel: None,
                    uri: tls_url.clone(),
                    tls_verify: Some(true),
                    ssl_certs: Some(SslCertConfig {
                        ca_cert_path: Some(ca_cert_path.clone()),
                        ..Default::default()
                    }),
                })
                .await
                .expect("Redis rediss:// with custom caCertPath (SSL_CERT_FILE unset) must succeed");
                assert!(ca_session.info().tls_active);
                assert!(ca_session.info().tls_verified);
                assert_eq!(
                    ca_session
                        .info()
                        .ssl_certs
                        .as_ref()
                        .and_then(|s| s.ca_cert_path.as_deref()),
                    Some(ca_cert_path.as_str())
                );
                assert_eq!(ca_session.execute("PING").await.unwrap().formatted, "PONG");
                let sw1 = ca_session.switch_database("1").await.unwrap();
                assert_eq!(ca_session.info().db, 1);
                assert!(sw1.keys.iter().any(|k| k.key == "db1:only_key"));
                assert_eq!(
                    ca_session
                        .info()
                        .ssl_certs
                        .as_ref()
                        .and_then(|s| s.ca_cert_path.as_deref()),
                    Some(ca_cert_path.as_str())
                );
                drop(ca_session);

                if let (Ok(client_cert_path), Ok(client_key_path)) = (
                    std::env::var("DBGATE_TEST_CLIENT_CERT"),
                    std::env::var("DBGATE_TEST_CLIENT_KEY"),
                ) {
                    let key_pass = std::env::var("DBGATE_TEST_CLIENT_KEY_PASS").ok();
                    let tls_parsed = Url::parse(&tls_url).unwrap();
                    let tls_pass = tls_parsed.password().map(percent_decode_str);

                    if key_pass.is_some() {
                        let wrong_pw = "WrongLiveRedisKeyPass!999";
                        let bad_pw = open(&RedisConnectInput::Params {
                            ssh_tunnel: None,
                            host: tls_parsed.host_str().unwrap().to_owned(),
                            port: tls_parsed.port(),
                            db: Some(0),
                            username: None,
                            password: tls_pass.clone(),
                            tls: Some(true),
                            tls_verify: Some(true),
                            ssl_certs: Some(SslCertConfig {
                                ca_cert_path: Some(ca_cert_path.clone()),
                                client_cert_path: Some(client_cert_path.clone()),
                                client_key_path: Some(client_key_path.clone()),
                                client_key_password: Some(wrong_pw.into()),
                            }),
                        })
                        .await
                        .err()
                        .expect("wrong client key passphrase must fail");
                        assert_eq!(bad_pw.kind, ErrorKind::TlsCertificate);
                        assert!(!bad_pw.message.contains(wrong_pw));
                    }

                    let (mut mtls_session, _) = open(&RedisConnectInput::Params {
                        ssh_tunnel: None,
                        host: tls_parsed.host_str().unwrap().to_owned(),
                        port: tls_parsed.port(),
                        db: Some(0),
                        username: None,
                        password: tls_pass,
                        tls: Some(true),
                        tls_verify: Some(true),
                        ssl_certs: Some(SslCertConfig {
                            ca_cert_path: Some(ca_cert_path.clone()),
                            client_cert_path: Some(client_cert_path.clone()),
                            client_key_path: Some(client_key_path.clone()),
                            client_key_password: key_pass,
                        }),
                    })
                    .await
                    .expect("Redis TLS + mTLS with encrypted key must succeed");
                    assert!(mtls_session.info().tls_active);
                    assert!(mtls_session.info().tls_verified);
                    assert_eq!(
                        mtls_session.info().ssl_certs,
                        Some(SslCertSummary {
                            ca_cert_path: Some(ca_cert_path),
                            client_cert_path: Some(client_cert_path),
                            client_key_path: Some(client_key_path),
                        })
                    );
                    assert_eq!(mtls_session.execute("PING").await.unwrap().formatted, "PONG");
                    let _ = mtls_session.switch_database("1").await.unwrap();
                    assert_eq!(mtls_session.info().db, 1);
                    assert!(mtls_session.info().ssl_certs.is_some());
                    drop(mtls_session);
                }
            }

            let (insec_session, _) = open(&RedisConnectInput::Uri {
                ssh_tunnel: None,
                uri: tls_url,
                tls_verify: Some(false),
                ssl_certs: None,
            })
            .await
            .expect("unverified Redis TLS should succeed");
            assert!(insec_session.info().tls_active);
            assert!(!insec_session.info().tls_verified);
        }

        session.set_query_timeout(Duration::from_secs(1));
        let to_err = session
            .execute("BLPOP __dbgate_timeout_nonexistent__ 5")
            .await
            .unwrap_err();
        assert_eq!(to_err.kind, ErrorKind::Timeout);
        assert!(to_err.disconnected);
        assert!(session.is_closed());
    });
}

#[test]
#[ignore = "requires DBGATE_REDIS_TEST_URL pointing to a live Redis server"]
fn live_redis_key_mutations() {
    crate::block_on(async {
        let plain_url = std::env::var("DBGATE_REDIS_TEST_URL")
            .expect("Set DBGATE_REDIS_TEST_URL=redis://:pass@127.0.0.1:56379/0");

        let (mut session, _) = open(&RedisConnectInput::Uri {
            ssh_tunnel: None,
            uri: plain_url,
            tls_verify: None,
            ssl_certs: None,
        })
        .await
        .expect("Redis connect for mutation tests should succeed");

        let prefix = format!("__dbgate_mut_{}", std::process::id());
        let k_str = format!("{prefix}:str");
        let k_hash = format!("{prefix}:hash");
        let k_list = format!("{prefix}:list");
        let k_set = format!("{prefix}:set");
        let k_zset = format!("{prefix}:zset");

        let p1 = session
            .mutate_key(&RedisKeyMutationInput::StringSet {
                key: k_str.clone(),
                value: "초기값".into(),
                ttl_seconds: Some(120),
                expected_value: None,
            })
            .await
            .unwrap();
        assert_eq!(p1.string_value.as_deref(), Some("초기값"));
        assert!(p1.ttl_seconds.is_some_and(|t| t > 0 && t <= 120));

        let p2 = session
            .mutate_key(&RedisKeyMutationInput::StringSet {
                key: k_str.clone(),
                value: "유지된TTL".into(),
                ttl_seconds: None,
                expected_value: None,
            })
            .await
            .unwrap();
        assert_eq!(p2.string_value.as_deref(), Some("유지된TTL"));
        assert!(p2.ttl_seconds.is_some_and(|t| t > 0));

        let p3 = session
            .mutate_key(&RedisKeyMutationInput::StringSet {
                key: k_str.clone(),
                value: "영구값".into(),
                ttl_seconds: Some(-1),
                expected_value: None,
            })
            .await
            .unwrap();
        assert_eq!(p3.string_value.as_deref(), Some("영구값"));
        assert_eq!(p3.ttl_seconds, None);

        let bad_ttl = session
            .mutate_key(&RedisKeyMutationInput::SetTtl {
                key: k_str.clone(),
                ttl_seconds: 0,
            })
            .await
            .unwrap_err();
        assert_eq!(bad_ttl.kind, ErrorKind::Validation);
        assert!(!bad_ttl.disconnected);

        let p4 = session
            .mutate_key(&RedisKeyMutationInput::SetTtl {
                key: k_str.clone(),
                ttl_seconds: 90,
            })
            .await
            .unwrap();
        assert!(p4.ttl_seconds.is_some_and(|t| t > 0 && t <= 90));

        let p5 = session
            .mutate_key(&RedisKeyMutationInput::SetTtl {
                key: k_str.clone(),
                ttl_seconds: -1,
            })
            .await
            .unwrap();
        assert_eq!(p5.ttl_seconds, None);

        let h1 = session
            .mutate_key(&RedisKeyMutationInput::HashSet {
                key: k_hash.clone(),
                field: "f1".into(),
                value: "v1".into(),
                original_field: None,
                expected_original_value: None,
            })
            .await
            .unwrap();
        assert_eq!(h1.key_type, "hash");
        assert!(h1.rows.iter().any(|r| r[0] == "f1" && r[1] == "v1"));

        let wt = session
            .mutate_key(&RedisKeyMutationInput::StringSet {
                key: k_hash.clone(),
                value: "clobber".into(),
                ttl_seconds: None,
                expected_value: None,
            })
            .await
            .unwrap_err();
        assert_eq!(wt.kind, ErrorKind::RedisCommand);
        assert_eq!(wt.code.as_deref(), Some("WRONGTYPE"));

        let _ = session
            .mutate_key(&RedisKeyMutationInput::HashSet {
                key: k_hash.clone(),
                field: "f2".into(),
                value: "v2".into(),
                original_field: None,
                expected_original_value: None,
            })
            .await
            .unwrap();
        let dup_rename = session
            .mutate_key(&RedisKeyMutationInput::HashSet {
                key: k_hash.clone(),
                field: "f2".into(),
                value: "v1_renamed".into(),
                original_field: Some("f1".into()),
                expected_original_value: None,
            })
            .await
            .unwrap_err();
        assert_eq!(dup_rename.kind, ErrorKind::Validation);

        let h2 = session
            .mutate_key(&RedisKeyMutationInput::HashSet {
                key: k_hash.clone(),
                field: "f1_new".into(),
                value: "v1_updated".into(),
                original_field: Some("f1".into()),
                expected_original_value: None,
            })
            .await
            .unwrap();
        assert!(!h2.rows.iter().any(|r| r[0] == "f1"));
        assert!(h2.rows.iter().any(|r| r[0] == "f1_new" && r[1] == "v1_updated"));

        let h3 = session
            .mutate_key(&RedisKeyMutationInput::HashDelete {
                key: k_hash.clone(),
                field: "f2".into(),
            })
            .await
            .unwrap();
        assert!(!h3.rows.iter().any(|r| r[0] == "f2"));

        let _ = session
            .mutate_key(&RedisKeyMutationInput::ListPush {
                key: k_list.clone(),
                value: "second".into(),
                position: Some(RedisListPushPosition::Tail),
            })
            .await
            .unwrap();
        let l1 = session
            .mutate_key(&RedisKeyMutationInput::ListPush {
                key: k_list.clone(),
                value: "first".into(),
                position: Some(RedisListPushPosition::Head),
            })
            .await
            .unwrap();
        assert_eq!(l1.rows, vec![vec!["0", "first"], vec!["1", "second"]]);

        let l2 = session
            .mutate_key(&RedisKeyMutationInput::ListSet {
                key: k_list.clone(),
                index: 1,
                value: "두 번째".into(),
                expected_value: None,
            })
            .await
            .unwrap();
        assert_eq!(l2.rows[1][1], "두 번째");

        let bad_idx = session
            .mutate_key(&RedisKeyMutationInput::ListSet {
                key: k_list.clone(),
                index: -1,
                value: "x".into(),
                expected_value: None,
            })
            .await
            .unwrap_err();
        assert_eq!(bad_idx.kind, ErrorKind::Validation);

        let k_list_cas = format!("{prefix}:list_cas");
        let k_list_empty = format!("{prefix}:list_empty");
        let k_list_type = format!("{prefix}:list_type");

        let _ = session
            .execute(&format!("DEL {k_list_cas} {k_list_empty} {k_list_type}"))
            .await;
        let _ = session
            .mutate_key(&RedisKeyMutationInput::ListPush {
                key: k_list_cas.clone(),
                value: "A".into(),
                position: Some(RedisListPushPosition::Tail),
            })
            .await
            .unwrap();
        let _ = session
            .mutate_key(&RedisKeyMutationInput::ListPush {
                key: k_list_cas.clone(),
                value: "B".into(),
                position: Some(RedisListPushPosition::Tail),
            })
            .await
            .unwrap();

        let cas_ok = session
            .mutate_key(&RedisKeyMutationInput::ListSet {
                key: k_list_cas.clone(),
                index: 0,
                value: "A-edited".into(),
                expected_value: Some("A".into()),
            })
            .await
            .unwrap();
        assert_eq!(cas_ok.rows, vec![vec!["0", "A-edited"], vec!["1", "B"]]);

        let _ = session
            .mutate_key(&RedisKeyMutationInput::ListSet {
                key: k_list_cas.clone(),
                index: 0,
                value: "A".into(),
                expected_value: Some("A-edited".into()),
            })
            .await
            .unwrap();
        let _ = session.execute(&format!("LPOP {k_list_cas}")).await.unwrap();

        let cas_shifted = session
            .mutate_key(&RedisKeyMutationInput::ListSet {
                key: k_list_cas.clone(),
                index: 0,
                value: "A-edited".into(),
                expected_value: Some("A".into()),
            })
            .await
            .unwrap_err();
        assert_eq!(cas_shifted.kind, ErrorKind::Validation);
        assert_eq!(
            cas_shifted.code.as_deref(),
            Some(REDIS_LIST_ITEM_CHANGED_CODE)
        );
        assert!(!cas_shifted.disconnected);
        let after_shift_preview = session.get_key(&k_list_cas).await.unwrap();
        assert_eq!(after_shift_preview.rows, vec![vec!["0", "B"]]);

        let _ = session
            .mutate_key(&RedisKeyMutationInput::ListPush {
                key: k_list_empty.clone(),
                value: "".into(),
                position: Some(RedisListPushPosition::Tail),
            })
            .await
            .unwrap();
        let empty_mismatch = session
            .mutate_key(&RedisKeyMutationInput::ListSet {
                key: k_list_empty.clone(),
                index: 0,
                value: "filled".into(),
                expected_value: Some("other".into()),
            })
            .await
            .unwrap_err();
        assert_eq!(empty_mismatch.kind, ErrorKind::Validation);
        assert_eq!(
            empty_mismatch.code.as_deref(),
            Some(REDIS_LIST_ITEM_CHANGED_CODE)
        );
        let empty_ok = session
            .mutate_key(&RedisKeyMutationInput::ListSet {
                key: k_list_empty.clone(),
                index: 0,
                value: "filled".into(),
                expected_value: Some("".into()),
            })
            .await
            .unwrap();
        assert_eq!(empty_ok.rows, vec![vec!["0", "filled"]]);

        let _ = session
            .mutate_key(&RedisKeyMutationInput::StringSet {
                key: k_list_type.clone(),
                value: "keep-string".into(),
                ttl_seconds: None,
                expected_value: None,
            })
            .await
            .unwrap();
        let type_changed = session
            .mutate_key(&RedisKeyMutationInput::ListSet {
                key: k_list_type.clone(),
                index: 0,
                value: "overwrite".into(),
                expected_value: Some("keep-string".into()),
            })
            .await
            .unwrap_err();
        assert_eq!(type_changed.kind, ErrorKind::Validation);
        assert_eq!(
            type_changed.code.as_deref(),
            Some(REDIS_LIST_ITEM_CHANGED_CODE)
        );
        let str_untouched = session.get_key(&k_list_type).await.unwrap();
        assert_eq!(str_untouched.key_type, "string");
        assert_eq!(str_untouched.string_value.as_deref(), Some("keep-string"));

        let watch_ok = session
            .list_set_cas_watch(&k_list_cas, 0, "B", "B-via-watch")
            .await
            .unwrap();
        assert!(watch_ok);
        let watch_mismatch = session
            .list_set_cas_watch(&k_list_cas, 0, "B", "B-stale")
            .await
            .unwrap();
        assert!(!watch_mismatch);
        let watch_after = session.get_key(&k_list_cas).await.unwrap();
        assert_eq!(watch_after.rows, vec![vec!["0", "B-via-watch"]]);

        let s1 = session
            .mutate_key(&RedisKeyMutationInput::SetAdd {
                key: k_set.clone(),
                member: "멤버A".into(),
            })
            .await
            .unwrap();
        assert!(s1.rows.iter().any(|r| r[0] == "멤버A"));

        let s2 = session
            .mutate_key(&RedisKeyMutationInput::SetRemove {
                key: k_set.clone(),
                member: "멤버A".into(),
            })
            .await
            .unwrap();
        assert!(!s2.exists);

        let bad_score = session
            .mutate_key(&RedisKeyMutationInput::ZsetAdd {
                key: k_zset.clone(),
                member: "m".into(),
                score: f64::NAN,
            })
            .await
            .unwrap_err();
        assert_eq!(bad_score.kind, ErrorKind::Validation);

        let z1 = session
            .mutate_key(&RedisKeyMutationInput::ZsetAdd {
                key: k_zset.clone(),
                member: "박영희".into(),
                score: 42.5,
            })
            .await
            .unwrap();
        assert!(z1.rows.iter().any(|r| r[0] == "박영희" && r[1] == "42.5"));

        let z2 = session
            .mutate_key(&RedisKeyMutationInput::ZsetAdd {
                key: k_zset.clone(),
                member: "박영희".into(),
                score: 99.0,
            })
            .await
            .unwrap();
        assert!(z2.rows.iter().any(|r| r[0] == "박영희" && r[1] == "99"));

        let z3 = session
            .mutate_key(&RedisKeyMutationInput::ZsetRemove {
                key: k_zset.clone(),
                member: "박영희".into(),
            })
            .await
            .unwrap();
        assert!(!z3.exists);

        let _ = session
            .execute(&format!(
                "DEL {k_str} {k_hash} {k_list} {k_list_cas} {k_list_empty} {k_list_type} {k_set} {k_zset}"
            ))
            .await;
    });
}

#[test]
fn redis_list_set_input_deserializes_expected_value_optionally() {
    let without_expected: RedisKeyMutationInput = serde_json::from_str(
        r#"{"op":"list_set","key":"jobs:q","index":0,"value":"updated"}"#,
    )
    .unwrap();
    match without_expected {
        RedisKeyMutationInput::ListSet {
            key,
            index,
            value,
            expected_value,
        } => {
            assert_eq!(key, "jobs:q");
            assert_eq!(index, 0);
            assert_eq!(value, "updated");
            assert_eq!(expected_value, None);
        }
        other => panic!("expected ListSet, got {other:?}"),
    }

    let with_expected: RedisKeyMutationInput = serde_json::from_str(
        r#"{"op":"list_set","key":"jobs:q","index":2,"value":"updated","expectedValue":"orig"}"#,
    )
    .unwrap();
    match with_expected {
        RedisKeyMutationInput::ListSet {
            key,
            index,
            value,
            expected_value,
        } => {
            assert_eq!(key, "jobs:q");
            assert_eq!(index, 2);
            assert_eq!(value, "updated");
            assert_eq!(expected_value.as_deref(), Some("orig"));
        }
        other => panic!("expected ListSet, got {other:?}"),
    }

    let with_empty_expected: RedisKeyMutationInput = serde_json::from_str(
        r#"{"op":"list_set","key":"jobs:q","index":0,"value":"filled","expectedValue":""}"#,
    )
    .unwrap();
    match with_empty_expected {
        RedisKeyMutationInput::ListSet { expected_value, .. } => {
            assert_eq!(expected_value.as_deref(), Some(""));
        }
        other => panic!("expected ListSet, got {other:?}"),
    }
}

#[test]
fn redis_scan_response_serializes_db_size_known_and_defaults_true() {
    let resp = RedisScanResponse {
        keys: vec![RedisKeyEntry {
            key: "k1".into(),
            key_type: "string".into(),
            ttl_seconds: Some(30),
            is_binary: false,
        }],
        cursor: 0,
        has_more: false,
        db_size: 12,
        db_size_known: false,
    };
    let serialized = serde_json::to_value(&resp).unwrap();
    assert_eq!(serialized["dbSize"], 12);
    assert_eq!(serialized["dbSizeKnown"], false);

    let without_field: RedisScanResponse = serde_json::from_str(
        r#"{"keys":[],"cursor":0,"hasMore":false,"dbSize":5}"#,
    )
    .unwrap();
    assert_eq!(without_field.db_size, 5);
    assert!(without_field.db_size_known);
}

#[test]
fn is_eval_disallowed_error_matches_only_eval_disallowed_command_errors() {
    assert!(is_eval_disallowed_error(&CommandError::redis_command(
        Some("NOPERM".into()),
        "this user has no permissions to run the 'eval' command",
    )));
    assert!(is_eval_disallowed_error(&CommandError::redis_command(
        Some("ERR".into()),
        "unknown command 'EVAL', with args beginning with: 'local'",
    )));
    assert!(is_eval_disallowed_error(&CommandError::redis_command(
        Some("ERR".into()),
        "Lua scripting is disabled",
    )));
    assert!(is_eval_disallowed_error(&CommandError::redis_command(
        Some("ERR".into()),
        "command 'eval' is not allowed",
    )));

    assert!(!is_eval_disallowed_error(&CommandError::redis_command(
        Some("NOPERM".into()),
        "this user has no permissions to run the 'lset' command",
    )));
    assert!(!is_eval_disallowed_error(&CommandError::redis_command(
        Some("NOPERM".into()),
        "No permissions to access a key",
    )));
    assert!(!is_eval_disallowed_error(&CommandError::redis_command(
        Some("ERR".into()),
        "Error running script (call to f_123): @user_script:1: -NOPERM this user has no permissions to run the 'lset' command",
    )));
    assert!(!is_eval_disallowed_error(&CommandError::redis_command(
        Some("WRONGTYPE".into()),
        "Operation against a key holding the wrong kind of value",
    )));
    assert!(!is_eval_disallowed_error(&CommandError::timeout(
        "eval timed out",
    )));
    assert!(!is_eval_disallowed_error(&CommandError::connection_closed(
        None,
        "eval connection closed",
    )));
}

#[test]
fn redis_list_set_cas_watch_fallback_and_scan_dbsize_known_handling() {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;

    fn read_resp_command(reader: &mut BufReader<std::net::TcpStream>) -> Option<Vec<String>> {
        let mut line = String::new();
        if reader.read_line(&mut line).ok()? == 0 {
            return None;
        }
        let count: usize = line.trim().strip_prefix('*')?.parse().ok()?;
        let mut args = Vec::with_capacity(count);
        for _ in 0..count {
            line.clear();
            if reader.read_line(&mut line).ok()? == 0 {
                return None;
            }
            let len: usize = line.trim().strip_prefix('$')?.parse().ok()?;
            let mut buf = vec![0u8; len + 2];
            reader.read_exact(&mut buf).ok()?;
            args.push(String::from_utf8_lossy(&buf[..len]).into_owned());
        }
        Some(args)
    }

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = std::thread::spawn(move || {
        let Ok((stream, _)) = listener.accept() else {
            return;
        };
        let mut writer = stream.try_clone().unwrap();
        let mut reader = BufReader::new(stream);
        let mut watched_key = String::new();
        let mut in_multi = false;
        let mut scan_calls = 0usize;

        while let Some(args) = read_resp_command(&mut reader) {
            let cmd = args[0].to_ascii_uppercase();
            let key = args.get(1).map(String::as_str).unwrap_or("");
            match cmd.as_str() {
                "INFO" => {
                    let body = "redis_version:7.4.0\r\n";
                    let _ = write!(writer, "${}\r\n{}\r\n", body.len(), body);
                }
                "CONFIG" => {
                    let _ = writer.write_all(b"*2\r\n$9\r\ndatabases\r\n$2\r\n16\r\n");
                }
                "SCAN" => {
                    scan_calls += 1;
                    if scan_calls <= 2 {
                        let _ = writer.write_all(b"*2\r\n$1\r\n0\r\n*1\r\n$5\r\nk:one\r\n");
                    } else {
                        let _ = writer.write_all(b"*2\r\n$1\r\n0\r\n*0\r\n");
                    }
                }
                "DBSIZE" => {
                    if scan_calls == 1 {
                        let _ = writer.write_all(b":42\r\n");
                    } else {
                        let _ = writer.write_all(
                            b"-NOPERM User has no permissions to run the 'dbsize' command\r\n",
                        );
                    }
                }
                "EVAL" => {
                    let _ = writer.write_all(
                        b"-NOPERM this user has no permissions to run the 'eval' command\r\n",
                    );
                }
                "WATCH" => {
                    watched_key = key.to_owned();
                    let _ = writer.write_all(b"+OK\r\n");
                }
                "UNWATCH" => {
                    watched_key.clear();
                    let _ = writer.write_all(b"+OK\r\n");
                }
                "TYPE" => {
                    if key == "str_key" {
                        let _ = writer.write_all(b"+string\r\n");
                    } else {
                        let _ = writer.write_all(b"+list\r\n");
                    }
                }
                "TTL" => {
                    let _ = writer.write_all(b":-1\r\n");
                }
                "LINDEX" => {
                    if key == "empty_list" {
                        let _ = writer.write_all(b"$0\r\n\r\n");
                    } else if key == "abort_list" || key == "ok_list" {
                        let _ = writer.write_all(b"$1\r\nA\r\n");
                    } else {
                        let _ = writer.write_all(b"$-1\r\n");
                    }
                }
                "MULTI" => {
                    in_multi = true;
                    let _ = writer.write_all(b"+OK\r\n");
                }
                "LSET" if in_multi => {
                    let _ = writer.write_all(b"+QUEUED\r\n");
                }
                "EXEC" => {
                    in_multi = false;
                    if watched_key == "abort_list" {
                        let _ = writer.write_all(b"$-1\r\n");
                    } else {
                        let _ = writer.write_all(b"*1\r\n+OK\r\n");
                    }
                    watched_key.clear();
                }
                "LLEN" => {
                    let _ = writer.write_all(b":1\r\n");
                }
                "LRANGE" => {
                    let _ = writer.write_all(b"*1\r\n$7\r\nupdated\r\n");
                }
                _ => {
                    let _ = writer.write_all(b"+OK\r\n");
                }
            }
            let _ = writer.flush();
        }
    });

    crate::block_on(async {
        let (session, initial_scan) = open(&RedisConnectInput::Params {
            host: "127.0.0.1".into(),
            port: Some(port),
            db: Some(0),
            username: None,
            password: None,
            tls: Some(false),
            tls_verify: None,
            ssl_certs: None,
            ssh_tunnel: None,
        })
        .await
        .unwrap();
        assert_eq!(initial_scan.db_size, 42);
        assert!(initial_scan.db_size_known);
        assert_eq!(session.info().db_size, 42);

        let filtered_non_empty = session.scan(Some("k:*"), Some(0), Some(10)).await.unwrap();
        assert!(!filtered_non_empty.db_size_known);
        assert_eq!(filtered_non_empty.db_size, 1);
        assert_eq!(session.info().db_size, 42);

        let filtered_empty = session.scan(Some("none:*"), Some(0), Some(10)).await.unwrap();
        assert!(!filtered_empty.db_size_known);
        assert_eq!(filtered_empty.db_size, 0);
        assert_eq!(session.info().db_size, 42);

        let ok_preview = session
            .mutate_key(&RedisKeyMutationInput::ListSet {
                key: "ok_list".into(),
                index: 0,
                value: "updated".into(),
                expected_value: Some("A".into()),
            })
            .await
            .unwrap();
        assert_eq!(ok_preview.rows, vec![vec!["0", "updated"]]);

        let empty_ok = session
            .mutate_key(&RedisKeyMutationInput::ListSet {
                key: "empty_list".into(),
                index: 0,
                value: "updated".into(),
                expected_value: Some("".into()),
            })
            .await
            .unwrap();
        assert_eq!(empty_ok.rows, vec![vec!["0", "updated"]]);

        let abort_err = session
            .mutate_key(&RedisKeyMutationInput::ListSet {
                key: "abort_list".into(),
                index: 0,
                value: "updated".into(),
                expected_value: Some("A".into()),
            })
            .await
            .unwrap_err();
        assert_eq!(abort_err.kind, ErrorKind::Validation);
        assert_eq!(abort_err.code.as_deref(), Some(REDIS_LIST_ITEM_CHANGED_CODE));

        let type_err = session
            .mutate_key(&RedisKeyMutationInput::ListSet {
                key: "str_key".into(),
                index: 0,
                value: "updated".into(),
                expected_value: Some("A".into()),
            })
            .await
            .unwrap_err();
        assert_eq!(type_err.kind, ErrorKind::Validation);
        assert_eq!(type_err.code.as_deref(), Some(REDIS_LIST_ITEM_CHANGED_CODE));

        drop(session);
    });
    let _ = server.join();
}

#[test]
fn decode_redis_bytes_single_alloc_hex_and_large_bulk_truncation() {
    let bin = vec![0x00u8, 0x0a, 0xff, 0xde, 0xad, 0xbe, 0xef];
    let (text, is_bin) = decode_redis_bytes(&bin, false);
    assert!(is_bin);
    assert_eq!(text, "<binary 7 bytes> 00 0a ff de ad be ef");

    let large_bin: Vec<u8> = (0..5000).map(|i| (i % 256) as u8).collect();
    let (large_text, is_large_bin) = decode_redis_bytes(&large_bin, false);
    assert!(is_large_bin);
    assert!(large_text.starts_with("<binary 5000 bytes> 00 01 02 03"));
    assert!(large_text.ends_with(" …"));

    let mut huge_utf8 = "가".repeat((MAX_PREVIEW_BYTES / 3) + 100);
    let huge_bytes = huge_utf8.as_bytes().to_vec();
    huge_utf8.clear();
    let res = format_redis_value(Value::BulkString(huge_bytes), 1, 0).unwrap();
    assert!(res.truncated);
    assert_eq!(res.truncation_reason, Some(TruncationReason::Bytes));
    assert_eq!(res.current_db, 0);
    assert!(res.formatted.len() <= MAX_PREVIEW_BYTES);
    assert!(res.formatted.chars().all(|c| c == '가'));
}

fn read_mock_resp_command(
    reader: &mut std::io::BufReader<std::net::TcpStream>,
) -> Option<Vec<String>> {
    use std::io::{BufRead, Read};

    let mut line = String::new();
    if reader.read_line(&mut line).ok()? == 0 {
        return None;
    }
    let count: usize = line.trim().strip_prefix('*')?.parse().ok()?;
    let mut args = Vec::with_capacity(count);
    for _ in 0..count {
        line.clear();
        if reader.read_line(&mut line).ok()? == 0 {
            return None;
        }
        let len: usize = line.trim().strip_prefix('$')?.parse().ok()?;
        let mut buf = vec![0u8; len + 2];
        reader.read_exact(&mut buf).ok()?;
        args.push(String::from_utf8_lossy(&buf[..len]).into_owned());
    }
    Some(args)
}

#[test]
fn redis_list_set_cas_watch_serializes_concurrent_session_requests() {
    use std::io::{BufReader, Write};
    use std::net::TcpListener;
    use std::sync::atomic::AtomicUsize;
    use std::sync::Mutex;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();

    let (lindex_a_tx_b, lindex_a_rx_b) = tokio::sync::oneshot::channel::<()>();
    let (lindex_a_tx_c, lindex_a_rx_c) = tokio::sync::oneshot::channel::<()>();
    let (peer_b_started_tx, peer_b_started_rx) = std::sync::mpsc::channel::<()>();
    let (peer_c_started_tx, peer_c_started_rx) = std::sync::mpsc::channel::<()>();

    let violations = Arc::new(Mutex::new(Vec::<String>::new()));
    let exec_count = Arc::new(AtomicUsize::new(0));
    let unwatch_count = Arc::new(AtomicUsize::new(0));
    let rpush_count = Arc::new(AtomicUsize::new(0));

    let violations_srv = Arc::clone(&violations);
    let exec_srv = Arc::clone(&exec_count);
    let unwatch_srv = Arc::clone(&unwatch_count);
    let rpush_srv = Arc::clone(&rpush_count);

    let server = std::thread::spawn(move || {
        let Ok((stream, _)) = listener.accept() else {
            return;
        };
        let mut writer = stream.try_clone().unwrap();
        let mut reader = BufReader::new(stream);
        let mut active_watch_key: Option<String> = None;
        let mut in_multi = false;
        let mut pending_lset: Option<(String, String)> = None;
        let mut list_a_val = "A".to_owned();
        let mut list_c_vals: Vec<String> = Vec::new();
        let mut lindex_a_tx_b = Some(lindex_a_tx_b);
        let mut lindex_a_tx_c = Some(lindex_a_tx_c);

        while let Some(args) = read_mock_resp_command(&mut reader) {
            let cmd = args[0].to_ascii_uppercase();
            let key = args.get(1).map(String::as_str).unwrap_or("");

            if let Some(ref wk) = active_watch_key {
                let allowed = match cmd.as_str() {
                    "TYPE" | "LINDEX" | "LSET" => key == wk.as_str(),
                    "MULTI" | "EXEC" | "DISCARD" | "UNWATCH" => true,
                    _ => false,
                };
                if !allowed {
                    violations_srv.lock().unwrap().push(format!(
                        "interleaved command {args:?} while WATCH active on {wk}"
                    ));
                }
            }

            match cmd.as_str() {
                "INFO" => {
                    let body = "redis_version:7.4.0\r\n";
                    let _ = write!(writer, "${}\r\n{}\r\n", body.len(), body);
                }
                "CONFIG" => {
                    let _ = writer.write_all(b"*2\r\n$9\r\ndatabases\r\n$2\r\n16\r\n");
                }
                "SCAN" => {
                    let _ = writer.write_all(b"*2\r\n$1\r\n0\r\n*0\r\n");
                }
                "DBSIZE" => {
                    let _ = writer.write_all(b":3\r\n");
                }
                "EVAL" => {
                    let _ = writer.write_all(
                        b"-NOPERM this user has no permissions to run the 'eval' command\r\n",
                    );
                }
                "WATCH" => {
                    active_watch_key = Some(key.to_owned());
                    let _ = writer.write_all(b"+OK\r\n");
                }
                "UNWATCH" => {
                    unwatch_srv.fetch_add(1, Ordering::SeqCst);
                    active_watch_key = None;
                    in_multi = false;
                    pending_lset = None;
                    let _ = writer.write_all(b"+OK\r\n");
                }
                "DISCARD" => {
                    active_watch_key = None;
                    in_multi = false;
                    pending_lset = None;
                    let _ = writer.write_all(b"+OK\r\n");
                }
                "TYPE" => {
                    let _ = writer.write_all(b"+list\r\n");
                }
                "TTL" => {
                    let _ = writer.write_all(b":-1\r\n");
                }
                "LINDEX" => {
                    if key == "listA" {
                        if let Some(tx) = lindex_a_tx_b.take() {
                            let _ = tx.send(());
                        }
                        if let Some(tx) = lindex_a_tx_c.take() {
                            let _ = tx.send(());
                        }
                        let _ = peer_b_started_rx.recv_timeout(Duration::from_secs(2));
                        let _ = peer_c_started_rx.recv_timeout(Duration::from_secs(2));
                        std::thread::sleep(Duration::from_millis(60));
                        let _ = write!(writer, "${}\r\n{}\r\n", list_a_val.len(), list_a_val);
                    } else if key == "listB" {
                        let val = "B-changed";
                        let _ = write!(writer, "${}\r\n{}\r\n", val.len(), val);
                    } else {
                        let _ = writer.write_all(b"$-1\r\n");
                    }
                }
                "MULTI" => {
                    in_multi = true;
                    let _ = writer.write_all(b"+OK\r\n");
                }
                "LSET" if in_multi => {
                    let new_val = args.get(3).cloned().unwrap_or_default();
                    pending_lset = Some((key.to_owned(), new_val));
                    let _ = writer.write_all(b"+QUEUED\r\n");
                }
                "EXEC" => {
                    exec_srv.fetch_add(1, Ordering::SeqCst);
                    if let Some((k, v)) = pending_lset.take() {
                        if k == "listA" {
                            list_a_val = v;
                        }
                    }
                    in_multi = false;
                    active_watch_key = None;
                    let _ = writer.write_all(b"*1\r\n+OK\r\n");
                }
                "RPUSH" => {
                    rpush_srv.fetch_add(1, Ordering::SeqCst);
                    if key == "listC" {
                        list_c_vals.push(args.get(2).cloned().unwrap_or_default());
                    }
                    let _ = write!(writer, ":{}\r\n", list_c_vals.len());
                }
                "LLEN" => {
                    let len = if key == "listC" {
                        list_c_vals.len()
                    } else {
                        1
                    };
                    let _ = write!(writer, ":{len}\r\n");
                }
                "LRANGE" => {
                    if key == "listA" {
                        let _ = write!(
                            writer,
                            "*1\r\n${}\r\n{}\r\n",
                            list_a_val.len(),
                            list_a_val
                        );
                    } else if key == "listC" {
                        let _ = write!(writer, "*{}\r\n", list_c_vals.len());
                        for item in &list_c_vals {
                            let _ = write!(writer, "${}\r\n{}\r\n", item.len(), item);
                        }
                    } else {
                        let _ = writer.write_all(b"*0\r\n");
                    }
                }
                _ => {
                    let _ = writer.write_all(b"+OK\r\n");
                }
            }
            let _ = writer.flush();
        }
    });

    crate::block_on(async {
        let (session, _) = open(&RedisConnectInput::Params {
            host: "127.0.0.1".into(),
            port: Some(port),
            db: Some(0),
            username: None,
            password: None,
            tls: Some(false),
            tls_verify: None,
            ssl_certs: None,
            ssh_tunnel: None,
        })
        .await
        .unwrap();
        let session = Arc::new(session);

        let input_a = RedisKeyMutationInput::ListSet {
            key: "listA".into(),
            index: 0,
            value: "A-edited".into(),
            expected_value: Some("A".into()),
        };
        let input_b = RedisKeyMutationInput::ListSet {
            key: "listB".into(),
            index: 0,
            value: "B-edited".into(),
            expected_value: Some("B".into()),
        };
        let input_c = RedisKeyMutationInput::ListPush {
            key: "listC".into(),
            value: "x".into(),
            position: Some(RedisListPushPosition::Tail),
        };

        let s_a = Arc::clone(&session);
        let s_b = Arc::clone(&session);
        let s_c = Arc::clone(&session);

        let (res_a, res_b, res_c) = tokio::join!(
            async move { s_a.mutate_key(&input_a).await },
            async move {
                let _ = lindex_a_rx_b.await;
                let _ = peer_b_started_tx.send(());
                s_b.mutate_key(&input_b).await
            },
            async move {
                let _ = lindex_a_rx_c.await;
                let _ = peer_c_started_tx.send(());
                s_c.mutate_key(&input_c).await
            },
        );

        let preview_a = res_a.expect("listA CAS should succeed cleanly");
        assert_eq!(preview_a.rows, vec![vec!["0", "A-edited"]]);

        let err_b = res_b.expect_err("listB CAS mismatch should fail with conflict");
        assert_eq!(err_b.kind, ErrorKind::Validation);
        assert_eq!(err_b.code.as_deref(), Some(REDIS_LIST_ITEM_CHANGED_CODE));
        assert!(!err_b.disconnected);

        let preview_c = res_c.expect("listC RPUSH should succeed cleanly");
        assert_eq!(preview_c.rows, vec![vec!["0", "x"]]);
        assert!(!session.is_closed());

        drop(session);
    });
    let _ = server.join();

    let recorded_violations = violations.lock().unwrap();
    assert!(
        recorded_violations.is_empty(),
        "expected zero interleaved commands during WATCH..EXEC, got: {recorded_violations:?}"
    );
    assert_eq!(exec_count.load(Ordering::SeqCst), 1);
    assert_eq!(unwatch_count.load(Ordering::SeqCst), 1);
    assert_eq!(rpush_count.load(Ordering::SeqCst), 1);
}

#[test]
fn redis_list_set_cas_watch_drop_marks_session_closed_and_blocks_subsequent_commands() {
    use std::io::{BufReader, Write};
    use std::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (lindex_tx, lindex_rx) = tokio::sync::oneshot::channel::<()>();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();

    let server = std::thread::spawn(move || {
        let Ok((stream, _)) = listener.accept() else {
            return;
        };
        let mut writer = stream.try_clone().unwrap();
        let mut reader = BufReader::new(stream);
        let mut lindex_tx = Some(lindex_tx);

        while let Some(args) = read_mock_resp_command(&mut reader) {
            let cmd = args[0].to_ascii_uppercase();
            match cmd.as_str() {
                "INFO" => {
                    let body = "redis_version:7.4.0\r\n";
                    let _ = write!(writer, "${}\r\n{}\r\n", body.len(), body);
                }
                "CONFIG" => {
                    let _ = writer.write_all(b"*2\r\n$9\r\ndatabases\r\n$2\r\n16\r\n");
                }
                "SCAN" => {
                    let _ = writer.write_all(b"*2\r\n$1\r\n0\r\n*0\r\n");
                }
                "DBSIZE" => {
                    let _ = writer.write_all(b":1\r\n");
                }
                "EVAL" => {
                    let _ = writer.write_all(
                        b"-NOPERM this user has no permissions to run the 'eval' command\r\n",
                    );
                }
                "WATCH" => {
                    let _ = writer.write_all(b"+OK\r\n");
                }
                "TYPE" => {
                    let _ = writer.write_all(b"+list\r\n");
                }
                "LINDEX" => {
                    if let Some(tx) = lindex_tx.take() {
                        let _ = tx.send(());
                    }
                    let _ = release_rx.recv_timeout(Duration::from_secs(5));
                    let _ = writer.write_all(b"$1\r\nA\r\n");
                }
                _ => {
                    let _ = writer.write_all(b"+OK\r\n");
                }
            }
            let _ = writer.flush();
        }
    });

    crate::block_on(async {
        let (session, _) = open(&RedisConnectInput::Params {
            host: "127.0.0.1".into(),
            port: Some(port),
            db: Some(0),
            username: None,
            password: None,
            tls: Some(false),
            tls_verify: None,
            ssl_certs: None,
            ssh_tunnel: None,
        })
        .await
        .unwrap();
        let session = Arc::new(session);

        let task_session = Arc::clone(&session);
        let handle = tokio::spawn(async move {
            task_session
                .mutate_key(&RedisKeyMutationInput::ListSet {
                    key: "cancel_list".into(),
                    index: 0,
                    value: "updated".into(),
                    expected_value: Some("A".into()),
                })
                .await
        });

        lindex_rx.await.unwrap();
        handle.abort();
        let join_err = handle.await.unwrap_err();
        assert!(join_err.is_cancelled());

        assert!(session.is_closed());
        let get_err = session.get_key("cancel_list").await.unwrap_err();
        assert_eq!(get_err.kind, ErrorKind::ConnectionClosed);
        assert!(get_err.disconnected);

        let scan_err = session.scan(None, Some(0), Some(10)).await.unwrap_err();
        assert_eq!(scan_err.kind, ErrorKind::ConnectionClosed);
        assert!(scan_err.disconnected);

        let _ = release_tx.send(());
        drop(session);
    });
    let _ = server.join();
}

#[test]
fn redis_list_set_cas_watch_unwatch_error_marks_session_closed() {
    use std::io::{BufReader, Write};
    use std::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();

    let server = std::thread::spawn(move || {
        let Ok((stream, _)) = listener.accept() else {
            return;
        };
        let mut writer = stream.try_clone().unwrap();
        let mut reader = BufReader::new(stream);

        while let Some(args) = read_mock_resp_command(&mut reader) {
            let cmd = args[0].to_ascii_uppercase();
            match cmd.as_str() {
                "INFO" => {
                    let body = "redis_version:7.4.0\r\n";
                    let _ = write!(writer, "${}\r\n{}\r\n", body.len(), body);
                }
                "CONFIG" => {
                    let _ = writer.write_all(b"*2\r\n$9\r\ndatabases\r\n$2\r\n16\r\n");
                }
                "SCAN" => {
                    let _ = writer.write_all(b"*2\r\n$1\r\n0\r\n*0\r\n");
                }
                "DBSIZE" => {
                    let _ = writer.write_all(b":0\r\n");
                }
                "EVAL" => {
                    let _ = writer.write_all(
                        b"-NOPERM this user has no permissions to run the 'eval' command\r\n",
                    );
                }
                "WATCH" => {
                    let _ = writer.write_all(b"+OK\r\n");
                }
                "TYPE" => {
                    let _ = writer.write_all(b"+string\r\n");
                }
                "UNWATCH" => {
                    let _ = writer.write_all(
                        b"-NOPERM this user has no permissions to run the 'unwatch' command\r\n",
                    );
                }
                _ => {
                    let _ = writer.write_all(b"+OK\r\n");
                }
            }
            let _ = writer.flush();
        }
    });

    crate::block_on(async {
        let (session, _) = open(&RedisConnectInput::Params {
            host: "127.0.0.1".into(),
            port: Some(port),
            db: Some(0),
            username: None,
            password: None,
            tls: Some(false),
            tls_verify: None,
            ssl_certs: None,
            ssh_tunnel: None,
        })
        .await
        .unwrap();

        let err = session
            .list_set_cas_watch("str_key", 0, "A", "B")
            .await
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::ConnectionClosed);
        assert!(err.disconnected);
        assert!(session.is_closed());

        let next_err = session.get_key("str_key").await.unwrap_err();
        assert_eq!(next_err.kind, ErrorKind::ConnectionClosed);
        assert!(next_err.disconnected);
        drop(session);
    });
    let _ = server.join();
}

#[test]
fn redis_db_size_known_tracks_dbsize_noperm_on_connect_and_switch_database() {
    use std::io::{BufReader, Write};
    use std::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();

    let server = std::thread::spawn(move || {
        let Ok((stream, _)) = listener.accept() else {
            return;
        };
        let mut writer = stream.try_clone().unwrap();
        let mut reader = BufReader::new(stream);
        let mut current_db = 0i64;
        let mut db0_scan_calls = 0usize;

        while let Some(args) = read_mock_resp_command(&mut reader) {
            let cmd = args[0].to_ascii_uppercase();
            let key = args.get(1).map(String::as_str).unwrap_or("");
            match cmd.as_str() {
                "INFO" => {
                    let body = "redis_version:7.4.0\r\n";
                    let _ = write!(writer, "${}\r\n{}\r\n", body.len(), body);
                }
                "CONFIG" => {
                    let _ = writer.write_all(b"*2\r\n$9\r\ndatabases\r\n$2\r\n16\r\n");
                }
                "SELECT" => {
                    current_db = key.parse::<i64>().unwrap_or(0);
                    let _ = writer.write_all(b"+OK\r\n");
                }
                "DBSIZE" => {
                    let _ = writer.write_all(
                        b"-NOPERM User has no permissions to run the 'dbsize' command\r\n",
                    );
                }
                "SCAN" => {
                    let pattern = args.get(3).map(String::as_str).unwrap_or("*");
                    match current_db {
                        0 => {
                            db0_scan_calls += 1;
                            if db0_scan_calls <= MAX_SCAN_ROUNDTRIPS {
                                let _ = writer
                                    .write_all(b"*2\r\n$1\r\n7\r\n*1\r\n$2\r\nk0\r\n");
                            } else {
                                let _ = writer
                                    .write_all(b"*2\r\n$1\r\n0\r\n*1\r\n$2\r\nk1\r\n");
                            }
                        }
                        1 => {
                            let _ = writer.write_all(
                                b"*2\r\n$1\r\n0\r\n*3\r\n$6\r\nlive:1\r\n$9\r\nexpired:1\r\n$6\r\nlive:2\r\n",
                            );
                        }
                        2 => {
                            if pattern == "*" {
                                let _ = writer
                                    .write_all(b"*2\r\n$2\r\n11\r\n*1\r\n$2\r\nk2\r\n");
                            } else {
                                let _ = writer
                                    .write_all(b"*2\r\n$1\r\n0\r\n*1\r\n$2\r\nk2\r\n");
                            }
                        }
                        3 => {
                            let _ = writer.write_all(b"*2\r\n$1\r\n0\r\n*0\r\n");
                        }
                        _ => {
                            let _ = writer.write_all(b"*2\r\n$1\r\n0\r\n*0\r\n");
                        }
                    }
                }
                "TYPE" => {
                    if key == "expired:1" {
                        let _ = writer.write_all(b"+none\r\n");
                    } else {
                        let _ = writer.write_all(b"+string\r\n");
                    }
                }
                "TTL" => {
                    if key == "expired:1" {
                        let _ = writer.write_all(b":-2\r\n");
                    } else {
                        let _ = writer.write_all(b":-1\r\n");
                    }
                }
                _ => {
                    let _ = writer.write_all(b"+OK\r\n");
                }
            }
            let _ = writer.flush();
        }
    });

    crate::block_on(async {
        let (mut session, initial_scan) = open(&RedisConnectInput::Params {
            host: "127.0.0.1".into(),
            port: Some(port),
            db: Some(0),
            username: None,
            password: None,
            tls: Some(false),
            tls_verify: None,
            ssl_certs: None,
            ssh_tunnel: None,
        })
        .await
        .unwrap();

        assert!(initial_scan.has_more);
        assert!(!initial_scan.db_size_known);
        assert!(!session.info().db_size_known);
        assert_eq!(session.info().db_size, 0);
        let info_json = serde_json::to_value(session.info()).unwrap();
        assert_eq!(info_json["dbSizeKnown"], false);

        let page2 = session.scan(None, Some(7), Some(10)).await.unwrap();
        assert!(!page2.has_more);
        assert!(!page2.db_size_known);
        assert!(!session.info().db_size_known);

        let db1_scan = session.switch_database("1").await.unwrap();
        assert!(!db1_scan.has_more);
        assert_eq!(db1_scan.keys.len(), 2);
        assert!(db1_scan.db_size_known);
        assert_eq!(db1_scan.db_size, 2);
        assert!(session.info().db_size_known);
        assert_eq!(session.info().db_size, 2);

        let db2_scan = session.switch_database("2").await.unwrap();
        assert!(db2_scan.has_more);
        assert!(!db2_scan.db_size_known);
        assert!(!session.info().db_size_known);
        assert_eq!(session.info().db_size, 0);

        let db2_filtered = session.scan(Some("k2*"), Some(0), Some(10)).await.unwrap();
        assert!(!db2_filtered.has_more);
        assert!(!db2_filtered.db_size_known);
        assert!(!session.info().db_size_known);

        let db3_scan = session.switch_database("3").await.unwrap();
        assert!(!db3_scan.has_more);
        assert!(db3_scan.keys.is_empty());
        assert!(db3_scan.db_size_known);
        assert_eq!(db3_scan.db_size, 0);
        assert!(session.info().db_size_known);
        assert_eq!(session.info().db_size, 0);

        drop(session);
    });
    let _ = server.join();
}

#[test]
fn redis_execute_watch_cleanup_on_mid_script_error_and_followup_cas() {
    use std::io::{BufReader, Write};
    use std::net::TcpListener;
    use std::sync::atomic::AtomicUsize;
    use std::sync::Mutex;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let watch_calls = Arc::new(AtomicUsize::new(0));
    let unwatch_calls = Arc::new(AtomicUsize::new(0));
    let discard_calls = Arc::new(AtomicUsize::new(0));
    let stale_watch_detected = Arc::new(Mutex::new(Vec::<String>::new()));

    let watch_srv = Arc::clone(&watch_calls);
    let unwatch_srv = Arc::clone(&unwatch_calls);
    let discard_srv = Arc::clone(&discard_calls);
    let stale_srv = Arc::clone(&stale_watch_detected);

    let server = std::thread::spawn(move || {
        let Ok((stream, _)) = listener.accept() else {
            return;
        };
        let mut writer = stream.try_clone().unwrap();
        let mut reader = BufReader::new(stream);
        let mut watched_keys: Vec<String> = Vec::new();
        let mut in_multi = false;
        let mut deny_exec_once = false;
        let mut list_val = "A".to_owned();
        let mut pending_lset: Option<String> = None;

        while let Some(args) = read_mock_resp_command(&mut reader) {
            let cmd = args[0].to_ascii_uppercase();
            let key = args.get(1).map(String::as_str).unwrap_or("");
            match cmd.as_str() {
                "INFO" => {
                    let body = "redis_version:7.4.0\r\n";
                    let _ = write!(writer, "${}\r\n{}\r\n", body.len(), body);
                }
                "CONFIG" => {
                    let _ = writer.write_all(b"*2\r\n$9\r\ndatabases\r\n$2\r\n16\r\n");
                }
                "SCAN" => {
                    let _ = writer.write_all(b"*2\r\n$1\r\n0\r\n*0\r\n");
                }
                "DBSIZE" => {
                    let _ = writer.write_all(b":1\r\n");
                }
                "EVAL" => {
                    let _ = writer.write_all(
                        b"-NOPERM this user has no permissions to run the 'eval' command\r\n",
                    );
                }
                "WATCH" => {
                    watch_srv.fetch_add(1, Ordering::SeqCst);
                    if key == "cas_list" && !watched_keys.is_empty() {
                        stale_srv.lock().unwrap().push(format!(
                            "stale watched keys still active before CAS: {watched_keys:?}"
                        ));
                    }
                    if key == "noperm_exec_key" {
                        deny_exec_once = true;
                    }
                    watched_keys.push(key.to_owned());
                    let _ = writer.write_all(b"+OK\r\n");
                }
                "UNWATCH" => {
                    unwatch_srv.fetch_add(1, Ordering::SeqCst);
                    if in_multi {
                        let _ = writer.write_all(b"+QUEUED\r\n");
                    } else {
                        watched_keys.clear();
                        let _ = writer.write_all(b"+OK\r\n");
                    }
                }
                "MULTI" => {
                    in_multi = true;
                    let _ = writer.write_all(b"+OK\r\n");
                }
                "DISCARD" => {
                    discard_srv.fetch_add(1, Ordering::SeqCst);
                    in_multi = false;
                    watched_keys.clear();
                    pending_lset = None;
                    let _ = writer.write_all(b"+OK\r\n");
                }
                "BADCMD" => {
                    let _ = writer.write_all(b"-ERR unknown command 'BADCMD'\r\n");
                }
                "TYPE" => {
                    let _ = writer.write_all(b"+list\r\n");
                }
                "TTL" => {
                    let _ = writer.write_all(b":-1\r\n");
                }
                "LINDEX" => {
                    let _ = write!(writer, "${}\r\n{}\r\n", list_val.len(), list_val);
                }
                "LSET" if in_multi => {
                    pending_lset = Some(args.get(3).cloned().unwrap_or_default());
                    let _ = writer.write_all(b"+QUEUED\r\n");
                }
                "SET" if in_multi => {
                    let _ = writer.write_all(b"+QUEUED\r\n");
                }
                "EXEC" => {
                    if deny_exec_once {
                        deny_exec_once = false;
                        let _ = writer.write_all(
                            b"-NOPERM this user has no permissions to run the 'exec' command\r\n",
                        );
                    } else {
                        if let Some(new_val) = pending_lset.take() {
                            list_val = new_val;
                        }
                        in_multi = false;
                        watched_keys.clear();
                        let _ = writer.write_all(b"*1\r\n+OK\r\n");
                    }
                }
                "LLEN" => {
                    let _ = writer.write_all(b":1\r\n");
                }
                "LRANGE" => {
                    let _ = write!(writer, "*1\r\n${}\r\n{}\r\n", list_val.len(), list_val);
                }
                _ => {
                    let _ = writer.write_all(b"+OK\r\n");
                }
            }
            let _ = writer.flush();
        }
    });

    crate::block_on(async {
        let (mut session, _) = open(&RedisConnectInput::Params {
            host: "127.0.0.1".into(),
            port: Some(port),
            db: Some(0),
            username: None,
            password: None,
            tls: Some(false),
            tls_verify: None,
            ssl_certs: None,
            ssh_tunnel: None,
        })
        .await
        .unwrap();

        let standalone_err = session.execute("WATCH account").await.unwrap_err();
        assert_eq!(standalone_err.kind, ErrorKind::Validation);
        assert!(!standalone_err.disconnected);
        assert_eq!(watch_calls.load(Ordering::SeqCst), 0);

        let mid_err = session
            .execute("WATCH account\nBADCMD\nMULTI\nSET account 1\nEXEC")
            .await
            .unwrap_err();
        assert_eq!(mid_err.kind, ErrorKind::RedisCommand);
        assert!(!mid_err.disconnected);
        assert!(!session.is_closed());
        assert_eq!(watch_calls.load(Ordering::SeqCst), 1);
        assert_eq!(unwatch_calls.load(Ordering::SeqCst), 1);

        let updated = session
            .list_set_cas_watch("cas_list", 0, "A", "A-updated")
            .await
            .unwrap();
        assert!(updated);
        assert!(!session.is_closed());

        let exec_noperm_err = session
            .execute("WATCH noperm_exec_key\nMULTI\nSET noperm_exec_key 1\nEXEC")
            .await
            .unwrap_err();
        assert_eq!(exec_noperm_err.kind, ErrorKind::RedisCommand);
        assert!(!exec_noperm_err.disconnected);
        assert!(!session.is_closed());
        assert_eq!(discard_calls.load(Ordering::SeqCst), 1);

        let updated2 = session
            .list_set_cas_watch("cas_list", 0, "A-updated", "A-final")
            .await
            .unwrap();
        assert!(updated2);
        assert!(!session.is_closed());

        drop(session);
    });
    let _ = server.join();

    let stale = stale_watch_detected.lock().unwrap();
    assert!(stale.is_empty(), "unexpected stale WATCH state: {stale:?}");
}

#[test]
fn redis_execute_watch_unwatch_failure_and_cancellation_close_session() {
    use std::io::{BufReader, Write};
    use std::net::TcpListener;

    let listener1 = TcpListener::bind("127.0.0.1:0").unwrap();
    let port1 = listener1.local_addr().unwrap().port();
    let server1 = std::thread::spawn(move || {
        let Ok((stream, _)) = listener1.accept() else {
            return;
        };
        let mut writer = stream.try_clone().unwrap();
        let mut reader = BufReader::new(stream);

        while let Some(args) = read_mock_resp_command(&mut reader) {
            let cmd = args[0].to_ascii_uppercase();
            match cmd.as_str() {
                "INFO" => {
                    let body = "redis_version:7.4.0\r\n";
                    let _ = write!(writer, "${}\r\n{}\r\n", body.len(), body);
                }
                "CONFIG" => {
                    let _ = writer.write_all(b"*2\r\n$9\r\ndatabases\r\n$2\r\n16\r\n");
                }
                "SCAN" => {
                    let _ = writer.write_all(b"*2\r\n$1\r\n0\r\n*0\r\n");
                }
                "DBSIZE" => {
                    let _ = writer.write_all(b":0\r\n");
                }
                "WATCH" => {
                    let _ = writer.write_all(b"+OK\r\n");
                }
                "BADCMD" => {
                    let _ = writer.write_all(b"-ERR unknown command 'BADCMD'\r\n");
                }
                "UNWATCH" => {
                    let _ = writer.write_all(
                        b"-NOPERM this user has no permissions to run the 'unwatch' command\r\n",
                    );
                }
                _ => {
                    let _ = writer.write_all(b"+OK\r\n");
                }
            }
            let _ = writer.flush();
        }
    });

    crate::block_on(async {
        let (mut session, _) = open(&RedisConnectInput::Params {
            host: "127.0.0.1".into(),
            port: Some(port1),
            db: Some(0),
            username: None,
            password: None,
            tls: Some(false),
            tls_verify: None,
            ssl_certs: None,
            ssh_tunnel: None,
        })
        .await
        .unwrap();

        let err = session
            .execute("WATCH account\nBADCMD\nUNWATCH")
            .await
            .unwrap_err();
        assert!(err.disconnected);
        assert!(session.is_closed());

        let next_err = session.execute("PING").await.unwrap_err();
        assert_eq!(next_err.kind, ErrorKind::ConnectionClosed);
        assert!(next_err.disconnected);

        drop(session);
    });
    let _ = server1.join();

    let listener2 = TcpListener::bind("127.0.0.1:0").unwrap();
    let port2 = listener2.local_addr().unwrap().port();
    let (get_tx, get_rx) = tokio::sync::oneshot::channel::<()>();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();

    let server2 = std::thread::spawn(move || {
        let Ok((stream, _)) = listener2.accept() else {
            return;
        };
        let mut writer = stream.try_clone().unwrap();
        let mut reader = BufReader::new(stream);
        let mut get_tx = Some(get_tx);

        while let Some(args) = read_mock_resp_command(&mut reader) {
            let cmd = args[0].to_ascii_uppercase();
            match cmd.as_str() {
                "INFO" => {
                    let body = "redis_version:7.4.0\r\n";
                    let _ = write!(writer, "${}\r\n{}\r\n", body.len(), body);
                }
                "CONFIG" => {
                    let _ = writer.write_all(b"*2\r\n$9\r\ndatabases\r\n$2\r\n16\r\n");
                }
                "SCAN" => {
                    let _ = writer.write_all(b"*2\r\n$1\r\n0\r\n*0\r\n");
                }
                "DBSIZE" => {
                    let _ = writer.write_all(b":0\r\n");
                }
                "WATCH" => {
                    let _ = writer.write_all(b"+OK\r\n");
                }
                "GET" => {
                    if let Some(tx) = get_tx.take() {
                        let _ = tx.send(());
                    }
                    let _ = release_rx.recv_timeout(Duration::from_secs(5));
                    let _ = writer.write_all(b"$1\r\n1\r\n");
                }
                _ => {
                    let _ = writer.write_all(b"+OK\r\n");
                }
            }
            let _ = writer.flush();
        }
    });

    crate::block_on(async {
        let (session, _) = open(&RedisConnectInput::Params {
            host: "127.0.0.1".into(),
            port: Some(port2),
            db: Some(0),
            username: None,
            password: None,
            tls: Some(false),
            tls_verify: None,
            ssl_certs: None,
            ssh_tunnel: None,
        })
        .await
        .unwrap();
        let session = Arc::new(tokio::sync::Mutex::new(session));

        let task_session = Arc::clone(&session);
        let handle = tokio::spawn(async move {
            let mut guard = task_session.lock().await;
            guard.execute("WATCH account\nGET account\nUNWATCH").await
        });

        get_rx.await.unwrap();
        handle.abort();
        assert!(handle.await.unwrap_err().is_cancelled());

        let mut guard = session.lock().await;
        assert!(guard.is_closed());
        let next_err = guard.execute("PING").await.unwrap_err();
        assert_eq!(next_err.kind, ErrorKind::ConnectionClosed);
        assert!(next_err.disconnected);
        drop(guard);

        let _ = release_tx.send(());
        drop(session);
    });
    let _ = server2.join();
}

#[test]
fn redis_list_set_cas_watch_cancel_after_multi_after_lset_and_discard_failure() {
    use std::io::{BufReader, Write};
    use std::net::TcpListener;

    #[derive(Clone, Copy)]
    enum CasStageScenario {
        PauseAtLset,
        PauseAtExec,
        LsetErrorAndDiscardFail,
    }

    fn run_stage(scenario: CasStageScenario) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (stage_tx, stage_rx) = tokio::sync::oneshot::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();

        let server = std::thread::spawn(move || {
            let Ok((stream, _)) = listener.accept() else {
                return;
            };
            let mut writer = stream.try_clone().unwrap();
            let mut reader = BufReader::new(stream);
            let mut stage_tx = Some(stage_tx);

            while let Some(args) = read_mock_resp_command(&mut reader) {
                let cmd = args[0].to_ascii_uppercase();
                match cmd.as_str() {
                    "INFO" => {
                        let body = "redis_version:7.4.0\r\n";
                        let _ = write!(writer, "${}\r\n{}\r\n", body.len(), body);
                    }
                    "CONFIG" => {
                        let _ = writer.write_all(b"*2\r\n$9\r\ndatabases\r\n$2\r\n16\r\n");
                    }
                    "SCAN" => {
                        let _ = writer.write_all(b"*2\r\n$1\r\n0\r\n*0\r\n");
                    }
                    "DBSIZE" => {
                        let _ = writer.write_all(b":1\r\n");
                    }
                    "EVAL" => {
                        let _ = writer.write_all(
                            b"-NOPERM this user has no permissions to run the 'eval' command\r\n",
                        );
                    }
                    "WATCH" | "MULTI" => {
                        let _ = writer.write_all(b"+OK\r\n");
                    }
                    "TYPE" => {
                        let _ = writer.write_all(b"+list\r\n");
                    }
                    "LINDEX" => {
                        let _ = writer.write_all(b"$1\r\nA\r\n");
                    }
                    "LSET" => match scenario {
                        CasStageScenario::PauseAtLset => {
                            if let Some(tx) = stage_tx.take() {
                                let _ = tx.send(());
                            }
                            let _ = release_rx.recv_timeout(Duration::from_secs(5));
                            let _ = writer.write_all(b"+QUEUED\r\n");
                        }
                        CasStageScenario::PauseAtExec => {
                            let _ = writer.write_all(b"+QUEUED\r\n");
                        }
                        CasStageScenario::LsetErrorAndDiscardFail => {
                            let _ = writer.write_all(
                                b"-NOPERM this user has no permissions to run the 'lset' command\r\n",
                            );
                        }
                    },
                    "EXEC" => {
                        if matches!(scenario, CasStageScenario::PauseAtExec) {
                            if let Some(tx) = stage_tx.take() {
                                let _ = tx.send(());
                            }
                            let _ = release_rx.recv_timeout(Duration::from_secs(5));
                        }
                        let _ = writer.write_all(b"*1\r\n+OK\r\n");
                    }
                    "DISCARD" => {
                        let _ = writer.write_all(
                            b"-NOPERM this user has no permissions to run the 'discard' command\r\n",
                        );
                    }
                    _ => {
                        let _ = writer.write_all(b"+OK\r\n");
                    }
                }
                let _ = writer.flush();
            }
        });

        crate::block_on(async {
            let (session, _) = open(&RedisConnectInput::Params {
                host: "127.0.0.1".into(),
                port: Some(port),
                db: Some(0),
                username: None,
                password: None,
                tls: Some(false),
                tls_verify: None,
                ssl_certs: None,
                ssh_tunnel: None,
            })
            .await
            .unwrap();
            let session = Arc::new(session);

            match scenario {
                CasStageScenario::PauseAtLset | CasStageScenario::PauseAtExec => {
                    let task_session = Arc::clone(&session);
                    let handle = tokio::spawn(async move {
                        task_session
                            .list_set_cas_watch("stage_list", 0, "A", "B")
                            .await
                    });
                    stage_rx.await.unwrap();
                    handle.abort();
                    assert!(handle.await.unwrap_err().is_cancelled());
                }
                CasStageScenario::LsetErrorAndDiscardFail => {
                    let err = session
                        .list_set_cas_watch("stage_list", 0, "A", "B")
                        .await
                        .unwrap_err();
                    assert!(err.disconnected);
                }
            }

            assert!(session.is_closed());
            let get_err = session.get_key("stage_list").await.unwrap_err();
            assert_eq!(get_err.kind, ErrorKind::ConnectionClosed);
            assert!(get_err.disconnected);

            let _ = release_tx.send(());
            drop(session);
        });
        let _ = server.join();
    }

    run_stage(CasStageScenario::PauseAtLset);
    run_stage(CasStageScenario::PauseAtExec);
    run_stage(CasStageScenario::LsetErrorAndDiscardFail);
}

#[test]
fn redis_hash_rename_acl_denial_never_executes_hdel_and_select_cancel_closes_session() {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn read_resp_command(reader: &mut BufReader<std::net::TcpStream>) -> Option<Vec<String>> {
        let mut header = String::new();
        if reader.read_line(&mut header).ok()? == 0 {
            return None;
        }
        let count: usize = header.trim().strip_prefix('*')?.parse().ok()?;
        let mut args = Vec::with_capacity(count);
        for _ in 0..count {
            let mut len_line = String::new();
            reader.read_line(&mut len_line).ok()?;
            let len: usize = len_line.trim().strip_prefix('$')?.parse().ok()?;
            let mut buf = vec![0u8; len + 2];
            reader.read_exact(&mut buf).ok()?;
            args.push(String::from_utf8_lossy(&buf[..len]).into_owned());
        }
        Some(args)
    }

    // 1. R3-CR1: When EVAL and MULTI are denied by ACL, HashSet rename must NEVER send HDEL.
    let saw_hdel = Arc::new(AtomicBool::new(false));
    let saw_hdel_srv = Arc::clone(&saw_hdel);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = std::thread::spawn(move || {
        let Ok((stream, _)) = listener.accept() else {
            return;
        };
        let mut writer = stream.try_clone().unwrap();
        let mut reader = BufReader::new(stream);
        while let Some(args) = read_resp_command(&mut reader) {
            let cmd = args[0].to_ascii_uppercase();
            match cmd.as_str() {
                "INFO" => {
                    let body = "redis_version:7.4.0\r\n";
                    let _ = write!(writer, "${}\r\n{}\r\n", body.len(), body);
                }
                "CONFIG" => {
                    let _ = writer.write_all(b"*2\r\n$9\r\ndatabases\r\n$2\r\n16\r\n");
                }
                "SCAN" => {
                    let _ = writer.write_all(b"*2\r\n$1\r\n0\r\n*0\r\n");
                }
                "DBSIZE" => {
                    let _ = writer.write_all(b":1\r\n");
                }
                "EVAL" => {
                    let _ = writer.write_all(
                        b"-NOPERM User has no permissions to run the 'eval' command\r\n",
                    );
                }
                "WATCH" | "UNWATCH" => {
                    let _ = writer.write_all(b"+OK\r\n");
                }
                "TYPE" => {
                    let _ = writer.write_all(b"+hash\r\n");
                }
                "HEXISTS" => {
                    let _ = writer.write_all(b":0\r\n");
                }
                "HGET" => {
                    let _ = writer.write_all(b"$4\r\norig\r\n");
                }
                "MULTI" => {
                    let _ = writer.write_all(
                        b"-NOPERM User has no permissions to run the 'multi' command\r\n",
                    );
                }
                "HDEL" => {
                    saw_hdel_srv.store(true, Ordering::SeqCst);
                    let _ = writer.write_all(b":1\r\n");
                }
                _ => {
                    let _ = writer.write_all(b"+OK\r\n");
                }
            }
            let _ = writer.flush();
        }
    });

    crate::block_on(async {
        let (session, _) = open(&RedisConnectInput::Params {
            host: "127.0.0.1".into(),
            port: Some(port),
            db: Some(0),
            username: None,
            password: None,
            tls: Some(false),
            tls_verify: None,
            ssl_certs: None,
            ssh_tunnel: None,
        })
        .await
        .unwrap();

        let err = session
            .mutate_key(&RedisKeyMutationInput::HashSet {
                key: "h".into(),
                field: "f_new".into(),
                value: "v_new".into(),
                original_field: Some("f_old".into()),
                expected_original_value: Some("orig".into()),
            })
            .await
            .unwrap_err();
        assert_eq!(err.code.as_deref(), Some("NOPERM"));
        assert!(
            !saw_hdel.load(Ordering::SeqCst),
            "HDEL must NEVER be sent when MULTI is denied by ACL"
        );
    });
    let _ = server.join();

    // 2. R3-CR6: Cancelling future while SELECT is in flight marks session closed.
    let (select_entered_tx, select_entered_rx) = tokio::sync::oneshot::channel::<()>();
    let (select_release_tx, select_release_rx) = std::sync::mpsc::channel::<()>();
    let listener2 = TcpListener::bind("127.0.0.1:0").unwrap();
    let port2 = listener2.local_addr().unwrap().port();
    let server2 = std::thread::spawn(move || {
        let mut entered = Some(select_entered_tx);
        let Ok((stream, _)) = listener2.accept() else {
            return;
        };
        let mut writer = stream.try_clone().unwrap();
        let mut reader = BufReader::new(stream);
        while let Some(args) = read_resp_command(&mut reader) {
            let cmd = args[0].to_ascii_uppercase();
            match cmd.as_str() {
                "INFO" => {
                    let body = "redis_version:7.4.0\r\n";
                    let _ = write!(writer, "${}\r\n{}\r\n", body.len(), body);
                }
                "CONFIG" => {
                    let _ = writer.write_all(b"*2\r\n$9\r\ndatabases\r\n$2\r\n16\r\n");
                }
                "SCAN" => {
                    let _ = writer.write_all(b"*2\r\n$1\r\n0\r\n*0\r\n");
                }
                "DBSIZE" => {
                    let _ = writer.write_all(b":0\r\n");
                }
                "SELECT" => {
                    if let Some(tx) = entered.take() {
                        let _ = tx.send(());
                    }
                    let _ = select_release_rx.recv();
                    let _ = writer.write_all(b"+OK\r\n");
                }
                _ => {
                    let _ = writer.write_all(b"+OK\r\n");
                }
            }
            let _ = writer.flush();
        }
    });

    crate::block_on(async {
        let (session, _) = open(&RedisConnectInput::Params {
            host: "127.0.0.1".into(),
            port: Some(port2),
            db: Some(0),
            username: None,
            password: None,
            tls: Some(false),
            tls_verify: None,
            ssl_certs: None,
            ssh_tunnel: None,
        })
        .await
        .unwrap();
        let session = Arc::new(tokio::sync::Mutex::new(session));
        let task_sess = Arc::clone(&session);
        let handle = tokio::spawn(async move {
            let mut guard = task_sess.lock().await;
            guard.switch_database("1").await
        });
        select_entered_rx.await.unwrap();
        handle.abort();
        assert!(handle.await.unwrap_err().is_cancelled());

        let guard = session.lock().await;
        assert!(
            guard.is_closed(),
            "session must be marked closed when SELECT future is cancelled in flight"
        );
        let _ = select_release_tx.send(());
    });
    let _ = server2.join();
}

#[test]
fn redis_collection_preview_preserves_per_row_binary_flags() {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;

    fn read_resp_command(reader: &mut BufReader<std::net::TcpStream>) -> Option<Vec<String>> {
        let mut header = String::new();
        if reader.read_line(&mut header).ok()? == 0 {
            return None;
        }
        let count: usize = header.trim().strip_prefix('*')?.parse().ok()?;
        let mut args = Vec::with_capacity(count);
        for _ in 0..count {
            let mut len_line = String::new();
            reader.read_line(&mut len_line).ok()?;
            let len: usize = len_line.trim().strip_prefix('$')?.parse().ok()?;
            let mut buf = vec![0u8; len + 2];
            reader.read_exact(&mut buf).ok()?;
            args.push(String::from_utf8_lossy(&buf[..len]).into_owned());
        }
        Some(args)
    }

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = std::thread::spawn(move || {
        let Ok((stream, _)) = listener.accept() else {
            return;
        };
        let mut writer = stream.try_clone().unwrap();
        let mut reader = BufReader::new(stream);
        while let Some(args) = read_resp_command(&mut reader) {
            let cmd = args[0].to_ascii_uppercase();
            match cmd.as_str() {
                "INFO" => {
                    let body = "redis_version:7.4.0\r\n";
                    let _ = write!(writer, "${}\r\n{}\r\n", body.len(), body);
                }
                "CONFIG" => {
                    let _ = writer.write_all(b"*2\r\n$9\r\ndatabases\r\n$2\r\n16\r\n");
                }
                "SCAN" => {
                    let _ = writer.write_all(b"*2\r\n$1\r\n0\r\n*0\r\n");
                }
                "DBSIZE" => {
                    let _ = writer.write_all(b":1\r\n");
                }
                "TYPE" => {
                    let _ = writer.write_all(b"+set\r\n");
                }
                "TTL" => {
                    let _ = writer.write_all(b":-1\r\n");
                }
                "SCARD" => {
                    let _ = writer.write_all(b":2\r\n");
                }
                "SSCAN" => {
                    // Row 0: raw 0xff (binary); Row 1: literal UTF-8 "<binary 1 bytes> ff" (NOT binary!)
                    let lit = b"<binary 1 bytes> ff";
                    let _ = writer.write_all(b"*2\r\n$1\r\n0\r\n*2\r\n$1\r\n");
                    let _ = writer.write_all(&[0xff]);
                    let _ = writer.write_all(b"\r\n");
                    let _ = write!(writer, "${}\r\n", lit.len());
                    let _ = writer.write_all(lit);
                    let _ = writer.write_all(b"\r\n");
                }
                _ => {
                    let _ = writer.write_all(b"+OK\r\n");
                }
            }
            let _ = writer.flush();
        }
    });

    crate::block_on(async {
        let (session, _) = open(&RedisConnectInput::Params {
            host: "127.0.0.1".into(),
            port: Some(port),
            db: Some(0),
            username: None,
            password: None,
            tls: Some(false),
            tls_verify: None,
            ssl_certs: None,
            ssh_tunnel: None,
        })
        .await
        .unwrap();

        let preview = session.get_key("mixed_set").await.unwrap();
        assert_eq!(preview.rows.len(), 2);
        assert_eq!(preview.rows[0], vec!["<binary 1 bytes> ff"]);
        assert_eq!(preview.rows[1], vec!["<binary 1 bytes> ff"]);
        assert_eq!(
            preview.row_is_binary,
            vec![true, false],
            "row 0 (0xff) must be binary while row 1 (literal UTF-8) must remain non-binary"
        );
    });
    let _ = server.join();
}

#[test]
fn redis_parser_preserves_escaped_trailing_space_rejects_dangling_escape_and_redacts_secrets() {
    let cmds = parse_redis_commands("DEL wrong\\ ").unwrap();
    assert_eq!(cmds, vec![vec!["DEL".to_string(), "wrong ".to_string()]]);

    let err = parse_redis_commands("DEL wrong\\").unwrap_err();
    assert_eq!(err.kind, ErrorKind::Validation);

    let sanitized = sanitize_redis_script_for_history(
        "ACL SETUSER alice on >TopSecret! #abcdef1234 ~*\nCONFIG SET requirepass s3cr3t masterauth m3cr3t\nMIGRATE 127.0.0.1 6379 k 0 5000 AUTH p1\nMIGRATE 127.0.0.1 6379 k 0 5000 AUTH2 u2 p2",
    );
    assert!(!sanitized.contains("TopSecret!"));
    assert!(!sanitized.contains("abcdef1234"));
    assert!(!sanitized.contains("s3cr3t"));
    assert!(!sanitized.contains("m3cr3t"));
    assert!(!sanitized.contains("p1"));
    assert!(!sanitized.contains("p2"));
    assert!(sanitized.contains(">***"));
    assert!(sanitized.contains("#***"));
    assert!(sanitized.contains("requirepass ***"));
    assert!(sanitized.contains("masterauth ***"));
    assert!(sanitized.contains("AUTH ***"));
    assert!(sanitized.contains("AUTH2 *** ***"));
}

#[test]
fn redis_format_bulk_string_marks_truncated_when_binary_exceeds_4096_bytes() {
    let mut bin = vec![0xffu8; 5000];
    bin[0] = 0xfe;
    let res = format_redis_value(Value::BulkString(bin), 1, 0).unwrap();
    assert!(res.truncated, "5000-byte binary bulk string must report truncated=true");
    assert_eq!(res.truncation_reason, Some(TruncationReason::Bytes));
    assert!(res.formatted.contains("<binary 5000 bytes>"));
}

#[test]
fn redis_open_with_username_without_password_sends_explicit_auth_and_handles_binary_scan_and_set_ttl() {
    use std::io::{BufReader, Write};
    use std::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let saw_auth = Arc::new(AtomicBool::new(false));
    let saw_auth_srv = Arc::clone(&saw_auth);

    let server = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut writer = stream;
        let mut persist_calls = 0usize;
        while let Some(args) = read_mock_resp_command(&mut reader) {
            let cmd = args[0].to_ascii_uppercase();
            match cmd.as_str() {
                "AUTH" => {
                    if args.len() == 3 && args[1] == "reader" && args[2].is_empty() {
                        saw_auth_srv.store(true, Ordering::SeqCst);
                        let _ = writer.write_all(b"+OK\r\n");
                    } else {
                        let _ = writer.write_all(b"-WRONGPASS bad auth\r\n");
                    }
                }
                "INFO" => {
                    let body = "redis_version:7.4.12\r\n";
                    let _ = write!(writer, "${}\r\n{body}\r\n", body.len());
                }
                "CONFIG" => {
                    let _ = writer.write_all(b"*2\r\n$9\r\ndatabases\r\n$2\r\n16\r\n");
                }
                "SCAN" => {
                    let _ = writer.write_all(b"*2\r\n$1\r\n0\r\n*2\r\n$2\r\n\xff\xfe\r\n$2\r\nok\r\n");
                }
                "TYPE" => {
                    let _ = writer.write_all(b"+string\r\n");
                }
                "TTL" => {
                    let _ = writer.write_all(b":-1\r\n");
                }
                "STRLEN" => {
                    let _ = writer.write_all(b":2\r\n");
                }
                "GETRANGE" => {
                    let _ = writer.write_all(b"$2\r\nok\r\n");
                }
                "DBSIZE" => {
                    let _ = writer.write_all(b":2\r\n");
                }
                "EXPIRE" => {
                    // Simulate missing/expired key
                    let _ = writer.write_all(b":0\r\n");
                }
                "PERSIST" => {
                    persist_calls += 1;
                    let _ = writer.write_all(b":0\r\n");
                }
                "EXISTS" => {
                    // First PERSIST checks a missing key (0), second checks an existing persistent key (1)
                    if persist_calls == 1 {
                        let _ = writer.write_all(b":0\r\n");
                    } else {
                        let _ = writer.write_all(b":1\r\n");
                    }
                }
                _ => {
                    let _ = writer.write_all(b"+OK\r\n");
                }
            }
            let _ = writer.flush();
        }
    });

    crate::block_on(async {
        let (session, scan) = open(&RedisConnectInput::Params {
            host: "127.0.0.1".into(),
            port: Some(port),
            db: Some(0),
            username: Some("reader".into()),
            password: None,
            tls: Some(false),
            tls_verify: None,
            ssl_certs: None,
            ssh_tunnel: None,
        })
        .await
        .unwrap();

        assert!(saw_auth.load(Ordering::SeqCst), "username without password must send explicit AUTH");
        assert_eq!(scan.keys.len(), 2);
        let bin_entry = scan.keys.iter().find(|k| k.is_binary).expect("binary key must be preserved");
        assert_eq!(bin_entry.key, "<binary 2 bytes> ff fe");
        let utf8_entry = scan.keys.iter().find(|k| !k.is_binary).expect("utf8 key must be preserved");
        assert_eq!(utf8_entry.key, "ok");

        // EXPIRE returning 0 must fail validation
        let expire_err = session
            .mutate_key(&RedisKeyMutationInput::SetTtl {
                key: "gone".into(),
                ttl_seconds: 60,
            })
            .await
            .unwrap_err();
        assert_eq!(expire_err.kind, ErrorKind::Validation);

        // PERSIST returning 0 + EXISTS 0 must fail validation
        let persist_missing_err = session
            .mutate_key(&RedisKeyMutationInput::SetTtl {
                key: "gone".into(),
                ttl_seconds: -1,
            })
            .await
            .unwrap_err();
        assert_eq!(persist_missing_err.kind, ErrorKind::Validation);

        // PERSIST returning 0 + EXISTS 1 (already persistent) must succeed
        let persist_ok = session
            .mutate_key_with_outcome(&RedisKeyMutationInput::SetTtl {
                key: "ok".into(),
                ttl_seconds: -1,
            })
            .await
            .unwrap();
        assert!(persist_ok.reload_error.is_none());
    });
    let _ = server.join();
}
