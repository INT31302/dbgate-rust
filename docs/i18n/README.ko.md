<p align="center">
  <img src="../../assets/logo.png" alt="DbGate.rs 로고" width="76" />
</p>

<h1 align="center">DbGate.rs</h1>

<p align="center">
  <strong>한국어</strong> · <a href="../../README.md" lang="en">English</a>
</p>

<p align="center">
  macOS용 경량 네이티브 <strong>PostgreSQL &amp; Redis</strong> 데스크톱 클라이언트<br />
  <sub>Electron이나 Node.js 백엔드 없이 Rust + Tauri 2 단일 네이티브 바이너리로 동작합니다.</sub>
</p>

<p align="center">
  <a href="https://github.com/INT31302/dbgate-rust/releases/latest"><strong>최신 버전 다운로드 (macOS DMG)</strong></a>
</p>

![DbGate.rs PostgreSQL 데이터 뷰어 및 통합 탐색기](../../assets/screenshot-postgres-data.png)

---

## 다운로드 및 설치 (macOS)

1. [GitHub Releases](https://github.com/INT31302/dbgate-rust/releases/latest)에서 최신 설치 파일(`.dmg`)을 내려받습니다.
   - Apple Silicon Mac (M1 / M2 / M3 / M4): `Dbgate-rs_<버전>_aarch64.dmg`
2. `.dmg` 파일을 열고 **Dbgate-rs** 앱을 **응용 프로그램(Applications)** 폴더로 드래그해 설치합니다.
3. 앱을 실행합니다.

### 처음 실행 시 macOS 보안 경고가 표시되는 경우

현재 배포 패키지는 Apple 공증(Notarization) 없이 임시 서명되어 있어, 브라우저로 내려받은 직후 실행하면 **"손상되었기 때문에 열 수 없습니다"** 또는 **"확인되지 않은 개발자"** 경고가 표시될 수 있습니다.

터미널에서 아래 명령어를 한 번 실행해 다운로드 격리 속성(`com.apple.quarantine`)을 해제한 뒤 실행해 주세요.

```bash
xattr -cr /Applications/Dbgate-rs.app
```

> 자동 업데이트(OTA)가 정상적으로 동작하려면 DMG 내부에서 바로 실행하지 말고 반드시 `/Applications` 폴더로 복사한 뒤 실행해 주세요.

---

## 자동 업데이트 (OTA)

DbGate.rs는 **GitHub Releases 기반 자동 업데이트(OTA)** 를 지원합니다.

- **자동 확인**: 앱 실행 시 백그라운드에서 새 버전을 자동으로 확인하며, 업데이트가 있으면 상단 바에 `↑ 업데이트 vX.Y.Z` 배지가 표시됩니다.
- **수동 확인**: 상단 바의 버전 배지(`v0.1.0`)를 클릭하거나 macOS 메뉴 막대에서 **Dbgate-rs → Check for Updates…** 를 선택해 언제든 확인할 수 있습니다.
- **안전한 설치**: 모든 업데이트 패키지는 다운로드 후 **Ed25519 전자 서명**을 검증한 뒤 적용되며, 저장하지 않은 테이블/키 편집 내용이 있으면 재시작 전에 저장 여부를 먼저 확인합니다.

---

## 화면 미리보기

### SQL 편집기 & 쿼리 결과
구문 강조 SQL 편집기, 선택 영역 실행(`⌘ Enter`), 결과 복사/내보내기 및 운영 환경 경고 배지를 한 화면에서 제공합니다.

![DbGate.rs PostgreSQL SQL 편집기 및 쿼리 결과](../../assets/screenshot-postgres-sql.png)

### Redis 키 탐색 & 인라인 편집
PostgreSQL과 Redis 연결을 같은 탐색기 트리에서 동시에 관리하며, 5종 자료구조(`string`, `hash`, `list`, `set`, `zset`) 값과 TTL을 바로 편집할 수 있습니다.

![DbGate.rs Redis 키 탐색 및 Hash 인라인 편집기](../../assets/screenshot-redis.png)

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
| `⌘ Enter` | SQL 쿼리 또는 Redis 명령 실행 (선택 영역 우선) |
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

## 소스에서 직접 빌드하기 (개발자용)

<details>
<summary>개발 환경 요구 사항 및 빌드 명령어 펼치기</summary>

### 요구 사항

- **OS**: macOS (Apple Silicon / Intel)
- **Node.js**: `>= 24` (`npm` 포함)
- **Rust / Cargo**: 최신 안정판 (`rustc`, `cargo`) 및 Xcode Command Line Tools
- **OpenSSL** (DMG / 릴리스 빌드 시 정적 링크용): `brew install openssl`

### 실행 및 빌드

```bash
git clone https://github.com/INT31302/dbgate-rust.git
cd dbgate-rust
npm install
```

| 명령어 | 설명 |
| --- | --- |
| `npm run start` | 프런트엔드(`dist/`) 빌드 후 Tauri 데스크톱 앱 실행 |
| `npm run build:web` | `rolldown` + Svelte 4로 프런트엔드 번들(`dist/`) 빌드 |
| `npm run build` | 프런트엔드 + Rust 릴리스 바이너리 빌드 (`--release`) |
| `npm run build:dmg` | 로컬 테스트용 미서명(OTA 제외) macOS DMG 생성 |
| `npm run build:release` | OTA 서명된 `.dmg`, `.app.tar.gz`, `.sig`, `latest.json` 릴리스 패키지 생성 |
| `npm run test:rust` | Rust 단위 테스트 실행 |

### OTA 릴리스 패키지 빌드

OTA 업데이트 패키지를 서명하려면 `TAURI_SIGNING_PRIVATE_KEY` 환경 변수(또는 `~/.tauri/dbgate-rs.key`)가 필요합니다.

```bash
TAURI_SIGNING_PRIVATE_KEY=~/.tauri/dbgate-rs.key npm run build:release -- --notes "릴리스 변경 사항"
```

생성된 파일은 `src-tauri/target/release/bundle/release-assets/`에 모이며, 이를 GitHub Release에 업로드하면 기존 사용자 앱에서 OTA 업데이트가 감지됩니다.

### GitHub Actions

`main`을 대상으로 PR을 열거나 커밋을 추가하면 Linux(`ubuntu-latest`)에서 버전 검사, 웹 빌드, 핵심 Rust 테스트를 빠르게 실행합니다. 버전 태그(`v*.*.*`) 푸시나 수동 실행(`workflow_dispatch`) 시에는 `macos-15`에서 전체 macOS 테스트까지 함께 검증합니다. Apple Silicon용 릴리스를 준비하려면 기존 업데이트 서명 키 파일의 내용을 Actions 시크릿 `TAURI_SIGNING_PRIVATE_KEY`에 등록합니다. 키가 암호화되어 있으면 `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`도 등록합니다.

두 패키지의 버전과 일치하는 태그(예: `v0.1.1`)를 푸시하면 테스트를 통과한 뒤 GitHub Release 초안에 DMG, 업데이트 압축 파일, 서명, `latest.json`을 첨부합니다. 파일을 확인하고 초안을 공개하면 기존 사용자가 업데이트를 받을 수 있습니다.

</details>

---

## 라이선스 (License)

이 프로젝트는 업스트림 [DbGate](https://github.com/dbgate/dbgate)의 [GNU General Public License v3.0](../../LICENSE)을 따릅니다.
