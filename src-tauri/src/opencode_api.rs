use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use base64::Engine as _;
use regex::Regex;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE};
use reqwest::{Client, Method};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::{Mutex as AsyncMutex, OnceCell};

use crate::app_state::AppState;
use crate::session_types::{
    OpenCodeInteractions, OpenCodePermissionRequest, OpenCodeQuestionInfo, OpenCodeQuestionOption,
    OpenCodeQuestionRequest,
};
use crate::types::SendMessageResult;

const DEFAULT_USERNAME: &str = "opencode";
const LIST_TIMEOUT_MS: u64 = 2500;
const SEND_TIMEOUT_MS: u64 = 10_000;
const PROBE_TIMEOUT_MS: u64 = 2000;

/// OpenCode retired minimax-m2.5-free in v2; this free model exists in the
/// current CLI model list, so it is the safe default for launches.
pub const DEFAULT_OPENCODE_MODEL: &str = "opencode/deepseek-v4.1-flash-free";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OpenCodeFlavor {
    V1,
    V2,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenCodeAuth {
    pub username: String,
    pub password: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenCodeServiceAuth {
    pub username: String,
    pub password: String,
    pub url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenCodeServerTarget {
    pub base: String,
    pub flavor: OpenCodeFlavor,
    pub auth: Option<OpenCodeAuth>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreatedSharedSession {
    pub id: String,
    pub prompt_sent: bool,
    pub error: Option<String>,
    pub flavor: OpenCodeFlavor,
    pub server_url: String,
    pub password: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelRef {
    #[serde(rename = "providerID")]
    pub provider_id: String,
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub variant: Option<String>,
}

/// Process-wide OpenCode HTTP client and cached server/interaction state.
pub struct OpenCodeClientState {
    client: Client,
    active_target: AsyncMutex<Option<OpenCodeServerTarget>>,
    service_attempted: AtomicBool,
    service_support: OnceCell<bool>,
    pending_permissions: Mutex<HashMap<String, String>>,
    pending_forms: Mutex<HashMap<String, FormPlan>>,
}

impl Default for OpenCodeClientState {
    fn default() -> Self {
        Self::new()
    }
}

impl OpenCodeClientState {
    pub fn new() -> Self {
        let client = Client::builder()
            .no_proxy()
            .build()
            .unwrap_or_else(|_| Client::new());
        Self {
            client,
            active_target: AsyncMutex::new(None),
            service_attempted: AtomicBool::new(false),
            service_support: OnceCell::new(),
            pending_permissions: Mutex::new(HashMap::new()),
            pending_forms: Mutex::new(HashMap::new()),
        }
    }
}

static GLOBAL_OC_STATE: OnceLock<OpenCodeClientState> = OnceLock::new();

fn global_state() -> &'static OpenCodeClientState {
    GLOBAL_OC_STATE.get_or_init(OpenCodeClientState::new)
}

/// Falls back from a stale pinned model to `DEFAULT_OPENCODE_MODEL` when the
/// live model list is known.
pub fn resolve_open_code_launch_model(model: &str, available: &[String]) -> String {
    let trimmed = model.trim();
    let selected = if trimmed.is_empty() {
        DEFAULT_OPENCODE_MODEL.to_string()
    } else {
        trimmed.to_string()
    };
    if available.is_empty() {
        return selected;
    }
    if available.iter().any(|m| m == &selected) {
        return selected;
    }
    if available.iter().any(|m| m == DEFAULT_OPENCODE_MODEL) {
        return DEFAULT_OPENCODE_MODEL.to_string();
    }
    selected
}

/// Builds the HTTP Basic Authorization header value when credentials are present.
pub fn basic_auth_header(auth: Option<&OpenCodeAuth>) -> Option<String> {
    let auth = auth?;
    if auth.password.is_empty() {
        return None;
    }
    let user = if auth.username.is_empty() {
        DEFAULT_USERNAME
    } else {
        auth.username.as_str()
    };
    let encoded = base64::engine::general_purpose::STANDARD.encode(format!("{user}:{}", auth.password));
    Some(format!("Basic {encoded}"))
}

/// Resolves the OpenCode CLI binary path, checking `PROMPT_PAD_OPENCODE_BIN`
/// and npm's global install locations on Windows.
pub fn find_open_code_bin() -> String {
    if let Ok(bin) = std::env::var("PROMPT_PAD_OPENCODE_BIN")
        && !bin.trim().is_empty()
    {
        return bin;
    }
    #[cfg(windows)]
    {
        if let Ok(appdata) = std::env::var("APPDATA")
            && !appdata.is_empty()
        {
            let npm_dir = Path::new(&appdata).join("npm").join("node_modules");
            let candidates = [
                npm_dir.join("@opencode").join("cli").join("bin").join("opencode.exe"),
                npm_dir
                    .join("@opencode-ai")
                    .join("cli")
                    .join("bin")
                    .join("opencode.exe"),
                npm_dir.join("opencode-ai").join("bin").join("opencode.exe"),
            ];
            for candidate in candidates {
                if candidate.exists() {
                    return candidate.to_string_lossy().into_owned();
                }
            }
        }
    }
    "opencode".to_string()
}

/// Discovers the running OpenCode background service credentials and URL from
/// `XDG_STATE_HOME`, `XDG_CONFIG_HOME`, or `APPDATA`.
pub fn discover_open_code_service() -> Option<OpenCodeServiceAuth> {
    let home = dirs::home_dir()?;
    let state_home = std::env::var("XDG_STATE_HOME")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".local").join("state"));
    let config_home = std::env::var("XDG_CONFIG_HOME")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config"));
    let appdata = std::env::var("APPDATA")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    discover_open_code_service_from(&state_home, &config_home, appdata.as_deref())
}

fn discover_open_code_service_from(
    state_home: &Path,
    config_home: &Path,
    appdata: Option<&Path>,
) -> Option<OpenCodeServiceAuth> {
    let mut candidates = vec![
        state_home.join("opencode").join("service.json"),
        config_home.join("opencode").join("service.json"),
    ];
    if let Some(dir) = appdata {
        candidates.push(dir.join("opencode").join("service.json"));
    }

    for file in candidates {
        let Ok(raw) = std::fs::read_to_string(&file) else {
            continue;
        };
        let Ok(parsed) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let Some(password) = parsed
            .get("password")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let username = parsed
            .get("username")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_USERNAME)
            .to_string();
        let url = parsed
            .get("url")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        return Some(OpenCodeServiceAuth {
            username,
            password: password.to_string(),
            url,
        });
    }
    None
}

/// Splits `provider/model` (and optional `#variant`) into its components.
pub fn parse_model_ref(model: &str) -> Option<ModelRef> {
    let value = model.trim();
    let slash = value.find('/')?;
    if slash == 0 || slash == value.len() - 1 {
        return None;
    }
    let provider_id = value[..slash].to_string();
    let mut rest = &value[slash + 1..];
    let mut variant = None;
    if let Some(hash) = rest.find('#')
        && hash > 0
    {
        let v = &rest[hash + 1..];
        if !v.is_empty() {
            variant = Some(v.to_string());
        }
        rest = &rest[..hash];
    }
    if rest.is_empty() {
        return None;
    }
    Some(ModelRef {
        provider_id,
        id: rest.to_string(),
        variant,
    })
}

async fn send_http_request(
    client: &Client,
    method: Method,
    url: &str,
    auth: Option<&OpenCodeAuth>,
    body: Option<&Value>,
    timeout_ms: u64,
) -> Result<(reqwest::StatusCode, String), String> {
    let mut req = client
        .request(method, url)
        .timeout(Duration::from_millis(timeout_ms));
    if let Some(header_val) = basic_auth_header(auth) {
        req = req.header(AUTHORIZATION, header_val);
    }
    if let Some(json_body) = body {
        req = req.header(CONTENT_TYPE, "application/json").json(json_body);
    } else {
        req = req.header(CONTENT_TYPE, "application/json");
    }
    let res = req.send().await.map_err(|e| e.to_string())?;
    let status = res.status();
    let text = res.text().await.unwrap_or_default();
    Ok((status, text))
}

/// Probes an OpenCode server to determine whether it speaks the v2 (`/api/session`)
/// or v1 (`/session`) API.
pub async fn detect_open_code_flavor(
    client: &Client,
    base: &str,
    auth: Option<&OpenCodeAuth>,
    timeout_ms: u64,
) -> Option<OpenCodeFlavor> {
    let base = base.trim_end_matches('/');
    let candidates = [
        ("/api/session", OpenCodeFlavor::V2),
        ("/session", OpenCodeFlavor::V1),
    ];
    for (path, flavor) in candidates {
        let url = format!("{base}{path}");
        if let Ok((status, _)) = send_http_request(client, Method::GET, &url, auth, None, timeout_ms).await
            && status.is_success()
        {
            return Some(flavor);
        }
    }
    None
}

async fn request_open_code_raw(
    client: &Client,
    target: &OpenCodeServerTarget,
    method: Method,
    api_path: &str,
    body: Option<&Value>,
    timeout_ms: u64,
) -> Result<String, String> {
    let url = format!("{}{}", target.base.trim_end_matches('/'), api_path);
    let (status, text) =
        send_http_request(client, method, &url, target.auth.as_ref(), body, timeout_ms).await?;
    if !status.is_success() {
        return Err(format!("OpenCode API {}: {}", status.as_u16(), text));
    }
    Ok(text)
}

async fn request_open_code<T: DeserializeOwned + Default>(
    client: &Client,
    target: &OpenCodeServerTarget,
    method: Method,
    api_path: &str,
    body: Option<&Value>,
    timeout_ms: u64,
) -> Result<T, String> {
    let text = request_open_code_raw(client, target, method, api_path, body, timeout_ms).await?;
    if text.trim().is_empty() {
        return Ok(T::default());
    }
    Ok(serde_json::from_str::<T>(&text).unwrap_or_default())
}

// ── Session creation / prompting ─────────────────────────────────────────────

#[derive(Debug, Deserialize, Default)]
struct V2CreateSessionResponse {
    data: Option<V2SessionIdData>,
}

#[derive(Debug, Deserialize, Default)]
struct V2SessionIdData {
    id: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
struct V1CreateSessionResponse {
    id: Option<String>,
}

/// Creates a new OpenCode session on the target v2 or v1 server.
pub async fn create_open_code_session(
    client: &Client,
    target: &OpenCodeServerTarget,
    title: &str,
    directory: &str,
    model: Option<&str>,
) -> Result<String, String> {
    let model_ref = model.and_then(parse_model_ref);
    if target.flavor == OpenCodeFlavor::V2 {
        let mut body = serde_json::json!({
            "title": title,
            "location": { "directory": directory },
        });
        if let Some(m) = model_ref
            && let Some(obj) = body.as_object_mut()
        {
            obj.insert("model".to_string(), serde_json::to_value(m).unwrap_or(Value::Null));
        }
        let resp: V2CreateSessionResponse =
            request_open_code(client, target, Method::POST, "/api/session", Some(&body), SEND_TIMEOUT_MS)
                .await?;
        let id = resp.data.and_then(|d| d.id).filter(|s| !s.is_empty());
        return id.ok_or_else(|| "OpenCode did not return a session id".to_string());
    }

    let query = format!("?directory={}", urlencoding::encode(directory));
    let body = serde_json::json!({ "title": title });
    let resp: V1CreateSessionResponse = request_open_code(
        client,
        target,
        Method::POST,
        &format!("/session{query}"),
        Some(&body),
        SEND_TIMEOUT_MS,
    )
    .await?;
    resp.id
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "OpenCode did not return a session id".to_string())
}

/// Sends a prompt into an existing OpenCode session (`steer` on v2, `prompt_async` on v1).
pub async fn send_open_code_prompt(
    client: &Client,
    target: &OpenCodeServerTarget,
    session_id: &str,
    text: &str,
    model: Option<&str>,
) -> Result<(), String> {
    let id = urlencoding::encode(session_id);
    if target.flavor == OpenCodeFlavor::V2 {
        let body = serde_json::json!({
            "text": text,
            "delivery": "steer",
        });
        request_open_code_raw(
            client,
            target,
            Method::POST,
            &format!("/api/session/{id}/prompt"),
            Some(&body),
            SEND_TIMEOUT_MS,
        )
        .await?;
        return Ok(());
    }

    let mut body = serde_json::json!({
        "parts": [{ "type": "text", "text": text }],
    });
    if let Some(model_ref) = model.and_then(parse_model_ref)
        && let Some(obj) = body.as_object_mut()
    {
        obj.insert(
            "model".to_string(),
            serde_json::json!({
                "providerID": model_ref.provider_id,
                "modelID": model_ref.id,
            }),
        );
    }
    request_open_code_raw(
        client,
        target,
        Method::POST,
        &format!("/session/{id}/prompt_async"),
        Some(&body),
        SEND_TIMEOUT_MS,
    )
    .await?;
    Ok(())
}

// ── OpenCode 2 forms ─────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct V2FormOption {
    pub value: Value,
    pub label: String,
    #[serde(default)]
    pub description: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct V2FormField {
    pub key: String,
    #[serde(rename = "type")]
    pub field_type: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub options: Option<Vec<V2FormOption>>,
    #[serde(default)]
    pub custom: Option<bool>,
    #[serde(default)]
    pub required: Option<bool>,
    #[serde(default)]
    pub hidden: Option<bool>,
    #[serde(default)]
    pub default: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct V2Form {
    pub id: String,
    #[serde(rename = "sessionID")]
    pub session_id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub fields: Vec<V2FormField>,
}

#[derive(Debug, Clone)]
pub struct FormFieldPlan {
    pub key: String,
    pub field_type: String,
    pub option_values: HashMap<String, Value>,
    pub custom: bool,
    pub default_value: Option<Value>,
}

#[derive(Debug, Clone)]
pub struct FormPlan {
    pub form: V2Form,
    pub fields: Vec<FormFieldPlan>,
    pub question: OpenCodeQuestionRequest,
}

fn value_as_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// Translates an OpenCode 2 form into the board/mobile question shape while
/// retaining label -> option value mappings for reply translation.
pub fn form_to_question_plan(form: &V2Form) -> Option<FormPlan> {
    let mut questions = Vec::new();
    let mut planned = Vec::new();

    for field in &form.fields {
        if field.key.is_empty() || field.hidden.unwrap_or(false) || field.field_type == "external" {
            continue;
        }
        let header = field
            .title
            .as_deref()
            .filter(|s| !s.is_empty())
            .or_else(|| (!form.title.is_empty()).then_some(form.title.as_str()))
            .unwrap_or("Question")
            .to_string();
        let question_text = field.description.clone().unwrap_or_default();
        let mut option_values = HashMap::new();
        let mut options = Vec::new();
        let mut multiple = false;
        let mut custom = false;

        match field.field_type.as_str() {
            "boolean" => {
                options.push(OpenCodeQuestionOption {
                    label: "Yes".to_string(),
                    description: String::new(),
                    extra: HashMap::new(),
                });
                options.push(OpenCodeQuestionOption {
                    label: "No".to_string(),
                    description: String::new(),
                    extra: HashMap::new(),
                });
                option_values.insert("Yes".to_string(), Value::Bool(true));
                option_values.insert("No".to_string(), Value::Bool(false));
            }
            "multiselect" => {
                multiple = true;
                custom = field.custom.unwrap_or(false);
                if let Some(opts) = &field.options {
                    for opt in opts {
                        options.push(OpenCodeQuestionOption {
                            label: opt.label.clone(),
                            description: opt.description.clone().unwrap_or_default(),
                            extra: HashMap::new(),
                        });
                        option_values.insert(opt.label.clone(), opt.value.clone());
                    }
                }
            }
            "string" => {
                let raw_opts = field.options.as_deref().unwrap_or(&[]);
                custom = field.custom.unwrap_or(false) || raw_opts.is_empty();
                for opt in raw_opts {
                    options.push(OpenCodeQuestionOption {
                        label: opt.label.clone(),
                        description: opt.description.clone().unwrap_or_default(),
                        extra: HashMap::new(),
                    });
                    option_values.insert(opt.label.clone(), opt.value.clone());
                }
            }
            _ => {
                // number / integer: a free-text box is enough for the board.
                custom = true;
            }
        }

        questions.push(OpenCodeQuestionInfo {
            question: question_text,
            header,
            options,
            multiple: Some(multiple),
            custom: Some(custom),
            extra: HashMap::new(),
        });
        planned.push(FormFieldPlan {
            key: field.key.clone(),
            field_type: field.field_type.clone(),
            option_values,
            custom,
            default_value: field.default.clone(),
        });
    }

    if questions.is_empty() {
        return None;
    }

    Some(FormPlan {
        form: form.clone(),
        fields: planned,
        question: OpenCodeQuestionRequest {
            id: form.id.clone(),
            session_id: form.session_id.clone(),
            questions,
            extra: HashMap::new(),
        },
    })
}

/// Builds the v2 `Form.Reply` answer object from positional UI label arrays.
pub fn build_form_answer(
    plan: &FormPlan,
    answers: &[Vec<String>],
) -> serde_json::Map<String, Value> {
    let mut answer = serde_json::Map::new();
    for (index, field) in plan.fields.iter().enumerate() {
        let picked = answers.get(index).map(Vec::as_slice).unwrap_or(&[]);
        let option_picks: Vec<&String> = picked
            .iter()
            .filter(|label| field.option_values.contains_key(*label))
            .collect();
        let custom_text = picked
            .iter()
            .filter(|label| !field.option_values.contains_key(*label))
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(" ")
            .trim()
            .to_string();

        match field.field_type.as_str() {
            "multiselect" => {
                let mut values: Vec<Value> = option_picks
                    .iter()
                    .filter_map(|label| field.option_values.get(*label))
                    .map(|v| Value::String(value_as_string(v)))
                    .collect();
                if !custom_text.is_empty() {
                    values.push(Value::String(custom_text));
                }
                let out = if !values.is_empty() {
                    Value::Array(values)
                } else if let Some(Value::Array(def)) = &field.default_value {
                    Value::Array(def.clone())
                } else {
                    Value::Array(Vec::new())
                };
                answer.insert(field.key.clone(), out);
            }
            "boolean" => {
                let out = if let Some(first) = option_picks.first() {
                    field
                        .option_values
                        .get(*first)
                        .and_then(Value::as_bool)
                        .unwrap_or(false)
                } else if let Some(Value::Bool(b)) = &field.default_value {
                    *b
                } else {
                    false
                };
                answer.insert(field.key.clone(), Value::Bool(out));
            }
            "number" | "integer" => {
                let raw = if !custom_text.is_empty() {
                    custom_text
                } else if let Some(first) = option_picks.first() {
                    field
                        .option_values
                        .get(*first)
                        .map(value_as_string)
                        .unwrap_or_default()
                } else {
                    String::new()
                };
                if field.field_type == "integer" {
                    if let Ok(parsed) = raw.trim().parse::<i64>() {
                        answer.insert(field.key.clone(), Value::Number(parsed.into()));
                    } else if let Some(Value::Number(def)) = &field.default_value {
                        answer.insert(field.key.clone(), Value::Number(def.clone()));
                    }
                } else if let Ok(parsed) = raw.trim().parse::<f64>()
                    && parsed.is_finite()
                    && let Some(num) = serde_json::Number::from_f64(parsed)
                {
                    answer.insert(field.key.clone(), Value::Number(num));
                } else if let Some(Value::Number(def)) = &field.default_value {
                    answer.insert(field.key.clone(), Value::Number(def.clone()));
                }
            }
            _ => {
                let out = if !custom_text.is_empty() {
                    custom_text
                } else if let Some(first) = option_picks.first() {
                    field
                        .option_values
                        .get(*first)
                        .map(value_as_string)
                        .unwrap_or_default()
                } else if let Some(Value::String(def)) = &field.default_value {
                    def.clone()
                } else {
                    String::new()
                };
                answer.insert(field.key.clone(), Value::String(out));
            }
        }
    }
    answer
}

#[derive(Debug, Deserialize, Default)]
struct V2ListFormsResponse {
    data: Option<Vec<V2Form>>,
}

async fn list_open_code_forms(
    client: &Client,
    target: &OpenCodeServerTarget,
    session_id: &str,
) -> Result<Vec<V2Form>, String> {
    let resp: V2ListFormsResponse = request_open_code(
        client,
        target,
        Method::GET,
        &format!("/api/session/{}/form", urlencoding::encode(session_id)),
        None,
        LIST_TIMEOUT_MS,
    )
    .await?;
    Ok(resp.data.unwrap_or_default())
}

async fn reply_open_code_form(
    client: &Client,
    target: &OpenCodeServerTarget,
    session_id: &str,
    form_id: &str,
    answer: serde_json::Map<String, Value>,
) -> Result<(), String> {
    let body = Value::Object({
        let mut m = serde_json::Map::new();
        m.insert("answer".to_string(), Value::Object(answer));
        m
    });
    request_open_code_raw(
        client,
        target,
        Method::POST,
        &format!(
            "/api/session/{}/form/{}/reply",
            urlencoding::encode(session_id),
            urlencoding::encode(form_id)
        ),
        Some(&body),
        SEND_TIMEOUT_MS,
    )
    .await?;
    Ok(())
}

// ── OpenCode 2 permissions ───────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct V2Permission {
    pub id: String,
    #[serde(rename = "sessionID")]
    pub session_id: String,
    pub action: String,
    #[serde(default)]
    pub resources: Vec<String>,
    #[serde(default)]
    pub save: Option<Vec<String>>,
    #[serde(default)]
    pub metadata: Option<HashMap<String, Value>>,
    #[serde(default)]
    pub message: Option<String>,
}

/// Converts an OpenCode 2 permission object to the legacy board shape.
pub fn permission_to_legacy(permission: &V2Permission) -> OpenCodePermissionRequest {
    OpenCodePermissionRequest {
        id: permission.id.clone(),
        session_id: permission.session_id.clone(),
        permission: permission.action.clone(),
        patterns: permission.resources.clone(),
        metadata: permission.metadata.clone(),
        always: Some(permission.save.clone().unwrap_or_default()),
        extra: HashMap::new(),
    }
}

#[derive(Debug, Deserialize, Default)]
struct V2ListPermissionsResponse {
    data: Option<Vec<V2Permission>>,
}

async fn list_open_code_permissions(
    client: &Client,
    target: &OpenCodeServerTarget,
    session_id: &str,
) -> Result<Vec<V2Permission>, String> {
    let resp: V2ListPermissionsResponse = request_open_code(
        client,
        target,
        Method::GET,
        &format!("/api/session/{}/permission", urlencoding::encode(session_id)),
        None,
        LIST_TIMEOUT_MS,
    )
    .await?;
    Ok(resp.data.unwrap_or_default())
}

async fn reply_open_code_permission(
    client: &Client,
    target: &OpenCodeServerTarget,
    session_id: &str,
    request_id: &str,
    reply: &str,
    message: Option<&str>,
) -> Result<(), String> {
    let body = match message {
        Some(msg) if !msg.is_empty() => serde_json::json!({ "decision": reply, "message": msg }),
        _ => serde_json::json!({ "decision": reply }),
    };
    request_open_code_raw(
        client,
        target,
        Method::POST,
        &format!(
            "/api/session/{}/permission/{}/reply",
            urlencoding::encode(session_id),
            urlencoding::encode(request_id)
        ),
        Some(&body),
        SEND_TIMEOUT_MS,
    )
    .await?;
    Ok(())
}

// ── Server discovery & lifecycle ─────────────────────────────────────────────

#[derive(Debug, Deserialize)]
struct PersistedServeAuth {
    port: u16,
    #[serde(default)]
    username: Option<String>,
    password: String,
}

fn serve_auth_path(app_dir: &Path) -> PathBuf {
    app_dir.join("opencode-serve-auth.json")
}

fn read_serve_auth(app_dir: &Path) -> Option<(u16, OpenCodeAuth)> {
    let raw = std::fs::read_to_string(serve_auth_path(app_dir)).ok()?;
    let parsed: PersistedServeAuth = serde_json::from_str(&raw).ok()?;
    if parsed.password.is_empty() {
        return None;
    }
    let username = parsed
        .username
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_USERNAME.to_string());
    Some((
        parsed.port,
        OpenCodeAuth {
            username,
            password: parsed.password,
        },
    ))
}

fn write_serve_auth(app_dir: &Path, port: u16, auth: &OpenCodeAuth) {
    let path = serve_auth_path(app_dir);
    let json = serde_json::json!({
        "port": port,
        "username": auth.username,
        "password": auth.password,
    });
    if let Ok(formatted) = serde_json::to_string_pretty(&json) {
        let _ = std::fs::write(path, formatted);
    }
}

fn extract_origin(raw_url: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(raw_url).ok()?;
    let scheme = parsed.scheme();
    let host = parsed.host_str()?;
    match parsed.port() {
        Some(port) => Some(format!("{scheme}://{host}:{port}")),
        None => Some(format!("{scheme}://{host}")),
    }
}

async fn resolve_running_server(
    state: &AppState,
    oc: &OpenCodeClientState,
) -> Option<OpenCodeServerTarget> {
    if let Some(ref ov) = state.test_opencode_api {
        let base = ov.base.trim_end_matches('/').to_string();
        {
            let guard = oc.active_target.lock().await;
            if let Some(ref current) = *guard
                && current.base == base
            {
                return Some(current.clone());
            }
        }
        let auth = ov
            .password
            .as_ref()
            .filter(|p| !p.is_empty())
            .map(|p| OpenCodeAuth {
                username: ov.username.clone(),
                password: p.clone(),
            });
        let flavor = detect_open_code_flavor(&oc.client, &base, auth.as_ref(), PROBE_TIMEOUT_MS).await?;
        let target = OpenCodeServerTarget { base, flavor, auth };
        *oc.active_target.lock().await = Some(target.clone());
        return Some(target);
    }

    // Never connect to a developer's real OpenCode daemon in test mode unless
    // PROMPT_PAD_OPENCODE_TEST_API was explicitly provided.
    if state.test_dir.is_some() {
        return None;
    }

    {
        let existing = oc.active_target.lock().await.clone();
        if let Some(mut target) = existing {
            if let Some(flavor) =
                detect_open_code_flavor(&oc.client, &target.base, target.auth.as_ref(), PROBE_TIMEOUT_MS)
                    .await
            {
                target.flavor = flavor;
                *oc.active_target.lock().await = Some(target.clone());
                return Some(target);
            }
            *oc.active_target.lock().await = None;
        }
    }

    let persisted = read_serve_auth(&state.app_dir);
    let service_auth = discover_open_code_service();
    let service_as_auth = service_auth.as_ref().map(|s| OpenCodeAuth {
        username: s.username.clone(),
        password: s.password.clone(),
    });

    let mut attempts: Vec<(String, Option<OpenCodeAuth>)> = Vec::new();
    let mut add = |base: String, auth: Option<OpenCodeAuth>| {
        let pw = auth.as_ref().map(|a| a.password.as_str());
        if !attempts
            .iter()
            .any(|(b, a)| b == &base && a.as_ref().map(|x| x.password.as_str()) == pw)
        {
            attempts.push((base, auth));
        }
    };

    if let Some(ref svc) = service_auth
        && let Some(ref raw_url) = svc.url
        && let Some(origin) = extract_origin(raw_url)
    {
        add(origin.clone(), service_as_auth.clone());
        add(origin, None);
    }
    if let Some((port, ref auth)) = persisted {
        let base = format!("http://127.0.0.1:{port}");
        add(base.clone(), Some(auth.clone()));
        add(base, None);
    }
    for port in [4096_u16, 4097_u16] {
        let base = format!("http://127.0.0.1:{port}");
        add(base.clone(), None);
        if let Some(ref auth) = service_as_auth {
            add(base.clone(), Some(auth.clone()));
        }
        if let Some((_, ref auth)) = persisted {
            add(base, Some(auth.clone()));
        }
    }

    for (base, auth) in attempts {
        if let Some(flavor) =
            detect_open_code_flavor(&oc.client, &base, auth.as_ref(), PROBE_TIMEOUT_MS).await
        {
            let target = OpenCodeServerTarget { base, flavor, auth };
            *oc.active_target.lock().await = Some(target.clone());
            return Some(target);
        }
    }
    None
}

fn configure_command(bin: &str, args: &[&str]) -> tokio::process::Command {
    #[cfg(windows)]
    let mut cmd = if bin == "opencode" {
        let mut c = tokio::process::Command::new("cmd.exe");
        c.arg("/C").arg("opencode");
        c
    } else {
        tokio::process::Command::new(bin)
    };
    #[cfg(not(windows))]
    let mut cmd = tokio::process::Command::new(bin);

    cmd.args(args);
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

async fn open_code_supports_service(oc: &OpenCodeClientState) -> bool {
    *oc.service_support
        .get_or_init(|| async {
            let bin = find_open_code_bin();
            let mut cmd = configure_command(&bin, &["service", "--help"]);
            cmd.stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            let fut = cmd.status();
            matches!(
                tokio::time::timeout(Duration::from_secs(8), fut).await,
                Ok(Ok(status)) if status.success()
            )
        })
        .await
}

async fn start_open_code_service(
    state: &AppState,
    oc: &OpenCodeClientState,
) -> Option<OpenCodeServerTarget> {
    if state.test_opencode_api.is_some()
        || std::env::var("PROMPT_PAD_DISABLE_SERVICE_START").as_deref() == Ok("1")
    {
        return None;
    }
    if !open_code_supports_service(oc).await {
        return None;
    }
    if !oc.service_attempted.swap(true, Ordering::SeqCst) {
        let bin = find_open_code_bin();
        let mut cmd = configure_command(&bin, &["service", "start"]);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if cmd.spawn().is_err() {
            return None;
        }
    }
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        if let Some(target) = resolve_running_server(state, oc).await {
            return Some(target);
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    None
}

async fn spawn_open_code_server(
    state: &AppState,
    oc: &OpenCodeClientState,
) -> Result<OpenCodeServerTarget, String> {
    let password = uuid::Uuid::new_v4().simple().to_string();
    let auth = OpenCodeAuth {
        username: DEFAULT_USERNAME.to_string(),
        password: password.clone(),
    };
    let bin = find_open_code_bin();
    let mut cmd = configure_command(&bin, &["serve", "--port", "0", "--hostname", "127.0.0.1"]);
    cmd.env("OPENCODE_SERVER_PASSWORD", &password)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

    let mut child = cmd
        .spawn()
        .map_err(|_| "OpenCode server did not start (is opencode on PATH?)".to_string())?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "OpenCode server did not start (is opencode on PATH?)".to_string())?;

    let re = Regex::new(r"listening on http://127\.0\.0\.1:(\d+)").unwrap();
    let mut reader = BufReader::new(stdout).lines();
    let deadline = Instant::now() + Duration::from_secs(60);

    while Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(Instant::now());
        match tokio::time::timeout(remaining, reader.next_line()).await {
            Ok(Ok(Some(line))) => {
                if let Some(caps) = re.captures(&line)
                    && let Ok(port) = caps[1].parse::<u16>()
                {
                    let base = format!("http://127.0.0.1:{port}");
                    let flavor =
                        detect_open_code_flavor(&oc.client, &base, Some(&auth), PROBE_TIMEOUT_MS)
                            .await
                            .unwrap_or(OpenCodeFlavor::V1);
                    write_serve_auth(&state.app_dir, port, &auth);
                    let target = OpenCodeServerTarget {
                        base,
                        flavor,
                        auth: Some(auth),
                    };
                    *oc.active_target.lock().await = Some(target.clone());
                    return Ok(target);
                }
            }
            Ok(Ok(None)) | Ok(Err(_)) => break,
            Err(_) => break,
        }
    }

    Err("OpenCode server did not start (is opencode on PATH?)".to_string())
}

/// Ensures an OpenCode server target is running and reachable, starting the
/// OpenCode 2 service or OpenCode 1 `serve` process if needed.
pub async fn ensure_open_code_service(state: &AppState) -> Result<OpenCodeServerTarget, String> {
    ensure_open_code_service_with(state, global_state()).await
}

async fn ensure_open_code_service_with(
    state: &AppState,
    oc: &OpenCodeClientState,
) -> Result<OpenCodeServerTarget, String> {
    if let Some(running) = resolve_running_server(state, oc).await {
        return Ok(running);
    }
    if state.test_opencode_api.is_some() {
        return Err("Test OpenCode API server is unreachable".to_string());
    }
    if state.test_dir.is_some() {
        return Err("OpenCode service is disabled in test mode".to_string());
    }
    if open_code_supports_service(oc).await {
        if let Some(service) = start_open_code_service(state, oc).await {
            return Ok(service);
        }
        return Err("OpenCode service did not start. Run \"opencode\" once, then retry.".to_string());
    }
    spawn_open_code_server(state, oc).await
}

/// Creates a shared OpenCode session and delivers the initial prompt.
/// Returns the session id even if prompt delivery fails so the caller can still
/// open the terminal UI.
pub async fn create_shared_session(
    state: &AppState,
    title: &str,
    prompt: &str,
    directory: &str,
    model: Option<&str>,
) -> Result<CreatedSharedSession, String> {
    create_shared_session_with(state, global_state(), title, prompt, directory, model).await
}

async fn create_shared_session_with(
    state: &AppState,
    oc: &OpenCodeClientState,
    title: &str,
    prompt: &str,
    directory: &str,
    model: Option<&str>,
) -> Result<CreatedSharedSession, String> {
    let target = ensure_open_code_service_with(state, oc).await?;
    let id = create_open_code_session(&oc.client, &target, title, directory, model).await?;
    let password = target.auth.as_ref().map(|a| a.password.clone());
    match send_open_code_prompt(&oc.client, &target, &id, prompt, model).await {
        Ok(()) => Ok(CreatedSharedSession {
            id,
            prompt_sent: true,
            error: None,
            flavor: target.flavor,
            server_url: target.base,
            password,
        }),
        Err(err) => Ok(CreatedSharedSession {
            id,
            prompt_sent: false,
            error: Some(err),
            flavor: target.flavor,
            server_url: target.base,
            password,
        }),
    }
}

// ── Lightweight OpenCode DB candidate & title reader ─────────────────────────
// Reads active/recent sessions directly from opencode.db so opencode_api.rs
// compiles and operates independently of opencode_sessions.rs.

fn find_open_code_db_path(test_dir: Option<&Path>) -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("PROMPT_PAD_OPENCODE_DB")
        && !explicit.trim().is_empty()
    {
        let p = PathBuf::from(explicit);
        if p.exists() {
            return Some(p);
        }
    }
    if let Some(dir) = test_dir {
        let p = dir.join("opencode.db");
        return p.exists().then_some(p);
    }
    let home = dirs::home_dir()?;
    let xdg_data = std::env::var("XDG_DATA_HOME")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".local").join("share"));
    let mut candidates = vec![xdg_data.join("opencode").join("opencode.db")];
    if let Ok(appdata) = std::env::var("APPDATA")
        && !appdata.is_empty()
    {
        candidates.push(PathBuf::from(appdata).join("opencode").join("opencode.db"));
    }
    candidates.push(
        home.join("Library")
            .join("Application Support")
            .join("opencode")
            .join("opencode.db"),
    );
    candidates.into_iter().find(|p| p.exists())
}

fn open_db_readonly(path: &Path) -> Option<Connection> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    let _ = conn.busy_timeout(Duration::from_millis(1000));
    Some(conn)
}

fn existing_tables(conn: &Connection) -> HashSet<String> {
    let mut set = HashSet::new();
    let Ok(mut stmt) = conn.prepare("SELECT name FROM sqlite_master WHERE type = 'table'") else {
        return set;
    };
    if let Ok(rows) = stmt.query_map([], |row| row.get::<_, String>(0)) {
        for name in rows.flatten() {
            set.insert(name);
        }
    }
    set
}

fn table_columns(conn: &Connection, table: &str) -> HashSet<String> {
    let mut set = HashSet::new();
    let Ok(mut stmt) = conn.prepare(&format!("PRAGMA table_info(\"{table}\")")) else {
        return set;
    };
    if let Ok(rows) = stmt.query_map([], |row| row.get::<_, String>(1)) {
        for name in rows.flatten() {
            set.insert(name);
        }
    }
    set
}

fn lookup_session_title(state: &AppState, session_id: &str) -> Option<String> {
    let db_path = find_open_code_db_path(state.test_dir.as_deref())?;
    let conn = open_db_readonly(&db_path)?;
    let tables = existing_tables(&conn);
    if tables.contains("session_v2")
        && let Ok(title) = conn.query_row(
            "SELECT COALESCE(NULLIF(title, ''), NULLIF(slug, ''), id) FROM session_v2 WHERE id = ?1",
            [session_id],
            |row| row.get::<_, String>(0),
        )
    {
        return Some(title);
    }
    if tables.contains("session")
        && let Ok(title) = conn.query_row(
            "SELECT COALESCE(NULLIF(title, ''), id) FROM session WHERE id = ?1",
            [session_id],
            |row| row.get::<_, String>(0),
        )
    {
        return Some(title);
    }
    None
}

fn read_candidate_v2_session_ids(state: &AppState) -> Vec<String> {
    let Some(db_path) = find_open_code_db_path(state.test_dir.as_deref()) else {
        return Vec::new();
    };
    let Some(conn) = open_db_readonly(&db_path) else {
        return Vec::new();
    };
    let tables = existing_tables(&conn);
    let now_ms = chrono::Utc::now().timestamp_millis();
    let mut candidates: Vec<(String, i64)> = Vec::new();
    let mut seen = HashSet::new();

    if tables.contains("session_v2") && tables.contains("session_message") {
        let cols = table_columns(&conn, "session_v2");
        let archived_col = if cols.contains("time_archived") {
            "time_archived"
        } else {
            "NULL AS time_archived"
        };
        let query = format!(
            "SELECT id, time_created, time_updated, {archived_col} FROM session_v2 ORDER BY time_created DESC, id LIMIT 400"
        );
        if let Ok(mut stmt) = conn.prepare(&query)
            && let Ok(mut msg_stmt) = conn.prepare(
                "SELECT type, data, time_created FROM session_message WHERE session_id = ?1 AND type NOT IN ('compaction', 'system') ORDER BY time_created DESC, seq DESC LIMIT 1",
            )
            && let Ok(rows) = stmt.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, Option<i64>>(2)?.unwrap_or(0),
                    row.get::<_, Option<i64>>(3)?,
                ))
            })
        {
            for (id, created, updated, archived) in rows.flatten() {
                if archived.is_some() || !seen.insert(id.clone()) {
                    continue;
                }
                let last_msg = msg_stmt
                    .query_row([&id], |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, i64>(2)?,
                        ))
                    })
                    .ok();
                let (terminal, updated_at) = if let Some((msg_type, data_raw, _msg_created)) = last_msg {
                    let data: Value = serde_json::from_str(&data_raw).unwrap_or(Value::Null);
                    let finish = data.get("finish").and_then(Value::as_str).unwrap_or("");
                    let completed_num = data
                        .get("time")
                        .and_then(|t| t.get("completed"))
                        .and_then(Value::as_i64);
                    let created_num = data
                        .get("time")
                        .and_then(|t| t.get("created"))
                        .and_then(Value::as_i64)
                        .unwrap_or(0);
                    let has_error = data.get("error").is_some_and(|v| !v.is_null());
                    let is_terminal = msg_type == "idle"
                        || (msg_type == "assistant"
                            && (has_error
                                || (completed_num.is_some()
                                    && matches!(finish, "stop" | "length" | "content-filter"))));
                    let max_upd = created
                        .max(updated)
                        .max(created_num)
                        .max(completed_num.unwrap_or(0));
                    (is_terminal, max_upd)
                } else {
                    (false, created.max(updated))
                };
                if !terminal && now_ms - updated_at < 15 * 60 * 1000 {
                    candidates.push((id, updated_at));
                }
            }
        }
    }

    if tables.contains("session") && tables.contains("message") {
        let cols = table_columns(&conn, "session");
        let where_clause = if cols.contains("time_archived") {
            "WHERE s.time_archived IS NULL"
        } else {
            ""
        };
        let query = format!(
            "SELECT s.id, s.time_created, s.time_updated, m.time_updated, m.data \
             FROM session s LEFT JOIN message m ON m.id = (\
               SELECT id FROM message WHERE session_id = s.id ORDER BY time_created DESC, id DESC LIMIT 1\
             ) {where_clause} ORDER BY s.time_created DESC, s.id"
        );
        if let Ok(mut stmt) = conn.prepare(&query)
            && let Ok(rows) = stmt.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, Option<i64>>(2)?.unwrap_or(0),
                    row.get::<_, Option<i64>>(3)?,
                    row.get::<_, Option<String>>(4)?,
                ))
            })
        {
            for (id, created, updated, msg_updated, data_opt) in rows.flatten() {
                if !seen.insert(id.clone()) {
                    continue;
                }
                let data: Value = data_opt
                    .as_deref()
                    .and_then(|s| serde_json::from_str(s).ok())
                    .unwrap_or(Value::Null);
                let role = data.get("role").and_then(Value::as_str).unwrap_or("");
                let has_error = data.get("error").is_some_and(|v| !v.is_null());
                let finish = data.get("finish").and_then(Value::as_str).unwrap_or("");
                let completed_num = data
                    .get("time")
                    .and_then(|t| t.get("completed"))
                    .and_then(Value::as_i64);
                let is_terminal = role == "assistant"
                    && (has_error
                        || (completed_num.is_some()
                            && matches!(finish, "stop" | "length" | "content-filter")));
                let updated_at = msg_updated.unwrap_or(created).max(updated);
                if !is_terminal && now_ms - updated_at < 15 * 60 * 1000 {
                    candidates.push((id, updated_at));
                }
            }
        }
    }

    candidates.sort_by(|a, b| b.1.cmp(&a.1));
    candidates.truncate(24);
    candidates.into_iter().map(|(id, _)| id).collect()
}

// ── Public API & Tauri commands ──────────────────────────────────────────────

/// Sends a message into a live OpenCode session via the shared server.
pub async fn send_to_session(
    state: &AppState,
    session_id: &str,
    text: &str,
) -> Result<SendMessageResult, String> {
    send_to_session_with(state, global_state(), session_id, text).await
}

async fn send_to_session_with(
    state: &AppState,
    oc: &OpenCodeClientState,
    session_id: &str,
    text: &str,
) -> Result<SendMessageResult, String> {
    if state.test_dir.is_some() && state.test_opencode_api.is_none() {
        return Err("Sessions sending is disabled in test mode".to_string());
    }
    let session_id = session_id.trim();
    let text = text.trim();
    if session_id.is_empty()
        || session_id.len() > 256
        || text.is_empty()
        || text.len() > 20_000
    {
        return Err("Invalid message".to_string());
    }
    let target = ensure_open_code_service_with(state, oc).await?;
    send_open_code_prompt(&oc.client, &target, session_id, text, None).await?;
    let title = lookup_session_title(state, session_id).unwrap_or_else(|| session_id.to_string());
    Ok(SendMessageResult {
        id: session_id.to_string(),
        title,
        created: false,
        extra: HashMap::new(),
    })
}

/// Lists pending permission and question requests from the running OpenCode server.
pub async fn list_interactions(state: &AppState) -> OpenCodeInteractions {
    list_interactions_with(state, global_state()).await
}

async fn list_interactions_with(
    state: &AppState,
    oc: &OpenCodeClientState,
) -> OpenCodeInteractions {
    if state.test_dir.is_some() && state.test_opencode_api.is_none() {
        return OpenCodeInteractions::default();
    }
    let Some(target) = resolve_running_server(state, oc).await else {
        return OpenCodeInteractions::default();
    };

    if target.flavor == OpenCodeFlavor::V2 {
        let candidate_ids = read_candidate_v2_session_ids(state);
        if candidate_ids.is_empty() {
            return OpenCodeInteractions::default();
        }
        let mut permissions = Vec::new();
        let mut questions = Vec::new();
        let mut next_permissions = HashMap::new();
        let mut next_forms = HashMap::new();

        let futures = candidate_ids.into_iter().map(|sid| {
            let client = oc.client.clone();
            let tgt = target.clone();
            async move {
                let (perms, forms) = tokio::join!(
                    list_open_code_permissions(&client, &tgt, &sid),
                    list_open_code_forms(&client, &tgt, &sid)
                );
                (sid, perms.unwrap_or_default(), forms.unwrap_or_default())
            }
        });

        let results = futures_join_all(futures).await;
        for (sid, perms, forms) in results {
            for perm in perms {
                if perm.id.is_empty() {
                    continue;
                }
                next_permissions.insert(perm.id.clone(), sid.clone());
                permissions.push(permission_to_legacy(&perm));
            }
            for form in forms {
                if form.id.is_empty() {
                    continue;
                }
                if let Some(plan) = form_to_question_plan(&form) {
                    questions.push(plan.question.clone());
                    next_forms.insert(form.id.clone(), plan);
                }
            }
        }

        if let Ok(mut guard) = oc.pending_permissions.lock() {
            *guard = next_permissions;
        }
        if let Ok(mut guard) = oc.pending_forms.lock() {
            *guard = next_forms;
        }
        return OpenCodeInteractions {
            permissions,
            questions,
            extra: HashMap::new(),
        };
    }

    let (perms_res, ques_res) = tokio::join!(
        request_open_code::<Vec<OpenCodePermissionRequest>>(
            &oc.client,
            &target,
            Method::GET,
            "/permission",
            None,
            SEND_TIMEOUT_MS,
        ),
        request_open_code::<Vec<OpenCodeQuestionRequest>>(
            &oc.client,
            &target,
            Method::GET,
            "/question",
            None,
            SEND_TIMEOUT_MS,
        )
    );
    OpenCodeInteractions {
        permissions: perms_res.unwrap_or_default(),
        questions: ques_res.unwrap_or_default(),
        extra: HashMap::new(),
    }
}

async fn futures_join_all<I, F, T>(iter: I) -> Vec<T>
where
    I: IntoIterator<Item = F>,
    F: std::future::Future<Output = T> + Send + 'static,
    T: Send + 'static,
{
    let handles: Vec<_> = iter.into_iter().map(tokio::spawn).collect();
    let mut out = Vec::with_capacity(handles.len());
    for handle in handles {
        if let Ok(val) = handle.await {
            out.push(val);
        }
    }
    out
}

/// Replies to a pending permission request on the OpenCode server.
pub async fn reply_permission(
    state: &AppState,
    request_id: &str,
    reply: &str,
    message: Option<&str>,
) -> Result<(), String> {
    reply_permission_with(state, global_state(), request_id, reply, message).await
}

async fn reply_permission_with(
    state: &AppState,
    oc: &OpenCodeClientState,
    request_id: &str,
    reply: &str,
    message: Option<&str>,
) -> Result<(), String> {
    if state.test_dir.is_some() && state.test_opencode_api.is_none() {
        return Err("Sessions replies are disabled in test mode".to_string());
    }
    let valid_id = Regex::new(r"^per_[A-Za-z0-9_-]+$").unwrap();
    if request_id.len() > 256 || !valid_id.is_match(request_id) {
        return Err("Invalid permission request".to_string());
    }
    if !matches!(reply, "once" | "always" | "reject") {
        return Err("Invalid permission reply".to_string());
    }
    let msg_trimmed = message
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(2000).collect::<String>());

    let target = ensure_open_code_service_with(state, oc).await?;
    if target.flavor == OpenCodeFlavor::V2 {
        let session_id = oc
            .pending_permissions
            .lock()
            .ok()
            .and_then(|g| g.get(request_id).cloned())
            .ok_or_else(|| "Permission request expired; refresh the sessions board.".to_string())?;
        reply_open_code_permission(
            &oc.client,
            &target,
            &session_id,
            request_id,
            reply,
            msg_trimmed.as_deref(),
        )
        .await?;
        if let Ok(mut guard) = oc.pending_permissions.lock() {
            guard.remove(request_id);
        }
        return Ok(());
    }

    let body = match msg_trimmed {
        Some(ref msg) => serde_json::json!({ "reply": reply, "message": msg }),
        None => serde_json::json!({ "reply": reply }),
    };
    request_open_code_raw(
        &oc.client,
        &target,
        Method::POST,
        &format!("/permission/{}/reply", urlencoding::encode(request_id)),
        Some(&body),
        SEND_TIMEOUT_MS,
    )
    .await?;
    Ok(())
}

/// Replies to a pending question or v2 form on the OpenCode server.
pub async fn reply_question(
    state: &AppState,
    request_id: &str,
    answers: Vec<Vec<String>>,
) -> Result<(), String> {
    reply_question_with(state, global_state(), request_id, answers).await
}

async fn reply_question_with(
    state: &AppState,
    oc: &OpenCodeClientState,
    request_id: &str,
    answers: Vec<Vec<String>>,
) -> Result<(), String> {
    if state.test_dir.is_some() && state.test_opencode_api.is_none() {
        return Err("Sessions replies are disabled in test mode".to_string());
    }
    let valid_id = Regex::new(r"^(que|frm|form)_[A-Za-z0-9_-]+$").unwrap();
    if request_id.len() > 256 || !valid_id.is_match(request_id) {
        return Err("Invalid question request".to_string());
    }
    let normalized: Vec<Vec<String>> = answers
        .into_iter()
        .map(|row| {
            row.into_iter()
                .map(|item| item.chars().take(500).collect::<String>())
                .collect()
        })
        .collect();

    let target = ensure_open_code_service_with(state, oc).await?;
    if target.flavor == OpenCodeFlavor::V2 {
        let plan = oc
            .pending_forms
            .lock()
            .ok()
            .and_then(|g| g.get(request_id).cloned())
            .ok_or_else(|| "Question expired; refresh the sessions board.".to_string())?;
        let answer = build_form_answer(&plan, &normalized);
        reply_open_code_form(&oc.client, &target, &plan.form.session_id, request_id, answer).await?;
        if let Ok(mut guard) = oc.pending_forms.lock() {
            guard.remove(request_id);
        }
        return Ok(());
    }

    let body = serde_json::json!({ "answers": normalized });
    request_open_code_raw(
        &oc.client,
        &target,
        Method::POST,
        &format!("/question/{}/reply", urlencoding::encode(request_id)),
        Some(&body),
        SEND_TIMEOUT_MS,
    )
    .await?;
    Ok(())
}

#[tauri::command]
pub async fn opencode_sessions_send(
    state: tauri::State<'_, AppState>,
    session_id: String,
    text: String,
) -> Result<SendMessageResult, String> {
    send_to_session(&state, &session_id, &text).await
}

#[tauri::command]
pub async fn opencode_interactions_list(
    state: tauri::State<'_, AppState>,
) -> Result<OpenCodeInteractions, String> {
    Ok(list_interactions(&state).await)
}

#[tauri::command]
pub async fn opencode_interactions_permission_reply(
    state: tauri::State<'_, AppState>,
    request_id: String,
    reply: String,
    message: Option<String>,
) -> Result<(), String> {
    reply_permission(&state, &request_id, &reply, message.as_deref()).await
}

#[tauri::command]
pub async fn opencode_interactions_question_reply(
    state: tauri::State<'_, AppState>,
    request_id: String,
    answers: Vec<Vec<String>>,
) -> Result<(), String> {
    reply_question(&state, &request_id, answers).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app_state::{ModelCaches, OpenCodeServerOverride};
    use axum::extract::{Path as AxumPath, State as AxumState};
    use axum::http::StatusCode;
    use axum::routing::{get, post};
    use axum::{Json, Router};
    use std::sync::Arc;
    use tokio::sync::Mutex as TokioMutex;

    fn test_app_state(dir: PathBuf, override_api: Option<OpenCodeServerOverride>) -> AppState {
        AppState {
            test_dir: Some(dir.clone()),
            test_opencode_api: override_api,
            app_dir: dir.clone(),
            prompts_dir: dir.join("prompts"),
            use_one_drive: AtomicBool::new(false),
            model_caches: Mutex::new(ModelCaches::default()),
            test_notifications: Mutex::new(Vec::new()),
        }
    }

    #[test]
    fn resolve_open_code_launch_model_falls_back_from_stale_model() {
        let available = vec![
            DEFAULT_OPENCODE_MODEL.to_string(),
            "opencode/glm-5.3-flash".to_string(),
        ];
        assert_eq!(
            resolve_open_code_launch_model("opencode/minimax-m2.5-free", &available),
            DEFAULT_OPENCODE_MODEL
        );
        assert_eq!(
            resolve_open_code_launch_model("opencode/glm-5.3-flash", &available),
            "opencode/glm-5.3-flash"
        );
        assert_eq!(
            resolve_open_code_launch_model("opencode/minimax-m2.5-free", &[]),
            "opencode/minimax-m2.5-free"
        );
        assert_eq!(
            resolve_open_code_launch_model("   ", &available),
            DEFAULT_OPENCODE_MODEL
        );
    }

    #[test]
    fn parse_model_ref_handles_provider_model_and_variant() {
        assert_eq!(
            parse_model_ref("opencode/deepseek-v4.1-flash-free"),
            Some(ModelRef {
                provider_id: "opencode".to_string(),
                id: "deepseek-v4.1-flash-free".to_string(),
                variant: None,
            })
        );
        assert_eq!(
            parse_model_ref("opencode/claude-4#high"),
            Some(ModelRef {
                provider_id: "opencode".to_string(),
                id: "claude-4".to_string(),
                variant: Some("high".to_string()),
            })
        );
        assert_eq!(parse_model_ref("invalid"), None);
        assert_eq!(parse_model_ref("/missing-provider"), None);
        assert_eq!(parse_model_ref("missing-model/"), None);
    }

    #[test]
    fn discover_open_code_service_checks_state_config_and_appdata() {
        let tmp = std::env::temp_dir().join(format!("pp-oc-svc-{}", uuid::Uuid::new_v4()));
        let state_home = tmp.join("state");
        let config_home = tmp.join("config");
        let appdata = tmp.join("appdata");
        std::fs::create_dir_all(config_home.join("opencode")).unwrap();
        std::fs::write(
            config_home.join("opencode").join("service.json"),
            r#"{"password":"secret-pw","url":"http://127.0.0.1:4096"}"#,
        )
        .unwrap();

        let svc = discover_open_code_service_from(&state_home, &config_home, Some(&appdata))
            .expect("should find config service.json");
        assert_eq!(svc.username, "opencode");
        assert_eq!(svc.password, "secret-pw");
        assert_eq!(svc.url.as_deref(), Some("http://127.0.0.1:4096"));

        std::fs::create_dir_all(state_home.join("opencode")).unwrap();
        std::fs::write(
            state_home.join("opencode").join("service.json"),
            r#"{"username":"custom","password":"v2-pw","url":"http://127.0.0.1:4099"}"#,
        )
        .unwrap();
        let svc2 = discover_open_code_service_from(&state_home, &config_home, Some(&appdata))
            .expect("state_home should take priority over config_home");
        assert_eq!(svc2.username, "custom");
        assert_eq!(svc2.password, "v2-pw");
        assert_eq!(svc2.url.as_deref(), Some("http://127.0.0.1:4099"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn v2_form_to_question_plan_and_answer_mapping() {
        let form = V2Form {
            id: "frm_1".to_string(),
            session_id: "ses_fake".to_string(),
            title: "Storage choice".to_string(),
            fields: vec![
                V2FormField {
                    key: "db".to_string(),
                    field_type: "string".to_string(),
                    title: Some("Which database?".to_string()),
                    description: Some("Pick one".to_string()),
                    options: Some(vec![
                        V2FormOption {
                            value: Value::String("pg".to_string()),
                            label: "Postgres".to_string(),
                            description: Some("Relational".to_string()),
                        },
                        V2FormOption {
                            value: Value::String("mongo".to_string()),
                            label: "Mongo".to_string(),
                            description: None,
                        },
                    ]),
                    custom: Some(true),
                    required: None,
                    hidden: None,
                    default: None,
                },
                V2FormField {
                    key: "extras".to_string(),
                    field_type: "multiselect".to_string(),
                    title: Some("Extras".to_string()),
                    description: None,
                    options: Some(vec![
                        V2FormOption {
                            value: Value::String("a".to_string()),
                            label: "Alpha".to_string(),
                            description: None,
                        },
                        V2FormOption {
                            value: Value::String("b".to_string()),
                            label: "Beta".to_string(),
                            description: None,
                        },
                    ]),
                    custom: None,
                    required: None,
                    hidden: None,
                    default: None,
                },
                V2FormField {
                    key: "confirm".to_string(),
                    field_type: "boolean".to_string(),
                    title: Some("Confirm?".to_string()),
                    description: None,
                    options: None,
                    custom: None,
                    required: None,
                    hidden: None,
                    default: Some(Value::Bool(false)),
                },
            ],
        };

        let plan = form_to_question_plan(&form).expect("plan should build");
        assert_eq!(plan.question.questions.len(), 3);
        assert_eq!(plan.question.questions[0].header, "Which database?");
        assert_eq!(plan.question.questions[0].custom, Some(true));
        assert_eq!(plan.question.questions[1].multiple, Some(true));

        let answer = build_form_answer(
            &plan,
            &[
                vec!["Postgres".to_string()],
                vec!["Alpha".to_string(), "Beta".to_string()],
                vec!["Yes".to_string()],
            ],
        );
        assert_eq!(answer.get("db"), Some(&Value::String("pg".to_string())));
        assert_eq!(
            answer.get("extras"),
            Some(&serde_json::json!(["a", "b"]))
        );
        assert_eq!(answer.get("confirm"), Some(&Value::Bool(true)));
    }

    #[derive(Default)]
    struct MockServerLog {
        calls: Vec<(String, String, Value)>,
    }

    async fn spawn_mock_v2_server() -> (String, Arc<TokioMutex<MockServerLog>>) {
        let log = Arc::new(TokioMutex::new(MockServerLog::default()));
        let app = Router::new()
            .route(
                "/api/session",
                get(|| async { Json(serde_json::json!({ "data": [] })) }).post({
                    let log = log.clone();
                    move |Json(body): Json<Value>| {
                        let log = log.clone();
                        async move {
                            log.lock().await.calls.push((
                                "POST".to_string(),
                                "/api/session".to_string(),
                                body,
                            ));
                            Json(serde_json::json!({ "data": { "id": "ses_created_by_pad" } }))
                        }
                    }
                }),
            )
            .route(
                "/api/session/{id}/prompt",
                post(
                    |AxumPath(id): AxumPath<String>,
                     AxumState(log): AxumState<Arc<TokioMutex<MockServerLog>>>,
                     Json(body): Json<Value>| async move {
                        log.lock().await.calls.push((
                            "POST".to_string(),
                            format!("/api/session/{id}/prompt"),
                            body,
                        ));
                        Json(serde_json::json!({ "data": { "id": "msg_1" } }))
                    },
                ),
            )
            .route(
                "/api/session/{id}/permission",
                get(|AxumPath(id): AxumPath<String>| async move {
                    if id == "ses_fake" {
                        Json(serde_json::json!({
                            "data": [{
                                "id": "per_1",
                                "sessionID": "ses_fake",
                                "action": "bash",
                                "resources": ["rm -rf build"],
                                "save": ["bash"]
                            }]
                        }))
                    } else {
                        Json(serde_json::json!({ "data": [] }))
                    }
                }),
            )
            .route(
                "/api/session/{id}/form",
                get(|AxumPath(id): AxumPath<String>| async move {
                    if id == "ses_fake" {
                        Json(serde_json::json!({
                            "data": [{
                                "id": "frm_1",
                                "sessionID": "ses_fake",
                                "title": "Storage",
                                "fields": [{
                                    "key": "db",
                                    "type": "string",
                                    "title": "Database",
                                    "options": [{ "value": "pg", "label": "Postgres" }]
                                }]
                            }]
                        }))
                    } else {
                        Json(serde_json::json!({ "data": [] }))
                    }
                }),
            )
            .route(
                "/api/session/{id}/permission/{rid}/reply",
                post(
                    |AxumPath((id, rid)): AxumPath<(String, String)>,
                     AxumState(log): AxumState<Arc<TokioMutex<MockServerLog>>>,
                     Json(body): Json<Value>| async move {
                        log.lock().await.calls.push((
                            "POST".to_string(),
                            format!("/api/session/{id}/permission/{rid}/reply"),
                            body,
                        ));
                        StatusCode::NO_CONTENT
                    },
                ),
            )
            .route(
                "/api/session/{id}/form/{fid}/reply",
                post(
                    |AxumPath((id, fid)): AxumPath<(String, String)>,
                     AxumState(log): AxumState<Arc<TokioMutex<MockServerLog>>>,
                     Json(body): Json<Value>| async move {
                        log.lock().await.calls.push((
                            "POST".to_string(),
                            format!("/api/session/{id}/form/{fid}/reply"),
                            body,
                        ));
                        StatusCode::NO_CONTENT
                    },
                ),
            )
            .with_state(log.clone());

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://127.0.0.1:{}", addr.port()), log)
    }

    async fn spawn_mock_v1_server() -> (String, Arc<TokioMutex<MockServerLog>>) {
        let log = Arc::new(TokioMutex::new(MockServerLog::default()));
        let app = Router::new()
            .route(
                "/session",
                get(|| async { Json(serde_json::json!([])) }).post({
                    let log = log.clone();
                    move |Json(body): Json<Value>| {
                        let log = log.clone();
                        async move {
                            log.lock().await.calls.push((
                                "POST".to_string(),
                                "/session".to_string(),
                                body,
                            ));
                            Json(serde_json::json!({ "id": "ses_v1_created" }))
                        }
                    }
                }),
            )
            .route(
                "/session/{id}/prompt_async",
                post(
                    |AxumPath(id): AxumPath<String>,
                     AxumState(log): AxumState<Arc<TokioMutex<MockServerLog>>>,
                     Json(body): Json<Value>| async move {
                        log.lock().await.calls.push((
                            "POST".to_string(),
                            format!("/session/{id}/prompt_async"),
                            body,
                        ));
                        Json(serde_json::json!({}))
                    },
                ),
            )
            .route(
                "/permission",
                get(|| async {
                    Json(serde_json::json!([{
                        "id": "per_v1",
                        "sessionID": "ses_fake",
                        "permission": "bash",
                        "patterns": ["ls"]
                    }]))
                }),
            )
            .route(
                "/question",
                get(|| async {
                    Json(serde_json::json!([{
                        "id": "que_1",
                        "sessionID": "ses_fake",
                        "questions": [{
                            "question": "Which?",
                            "header": "Pick",
                            "options": [{ "label": "One", "description": "" }],
                            "custom": true
                        }]
                    }]))
                }),
            )
            .route(
                "/permission/{rid}/reply",
                post(
                    |AxumPath(rid): AxumPath<String>,
                     AxumState(log): AxumState<Arc<TokioMutex<MockServerLog>>>,
                     Json(body): Json<Value>| async move {
                        log.lock().await.calls.push((
                            "POST".to_string(),
                            format!("/permission/{rid}/reply"),
                            body,
                        ));
                        StatusCode::OK
                    },
                ),
            )
            .route(
                "/question/{qid}/reply",
                post(
                    |AxumPath(qid): AxumPath<String>,
                     AxumState(log): AxumState<Arc<TokioMutex<MockServerLog>>>,
                     Json(body): Json<Value>| async move {
                        log.lock().await.calls.push((
                            "POST".to_string(),
                            format!("/question/{qid}/reply"),
                            body,
                        ));
                        StatusCode::OK
                    },
                ),
            )
            .with_state(log.clone());

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://127.0.0.1:{}", addr.port()), log)
    }

    fn seed_v2_db(dir: &Path) {
        let now = chrono::Utc::now().timestamp_millis();
        let conn = Connection::open(dir.join("opencode.db")).unwrap();
        conn.execute_batch(
            "CREATE TABLE session_v2 (id TEXT PRIMARY KEY, slug TEXT, title TEXT, directory TEXT, parent_id TEXT,
               agent TEXT, model TEXT, time_created INTEGER, time_updated INTEGER, time_idle INTEGER, time_archived INTEGER);
             CREATE TABLE session_message (id TEXT PRIMARY KEY, session_id TEXT, type TEXT, data TEXT, time_created INTEGER, seq INTEGER);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session_v2 VALUES (?1, 'slug', 'Live v2 session', 'C:\\v2', NULL, 'build', NULL, ?2, ?3, NULL, NULL)",
            rusqlite::params!["ses_fake", now - 5000, now],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session_message VALUES ('m1', 'ses_fake', 'user', '{\"text\":\"go\"}', ?1, 1)",
            [now - 1000],
        )
        .unwrap();
    }

    #[tokio::test]
    async fn v2_api_flow_send_list_and_reply() {
        let tmp = std::env::temp_dir().join(format!("pp-oc-v2-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        seed_v2_db(&tmp);

        let (url, log) = spawn_mock_v2_server().await;
        let state = test_app_state(
            tmp.clone(),
            Some(OpenCodeServerOverride {
                base: url,
                username: "opencode".to_string(),
                password: None,
            }),
        );
        let oc = OpenCodeClientState::new();

        let created = create_shared_session_with(
            &state,
            &oc,
            "My title",
            "Prompt text",
            "C:\\proj",
            Some("opencode/deepseek-v4.1-flash-free"),
        )
        .await
        .unwrap();
        assert_eq!(created.id, "ses_created_by_pad");
        assert!(created.prompt_sent);
        assert_eq!(created.flavor, OpenCodeFlavor::V2);

        let sent = send_to_session_with(&state, &oc, "ses_fake", "ship it")
            .await
            .unwrap();
        assert_eq!(sent.id, "ses_fake");
        assert_eq!(sent.title, "Live v2 session");

        let interactions = list_interactions_with(&state, &oc).await;
        assert_eq!(interactions.permissions.len(), 1);
        assert_eq!(interactions.permissions[0].id, "per_1");
        assert_eq!(interactions.questions.len(), 1);
        assert_eq!(interactions.questions[0].id, "frm_1");

        reply_permission_with(&state, &oc, "per_1", "always", None)
            .await
            .unwrap();
        reply_question_with(&state, &oc, "frm_1", vec![vec!["Postgres".to_string()]])
            .await
            .unwrap();

        let calls = &log.lock().await.calls;
        assert!(calls.iter().any(|(m, p, b)| {
            m == "POST"
                && p == "/api/session/ses_fake/prompt"
                && b == &serde_json::json!({ "text": "ship it", "delivery": "steer" })
        }));
        assert!(calls.iter().any(|(m, p, b)| {
            m == "POST"
                && p == "/api/session/ses_fake/permission/per_1/reply"
                && b == &serde_json::json!({ "decision": "always" })
        }));
        assert!(calls.iter().any(|(m, p, b)| {
            m == "POST"
                && p == "/api/session/ses_fake/form/frm_1/reply"
                && b == &serde_json::json!({ "answer": { "db": "pg" } })
        }));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn v1_api_flow_send_list_and_reply() {
        let tmp = std::env::temp_dir().join(format!("pp-oc-v1-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();

        let (url, log) = spawn_mock_v1_server().await;
        let state = test_app_state(
            tmp.clone(),
            Some(OpenCodeServerOverride {
                base: url,
                username: "opencode".to_string(),
                password: None,
            }),
        );
        let oc = OpenCodeClientState::new();

        let created = create_shared_session_with(
            &state,
            &oc,
            "v1 launch",
            "v1 prompt",
            "C:\\v1",
            Some("opencode/glm-5.3-flash"),
        )
        .await
        .unwrap();
        assert_eq!(created.id, "ses_v1_created");
        assert_eq!(created.flavor, OpenCodeFlavor::V1);

        let interactions = list_interactions_with(&state, &oc).await;
        assert_eq!(interactions.permissions.len(), 1);
        assert_eq!(interactions.questions.len(), 1);

        reply_permission_with(&state, &oc, "per_v1", "once", None)
            .await
            .unwrap();
        reply_question_with(&state, &oc, "que_1", vec![vec!["One".to_string()]])
            .await
            .unwrap();

        let calls = &log.lock().await.calls;
        assert!(calls.iter().any(|(m, p, b)| {
            m == "POST"
                && p == "/session/ses_v1_created/prompt_async"
                && b == &serde_json::json!({
                    "parts": [{ "type": "text", "text": "v1 prompt" }],
                    "model": { "providerID": "opencode", "modelID": "glm-5.3-flash" }
                })
        }));
        assert!(calls.iter().any(|(m, p, b)| {
            m == "POST"
                && p == "/permission/per_v1/reply"
                && b == &serde_json::json!({ "reply": "once" })
        }));
        assert!(calls.iter().any(|(m, p, b)| {
            m == "POST"
                && p == "/question/que_1/reply"
                && b == &serde_json::json!({ "answers": [["One"]] })
        }));

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
