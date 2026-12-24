<p align="center">
  <img src="../../assets/logo.png" alt="DbGate.rs 로고" width="76" />
</p>

<h1 align="center">DbGate.rs</h1>

<p align="center">
  <strong>한국어</strong> · <a href="../../README.md" lang="en">English</a>
</p>

<p align="center">
  macOS용 경량 네이티브 <strong>PostgreSQL &amp; Redis</strong> 데스크톱 클라이언트<br />
  <sub>Rust와 GPUI로 구현한 데스크톱 앱으로, macOS에서 단일 프로세스로 실행됩니다.</sub>
</p>

<p align="center">
  <a href="https://github.com/INT31302/dbgate-rust/releases"><strong>macOS 릴리스 보기</strong></a>
</p>

![DbGate.rs PostgreSQL 데이터 뷰어 및 통합 탐색기](../screenshots/ko/screenshot-postgres-data.png)

---

## macOS 설치 및 업데이트

1. [GitHub Releases](https://github.com/INT31302/dbgate-rust/releases)에서 GPUI 설치 파일을 선택하거나 아래 빌드 명령으로 직접 만듭니다. Apple Silicon용 파일명은 `Dbgate-rs_GPUI_<버전>_aarch64.dmg`입니다.
2. 디스크 이미지를 열고 **Dbgate-rs**를 **응용 프로그램** 폴더에 복사합니다.
3. 응용 프로그램 폴더에서 앱을 엽니다. 상단 버전 표시를 클릭하면 릴리스 목록이 열립니다. 업데이트할 때는 작업을 저장하고 앱을 종료한 다음 새 버전을 설치합니다.

로컬 빌드는 임시 서명을 사용하며 Apple 공증을 받지 않습니다. 앱을 교체한 뒤 macOS에서 키체인 접근 권한을 다시 요청할 수 있습니다.

## 화면 미리보기

### PostgreSQL JSON 편집

JSON 셀을 더블클릭하면 값을 검증하고 정렬하거나 압축할 수 있습니다.

![GPUI JSON 편집기](../screenshots/ko/screenshot-json.png)

### Redis 키 탐색 & 인라인 편집
PostgreSQL과 Redis 연결을 같은 탐색기 트리에서 동시에 관리하며, 5종 자료구조(`string`, `hash`, `list`, `set`, `zset`) 값과 TTL을 바로 편집할 수 있습니다.

![DbGate.rs Redis 키 탐색 및 Hash 인라인 편집기](../screenshots/ko/screenshot-redis.png)

---

## 주요 기능

- **PostgreSQL & Redis 멀티 연결 워크벤치**
  - 여러 PostgreSQL·Redis 서버에 동시에 연결하고 하나의 통합 탐색기 트리에서 관리
  - 내장 **SSH 터널**(비밀번호, 평문/암호화 개인 키, `known_hosts` 검증) 지원
  - **TLS / mTLS 커스텀 인증서**: 커스텀 CA 인증서, 클라이언트 인증서·암호화 개인 키 지정 및 `verify-full` / `verify-ca` / `require` / `prefer` / `disable` 모드, 연결 테스트 제공
- **안전한 연결 프로필 & 작업 공간 관리**
  - 연결 폴더 생성·이름 변경·접기·드래그/순서 정렬, 운영 환경(`⚠ 운영`) 경고 배지 및 연결별 색상 태그
  - 연결 정보는 로컬 설정 파일에 비밀번호 없이 저장되며, 비밀번호·SSH 암호·인증서 키 암호는 **macOS Keychain**에 안전하게 보관
- **데이터 탐색·인라인 편집 & DDL 뷰어**
  - PostgreSQL 테이블 **DDL 뷰어**(구문 강조) 및 **인라인 데이터 편집기**(트랜잭션 원자적 `INSERT`/`UPDATE`/`DELETE`, PK/FK 관계 탐색, PK 없는 테이블 `ctid` 안전 가드, JSON/날짜/텍스트 전용 편집기)
  - 단일 읽기 쿼리 대용량 결과 조기 중단 보호(500행 / 약 4 MiB 표시 제한), 다중 열 정렬(Multi-Sort), 필터, 행 수 제한 제어
  - Redis 5종 자료구조(`string`, `hash`, `list`, `set`, `zset`) 조회·편집, TTL 설정/`PERSIST`, 콘솔 명령 실행
- **결과 복사·내보내기 & 편의 기능**
  - CSV, TSV, JSON, SQL `INSERT`, Markdown 형식으로 클립보드 복사 및 파일 저장, 선택 셀/행 복사
  - 데이터 뷰어·SQL 편집기 글꼴 크기 조절 및 한국어 / English 실시간 언어 전환

---

## 키보드 단축키

| 단축키 | 동작 |
| --- | --- |
| `⌘ Enter` | 표에서 변경 사항 저장, 편집기에서 SQL 또는 Redis 명령 실행 |
| `⌘ P` | 테이블·뷰·Redis 키 빠른 찾기 |
| `⌘ ↓` | 선택한 PK/FK 셀의 관련 테이블로 이동 |
| `Ctrl + Tab` | 최근 사용한 작업 탭 전환 (MRU) |
| `⌘ W` | 현재 작업 탭 닫기 |
| `⌘ R` | 현재 테이블 데이터 / DDL / Redis 키 새로고침 |
| `⌘ +` / `⌘ -` / `⌘ 0` | 글꼴 크기 크게 / 작게 / 기본값 복원 |
| `⌘ ⌫` | 테이블 데이터 뷰어에서 선택 행 삭제 표시 |
| `⌘ Q` | 두 번 누르거나 1초간 길게 눌러 안전 종료 |

---

## 데이터 저장 위치 및 보안

- **연결 프로필**: `~/Library/Application Support/org.dbgate.postgres/connections.json` (`0600` 권한, 비밀번호 미저장)
- **자격 증명(비밀번호·SSH 암호·인증서 키 암호)**: **macOS Keychain**(`org.dbgate.tauri.vault`)에 보관된 단일 256비트 마스터 키로 보호되는 로컬 AES-256-GCM 암호화 볼트(`secrets.enc`, `0600` 권한)에 저장됩니다. 기존 버전의 프로필별 키체인 항목(`org.dbgate.tauri`)은 최초 사용 시 자동으로 안전하게 이관됩니다.
- 앱 내 연결 삭제 시 암호화 볼트에 저장된 관련 자격 증명도 함께 제거됩니다.

---

## 소스에서 빌드하기

macOS에 Xcode와 Rust 도구 모음(`rust-toolchain.toml`), OpenSSL 3를 설치합니다. 빌드 및 테스트 스크립트는 Node.js 24 이상과 npm을 사용하며 별도 npm 패키지는 필요하지 않습니다.

| 명령어 | 동작 |
| --- | --- |
| `cargo run --locked` 또는 `npm start` | GPUI 앱 실행 |
| `npm start -- --mock` | 모의 데이터로 실행 |
| `npm run build` | `target/release/bundle/gpui/Dbgate-rs.app` 생성 |
| `npm run build:dmg` 또는 `npm run build:release` | 같은 폴더에 설치용 DMG 생성 및 검증 |
| `npm test` | 도구 테스트와 코어 및 GPUI 테스트 실행 |
| `npm run test:live` | Docker에서 임시 PostgreSQL 및 Redis를 사용해 통합 테스트까지 실행 |
| `npm run release:macos -- --dry-run` | Apple Silicon에서 태그 생성이나 업로드 없이 릴리스 검증 |

CI는 macOS에서 버전을 확인하고 테스트와 DMG 빌드를 실행합니다. `npm run release:macos`는 버전 태그를 푸시하고 DMG가 첨부된 GitHub 릴리스 초안을 만듭니다. 실제 배포 전 버전을 올리고 변경 사항을 커밋합니다.

---

## 라이선스 (License)

이 프로젝트는 업스트림 [DbGate](https://github.com/dbgate/dbgate)의 [GNU General Public License v3.0](../../LICENSE)을 따릅니다.
