# DbGate.rs (PostgreSQL & Redis)

DbGate.rs는 [DbGate](https://github.com/dbgate/dbgate)를 Rust, Tauri 2, Svelte 4로 포팅한 비공식 macOS 클라이언트입니다. PostgreSQL과 Redis를 하나의 앱에서 관리할 수 있습니다.

> DbGate.rs is an unofficial, independent Rust and Tauri port of DbGate. It is not affiliated with or endorsed by the original DbGate project.

## 주요 기능 (Features)

- **PostgreSQL & Redis 멀티 연결 워크벤치**
  - PostgreSQL(`tokio-postgres`, OpenSSL TLS/mTLS) 및 Redis(`redis-rs`, `rustls`) 다중 동시 세션 관리
  - 내장 **SSH 터널**(`russh`, 비밀번호 및 평문/암호화 개인 키 인증, `known_hosts` 검증) 지원
  - **TLS / mTLS 커스텀 인증서**: 커스텀 CA 인증서, 클라이언트 인증서·암호화 개인 키 선택(`NSOpenPanel`), `verify-full` / `verify-ca` / `require` / `prefer` / `disable` 모드 지원 및 연결 테스트
- **저장된 연결 & macOS Keychain**
  - 연결 프로필을 `connections.json`(`0600`, 디스크 무비밀)으로 저장하고, 비밀번호·인증서 암호·SSH 암호는 **macOS Keychain**에 안전하게 보관
  - 폴더 생성/이름 변경/접기/안전 삭제, 커스텀 정렬 순서, 운영(`⚠ 운영`) 배지 및 연결 색상 태그, 삭제 확인 모달
- **DDL 뷰어 & 인라인 데이터 편집기**
  - PostgreSQL 테이블 **DDL 뷰어**(Ace 구문 강조) 및 **인라인 데이터 편집기**(트랜잭션 원자적 `INSERT`/`UPDATE`/`DELETE`, PK/FK 메타데이터, PK 없는 테이블 `ctid` 가드, JSON/타입별 편집기)
  - Redis 5종 자료구조(`string`, `hash`, `list`, `set`, `zset`) 조회·편집, TTL 설정/`PERSIST`, 콘솔 명령 실행
- **결과 내보내기·복사 & 다중 정렬**
  - CSV, TSV, JSON, SQL `INSERT`, Markdown 형식 클립보드 복사 및 파일 내보내기, 선택 셀/행 복사
  - 테이블 데이터 **다중 열 정렬(Multi-Sort)**, 필터, 조회 행 수 제한(`limit`) 제어
- **글꼴 크기 제어 & 키보드 단축키**
  - 데이터 뷰어·SQL 편집기 글꼴 크기 확대/축소/초기화 제어, 한국어 / English 전환
  - 주요 단축키: `⌘/Ctrl+Enter`(SQL/Redis 실행), `⌘P`(빠른 객체 찾기), `⌘↓`(PK/FK 관련 테이블 탐색·팝오버), `Ctrl+Tab`(MRU 탭 전환), `⌘⌫`(행 삭제), `⌘Q` 두 번/길게 눌러 안전 종료

## 요구 사항 (Prerequisites)

- **OS**: macOS (Apple Silicon / Intel)
- **Node.js**: `>= 24` (`npm` 포함)
- **Rust / Cargo**: 최신 안정판 (`rustc`, `cargo`) 및 Xcode Command Line Tools

## 빠른 시작 (Quick Start)

```bash
git clone https://github.com/INT31302/dbgate-rust.git
cd dbgate-rust
npm ci
```

### 명령어 (Commands)

| 명령어 | 설명 |
| --- | --- |
| `npm run start` | 프런트엔드(`dist/`) 빌드 후 Tauri 앱 실행 (`npm run start:tauri` 동일) |
| `npm run build:web` | `rolldown` + Svelte 4로 프런트엔드 번들(`dist/`)만 빌드 |
| `npm run build` | 프런트엔드 빌드 + Rust 릴리스 바이너리 빌드 (`--release`) |
| `npm run build:dmg` | 현재 Mac의 아키텍처에 맞는 DMG 설치 이미지 생성 |
| `npm run test:rust` | Rust 단위 테스트 실행 (`cargo test --manifest-path src-tauri/Cargo.toml`) |

### macOS 설치 이미지 만들기

DMG를 빌드할 때는 OpenSSL을 앱에 정적으로 링크합니다. 빌드할 Mac에 OpenSSL이 없다면 `brew install openssl`로 설치합니다.

`npm run build:dmg`를 실행하면 `src-tauri/target/release/bundle/dmg/`에 DMG 파일이 생성됩니다. 이 명령은 로컬 테스트용으로 앱에 임시 서명하며 Apple 공증은 진행하지 않습니다.

## 테스트

[테스트 안내](docs/tauri-postgresql-mvp-verification.md)에서 기본 테스트와 선택적 통합 테스트의 실행 방법을 확인할 수 있습니다. 통합 테스트는 데이터를 변경하므로 폐기할 수 있는 전용 서버에서만 실행하세요.

## 프로젝트 구조 (Project Layout)

```text
dbgate-rust/
├── assets/          # 앱 로고 및 PostgreSQL / Redis SVG 아이콘
├── docs/            # 앱 검증 시나리오 및 통합 테스트 안내
├── src/             # Svelte 4 프런트엔드 소스 (Ace Editor 지연 로딩 포함)
├── src-tauri/       # Rust + Tauri 2 백엔드 (PG, Redis, SSH, TLS/mTLS, Keychain)
├── build-web.mjs    # rolldown 기반 프런트엔드 번들러 스크립트
└── package.json     # 최소 프런트엔드 의존성 및 실행 스크립트
```

## 원작과 라이선스

원작은 Jan Prochazka와 기여자들이 개발한 [DbGate](https://github.com/dbgate/dbgate)입니다. 이 포트는 원작과 동일한 [GNU General Public License v3.0](LICENSE)으로 배포합니다. 원작의 초기 코드에 적용되는 저작권 및 MIT 라이선스 고지는 [LICENSE-OLD](LICENSE-OLD)에 보존했습니다.

**변경 고지 (2026년 12월 22일)**

원작에서 PostgreSQL 및 Redis 기능을 중심으로 독립형 macOS 앱을 구성했습니다. Rust 백엔드와 Tauri 명령을 사용하도록 연결 관리, SQL 실행 및 Svelte 화면을 변경했습니다.

데이터베이스 아이콘은 원작의 [PostgreSQL 드라이버](https://github.com/dbgate/dbgate/blob/8e140d9d2e0a70fa65520365b17cd0957f96d618/plugins/dbgate-plugin-postgres/src/frontend/drivers.js)와 [Redis 드라이버](https://github.com/dbgate/dbgate/blob/8e140d9d2e0a70fa65520365b17cd0957f96d618/plugins/dbgate-plugin-redis/src/frontend/driver.js)에 포함된 SVG를 사용합니다.
