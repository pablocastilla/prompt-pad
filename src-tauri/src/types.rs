use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use std::collections::HashMap;

/// Deserializes an optional string field that in v3 JSON files may have been
/// persisted as either a JSON string or a JSON number (e.g. positional shortcuts).
fn deserialize_optional_string_or_number<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    let opt = Option::<Value>::deserialize(deserializer)?;
    match opt {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s)),
        Some(Value::Number(n)) => Ok(Some(n.to_string())),
        Some(other) => Err(serde::de::Error::custom(format!(
            "expected string, number, or null for shortcut, got {other}"
        ))),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum LaunchTool {
    #[default]
    #[serde(rename = "copilot")]
    Copilot,
    #[serde(rename = "opencode")]
    OpenCode,
    #[serde(rename = "antigravity")]
    Antigravity,
    #[serde(rename = "claude-code")]
    ClaudeCode,
    #[serde(rename = "codex")]
    Codex,
    #[serde(rename = "gemini")]
    Gemini,
    #[serde(rename = "opencode2")]
    OpenCode2,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct Phrase {
    pub id: String,
    pub name: String,
    pub content: String,
    #[serde(
        default,
        deserialize_with = "deserialize_optional_string_or_number",
        skip_serializing_if = "Option::is_none"
    )]
    pub shortcut: Option<String>,
    #[serde(flatten)]
    pub extra: HashMap<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct LaunchConfig {
    pub id: String,
    pub name: String,
    pub folder: String,
    #[serde(
        default,
        deserialize_with = "deserialize_optional_string_or_number",
        skip_serializing_if = "Option::is_none"
    )]
    pub shortcut: Option<String>,
    #[serde(flatten)]
    pub extra: HashMap<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Settings {
    pub theme: String,
    pub language: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub use_one_drive: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_sound_enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_notification_enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pinned_models: Option<HashMap<String, Vec<String>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub show_go_models_only: Option<HashMap<String, bool>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub show_zen_models_only: Option<HashMap<String, bool>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub show_nvidia_models_only: Option<HashMap<String, bool>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub show_free_models_only: Option<HashMap<String, bool>>,
    pub phrase_shortcut_modifier: String,
    pub launch_shortcut_modifier: String,
    pub open_vs_code_shortcut_modifier: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote_sessions_external_url: Option<String>,
    #[serde(flatten)]
    pub extra: HashMap<String, Value>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: "dark".to_string(),
            language: "auto".to_string(),
            use_one_drive: Some(true),
            session_sound_enabled: None,
            session_notification_enabled: None,
            pinned_models: None,
            show_go_models_only: None,
            show_zen_models_only: None,
            show_nvidia_models_only: None,
            show_free_models_only: None,
            phrase_shortcut_modifier: "ctrl".to_string(),
            launch_shortcut_modifier: "ctrl+shift".to_string(),
            open_vs_code_shortcut_modifier: "ctrl+alt+shift".to_string(),
            remote_sessions_external_url: None,
            extra: HashMap::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct AttachedFile {
    pub id: String,
    pub name: String,
    pub path: String,
    pub size: u64,
    #[serde(flatten)]
    pub extra: HashMap<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct PhraseRange {
    pub start: usize,
    pub end: usize,
    #[serde(flatten)]
    pub extra: HashMap<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct SessionTab {
    pub id: String,
    pub title: String,
    pub content: String,
    pub path: Option<String>,
    pub phrase_ranges: Vec<PhraseRange>,
    #[serde(flatten)]
    pub extra: HashMap<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct SessionData {
    pub tabs: Vec<SessionTab>,
    pub active_tab_id: String,
    #[serde(flatten)]
    pub extra: HashMap<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct LaunchHistoryEntry {
    pub id: String,
    pub launch_id: String,
    pub launch_name: String,
    pub tool: LaunchTool,
    pub model: String,
    pub prompt: String,
    pub timestamp: i64,
    pub folder: String,
    #[serde(flatten)]
    pub extra: HashMap<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct ExecuteLaunchConfig {
    pub tool: LaunchTool,
    pub model: String,
    pub folder: String,
    pub yolo: bool,
    pub prompt: String,
    pub mode: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attached_file_paths: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phrase_ranges: Option<Vec<PhraseRange>>,
    #[serde(flatten)]
    pub extra: HashMap<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct ModelOption {
    pub id: String,
    pub label: String,
    #[serde(flatten)]
    pub extra: HashMap<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct DefaultModels {
    pub copilot: String,
    pub opencode: String,
    pub antigravity: String,
    pub claude_code: String,
    pub codex: String,
    #[serde(flatten)]
    pub extra: HashMap<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct OpenedFile {
    pub file_path: String,
    pub content: String,
    #[serde(flatten)]
    pub extra: HashMap<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct PickedFileInfo {
    pub name: String,
    pub path: String,
    pub size: u64,
    #[serde(flatten)]
    pub extra: HashMap<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct FileInfo {
    pub name: String,
    pub size: u64,
    #[serde(flatten)]
    pub extra: HashMap<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct OpenCodeModelCost {
    pub model_id: String,
    pub cost: f64,
    pub sessions: u64,
    pub tokens_in: u64,
    pub tokens_out: u64,
    #[serde(flatten)]
    pub extra: HashMap<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct OpenCodeDayCost {
    pub date: String,
    pub cost: f64,
    pub sessions: u64,
    pub tokens_in: u64,
    pub tokens_out: u64,
    pub models: Vec<OpenCodeModelCost>,
    #[serde(flatten)]
    pub extra: HashMap<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct OpenCodeStats {
    pub days: Vec<OpenCodeDayCost>,
    pub total_cost: f64,
    pub total_sessions: u64,
    pub db_path: Option<String>,
    #[serde(flatten)]
    pub extra: HashMap<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct DayPRs {
    pub date: String,
    pub count: u64,
    #[serde(flatten)]
    pub extra: HashMap<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct PRStats {
    pub days: Vec<DayPRs>,
    pub total: u64,
    #[serde(flatten)]
    pub extra: HashMap<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct GitFile {
    pub path: String,
    pub status: String,
    #[serde(flatten)]
    pub extra: HashMap<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct RemotePricing {
    pub input: f64,
    pub output: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_read: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_write: Option<f64>,
    #[serde(flatten)]
    pub extra: HashMap<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct RemoteServerInfo {
    pub port: u16,
    pub key: String,
    #[serde(flatten)]
    pub extra: HashMap<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct RemoteQrInfo {
    pub url: String,
    pub qr: String,
    #[serde(flatten)]
    pub extra: HashMap<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct SendMessageResult {
    pub id: String,
    pub title: String,
    pub created: bool,
    #[serde(flatten)]
    pub extra: HashMap<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase")]
pub struct DesktopNotificationRecord {
    pub title: String,
    pub body: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
}
