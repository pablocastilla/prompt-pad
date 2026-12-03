use crate::app_state::AppState;
use crate::storage::atomic_write;
use crate::types::{DefaultModels, ModelOption, RemotePricing};
use regex::Regex;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use tauri::State;
use tokio::process::Command;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x08000000;

pub const DEFAULT_MODEL: &str = "auto";
pub const DEFAULT_OPENCODE_MODEL: &str = "opencode/deepseek-v4.1-flash-free";
pub const DEFAULT_ANTIGRAVITY_MODEL: &str = "gemini-3.8-flash-medium";
pub const DEFAULT_CLAUDE_CODE_MODEL: &str = "default";
pub const DEFAULT_CODEX_MODEL: &str = "default";

pub const CLAUDE_CODE_MODELS: &[(&str, &str)] = &[
    ("default", "Default (Claude Code setting)"),
    ("fable", "Fable (latest)"),
    ("opus", "Opus (latest)"),
    ("sonnet", "Sonnet (latest)"),
    ("haiku", "Haiku (latest)"),
    ("best", "Best (same as Opus)"),
    ("opusplan", "Opus plan, Sonnet execute"),
];

pub const CODEX_MODELS: &[(&str, &str)] = &[
    ("default", "Default (Codex config)"),
    ("gpt-6.2-sol", "GPT-6.2 Sol"),
    ("gpt-6.2-astra", "GPT-6.2 Astra"),
    ("gpt-6.1-terra", "GPT-6.1 Terra"),
    ("gpt-6-astra", "GPT-6 Astra"),
    ("gpt-5.6-sol", "GPT-5.6 Sol"),
    ("gpt-5.6-terra", "GPT-5.6 Terra"),
    ("gpt-5.6-luna", "GPT-5.6 Luna"),
    ("gpt-5.5", "GPT-5.5"),
    ("gpt-5.4", "GPT-5.4"),
    ("gpt-5.3-codex", "GPT-5.3 Codex"),
    ("gpt-5.2-codex", "GPT-5.2 Codex"),
    ("gpt-5.1-codex-max", "GPT-5.1 Codex Max"),
    ("gpt-5.1-codex-mini", "GPT-5.1 Codex Mini"),
    ("gpt-5-codex", "GPT-5 Codex"),
    ("gpt-5", "GPT-5"),
];

fn antigravity_fallback_models() -> Vec<ModelOption> {
    [
        ("gemini-3.8-flash-high", "Gemini 3.8 Flash (High)"),
        ("gemini-3.8-flash-medium", "Gemini 3.8 Flash (Medium)"),
        ("gemini-3.8-flash-low", "Gemini 3.8 Flash (Low)"),
        ("gemini-3.7-flash-high", "Gemini 3.7 Flash (High)"),
        ("gemini-3.7-flash-medium", "Gemini 3.7 Flash (Medium)"),
        ("gemini-3.7-flash-low", "Gemini 3.7 Flash (Low)"),
        ("gemini-3.6-flash-high", "Gemini 3.6 Flash (High)"),
        ("gemini-3.6-flash-medium", "Gemini 3.6 Flash (Medium)"),
        ("gemini-3.6-flash-low", "Gemini 3.6 Flash (Low)"),
        ("gemini-3.1-pro-high", "Gemini 3.1 Pro (High)"),
        ("gemini-3.1-pro-low", "Gemini 3.1 Pro (Low)"),
        ("claude-sonnet-4-6", "Claude Sonnet 4.6 (Thinking)"),
        ("claude-opus-4-6-thinking", "Claude Opus 4.6 (Thinking)"),
        ("gpt-oss-120b-medium", "GPT-OSS 120B (Medium)"),
        ("Gemini 3.5 Flash (Medium)", "Gemini 3.5 Flash (Medium)"),
        ("Gemini 3.5 Flash (High)", "Gemini 3.5 Flash (High)"),
        ("Gemini 3.5 Flash (Low)", "Gemini 3.5 Flash (Low)"),
    ]
    .into_iter()
    .map(|(id, label)| ModelOption {
        id: id.to_string(),
        label: label.to_string(),
        extra: Default::default(),
    })
    .collect()
}

fn static_catalog(entries: &[(&str, &str)]) -> Vec<ModelOption> {
    entries
        .iter()
        .map(|(id, label)| ModelOption {
            id: (*id).to_string(),
            label: (*label).to_string(),
            extra: Default::default(),
        })
        .collect()
}

fn models_dev_cache() -> &'static Mutex<Option<HashMap<String, RemotePricing>>> {
    static CACHE: OnceLock<Mutex<Option<HashMap<String, RemotePricing>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(None))
}

fn model_id_pattern() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[A-Za-z0-9._:/@\[\]-]+$").unwrap())
}

pub fn normalize_model(model: Option<&str>) -> String {
    match model.map(str::trim).filter(|s| !s.is_empty()) {
        Some(v) => v.to_string(),
        None => DEFAULT_MODEL.to_string(),
    }
}

pub fn normalize_open_code_model(model: Option<&str>) -> String {
    match model.map(str::trim).filter(|s| !s.is_empty()) {
        Some(v) => v.to_string(),
        None => DEFAULT_OPENCODE_MODEL.to_string(),
    }
}

pub fn normalize_antigravity_model(model: Option<&str>) -> String {
    let Some(raw) = model else {
        return DEFAULT_ANTIGRAVITY_MODEL.to_string();
    };
    let mut candidate = raw.trim();
    if let Some((head, _)) = candidate.split_once('\t') {
        candidate = head.trim();
    }
    if candidate.is_empty() {
        DEFAULT_ANTIGRAVITY_MODEL.to_string()
    } else {
        candidate.to_string()
    }
}

fn normalize_cli_model(model: Option<&str>, fallback: &str) -> String {
    let value = model.map(str::trim).unwrap_or("");
    if value.is_empty() || value == "default" || !model_id_pattern().is_match(value) {
        fallback.to_string()
    } else {
        value.to_string()
    }
}

pub fn normalize_claude_code_model(model: Option<&str>) -> String {
    normalize_cli_model(model, DEFAULT_CLAUDE_CODE_MODEL)
}

pub fn normalize_codex_model(model: Option<&str>) -> String {
    normalize_cli_model(model, DEFAULT_CODEX_MODEL)
}

fn format_open_code_label(id: &str) -> String {
    let stripped = id
        .strip_prefix("opencode-go/")
        .or_else(|| id.strip_prefix("opencode/"))
        .or_else(|| id.strip_prefix("nvidia/"))
        .unwrap_or(id);
    let spaced = stripped.replace('-', " ");
    let mut out = String::with_capacity(spaced.len());
    let mut prev_is_word = false;
    for ch in spaced.chars() {
        let is_word = ch.is_alphanumeric() || ch == '_';
        if is_word && !prev_is_word {
            for up in ch.to_uppercase() {
                out.push(up);
            }
        } else {
            out.push(ch);
        }
        prev_is_word = is_word;
    }
    out
}

fn has_opencode_prefix(s: &str) -> bool {
    s.starts_with("opencode/") || s.starts_with("opencode-go/") || s.starts_with("nvidia/")
}

/// Parses `opencode models` output (verbose JSON blocks or plain line-by-line list).
pub fn parse_open_code_models(raw: &str) -> Vec<ModelOption> {
    let mut result: Vec<ModelOption> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    let lines: Vec<&str> = raw.split('\n').map(|l| l.trim_end_matches('\r')).collect();
    let mut current_id: Option<String> = None;
    let mut json_buffer = String::new();

    let finish_block = |current_id: &mut Option<String>,
                        json_buffer: &mut String,
                        seen: &mut HashSet<String>,
                        result: &mut Vec<ModelOption>| {
        let Some(id) = current_id.take() else {
            return;
        };
        if seen.contains(&id) {
            json_buffer.clear();
            return;
        }
        let mut label = String::new();
        let trimmed_json = json_buffer.trim();
        if !trimmed_json.is_empty()
            && let Ok(parsed) = serde_json::from_str::<Value>(trimmed_json)
            && let Some(name) = parsed.get("name").and_then(|v| v.as_str())
            && !name.trim().is_empty()
        {
            label = name.trim().to_string();
        }
        if label.is_empty() {
            label = format_open_code_label(&id);
        }
        seen.insert(id.clone());
        result.push(ModelOption {
            id,
            label,
            extra: Default::default(),
        });
        json_buffer.clear();
    };

    for line in &lines {
        let trimmed = line.trim();
        if has_opencode_prefix(trimmed) {
            finish_block(&mut current_id, &mut json_buffer, &mut seen, &mut result);
            current_id = Some(trimmed.to_string());
            json_buffer.clear();
            continue;
        }
        if current_id.is_some() {
            json_buffer.push_str(line);
            json_buffer.push('\n');
        }
    }
    finish_block(&mut current_id, &mut json_buffer, &mut seen, &mut result);

    if result.is_empty() {
        for line in &lines {
            let clean = line.trim();
            if !has_opencode_prefix(clean) || seen.contains(clean) {
                continue;
            }
            seen.insert(clean.to_string());
            result.push(ModelOption {
                id: clean.to_string(),
                label: format_open_code_label(clean),
                extra: Default::default(),
            });
        }
    }

    result
}

/// Parses `agy models` output (stripping ANSI escapes, status lines, and column headers).
pub fn parse_antigravity_models(raw: &str) -> Vec<ModelOption> {
    if raw.is_empty() {
        return Vec::new();
    }
    static ANSI_RE: OnceLock<Regex> = OnceLock::new();
    static STATUS_RE: OnceLock<Regex> = OnceLock::new();
    static HEADER_RE: OnceLock<Regex> = OnceLock::new();
    static MULTI_SPACE_RE: OnceLock<Regex> = OnceLock::new();

    let ansi = ANSI_RE.get_or_init(|| Regex::new(r"\x1B\[[0-?]*[ -/]*[@-~]").unwrap());
    let status_re = STATUS_RE.get_or_init(|| Regex::new(r"(?i)^(fetching|loading)\b").unwrap());
    let header_re =
        HEADER_RE.get_or_init(|| Regex::new(r"(?i)^id\s+(name|label|model)").unwrap());
    let multi_space = MULTI_SPACE_RE.get_or_init(|| Regex::new(r"\s{2,}").unwrap());

    let clean = ansi.replace_all(raw, "");
    let mut result = Vec::new();
    let mut seen = HashSet::new();

    for line in clean.split('\n').map(str::trim).filter(|l| !l.is_empty()) {
        if status_re.is_match(line) || header_re.is_match(line) {
            continue;
        }

        let (id, label) = if line.contains('\t') {
            let parts: Vec<&str> = line
                .split('\t')
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .collect();
            if parts.len() >= 2 {
                (parts[0].to_string(), parts[1..].join(" "))
            } else if parts.len() == 1 {
                (parts[0].to_string(), parts[0].to_string())
            } else {
                (String::new(), String::new())
            }
        } else {
            let parts: Vec<&str> = multi_space
                .split(line)
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .collect();
            if parts.len() >= 2 {
                (parts[0].to_string(), parts[1..].join(" "))
            } else {
                (line.to_string(), line.to_string())
            }
        };

        if !id.is_empty() && seen.insert(id.clone()) {
            let final_label = if label.is_empty() { id.clone() } else { label };
            result.push(ModelOption {
                id,
                label: final_label,
                extra: Default::default(),
            });
        }
    }

    result
}

/// Parses `copilot help config` output for the `` `model`: `` section.
pub fn parse_copilot_models(raw: &str) -> Vec<ModelOption> {
    static QUOTED_RE: OnceLock<Regex> = OnceLock::new();
    let quoted_re = QUOTED_RE.get_or_init(|| Regex::new(r#"^-\s+"([^"]+)"$"#).unwrap());

    let mut unique: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut in_model_section = false;

    for line in raw.split('\n').map(|l| l.trim_end_matches('\r')) {
        let trimmed = line.trim();
        if !in_model_section {
            if trimmed.starts_with("`model`:") {
                in_model_section = true;
            }
            continue;
        }

        if trimmed.starts_with('`')
            && trimmed
                != "`model`: AI model to use for Copilot CLI; can be changed with /model command or --model flag option."
        {
            break;
        }

        if let Some(caps) = quoted_re.captures(trimmed) {
            let model = caps[1].to_string();
            if seen.insert(model.clone()) {
                unique.push(model);
            }
        }
    }

    let mut out = vec![ModelOption {
        id: "auto".to_string(),
        label: "auto".to_string(),
        extra: Default::default(),
    }];
    for model in unique {
        if model != "auto" {
            out.push(ModelOption {
                id: model.clone(),
                label: model,
                extra: Default::default(),
            });
        }
    }
    out
}

fn find_open_code_exe(cli: &str) -> String {
    if let Ok(bin) = std::env::var("PROMPT_PAD_OPENCODE_BIN")
        && !bin.trim().is_empty()
    {
        return bin;
    }

    #[cfg(windows)]
    {
        let appdata = std::env::var("APPDATA").unwrap_or_default();
        if !appdata.is_empty() {
            let npm_dir = PathBuf::from(appdata).join("npm").join("node_modules");
            let candidates = [
                npm_dir.join("@opencode").join("cli").join("bin").join(format!("{cli}.exe")),
                npm_dir
                    .join("@opencode-ai")
                    .join("cli")
                    .join("bin")
                    .join(format!("{cli}.exe")),
                npm_dir.join("opencode-ai").join("bin").join(format!("{cli}.exe")),
            ];
            for c in candidates {
                if c.exists() {
                    return c.to_string_lossy().to_string();
                }
            }
        }
    }

    cli.to_string()
}

async fn run_once(prog: &str, prog_args: &[String], timeout_ms: u64) -> Result<String, String> {
    let mut cmd = Command::new(prog);
    cmd.args(prog_args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let child = cmd
        .spawn()
        .map_err(|e| format!("Failed to spawn {prog}: {e}"))?;
    let output = tokio::time::timeout(Duration::from_millis(timeout_ms), child.wait_with_output())
        .await
        .map_err(|_| format!("{prog} timed out after {timeout_ms}ms"))?
        .map_err(|e| format!("{prog} failed: {e}"))?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        let err = String::from_utf8_lossy(&output.stderr).into_owned();
        Err(if err.is_empty() {
            format!("Command failed with code {:?}", output.status.code())
        } else {
            err
        })
    }
}

async fn run_command(program: &str, args: &[&str], timeout_ms: u64) -> Result<String, String> {
    let own_args: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();

    #[cfg(windows)]
    {
        if let Ok(out) = run_once(program, &own_args, timeout_ms).await {
            return Ok(out);
        }
        let mut cmd_args = Vec::with_capacity(args.len() + 2);
        cmd_args.push("/C".to_string());
        cmd_args.push(program.to_string());
        cmd_args.extend(own_args);
        run_once("cmd.exe", &cmd_args, timeout_ms).await
    }

    #[cfg(not(windows))]
    {
        run_once(program, &own_args, timeout_ms).await
    }
}

async fn mock_models_for(test_dir: &Path, test_file: &str) -> Result<Option<Vec<ModelOption>>, String> {
    let mock_file = test_dir.join(test_file);
    if !mock_file.exists() {
        return Ok(None);
    }
    let raw = std::fs::read_to_string(&mock_file)
        .map_err(|e| format!("Failed to read {}: {e}", mock_file.display()))?;
    let data: Value = serde_json::from_str(&raw)
        .map_err(|e| format!("Invalid mock JSON in {}: {e}", mock_file.display()))?;

    if let Some(obj) = data.as_object() {
        if let Some(delay) = obj.get("delayMs").and_then(|v| v.as_u64()) {
            tokio::time::sleep(Duration::from_millis(delay)).await;
        }
        if obj
            .get("shouldThrow")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
        {
            let msg = obj
                .get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("CLI not found")
                .to_string();
            return Err(msg);
        }
        if let Some(models_val) = obj.get("models").filter(|v| v.is_array()) {
            let parsed: Vec<ModelOption> = serde_json::from_value(models_val.clone())
                .map_err(|e| format!("Invalid mock models array: {e}"))?;
            return Ok(Some(parsed));
        }
    }

    let parsed: Vec<ModelOption> =
        serde_json::from_value(data).map_err(|e| format!("Invalid mock models: {e}"))?;
    Ok(Some(parsed))
}

/// Preloads OpenCode model list in the background at startup.
pub async fn preload_open_code_models(state: &AppState) {
    {
        let cache = state.model_caches.lock().unwrap();
        if cache.opencode.as_ref().is_some_and(|v| !v.is_empty()) {
            return;
        }
    }
    let output = match run_command("opencode", &["models"], 30_000).await {
        Ok(out) => out,
        Err(_) => {
            let exe = find_open_code_exe("opencode");
            match run_command(&exe, &["models"], 30_000).await {
                Ok(out) => out,
                Err(_) => return,
            }
        }
    };
    let parsed = parse_open_code_models(&output);
    if parsed.is_empty() {
        return;
    }
    let mut cache = state.model_caches.lock().unwrap();
    cache.opencode = Some(parsed);
}

#[tauri::command]
pub async fn models_get_opencode(state: State<'_, AppState>) -> Result<Vec<ModelOption>, String> {
    if let Some(ref test_dir) = state.test_dir
        && let Some(mock) = mock_models_for(test_dir, "mock-opencode-models.json").await?
    {
        return Ok(mock);
    }

    {
        let cache = state.model_caches.lock().unwrap();
        if let Some(ref cached) = cache.opencode
            && !cached.is_empty()
        {
            return Ok(cached.clone());
        }
    }

    let output = match run_command("opencode", &["models"], 30_000).await {
        Ok(out) => out,
        Err(_) => match run_command("opencode", &["models"], 30_000).await {
            Ok(out) => out,
            Err(_) => run_command(&find_open_code_exe("opencode"), &["models"], 30_000).await?,
        },
    };

    let parsed = parse_open_code_models(&output);
    if parsed.is_empty() {
        return Err("No models returned from opencode CLI".to_string());
    }

    let mut cache = state.model_caches.lock().unwrap();
    cache.opencode = Some(parsed.clone());
    Ok(parsed)
}

#[tauri::command]
pub async fn models_get_antigravity(
    state: State<'_, AppState>,
) -> Result<Vec<ModelOption>, String> {
    if let Some(ref test_dir) = state.test_dir
        && let Some(mock) = mock_models_for(test_dir, "mock-antigravity-models.json").await?
    {
        return Ok(mock);
    }

    let agy_cmd = if cfg!(windows) { "agy.exe" } else { "agy" };
    if let Ok(output) = run_command(agy_cmd, &["models"], 15_000).await {
        let parsed = parse_antigravity_models(&output);
        if !parsed.is_empty() {
            let mut cache = state.model_caches.lock().unwrap();
            cache.antigravity = Some(parsed.clone());
            return Ok(parsed);
        }
    }

    {
        let cache = state.model_caches.lock().unwrap();
        if let Some(ref cached) = cache.antigravity
            && !cached.is_empty()
        {
            return Ok(cached.clone());
        }
    }

    Ok(antigravity_fallback_models())
}

#[tauri::command]
pub async fn models_get_copilot(state: State<'_, AppState>) -> Result<Vec<ModelOption>, String> {
    if let Some(ref test_dir) = state.test_dir
        && let Some(mock) = mock_models_for(test_dir, "mock-copilot-models.json").await?
    {
        return Ok(mock);
    }

    {
        let cache = state.model_caches.lock().unwrap();
        if let Some(ref cached) = cache.copilot
            && !cached.is_empty()
        {
            return Ok(cached.clone());
        }
    }

    let cmd = if cfg!(windows) {
        "copilot.exe"
    } else {
        "copilot"
    };
    let output = run_command(cmd, &["help", "config"], 8_000).await?;
    let parsed = parse_copilot_models(&output);
    if parsed.is_empty() {
        return Err("No models returned from copilot CLI".to_string());
    }
    let mut cache = state.model_caches.lock().unwrap();
    cache.copilot = Some(parsed.clone());
    Ok(parsed)
}

#[tauri::command]
pub async fn models_get_claude_code(
    state: State<'_, AppState>,
) -> Result<Vec<ModelOption>, String> {
    if let Some(ref test_dir) = state.test_dir {
        if let Some(mock) = mock_models_for(test_dir, "mock-claude-code-models.json").await? {
            return Ok(mock);
        }
        if let Some(mock) = mock_models_for(test_dir, "mock-claude-models.json").await? {
            return Ok(mock);
        }
    }
    Ok(static_catalog(CLAUDE_CODE_MODELS))
}

#[tauri::command]
pub async fn models_get_codex(state: State<'_, AppState>) -> Result<Vec<ModelOption>, String> {
    if let Some(ref test_dir) = state.test_dir
        && let Some(mock) = mock_models_for(test_dir, "mock-codex-models.json").await?
    {
        return Ok(mock);
    }
    Ok(static_catalog(CODEX_MODELS))
}

#[tauri::command]
pub fn models_get_defaults() -> DefaultModels {
    DefaultModels {
        copilot: DEFAULT_MODEL.to_string(),
        opencode: DEFAULT_OPENCODE_MODEL.to_string(),
        antigravity: DEFAULT_ANTIGRAVITY_MODEL.to_string(),
        claude_code: DEFAULT_CLAUDE_CODE_MODEL.to_string(),
        codex: DEFAULT_CODEX_MODEL.to_string(),
        extra: Default::default(),
    }
}

#[tauri::command]
pub fn models_clear_cache(state: State<'_, AppState>) {
    {
        let mut cache = state.model_caches.lock().unwrap();
        cache.opencode = None;
        cache.copilot = None;
        cache.antigravity = None;
    }
    {
        let mut pricing = models_dev_cache().lock().unwrap();
        *pricing = None;
    }
}

/// Parses raw `models.dev/api.json` payload for `opencode` and `opencode-go` providers.
pub fn parse_models_dev_pricing(data: &Value) -> HashMap<String, RemotePricing> {
    let mut result = HashMap::new();
    let Some(root) = data.as_object() else {
        return result;
    };

    for provider_key in ["opencode", "opencode-go"] {
        let Some(models) = root
            .get(provider_key)
            .and_then(|p| p.get("models"))
            .and_then(|m| m.as_object())
        else {
            continue;
        };

        for (id, model) in models {
            let Some(cost) = model.get("cost").and_then(|c| c.as_object()) else {
                continue;
            };
            let input_opt = cost.get("input").and_then(|v| v.as_f64());
            let output_opt = cost.get("output").and_then(|v| v.as_f64());
            if input_opt.is_none() && output_opt.is_none() {
                continue;
            }
            let entry = RemotePricing {
                input: input_opt.unwrap_or(0.0),
                output: output_opt.unwrap_or(0.0),
                cache_read: cost.get("cache_read").and_then(|v| v.as_f64()),
                cache_write: cost.get("cache_write").and_then(|v| v.as_f64()),
                extra: Default::default(),
            };
            result.insert(id.clone(), entry);
        }
    }

    result
}

#[tauri::command]
pub async fn pricing_get(
    state: State<'_, AppState>,
) -> Result<Option<HashMap<String, RemotePricing>>, String> {
    {
        let guard = models_dev_cache().lock().unwrap();
        if let Some(ref cached) = *guard {
            return Ok(Some(cached.clone()));
        }
    }

    let local_cache_path = state.app_dir.join("models-dev-cache.json");

    let custom_url = std::env::var("PROMPT_PAD_MODELS_DEV_URL")
        .ok()
        .filter(|s| !s.trim().is_empty());

    // In test mode, avoid hitting external network unless explicitly overridden.
    if state.test_dir.is_some() && custom_url.is_none() {
        if let Ok(raw) = std::fs::read_to_string(&local_cache_path)
            && let Ok(parsed) = serde_json::from_str::<HashMap<String, RemotePricing>>(&raw)
        {
            *models_dev_cache().lock().unwrap() = Some(parsed.clone());
            return Ok(Some(parsed));
        }
        return Ok(None);
    }

    let url = custom_url.unwrap_or_else(|| "https://models.dev/api.json".to_string());
    let fetched = match reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
    {
        Ok(client) => match client.get(&url).send().await {
            Ok(resp) if resp.status().is_success() => resp.json::<Value>().await.ok(),
            _ => None,
        },
        Err(_) => None,
    };

    if let Some(json) = fetched {
        let parsed = parse_models_dev_pricing(&json);
        *models_dev_cache().lock().unwrap() = Some(parsed.clone());
        if let Ok(serialized) = serde_json::to_string(&parsed) {
            let _ = atomic_write(&local_cache_path, &serialized);
        }
        return Ok(Some(parsed));
    }

    // Fallback to local disk cache when offline
    if let Ok(raw) = std::fs::read_to_string(&local_cache_path)
        && let Ok(parsed) = serde_json::from_str::<HashMap<String, RemotePricing>>(&raw)
    {
        *models_dev_cache().lock().unwrap() = Some(parsed.clone());
        return Ok(Some(parsed));
    }

    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_opencode_verbose_and_plain_lists() {
        let verbose = "\
opencode/glm-5.3-flash
{
  \"name\": \"GLM 5.3 Flash\"
}
opencode-go/deepseek-v4-pro
{
  \"id\": \"deepseek-v4-pro\"
}
nvidia/nemotron-3-super-free
";
        let parsed = parse_open_code_models(verbose);
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0].id, "opencode/glm-5.3-flash");
        assert_eq!(parsed[0].label, "GLM 5.3 Flash");
        assert_eq!(parsed[1].id, "opencode-go/deepseek-v4-pro");
        assert_eq!(parsed[1].label, "Deepseek V4 Pro");
        assert_eq!(parsed[2].id, "nvidia/nemotron-3-super-free");
        assert_eq!(parsed[2].label, "Nemotron 3 Super Free");
    }

    #[test]
    fn parses_antigravity_models_stripping_ansi_and_headers() {
        let raw = "\x1b[32mFetching models...\x1b[0m\nID  Name\ngemini-3.8-flash-medium\tGemini 3.8 Flash (Medium)\nclaude-sonnet-4-6    Claude Sonnet 4.6\ngemini-3.8-flash-medium\tDuplicate\n";
        let parsed = parse_antigravity_models(raw);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].id, "gemini-3.8-flash-medium");
        assert_eq!(parsed[0].label, "Gemini 3.8 Flash (Medium)");
        assert_eq!(parsed[1].id, "claude-sonnet-4-6");
        assert_eq!(parsed[1].label, "Claude Sonnet 4.6");
    }

    #[test]
    fn parses_copilot_help_config_models() {
        let raw = "\
Other section:
  - \"ignore-me\"
`model`: AI model to use for Copilot CLI; can be changed with /model command or --model flag option.
  - \"gpt-5\"
  - \"claude-sonnet-4.6\"
  - \"gpt-5\"
`effort`: reasoning effort
  - \"high\"
";
        let parsed = parse_copilot_models(raw);
        let ids: Vec<&str> = parsed.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, vec!["auto", "gpt-5", "claude-sonnet-4.6"]);
    }

    #[test]
    fn normalizes_models_and_rejects_invalid_cli_ids() {
        assert_eq!(normalize_model(None), "auto");
        assert_eq!(normalize_model(Some("  ")), "auto");
        assert_eq!(normalize_open_code_model(Some("")), DEFAULT_OPENCODE_MODEL);
        assert_eq!(
            normalize_antigravity_model(Some("gemini-3.8-flash-high\tExtra")),
            "gemini-3.8-flash-high"
        );
        assert_eq!(normalize_claude_code_model(Some("opus")), "opus");
        assert_eq!(normalize_claude_code_model(Some("bad model!")), "default");
        assert_eq!(normalize_codex_model(Some("gpt-5.4")), "gpt-5.4");
        assert_eq!(normalize_codex_model(Some("default")), "default");
    }

    #[test]
    fn parses_models_dev_pricing_json() {
        let data = serde_json::json!({
            "opencode": {
                "models": {
                    "gpt-5-nano": { "cost": { "input": 0.05, "output": 0.4, "cache_read": 0.005 } },
                    "no-cost": {}
                }
            },
            "opencode-go": {
                "models": {
                    "kimi-k2.5": { "cost": { "input": 0.6, "output": 3.0, "cache_write": 0.75 } }
                }
            }
        });
        let pricing = parse_models_dev_pricing(&data);
        assert_eq!(pricing.len(), 2);
        assert_eq!(pricing["gpt-5-nano"].input, 0.05);
        assert_eq!(pricing["gpt-5-nano"].cache_read, Some(0.005));
        assert_eq!(pricing["kimi-k2.5"].cache_write, Some(0.75));
    }

    #[tokio::test]
    async fn mock_models_for_handles_array_object_and_throw() {
        let dir = std::env::temp_dir().join(format!("pp-models-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();

        std::fs::write(
            dir.join("mock-opencode-models.json"),
            r#"[{"id":"opencode/a","label":"A"}]"#,
        )
        .unwrap();
        let res = mock_models_for(&dir, "mock-opencode-models.json")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(res.len(), 1);
        assert_eq!(res[0].id, "opencode/a");

        std::fs::write(
            dir.join("mock-err.json"),
            r#"{"shouldThrow":true,"message":"boom"}"#,
        )
        .unwrap();
        let err = mock_models_for(&dir, "mock-err.json").await.unwrap_err();
        assert_eq!(err, "boom");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
