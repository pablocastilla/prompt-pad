pub mod antigravity_sessions;
pub mod app_state;
pub mod cli_sessions;
pub mod files_clipboard;
pub mod git_prs;
pub mod launcher;
pub mod launcher_scripts;
pub mod markdown;
pub mod models;
pub mod notifications;
pub mod opencode_api;
pub mod opencode_sessions;
pub mod prompt_excerpt;
pub mod remote_server;
pub mod session_types;
pub mod storage;
pub mod types;
pub mod updater;

use app_state::AppState;
use tauri::{window::Color, Manager, WebviewWindowBuilder};

/// Maps a normalized theme name to the initial native window background color
/// so WebView2 / WKWebView never flashes black or white before HTML/CSS paints.
pub fn theme_background_color(theme: &str) -> Color {
    match storage::normalize_theme(theme) {
        "light" => Color(0xfa, 0xfa, 0xfa, 0xff),
        "gaudy" => Color(0x14, 0x04, 0x18, 0xff),
        "cyberpunk" => Color(0x06, 0x09, 0x13, 0xff),
        _ => Color(0x09, 0x09, 0x0b, 0xff),
    }
}

/// Builds a document-creation script that sets the saved theme on `<html>` and
/// `window.__PROMPT_PAD_INITIAL_THEME__` before the first CSS/DOM paint.
pub fn theme_init_script(theme: &str) -> String {
    let normalized = storage::normalize_theme(theme);
    let theme_json =
        serde_json::to_string(normalized).unwrap_or_else(|_| "\"dark\"".to_string());
    let scheme = if normalized == "light" { "light" } else { "dark" };
    format!(
        r#"(function() {{
  var theme = {theme_json};
  var scheme = "{scheme}";
  window.__PROMPT_PAD_INITIAL_THEME__ = theme;
  function apply() {{
    var root = document.documentElement;
    if (!root) return false;
    root.setAttribute("data-theme", theme);
    var meta = document.querySelector('meta[name="color-scheme"]');
    if (meta) meta.setAttribute("content", scheme);
    return true;
  }}
  if (!apply() && typeof MutationObserver !== "undefined") {{
    var obs = new MutationObserver(function() {{
      if (apply()) obs.disconnect();
    }});
    obs.observe(document, {{ childList: true, subtree: true }});
    document.addEventListener("DOMContentLoaded", function() {{
      apply();
      obs.disconnect();
    }}, {{ once: true }});
  }}
  try {{
    localStorage.setItem("prompt-pad:theme", theme);
  }} catch (_e) {{}}
}})();"#
    )
}

#[tauri::command]
fn window_show(window: tauri::WebviewWindow) -> Result<(), String> {
    window
        .show()
        .map_err(|e| format!("Failed to show window: {e}"))
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let app_state = AppState::from_env();
    let _ = storage::ensure_app_dirs(&app_state);
    storage::init_sync_preference(&app_state);
    let saved_theme = storage::read_saved_theme(&app_state);
    remote_server::set_remote_theme(&saved_theme);

    let test_dir = app_state.test_dir.clone();
    let is_test_mode = test_dir.is_some();

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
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
            notifications::desktop_notify,
            notifications::test_get_desktop_notifications,
            notifications::test_clear_desktop_notifications,
            window_show,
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
                builder = builder
                    .visible(false)
                    .background_color(theme_background_color(&saved_theme))
                    .initialization_script(&theme_init_script(&saved_theme));
                if let Some(ref dir) = test_dir {
                    let profile_dir = dir.join("webview2-profile");
                    std::fs::create_dir_all(&profile_dir)?;
                    builder = builder.data_directory(profile_dir);
                }
                builder.build()?;

                // Safety net: never leave the main window hidden if the frontend fails to signal readiness.
                let show_fallback_handle = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
                    if let Some(win) = show_fallback_handle.get_webview_window("main")
                        && !win.is_visible().unwrap_or(true)
                    {
                        let _ = win.show();
                    }
                });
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_background_color_matches_each_theme_palette() {
        assert_eq!(theme_background_color("gaudy"), Color(0x14, 0x04, 0x18, 0xff));
        assert_eq!(theme_background_color("cyberpunk"), Color(0x06, 0x09, 0x13, 0xff));
        assert_eq!(theme_background_color("light"), Color(0xfa, 0xfa, 0xfa, 0xff));
        assert_eq!(theme_background_color("dark"), Color(0x09, 0x09, 0x0b, 0xff));
        assert_eq!(theme_background_color("unexpected"), Color(0x09, 0x09, 0x0b, 0xff));
    }

    #[test]
    fn theme_init_script_injects_normalized_theme_and_scheme() {
        let gaudy_script = theme_init_script("gaudy");
        assert!(gaudy_script.contains(r#"var theme = "gaudy";"#));
        assert!(gaudy_script.contains(r#"var scheme = "dark";"#));
        assert!(gaudy_script.contains("data-theme"));

        let light_script = theme_init_script("light");
        assert!(light_script.contains(r#"var theme = "light";"#));
        assert!(light_script.contains(r#"var scheme = "light";"#));

        let fallback_script = theme_init_script("not-a-theme");
        assert!(fallback_script.contains(r#"var theme = "dark";"#));
    }
}
