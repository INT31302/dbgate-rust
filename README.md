<p align="center">
  <img src="assets/logo.png" alt="DbGate.rs logo" width="76" />
</p>

<h1 align="center">DbGate.rs</h1>

<p align="center">
  <a href="docs/i18n/README.ko.md" lang="ko">한국어</a> · <strong>English</strong>
</p>

<p align="center">
  A lightweight native <strong>PostgreSQL &amp; Redis</strong> desktop client for macOS<br />
  <sub>Built with Rust and Tauri 2, DbGate.rs runs as a single native binary without Electron or a Node.js backend.</sub>
</p>

<p align="center">
  <a href="https://github.com/INT31302/dbgate-rust/releases/latest"><strong>Download the latest release (macOS DMG)</strong></a>
</p>

![DbGate.rs PostgreSQL data viewer and unified explorer](assets/en/screenshot-postgres-data.png)

---

## Download and install on macOS

1. Download the latest disk image (`.dmg`) from [GitHub Releases](https://github.com/INT31302/dbgate-rust/releases/latest).
   - For Apple Silicon Macs (M1, M2, M3, M4), choose `Dbgate-rs_<version>_aarch64.dmg`.
2. Open the disk image and drag **Dbgate-rs** into **Applications**.
3. Launch the app.

### If macOS displays a security warning on first launch

The current release uses an ad hoc signature and has not been notarized by Apple. After a browser download, macOS may report that the app **is damaged and can’t be opened** or that the **developer cannot be verified**.

Only if you trust the download, run the following command once in Terminal to clear the app’s extended attributes, including `com.apple.quarantine`, then open the app again.

```bash
xattr -cr /Applications/Dbgate-rs.app
```

> Automatic updates require the app to run from `/Applications`. Copy it there and open it from that folder. Do not launch it directly from the mounted disk image.

---

## Automatic updates (OTA)

DbGate.rs delivers over-the-air (OTA) updates through **GitHub Releases**.

- **Automatic checks** run in the background at launch. When a new version is available, the top bar shows an `↑ Update vX.Y.Z` badge.
- **Manual checks** are available by clicking the version badge (e.g. `v0.1.0`) in the top bar or choosing **Dbgate-rs → Check for Updates…** in the macOS menu bar.
- **Installation** starts after the app verifies the downloaded package’s **Ed25519 signature**. If you have unsaved table or key edits, the app asks whether to save them before restarting.

---

## Screenshots

### SQL editor and query results

Write SQL with syntax highlighting, run a selection with `⌘ Enter`, and copy or export results. A warning badge identifies production connections.

![DbGate.rs PostgreSQL SQL editor and query results](assets/en/screenshot-postgres-sql.png)

### Redis key browser and inline editing

Manage PostgreSQL and Redis connections in one explorer tree. Edit values for five Redis data types (`string`, `hash`, `list`, `set`, `zset`) and adjust their time to live (TTL) inline.

![DbGate.rs Redis key browser and inline hash editor](assets/en/screenshot-redis.png)

---

## Key features

- **PostgreSQL and Redis connections**
  - Connect to multiple servers at once and manage them in a single explorer tree.
  - Use built-in **SSH tunnels** with password authentication, encrypted or unencrypted private keys, and `known_hosts` verification.
  - Configure **TLS or mTLS** with custom CA certificates, client certificates, and encrypted private keys. Choose `verify-full`, `verify-ca`, `require`, `prefer`, or `disable` and test the connection.
- **Connection profiles and workspace**
  - Create, rename, collapse, and drag folders to reorder them. Assign colors to connections and mark production environments with a warning badge.
  - Store profiles locally without passwords. **macOS Keychain** holds database passwords, SSH credentials, and certificate key passphrases.
- **Data browsing, inline editing, and DDL**
  - View PostgreSQL DDL with syntax highlighting. Apply `INSERT`, `UPDATE`, and `DELETE` operations atomically in a transaction, follow primary and foreign key relationships, and edit JSON, dates, and text in dedicated editors. Tables without primary keys use `ctid` safeguards.
  - Limit large results from a single read query to 500 rows or about 4 MiB by stopping early. Sort by multiple columns, apply filters, and adjust row limits.
  - Browse and edit Redis strings, hashes, lists, sets, and sorted sets. Set a TTL, remove expiration with `PERSIST`, or run commands in the console.
- **Export and display options**
  - Copy selected cells or rows. Copy results to the clipboard or save them as CSV, TSV, JSON, SQL `INSERT` statements, or Markdown.
  - Adjust font sizes in the data viewer and SQL editor. Switch between Korean and English without restarting.

---

## Keyboard shortcuts

| Shortcut | Action |
| --- | --- |
| `⌘ Enter` | Run the selected text, or the SQL query or Redis command if nothing is selected |
| `⌘ P` | Find a table, view, or Redis key |
| `⌘ ↓` | Jump to the related table from a selected primary or foreign key cell |
| `Ctrl + Tab` | Switch tabs in most recently used order |
| `⌘ W` | Close the current work tab |
| `⌘ R` | Refresh the current table data, DDL, or Redis key |
| `⌘ +` / `⌘ -` / `⌘ 0` | Increase, decrease, or reset the font size |
| `⌘ ⌫` | Mark selected rows for deletion in the table viewer |
| `⌘ Q` | Press twice or hold for one second to quit safely |

---

## Data storage and security

- **Connection profiles** are stored in `~/Library/Application Support/org.dbgate.postgres/connections.json` with permissions set to `0600`. The file contains no passwords.
- **Credentials** including passwords, SSH secrets, and certificate key passphrases are stored in an AES-256-GCM encrypted vault (`secrets.enc`, `0600`) protected by a single 256-bit master key in **macOS Keychain** (`org.dbgate.tauri.vault`). Existing per-profile Keychain entries under `org.dbgate.tauri` are migrated automatically on first use.

When deleting a connection in the app, its encrypted credentials are removed from the vault as well.

---

## Build from source

<details>
<summary>Show prerequisites and build commands</summary>

### Prerequisites

- macOS on Apple Silicon or Intel
- Node.js `>= 24` with `npm`
- Latest stable Rust toolchain (`rustc`, `cargo`) and Xcode Command Line Tools
- OpenSSL for static linking in DMG and release builds (`brew install openssl`)

### Run and build

```bash
git clone https://github.com/INT31302/dbgate-rust.git
cd dbgate-rust
npm install
```

| Command | Description |
| --- | --- |
| `npm run start` | Build the frontend in `dist/` and launch the Tauri desktop app |
| `npm run build:web` | Bundle the frontend into `dist/` with `rolldown` and Svelte 4 |
| `npm run build` | Build the frontend and Rust release binary (`--release`) |
| `npm run build:dmg` | Create an unsigned macOS DMG for local testing without OTA updates |
| `npm run build:release` | Generate release assets with OTA signing (`.dmg`, `.app.tar.gz`, `.sig`, `latest.json`) |
| `npm run test:rust` | Run Rust unit tests |

### Build an OTA release

To sign update packages, set the `TAURI_SIGNING_PRIVATE_KEY` environment variable or place your key at `~/.tauri/dbgate-rs.key`.

```bash
TAURI_SIGNING_PRIVATE_KEY=~/.tauri/dbgate-rs.key npm run build:release -- --notes "Release notes"
```

Upload the files from `src-tauri/target/release/bundle/release-assets/` to a GitHub Release so existing installations can discover the update.

### GitHub Actions

Pull requests to `main` run fast version checks, web builds, and core Rust tests on Linux (`ubuntu-latest`), while version tags (`v*.*.*`) and manual workflow runs (`workflow_dispatch`) also run the full macOS test suite on `macos-15`. To prepare an Apple Silicon release, store the contents of the existing updater key in the Actions secret `TAURI_SIGNING_PRIVATE_KEY`. For an encrypted key, also set `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`.

Push a tag matching both package versions (for example, `v0.1.1`). After tests pass, the workflow attaches the DMG, updater archive, signature and `latest.json` to a draft GitHub Release. Review the assets and publish the draft to make the update available.

</details>

---

## License

This project follows the [GNU General Public License v3.0](LICENSE) used by the upstream [DbGate](https://github.com/dbgate/dbgate) project.
