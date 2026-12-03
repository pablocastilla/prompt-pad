pub mod antigravity_sessions;
pub mod app_state;
pub mod cli_sessions;
pub mod files_clipboard;
pub mod git_prs;
pub mod launcher;
pub mod launcher_scripts;
pub mod markdown;
pub mod models;
pub mod opencode_api;
pub mod opencode_sessions;
pub mod prompt_excerpt;
pub mod remote_server;
pub mod session_types;
pub mod storage;
pub mod types;
pub mod updater;

use app_state::AppState;
use tauri::{Manager, WebviewWindowBuilder};

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let app_state = AppState::from_env();
    let _ = storage::ensure_app_dirs(&app_state);
    storage::init_sync_preference(&app_state);
    remote_server::set_remote_theme(&storage::read_saved_theme(&app_state));

    let test_dir = app_state.test_dir.clone();
    let is_test_mode = test_dir.is_some();

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(app_state)
        .invoke_handler(tauri::generate_handler![
            storage::settings_load,
            storage::settings_save,
            storage::phrases_load,
            storage::phrases_save,
            storage::launches_load,
            storage::launches_save,
            storage::launch_history_load,
            storage::launch_history_save,
            storage::session_load,
            storage::session_save,
            storage::onedrive_detect,
            files_clipboard::file_save,
            files_clipboard::file_save_as,
            files_clipboard::file_open,
            files_clipboard::file_get_prompts_dir,
            files_clipboard::file_get_info,
            files_clipboard::file_save_blob,
            files_clipboard::file_pick_files,
            files_clipboard::dialog_pick_folder,
            files_clipboard::clipboard_read_image,
            files_clipboard::clipboard_has_image,
            files_clipboard::system_locale,
            files_clipboard::app_version,
            models::models_get_opencode,
            models::models_get_copilot,
            models::models_get_antigravity,
            models::models_get_claude_code,
            models::models_get_codex,
            models::models_get_defaults,
            models::models_clear_cache,
            models::pricing_get,
            git_prs::git_status,
            git_prs::git_diff,
            git_prs::prs_stats,
            updater::updater_check,
            launcher::launch_execute,
            launcher::vscode_open,
            opencode_api::opencode_sessions_send,
            opencode_api::opencode_interactions_list,
            opencode_api::opencode_interactions_permission_reply,
            opencode_api::opencode_interactions_question_reply,
            opencode_sessions::opencode_sessions_list,
            opencode_sessions::opencode_sessions_dismiss,
            opencode_sessions::opencode_sessions_restore,
            opencode_sessions::stats_opencode,
            opencode_sessions::test_set_clock_ms,
            antigravity_sessions::antigravity_sessions_list,
            antigravity_sessions::antigravity_sessions_dismiss,
            antigravity_sessions::antigravity_sessions_restore,
            cli_sessions::claude_sessions_list,
            cli_sessions::claude_sessions_dismiss,
            cli_sessions::claude_sessions_restore,
            cli_sessions::codex_sessions_list,
            cli_sessions::codex_sessions_dismiss,
            cli_sessions::codex_sessions_restore,
            remote_server::remote_sessions_start,
            remote_server::remote_sessions_qr,
        ])
        .setup(move |app| {
            if let Some(window_config) = app
                .config()
                .app
                .windows
                .iter()
                .find(|w| w.label == "main")
                .cloned()
            {
                let mut builder = WebviewWindowBuilder::from_config(app.handle(), &window_config)?;
                if let Some(ref dir) = test_dir {
                    let profile_dir = dir.join("webview2-profile");
                    std::fs::create_dir_all(&profile_dir)?;
                    builder = builder.data_directory(profile_dir);
                }
                builder.build()?;
            }

            updater::setup_auto_updater(app.handle().clone());

            if !is_test_mode {
                let handle = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    let state = handle.state::<AppState>();
                    models::preload_open_code_models(&state).await;
                });
            }

            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running Prompt-Pad");
}
