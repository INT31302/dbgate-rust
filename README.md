<p align="center">
  <img src="assets/logo.png" alt="DbGate.rs logo" width="76" />
</p>

<h1 align="center">DbGate.rs</h1>

<p align="center">
  <a href="docs/i18n/README.ko.md" lang="ko">한국어</a> · <strong>English</strong>
</p>

<p align="center">
  A lightweight native <strong>PostgreSQL &amp; Redis</strong> desktop client for macOS<br />
  <sub>The desktop app uses Rust and GPUI and runs as a single native process on macOS.</sub>
</p>

<p align="center">
  <a href="https://github.com/INT31302/dbgate-rust/releases"><strong>View macOS releases</strong></a>
</p>

![DbGate.rs PostgreSQL data viewer and unified explorer](docs/screenshots/en/screenshot-postgres-data.png)

---

## Install and update on macOS

1. Choose a GPUI disk image on [GitHub Releases](https://github.com/INT31302/dbgate-rust/releases) or build one locally using the commands below. For Apple Silicon, use `Dbgate-rs_GPUI_<version>_aarch64.dmg`.
2. Open the disk image and drag **Dbgate-rs** to **Applications**.
3. Launch the app from Applications. Click the version in the title bar to view releases. To update, save your work, quit the app and install the new build.

Local builds use an ad hoc signature without Apple notarization. macOS may request Keychain access again after the app is replaced.

## Screenshots

### PostgreSQL JSON editing

Double-click a JSON cell to validate, format or minify its contents.

![GPUI JSON editor](docs/screenshots/en/screenshot-json.png)

### Redis key browser and inline editing

Manage PostgreSQL and Redis connections in one explorer tree. Edit values for five Redis data types (`string`, `hash`, `list`, `set`, `zset`) and adjust their time to live (TTL) inline.

![DbGate.rs Redis key browser and inline hash editor](docs/screenshots/en/screenshot-redis.png)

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
| `⌘ Enter` | Save pending table changes or run SQL or Redis commands in the editor |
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

Install Xcode, the Rust toolchain in `rust-toolchain.toml`, and OpenSSL 3 on macOS. Build and test scripts use Node.js 24 or later and npm. They have no npm package dependencies.

| Command | Action |
| --- | --- |
| `cargo run --locked` or `npm start` | Launch the GPUI app |
| `npm start -- --mock` | Explore the app using sample data |
| `npm run build` | Create `target/release/bundle/gpui/Dbgate-rs.app` |
| `npm run build:dmg` or `npm run build:release` | Build and verify the disk image in the same folder |
| `npm test` | Run tooling, core and GPUI tests |
| `npm run test:live` | Also run integration tests against disposable PostgreSQL and Redis containers in Docker |
| `npm run release:macos -- --dry-run` | Check a local Apple Silicon release without tagging or uploading |

CI checks versions, runs tests and builds the DMG on macOS. For release, bump the version and commit the changes first. Running `npm run release:macos` pushes the version tag and creates a draft GitHub release with the disk image attached.

---

## License

This project follows the [GNU General Public License v3.0](LICENSE) used by the upstream [DbGate](https://github.com/dbgate/dbgate) project.
