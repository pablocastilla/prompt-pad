use crate::app_state::AppState;
use crate::types::{LaunchConfig, LaunchHistoryEntry, Phrase, SessionData, Settings};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use tauri::State;

/// Atomically writes `content` to `path` by writing a sibling `.tmp` file and renaming.
pub fn atomic_write(path: &Path, content: &str) -> Result<(), String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
        && !parent.exists()
    {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create directory {}: {e}", parent.display()))?;
    }

    let mut tmp_os = OsString::from(path.as_os_str());
    tmp_os.push(".tmp");
    let tmp_path = PathBuf::from(tmp_os);

    fs::write(&tmp_path, content.as_bytes())
        .map_err(|e| format!("Failed to write {}: {e}", tmp_path.display()))?;
    fs::rename(&tmp_path, path)
        .map_err(|e| format!("Failed to rename {} to {}: {e}", tmp_path.display(), path.display()))
}

/// Detects the OneDrive sync folder (`<OneDrive>/Apps/PromptPad`) on Windows and macOS.
pub fn detect_one_drive_path() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        let mut candidates: Vec<PathBuf> = Vec::new();
        if let Some(v) = std::env::var_os("OneDriveConsumer")
            && !v.is_empty()
        {
            candidates.push(PathBuf::from(v));
        }
        if let Some(v) = std::env::var_os("OneDrive")
            && !v.is_empty()
        {
            candidates.push(PathBuf::from(v));
        }
        if let Some(home) = dirs::home_dir() {
            candidates.push(home.join("OneDrive"));
        }
        let found = candidates.into_iter().find(|p| p.exists())?;
        return Some(found.join("Apps").join("PromptPad"));
    }

    #[cfg(target_os = "macos")]
    {
        let home = dirs::home_dir()?;
        let candidates = [
            home.join("Library")
                .join("CloudStorage")
                .join("OneDrive-Personal"),
            home.join("OneDrive"),
        ];
        let found = candidates.into_iter().find(|p| p.exists())?;
        return Some(found.join("Apps").join("PromptPad"));
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        None
    }
}

fn get_sync_dir_with<F>(state: &AppState, detect_fn: F) -> PathBuf
where
    F: FnOnce() -> Option<PathBuf>,
{
    if state.test_dir.is_some() {
        return state.app_dir.clone();
    }
    if !state.use_one_drive.load(Ordering::SeqCst) {
        return state.app_dir.clone();
    }
    if let Some(od_path) = detect_fn() {
        if !od_path.exists() {
            let _ = fs::create_dir_all(&od_path);
        }
        return od_path;
    }
    state.app_dir.clone()
}

/// Returns the active sync directory. In test mode this ALWAYS returns `state.app_dir`.
pub fn get_sync_dir(state: &AppState) -> PathBuf {
    get_sync_dir_with(state, detect_one_drive_path)
}

/// Ensures `app_dir` and `prompts_dir` exist on disk.
pub fn ensure_app_dirs(state: &AppState) -> Result<(), String> {
    for dir in [&state.app_dir, &state.prompts_dir] {
        if !dir.exists() {
            fs::create_dir_all(dir)
                .map_err(|e| format!("Failed to create {}: {e}", dir.display()))?;
        }
    }
    Ok(())
}

fn migrate_if_needed(primary: &Path, fallback: &Path) {
    if primary != fallback && !primary.exists() && fallback.exists() {
        if let Some(parent) = primary.parent()
            && !parent.exists()
        {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::copy(fallback, primary);
    }
}

pub fn get_settings_path(state: &AppState) -> PathBuf {
    get_settings_path_with(state, detect_one_drive_path)
}

fn get_settings_path_with<F>(state: &AppState, detect_fn: F) -> PathBuf
where
    F: FnOnce() -> Option<PathBuf>,
{
    let sync_settings = get_sync_dir_with(state, detect_fn).join("settings.json");
    let local_settings = state.app_dir.join("settings.json");
    migrate_if_needed(&sync_settings, &local_settings);
    sync_settings
}

fn read_json_or<T: DeserializeOwned>(path: &Path, fallback: T) -> T {
    match fs::read_to_string(path) {
        Ok(raw) => serde_json::from_str::<T>(&raw).unwrap_or(fallback),
        Err(_) => fallback,
    }
}

/// Initializes `state.use_one_drive` from saved settings at startup.
pub fn init_sync_preference(state: &AppState) {
    if state.test_dir.is_some() {
        state.use_one_drive.store(false, Ordering::SeqCst);
        return;
    }
    let settings = read_json_or::<Settings>(&get_settings_path(state), Settings::default());
    state
        .use_one_drive
        .store(settings.use_one_drive == Some(true), Ordering::SeqCst);
}

/// Normalizes any persisted or user-supplied theme string to a supported theme ID.
pub fn normalize_theme(theme: &str) -> &'static str {
    match theme.trim().to_ascii_lowercase().as_str() {
        "light" => "light",
        "dark" => "dark",
        "gaudy" => "gaudy",
        "cyberpunk" => "cyberpunk",
        _ => "dark",
    }
}

/// Reads the persisted theme (`"dark"`, `"light"`, `"gaudy"`, `"cyberpunk"`) for startup.
pub fn read_saved_theme(state: &AppState) -> String {
    let settings = read_json_or::<Settings>(&get_settings_path(state), Settings::default());
    normalize_theme(&settings.theme).to_string()
}

fn sanitize_launches(launches: Vec<LaunchConfig>) -> Vec<LaunchConfig> {
    launches
        .into_iter()
        .map(|mut launch| {
            launch.extra.clear();
            launch
        })
        .collect()
}

fn sanitize_launch_values(items: Vec<Value>) -> Vec<Value> {
    items
        .into_iter()
        .map(|item| match serde_json::from_value::<LaunchConfig>(item.clone()) {
            Ok(mut launch) => {
                launch.extra.clear();
                serde_json::to_value(launch).unwrap_or(item)
            }
            Err(_) => item,
        })
        .collect()
}

fn settings_load_with<F>(state: &AppState, detect_fn: F) -> Settings
where
    F: FnOnce() -> Option<PathBuf>,
{
    let path = get_settings_path_with(state, detect_fn);
    let mut settings = read_json_or(&path, Settings::default());
    if state.test_dir.is_some() {
        // Never force OneDrive in test mode
        return settings;
    }
    if detect_one_drive_path().is_some() {
        settings.use_one_drive = Some(true);
    }
    settings
}

fn settings_save_with<F>(state: &AppState, settings: Value, detect_fn: F) -> Result<(), String>
where
    F: Fn() -> Option<PathBuf>,
{
    let _ = ensure_app_dirs(state);
    if state.test_dir.is_some() {
        state.use_one_drive.store(false, Ordering::SeqCst);
        let path = get_settings_path_with(state, &detect_fn);
        let json = serde_json::to_string_pretty(&settings)
            .map_err(|e| format!("Failed to serialize settings: {e}"))?;
        return atomic_write(&path, &json);
    }

    let has_od = detect_fn().is_some();
    let requested_od = settings
        .get("useOneDrive")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let effective_od = has_od || requested_od;

    let mut persisted = settings;
    if let Some(obj) = persisted.as_object_mut() {
        obj.insert("useOneDrive".to_string(), Value::Bool(effective_od));
    }

    state.use_one_drive.store(effective_od, Ordering::SeqCst);
    let path = get_settings_path_with(state, &detect_fn);
    let json = serde_json::to_string_pretty(&persisted)
        .map_err(|e| format!("Failed to serialize settings: {e}"))?;
    atomic_write(&path, &json)
}

#[tauri::command]
pub fn settings_load(state: State<'_, AppState>) -> Settings {
    let settings = settings_load_with(&state, detect_one_drive_path);
    crate::remote_server::set_remote_theme(&settings.theme);
    settings
}

#[tauri::command]
pub fn settings_save(state: State<'_, AppState>, settings: Value) -> Result<(), String> {
    if let Some(theme) = settings.get("theme").and_then(|v| v.as_str()) {
        crate::remote_server::set_remote_theme(theme);
    }
    settings_save_with(&state, settings, detect_one_drive_path)
}

#[tauri::command]
pub fn phrases_load(state: State<'_, AppState>) -> Vec<Phrase> {
    let primary = get_sync_dir(&state).join("phrases.json");
    let fallback = state.app_dir.join("phrases.json");
    migrate_if_needed(&primary, &fallback);
    read_json_or(&primary, Vec::new())
}

#[tauri::command]
pub fn phrases_save(state: State<'_, AppState>, phrases: Vec<Value>) -> Result<(), String> {
    let _ = ensure_app_dirs(&state);
    let path = get_sync_dir(&state).join("phrases.json");
    let json = serde_json::to_string_pretty(&phrases)
        .map_err(|e| format!("Failed to serialize phrases: {e}"))?;
    atomic_write(&path, &json)
}

#[tauri::command]
pub fn launches_load(state: State<'_, AppState>) -> Vec<LaunchConfig> {
    let primary = get_sync_dir(&state).join("launches.json");
    let fallback = state.app_dir.join("launches.json");
    migrate_if_needed(&primary, &fallback);
    sanitize_launches(read_json_or(&primary, Vec::new()))
}

#[tauri::command]
pub fn launches_save(state: State<'_, AppState>, launches: Vec<Value>) -> Result<(), String> {
    let _ = ensure_app_dirs(&state);
    let sanitized = sanitize_launch_values(launches);
    let path = get_sync_dir(&state).join("launches.json");
    let json = serde_json::to_string_pretty(&sanitized)
        .map_err(|e| format!("Failed to serialize launches: {e}"))?;
    atomic_write(&path, &json)
}

#[tauri::command]
pub fn launch_history_load(state: State<'_, AppState>) -> Vec<LaunchHistoryEntry> {
    let primary = get_sync_dir(&state).join("launch-history.json");
    let fallback = state.app_dir.join("launch-history.json");
    migrate_if_needed(&primary, &fallback);
    read_json_or(&primary, Vec::new())
}

#[tauri::command]
pub fn launch_history_save(
    state: State<'_, AppState>,
    entries: Vec<Value>,
) -> Result<(), String> {
    let _ = ensure_app_dirs(&state);
    let path = get_sync_dir(&state).join("launch-history.json");
    let json = serde_json::to_string_pretty(&entries)
        .map_err(|e| format!("Failed to serialize launch history: {e}"))?;
    atomic_write(&path, &json)
}

#[tauri::command]
pub fn session_load(state: State<'_, AppState>) -> Option<SessionData> {
    let session_path = state.app_dir.join("session.json");
    read_json_or(&session_path, None)
}

#[tauri::command]
pub fn session_save(state: State<'_, AppState>, session: Value) -> Result<(), String> {
    let _ = ensure_app_dirs(&state);
    let session_path = state.app_dir.join("session.json");
    let json = serde_json::to_string_pretty(&session)
        .map_err(|e| format!("Failed to serialize session: {e}"))?;
    atomic_write(&session_path, &json)
}

#[tauri::command]
pub fn onedrive_detect() -> Option<String> {
    detect_one_drive_path().map(|p| p.to_string_lossy().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app_state::ModelCaches;
    use std::sync::atomic::AtomicBool;
    use std::sync::Mutex;

    fn make_temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "pp-storage-test-{name}-{}",
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn make_state(app_dir: PathBuf, is_test: bool) -> AppState {
        AppState {
            test_dir: if is_test { Some(app_dir.clone()) } else { None },
            test_opencode_api: None,
            prompts_dir: app_dir.join("prompts"),
            app_dir,
            use_one_drive: AtomicBool::new(true),
            model_caches: Mutex::new(ModelCaches::default()),
            test_notifications: Mutex::new(Vec::new()),
        }
    }

    #[test]
    fn atomic_write_replaces_existing_file_without_leaving_tmp() {
        let dir = make_temp_dir("atomic");
        let target = dir.join("nested").join("data.json");
        atomic_write(&target, "first").unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), "first");
        atomic_write(&target, "second").unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), "second");
        assert!(!dir.join("nested").join("data.json.tmp").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn strict_onedrive_isolation_in_test_mode() {
        let test_dir = make_temp_dir("iso-test");
        let fake_od = make_temp_dir("iso-od");
        let od_sync = fake_od.join("Apps").join("PromptPad");
        let state = make_state(test_dir.clone(), true);

        // Even with useOneDrive: true on disk and an available OneDrive path,
        // test mode MUST stay inside test_dir and never create od_sync.
        atomic_write(
            &test_dir.join("settings.json"),
            r#"{"theme":"light","useOneDrive":true}"#,
        )
        .unwrap();

        let sync_dir = get_sync_dir_with(&state, || Some(od_sync.clone()));
        assert_eq!(sync_dir, test_dir);
        assert!(!od_sync.exists());

        // settings_load must NOT force useOneDrive = true when saved as false in test mode
        atomic_write(
            &test_dir.join("settings.json"),
            r#"{"theme":"light","useOneDrive":false}"#,
        )
        .unwrap();
        let loaded = settings_load_with(&state, || Some(od_sync.clone()));
        assert_eq!(loaded.use_one_drive, Some(false));
        assert_eq!(loaded.theme, "light");
        assert_eq!(loaded.language, "auto");

        // settings_save in test mode sets use_one_drive = false and writes only to test_dir
        settings_save_with(
            &state,
            serde_json::json!({ "theme": "gaudy", "useOneDrive": true }),
            || Some(od_sync.clone()),
        )
        .unwrap();
        assert!(!state.use_one_drive.load(Ordering::SeqCst));
        assert!(!od_sync.exists());
        assert_eq!(read_saved_theme(&state), "gaudy");

        let _ = fs::remove_dir_all(&test_dir);
        let _ = fs::remove_dir_all(&fake_od);
    }

    #[test]
    fn non_test_mode_migrates_to_onedrive_sync_dir() {
        let app_dir = make_temp_dir("mig-app");
        let od_sync = make_temp_dir("mig-od").join("Apps").join("PromptPad");
        let state = make_state(app_dir.clone(), false);

        atomic_write(&app_dir.join("settings.json"), r#"{"theme":"cyberpunk"}"#).unwrap();
        let sync_dir = get_sync_dir_with(&state, || Some(od_sync.clone()));
        assert_eq!(sync_dir, od_sync);
        let settings_path = get_settings_path_with(&state, || Some(od_sync.clone()));
        assert_eq!(settings_path, od_sync.join("settings.json"));
        assert!(settings_path.exists());

        let _ = fs::remove_dir_all(&app_dir);
        let _ = fs::remove_dir_all(od_sync.parent().unwrap().parent().unwrap());
    }

    #[test]
    fn v3_legacy_compat_numeric_shortcuts_and_launch_sanitization() {
        let phrases_json = r#"[{"id":"p1","name":"Header","content":"Hi","shortcut":1,"legacyExtra":"keep"}]"#;
        let phrases: Vec<Phrase> = serde_json::from_str(phrases_json).unwrap();
        assert_eq!(phrases[0].shortcut.as_deref(), Some("1"));
        assert_eq!(
            phrases[0].extra.get("legacyExtra").and_then(|v| v.as_str()),
            Some("keep")
        );

        let raw_launches = vec![serde_json::json!({
            "id": "l1",
            "name": "Repo",
            "folder": "C:/repo",
            "shortcut": 2,
            "transientField": "drop-me"
        })];
        let sanitized = sanitize_launch_values(raw_launches);
        let obj = sanitized[0].as_object().unwrap();
        assert_eq!(obj.get("shortcut").and_then(|v| v.as_str()), Some("2"));
        assert!(!obj.contains_key("transientField"));
    }

    #[test]
    fn normalize_and_read_saved_theme_handles_all_themes_and_legacy_defaults() {
        assert_eq!(normalize_theme("gaudy"), "gaudy");
        assert_eq!(normalize_theme("  GAUDY "), "gaudy");
        assert_eq!(normalize_theme("light"), "light");
        assert_eq!(normalize_theme("cyberpunk"), "cyberpunk");
        assert_eq!(normalize_theme("dark"), "dark");
        assert_eq!(normalize_theme(""), "dark");
        assert_eq!(normalize_theme("unknown-legacy"), "dark");

        let dir = make_temp_dir("saved-theme");
        let state = make_state(dir.clone(), true);
        assert_eq!(read_saved_theme(&state), "dark");

        atomic_write(&dir.join("settings.json"), r#"{"language":"es"}"#).unwrap();
        assert_eq!(read_saved_theme(&state), "dark");

        atomic_write(&dir.join("settings.json"), r#"{"theme":"gaudy"}"#).unwrap();
        assert_eq!(read_saved_theme(&state), "gaudy");

        let _ = fs::remove_dir_all(&dir);
    }
}
