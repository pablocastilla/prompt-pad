use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Mutex;

use crate::types::{DesktopNotificationRecord, ModelOption};

/// Optional OpenCode HTTP server override used in Playwright test mode.
#[derive(Debug, Clone)]
pub struct OpenCodeServerOverride {
    pub base: String,
    pub username: String,
    pub password: Option<String>,
}

#[derive(Debug, Default)]
pub struct ModelCaches {
    pub opencode: Option<Vec<ModelOption>>,
    pub copilot: Option<Vec<ModelOption>>,
    pub antigravity: Option<Vec<ModelOption>>,
}

/// Shared application state managed by Tauri across all IPC commands.
pub struct AppState {
    pub test_dir: Option<PathBuf>,
    pub test_opencode_api: Option<OpenCodeServerOverride>,
    pub app_dir: PathBuf,
    pub prompts_dir: PathBuf,
    pub use_one_drive: AtomicBool,
    pub model_caches: Mutex<ModelCaches>,
    pub test_notifications: Mutex<Vec<DesktopNotificationRecord>>,
}

impl AppState {
    /// Initializes runtime paths and test overrides from process environment variables.
    pub fn from_env() -> Self {
        let test_dir = std::env::var("PROMPT_PAD_TEST_DIR")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);

        let test_opencode_api = test_dir.as_ref().and_then(|_| {
            let base = std::env::var("PROMPT_PAD_OPENCODE_TEST_API")
                .ok()
                .filter(|s| !s.is_empty())?;
            let username = std::env::var("PROMPT_PAD_OPENCODE_TEST_API_USER")
                .ok()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "opencode".to_string());
            let password = std::env::var("PROMPT_PAD_OPENCODE_TEST_API_PASSWORD")
                .ok()
                .filter(|s| !s.is_empty());
            Some(OpenCodeServerOverride {
                base,
                username,
                password,
            })
        });

        let app_dir = test_dir.clone().unwrap_or_else(|| {
            dirs::home_dir()
                .unwrap_or_else(|| PathBuf::from("."))
                .join(".prompt-pad")
        });
        let prompts_dir = app_dir.join("prompts");

        Self {
            test_dir,
            test_opencode_api,
            app_dir,
            prompts_dir,
            use_one_drive: AtomicBool::new(true),
            model_caches: Mutex::new(ModelCaches::default()),
            test_notifications: Mutex::new(Vec::new()),
        }
    }
}
