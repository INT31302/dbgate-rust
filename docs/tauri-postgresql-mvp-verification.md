# PostgreSQL과 Redis 검증 안내

## 기본 테스트

저장소 루트에서 다음 명령을 실행합니다. 프런트엔드 빌드 결과는 Rust 앱에 포함됩니다.

```sh
npm ci
npm run test:web
npm run build:web
npm run test:rust
```

`npm run test:rust`는 `cargo test --workspace`를 실행해 `dbgate-core`, `dbgate-gpui`, `dbgate-tauri` 워크스페이스 전체의 단위 테스트를 검증합니다.

기본 테스트는 외부 서비스가 필요한 항목을 건너뜁니다. 어떤 통합 테스트가 포함되는지는 현재 소스에서 확인합니다.

```sh
cargo test -p dbgate-core -- --ignored --list
```

## 통합 테스트

Docker가 설치된 환경에서는 다음 명령으로 일회용 PostgreSQL 16과 Redis 7(TLS·상호 TLS 포함)을 띄우고 단위 테스트, 프런트엔드 빌드, 워크스페이스의 `#[ignore]` 통합 테스트를 한 번에 실행한 뒤 컨테이너와 임시 인증서를 자동 정리할 수 있습니다.

```sh
npm run test:live
```

직접 서버를 준비해 실행할 때는 **반드시 폐기할 수 있는 전용 서버를 사용하세요.** 테스트는 PostgreSQL 스키마를 삭제하거나 다시 만들고 Redis 키를 변경합니다. 일부 테스트는 macOS 키체인에도 임시 항목을 만듭니다.

연결 정보와 암호는 테스트 프로세스의 환경 변수로 전달합니다. 비밀번호, 개인 키, 실제 접속 주소를 저장소나 공개 로그에 기록하지 마세요.

| 대상 | 필요한 환경 변수 |
| --- | --- |
| PostgreSQL | `DBGATE_TEST_URL` |
| Redis | `DBGATE_REDIS_TEST_URL` (DB 0, 1 사용), TLS 검사 시 `DBGATE_REDIS_TLS_TEST_URL` |
| 인증서 검증 | `DBGATE_TEST_CA_CERT`, 상호 TLS 검사 시 `DBGATE_TEST_CLIENT_CERT`, `DBGATE_TEST_CLIENT_KEY`, 필요하면 `DBGATE_TEST_CLIENT_KEY_PASS`와 `DBGATE_TEST_MTLS_USER` |
| PostgreSQL의 SSH 터널 | `DBGATE_SSH_TEST_PORT`, `DBGATE_SSH_TEST_USER`, 비밀번호 인증 시 `DBGATE_SSH_TEST_PASS` |
| 암호화된 SSH 키 | `DBGATE_SSH_TEST_ENC_KEY`, `DBGATE_SSH_TEST_KEY_PASS` |

실행할 테스트의 계정 권한, 대상 데이터베이스, TLS 인증서의 호스트 이름을 먼저 확인합니다. 목록에서 준비한 테스트 하나를 선택해 다음과 같이 실행합니다.

```sh
cargo test -p dbgate-core redis_db::tests::live_redis_key_mutations -- --ignored --exact --test-threads=1
```

테스트 후에는 생성된 데이터와 키체인 항목을 확인하고 테스트 서버와 임시 인증서를 정리합니다.

## 이전 검증 기록

2026년 12월 21일 macOS에서 진행한 초기 검증에서는 Rust 기본 테스트 49개와 통합 테스트 6개가 통과했습니다. 당시 검증한 항목은 다음과 같습니다.

- PostgreSQL 및 Redis의 TLS·상호 TLS 연결, SSH 터널, 인증 실패 처리
- 연결 정보 저장 및 재시작 후 복구, 키체인 연동, 삭제 취소와 확정
- 테이블과 DDL 조회, 데이터 편집, 외래 키 탐색, 키보드 단축키
- 폴더 정렬과 검색, 한국어 및 영어 전환

이 결과는 초기 빌드에 한정됩니다. 변경 후에는 [앱 검증 시나리오](tauri-postgresql-mvp-plan.md)도 다시 확인합니다.
