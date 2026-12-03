use crate::app_state::AppState;
use crate::types::DesktopNotificationRecord;
use tauri::{AppHandle, State};
use tauri_plugin_notification::{NotificationExt, PermissionState};

const MAX_TEST_NOTIFICATIONS: usize = 50;

fn record_test_notification(state: &AppState, record: DesktopNotificationRecord) {
    if let Ok(mut list) = state.test_notifications.lock() {
        list.push(record);
        if list.len() > MAX_TEST_NOTIFICATIONS {
            let overflow = list.len() - MAX_TEST_NOTIFICATIONS;
            list.drain(0..overflow);
        }
    }
}

/// Dispatches a native OS desktop notification (or records it in-memory in test mode).
/// Best-effort: returns `Ok(false)` rather than failing if the OS notification service is unavailable.
#[tauri::command]
pub fn desktop_notify(
    app: AppHandle,
    state: State<'_, AppState>,
    title: String,
    body: String,
    session_id: Option<String>,
    source: Option<String>,
    status: Option<String>,
) -> Result<bool, String> {
    let trimmed_title = title.trim().to_string();
    let trimmed_body = body.trim().to_string();
    if trimmed_title.is_empty() && trimmed_body.is_empty() {
        return Ok(false);
    }

    if state.test_dir.is_some() {
        record_test_notification(
            &state,
            DesktopNotificationRecord {
                title: trimmed_title,
                body: trimmed_body,
                session_id,
                source,
                status,
            },
        );
        return Ok(true);
    }

    let notification = app.notification();
    if let Ok(perm) = notification.permission_state()
        && matches!(perm, PermissionState::Prompt | PermissionState::PromptWithRationale)
    {
        let _ = notification.request_permission();
    }

    let mut builder = notification.builder();
    if !trimmed_title.is_empty() {
        builder = builder.title(&trimmed_title);
    }
    if !trimmed_body.is_empty() {
        builder = builder.body(&trimmed_body);
    }

    match builder.show() {
        Ok(()) => Ok(true),
        Err(err) => {
            log::warn!("Desktop notification failed: {err}");
            Ok(false)
        }
    }
}

/// Returns desktop notifications recorded during Playwright test mode.
#[tauri::command]
pub fn test_get_desktop_notifications(
    state: State<'_, AppState>,
) -> Vec<DesktopNotificationRecord> {
    if state.test_dir.is_none() {
        return Vec::new();
    }
    state
        .test_notifications
        .lock()
        .map(|list| list.clone())
        .unwrap_or_default()
}

/// Clears desktop notifications recorded during Playwright test mode.
#[tauri::command]
pub fn test_clear_desktop_notifications(state: State<'_, AppState>) {
    if state.test_dir.is_some()
        && let Ok(mut list) = state.test_notifications.lock()
    {
        list.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::AtomicBool;
    use std::sync::Mutex;

    fn test_app_state() -> AppState {
        AppState {
            test_dir: Some(PathBuf::from("test-tmp")),
            test_opencode_api: None,
            app_dir: PathBuf::from("test-tmp"),
            prompts_dir: PathBuf::from("test-tmp/prompts"),
            use_one_drive: AtomicBool::new(false),
            model_caches: Mutex::new(Default::default()),
            test_notifications: Mutex::new(Vec::new()),
        }
    }

    #[test]
    fn test_notification_records_are_capped() {
        let state = test_app_state();
        for i in 0..(MAX_TEST_NOTIFICATIONS + 5) {
            record_test_notification(
                &state,
                DesktopNotificationRecord {
                    title: format!("Title {i}"),
                    body: "Done".to_string(),
                    session_id: Some(format!("s-{i}")),
                    source: Some("opencode".to_string()),
                    status: Some("completed".to_string()),
                },
            );
        }
        let guard = state.test_notifications.lock().unwrap();
        assert_eq!(guard.len(), MAX_TEST_NOTIFICATIONS);
        assert_eq!(guard.first().unwrap().title, "Title 5");
        assert_eq!(
            guard.last().unwrap().title,
            format!("Title {}", MAX_TEST_NOTIFICATIONS + 4)
        );
    }
}
