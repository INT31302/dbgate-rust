use dbgate_core::error::{CommandError, ErrorKind};
use serde::Serialize;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::State;
use tauri_plugin_updater::{Error as UpdaterError, Update, UpdaterExt};
use tokio::sync::Mutex;

const UPDATE_CHECK_TIMEOUT: Duration = Duration::from_secs(20);
const UPDATE_DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(300);
const PROGRESS_EMIT_INTERVAL: Duration = Duration::from_millis(80);

#[derive(Default)]
pub(crate) struct PendingUpdateState {
    pending: Mutex<Option<Update>>,
    installing: AtomicBool,
}

struct InstallingGuard<'a>(&'a AtomicBool);

impl Drop for InstallingGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AppVersionInfo {
    pub version: String,
    pub target: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct UpdateCheckResponse {
    pub current_version: String,
    pub available: bool,
    pub version: Option<String>,
    pub date: Option<String>,
    pub body: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum UpdateProgressStage {
    Downloading,
    Installing,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct UpdateProgressEvent {
    stage: UpdateProgressStage,
    downloaded: u64,
    total: Option<u64>,
}

fn format_release_date(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    // Extract YYYY-MM-DD prefix from RFC3339 ("2026-12-22T05:00:00Z")
    // or time::OffsetDateTime Display ("2026-12-22 05:00:00.0 +00:00:00").
    if let Some(date_prefix) = trimmed.get(..10) {
        let bytes = date_prefix.as_bytes();
        if bytes[4] == b'-'
            && bytes[7] == b'-'
            && bytes[..4].iter().all(u8::is_ascii_digit)
            && bytes[5..7].iter().all(u8::is_ascii_digit)
            && bytes[8..10].iter().all(u8::is_ascii_digit)
        {
            return Some(date_prefix.to_owned());
        }
    }
    Some(trimmed.to_owned())
}

fn non_empty_trimmed(value: Option<String>) -> Option<String> {
    value.and_then(|s| {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_owned())
        }
    })
}

fn build_progress_event_script(payload: &UpdateProgressEvent) -> Option<String> {
    let json = serde_json::to_string(payload).ok()?;
    Some(format!(
        "window.dispatchEvent(new CustomEvent('dbgate:update-progress', {{ detail: {json} }}))"
    ))
}

fn emit_progress(window: &tauri::WebviewWindow, payload: &UpdateProgressEvent) {
    if let Some(script) = build_progress_event_script(payload) {
        let _ = window.eval(&script);
    }
}

fn updater_error(kind: ErrorKind, code: Option<String>, message: impl Into<String>) -> CommandError {
    CommandError {
        kind,
        code,
        message: message.into(),
        disconnected: false,
    }
}

fn map_updater_error(err: UpdaterError) -> CommandError {
    match err {
        UpdaterError::ReleaseNotFound => updater_error(
            ErrorKind::Connection,
            None,
            "업데이트 정보를 찾을 수 없습니다. GitHub Releases에 배포된 최신 버전이 없거나 저장소에 접근할 수 없습니다.",
        ),
        UpdaterError::TargetNotFound(_) | UpdaterError::TargetsNotFound(_) => updater_error(
            ErrorKind::Validation,
            None,
            "현재 시스템 아키텍처에 맞는 업데이트 패키지가 릴리스에 포함되어 있지 않습니다.",
        ),
        UpdaterError::Minisign(_)
        | UpdaterError::SignatureUtf8(_)
        | UpdaterError::Base64(_)
        | UpdaterError::SignedVersionMismatch { .. }
        | UpdaterError::MissingSignedVersion => updater_error(
            ErrorKind::Validation,
            None,
            "업데이트 패키지의 전자 서명 검증에 실패했습니다. 보안을 위해 설치를 중단했습니다.",
        ),
        UpdaterError::Reqwest(req_err) => {
            if req_err.is_timeout() {
                updater_error(
                    ErrorKind::Timeout,
                    None,
                    "업데이트 서버 응답 시간이 초과되었습니다. 잠시 후 다시 시도해 주세요.",
                )
            } else {
                let code = req_err.status().map(|s| s.as_u16().to_string());
                updater_error(
                    ErrorKind::Connection,
                    code,
                    format!("업데이트 서버에 연결하지 못했습니다: {req_err}"),
                )
            }
        }
        UpdaterError::Network(detail) => updater_error(
            ErrorKind::Connection,
            None,
            format!("업데이트 파일을 내려받지 못했습니다: {detail}"),
        ),
        UpdaterError::AuthenticationFailed => updater_error(
            ErrorKind::Auth,
            None,
            "업데이트 설치를 위한 관리자 권한 인증이 취소되었거나 실패했습니다.",
        ),
        UpdaterError::TempDirNotOnSameMountPoint => updater_error(
            ErrorKind::Validation,
            None,
            "앱이 설치된 볼륨과 임시 디렉터리가 달라 자동 업데이트할 수 없습니다. 앱을 Applications 폴더로 옮긴 뒤 다시 시도해 주세요.",
        ),
        UpdaterError::InsecureTransportProtocol => updater_error(
            ErrorKind::TlsConnection,
            None,
            "보안(HTTPS) 업데이트 엔드포인트만 허용됩니다.",
        ),
        other => updater_error(
            ErrorKind::Validation,
            None,
            format!("업데이트 처리 중 오류가 발생했습니다: {other}"),
        ),
    }
}

#[tauri::command]
pub(crate) fn get_app_version(app: tauri::AppHandle) -> AppVersionInfo {
    let version = app.package_info().version.to_string();
    let target = tauri_plugin_updater::target()
        .unwrap_or_else(|| format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH));
    AppVersionInfo { version, target }
}

#[tauri::command]
pub(crate) async fn check_for_update(
    app: tauri::AppHandle,
    state: State<'_, PendingUpdateState>,
) -> Result<UpdateCheckResponse, CommandError> {
    if state.installing.load(Ordering::Acquire) {
        return Err(updater_error(
            ErrorKind::Validation,
            None,
            "업데이트를 이미 설치하고 있습니다.",
        ));
    }

    let current_version = app.package_info().version.to_string();
    let updater = app
        .updater_builder()
        .timeout(UPDATE_CHECK_TIMEOUT)
        .build()
        .map_err(map_updater_error)?;

    let maybe_update = updater.check().await.map_err(map_updater_error)?;
    match maybe_update {
        Some(update) => {
            let response = UpdateCheckResponse {
                current_version: update.current_version.clone(),
                available: true,
                version: Some(update.version.clone()),
                date: update
                    .date
                    .as_ref()
                    .and_then(|d| format_release_date(&d.to_string())),
                body: non_empty_trimmed(update.body.clone()),
            };
            *state.pending.lock().await = Some(update);
            Ok(response)
        }
        None => {
            *state.pending.lock().await = None;
            Ok(UpdateCheckResponse {
                current_version,
                available: false,
                version: None,
                date: None,
                body: None,
            })
        }
    }
}

#[tauri::command]
pub(crate) async fn install_update(
    window: tauri::WebviewWindow,
    state: State<'_, PendingUpdateState>,
) -> Result<(), CommandError> {
    if state
        .installing
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return Err(updater_error(
            ErrorKind::Validation,
            None,
            "업데이트를 이미 설치하고 있습니다.",
        ));
    }
    let _guard = InstallingGuard(&state.installing);

    let mut update = {
        let guard = state.pending.lock().await;
        guard.clone()
    }
    .ok_or_else(|| {
        updater_error(
            ErrorKind::Validation,
            None,
            "설치할 업데이트 정보가 없습니다. 먼저 업데이트 확인을 실행해 주세요.",
        )
    })?;

    update.timeout = Some(UPDATE_DOWNLOAD_TIMEOUT);

    emit_progress(
        &window,
        &UpdateProgressEvent {
            stage: UpdateProgressStage::Downloading,
            downloaded: 0,
            total: None,
        },
    );

    let downloaded = Arc::new(AtomicU64::new(0));
    let total_bytes = Arc::new(AtomicU64::new(0));
    let mut last_emit = Instant::now() - PROGRESS_EMIT_INTERVAL;
    let progress_window = window.clone();
    let finish_window = window.clone();
    let downloaded_chunk = Arc::clone(&downloaded);
    let total_chunk = Arc::clone(&total_bytes);
    let downloaded_finish = Arc::clone(&downloaded);
    let total_finish = Arc::clone(&total_bytes);

    let bytes = update
        .download(
            move |chunk_len, content_length| {
                let current =
                    downloaded_chunk.fetch_add(chunk_len as u64, Ordering::Relaxed)
                        .saturating_add(chunk_len as u64);
                if let Some(len) = content_length {
                    total_chunk.store(len, Ordering::Relaxed);
                }
                let raw_total = total_chunk.load(Ordering::Relaxed);
                let total = (raw_total > 0).then_some(raw_total);
                let finished = total.is_some_and(|t| current >= t);
                if finished || last_emit.elapsed() >= PROGRESS_EMIT_INTERVAL {
                    last_emit = Instant::now();
                    emit_progress(
                        &progress_window,
                        &UpdateProgressEvent {
                            stage: UpdateProgressStage::Downloading,
                            downloaded: current,
                            total,
                        },
                    );
                }
            },
            move || {
                let current = downloaded_finish.load(Ordering::Relaxed);
                let raw_total = total_finish.load(Ordering::Relaxed);
                let total = (raw_total > 0).then_some(raw_total);
                emit_progress(
                    &finish_window,
                    &UpdateProgressEvent {
                        stage: UpdateProgressStage::Installing,
                        downloaded: current,
                        total,
                    },
                );
            },
        )
        .await
        .map_err(map_updater_error)?;

    let install_update = update.clone();
    tokio::task::spawn_blocking(move || install_update.install(&bytes))
        .await
        .map_err(|_| {
            updater_error(
                ErrorKind::Validation,
                None,
                "업데이트 설치 작업이 예기치 않게 중단되었습니다.",
            )
        })?
        .map_err(map_updater_error)?;

    *state.pending.lock().await = None;
    Ok(())
}

#[tauri::command]
pub(crate) fn restart_app(app: tauri::AppHandle) {
    // Give the IPC response a brief moment to settle before restarting the process.
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(120));
        app.restart();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_release_date_extracts_iso_date_prefix() {
        assert_eq!(
            format_release_date("2026-12-22T05:30:00Z").as_deref(),
            Some("2026-12-22")
        );
        assert_eq!(
            format_release_date("2026-12-22 05:30:00.0 +00:00:00").as_deref(),
            Some("2026-12-22")
        );
        assert_eq!(format_release_date("   "), None);
        assert_eq!(format_release_date("custom").as_deref(), Some("custom"));
        assert_eq!(
            format_release_date("Dec 22, 2026").as_deref(),
            Some("Dec 22, 2026")
        );
    }

    #[test]
    fn update_ipc_payloads_serialize_to_camel_case_contract() {
        let info = AppVersionInfo {
            version: "0.1.0".into(),
            target: "darwin-aarch64".into(),
        };
        assert_eq!(
            serde_json::to_value(&info).unwrap(),
            serde_json::json!({
                "version": "0.1.0",
                "target": "darwin-aarch64"
            })
        );

        let check = UpdateCheckResponse {
            current_version: "0.1.0".into(),
            available: true,
            version: Some("0.2.0".into()),
            date: Some("2026-12-22".into()),
            body: Some("OTA support added".into()),
        };
        assert_eq!(
            serde_json::to_value(&check).unwrap(),
            serde_json::json!({
                "currentVersion": "0.1.0",
                "available": true,
                "version": "0.2.0",
                "date": "2026-12-22",
                "body": "OTA support added"
            })
        );

        let script = build_progress_event_script(&UpdateProgressEvent {
            stage: UpdateProgressStage::Downloading,
            downloaded: 512_000,
            total: Some(1_024_000),
        })
        .unwrap();
        assert!(script.contains("dbgate:update-progress"));
        assert!(script.contains("\"stage\":\"downloading\""));
        assert!(script.contains("\"downloaded\":512000"));
        assert!(script.contains("\"total\":1024000"));
    }

    #[test]
    fn updater_errors_never_mark_database_sessions_disconnected() {
        let cases = [
            (UpdaterError::ReleaseNotFound, ErrorKind::Connection),
            (
                UpdaterError::TargetNotFound("darwin-aarch64".into()),
                ErrorKind::Validation,
            ),
            (
                UpdaterError::SignedVersionMismatch {
                    signed: "0.1.0".into(),
                    announced: "0.2.0".into(),
                },
                ErrorKind::Validation,
            ),
            (UpdaterError::AuthenticationFailed, ErrorKind::Auth),
            (
                UpdaterError::TempDirNotOnSameMountPoint,
                ErrorKind::Validation,
            ),
            (
                UpdaterError::InsecureTransportProtocol,
                ErrorKind::TlsConnection,
            ),
        ];
        for (err, expected_kind) in cases {
            let mapped = map_updater_error(err);
            assert_eq!(mapped.kind, expected_kind);
            assert!(!mapped.disconnected);
            assert!(!mapped.message.trim().is_empty());
        }
    }
}
