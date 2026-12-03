use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::Ordering;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use regex::Regex;
use serde::Deserialize;

use crate::app_state::AppState;
use crate::launcher_scripts::{
    AntigravityScriptOptions, ClaudeCodeScriptOptions, CodexScriptOptions, CopilotScriptOptions,
    GeminiScriptOptions, OpenCodeAttachScriptOptions, OpenCodeScriptOptions,
    OpenCodeStandaloneScriptOptions, build_antigravity_sh_script, build_antigravity_win_script,
    build_claude_code_sh_script, build_claude_code_win_script, build_codex_sh_script,
    build_codex_win_script, build_copilot_sh_script, build_copilot_win_script,
    build_gemini_sh_script, build_gemini_win_script, build_open_code_sh_script,
    build_open_code_win_script, write_ps1,
};
use crate::opencode_api::{
    DEFAULT_OPENCODE_MODEL, OpenCodeFlavor, create_shared_session, find_open_code_bin,
    parse_model_ref, resolve_open_code_launch_model,
};
use crate::types::{ExecuteLaunchConfig, LaunchTool, PhraseRange};

const DEFAULT_MODEL: &str = "auto";
const DEFAULT_ANTIGRAVITY_MODEL: &str = "gemini-3.8-flash-medium";
const DEFAULT_CLI_MODEL: &str = "default";

// ── Model normalization & effort helpers ─────────────────────────────────────

pub fn max_effort_for_model(model: &str) -> &'static str {
    match model {
        "gpt-4.5" => "xhigh",
        "claude-opus-4.6" | "claude-sonnet-4.6" => "high",
        _ => "high",
    }
}

pub fn normalize_model(model: &str) -> String {
    let candidate = model.trim();
    if candidate.is_empty() {
        DEFAULT_MODEL.to_string()
    } else {
        candidate.to_string()
    }
}

pub fn normalize_open_code_model(model: &str) -> String {
    let candidate = model.trim();
    if candidate.is_empty() {
        DEFAULT_OPENCODE_MODEL.to_string()
    } else {
        candidate.to_string()
    }
}

pub fn normalize_antigravity_model(model: &str) -> String {
    let mut candidate = model.trim();
    if let Some((head, _)) = candidate.split_once('\t') {
        candidate = head.trim();
    }
    if candidate.is_empty() {
        DEFAULT_ANTIGRAVITY_MODEL.to_string()
    } else {
        candidate.to_string()
    }
}

fn is_valid_cli_model_id(value: &str) -> bool {
    !value.is_empty()
        && value.chars().all(|c| {
            c.is_ascii_alphanumeric()
                || matches!(c, '.' | '_' | ':' | '/' | '@' | '[' | ']' | '-')
        })
}

pub fn normalize_claude_code_model(model: &str) -> String {
    let value = model.trim();
    if value.is_empty() || value == DEFAULT_CLI_MODEL || !is_valid_cli_model_id(value) {
        DEFAULT_CLI_MODEL.to_string()
    } else {
        value.to_string()
    }
}

pub fn normalize_codex_model(model: &str) -> String {
    let value = model.trim();
    if value.is_empty() || value == DEFAULT_CLI_MODEL || !is_valid_cli_model_id(value) {
        DEFAULT_CLI_MODEL.to_string()
    } else {
        value.to_string()
    }
}

// ── Self-contained prompt excerpt helper (mirrors electron/promptExcerpt.ts) ─

/// Converts a UTF-16 code-unit offset (from JS editor ranges) to a valid UTF-8
/// byte offset in `s`, clamping cleanly at the string bounds.
fn utf16_offset_to_byte(s: &str, utf16_idx: usize) -> usize {
    let mut u16_pos = 0usize;
    for (byte_idx, ch) in s.char_indices() {
        if u16_pos >= utf16_idx {
            return byte_idx;
        }
        u16_pos += ch.len_utf16();
    }
    s.len()
}

fn strip_phrase_spans(prompt: &str, ranges: Option<&[PhraseRange]>) -> String {
    let Some(ranges) = ranges else {
        return prompt.to_string();
    };
    if prompt.is_empty() || ranges.is_empty() {
        return prompt.to_string();
    }

    let mut sorted: Vec<(usize, usize)> = ranges.iter().map(|r| (r.start, r.end)).collect();
    sorted.sort_by(|a, b| b.0.cmp(&a.0));

    let mut result = prompt.to_string();
    for (raw_start, raw_end) in sorted {
        let len_u16: usize = result.chars().map(char::len_utf16).sum();
        let start_u16 = raw_start.min(len_u16);
        let end_u16 = raw_end.min(len_u16);
        if end_u16 > start_u16 {
            let start_b = utf16_offset_to_byte(&result, start_u16);
            let end_b = utf16_offset_to_byte(&result, end_u16);
            result = format!("{}{}", &result[..start_b], &result[end_b..]);
        }
    }
    result
}

fn truncate_excerpt(flat: &str, max_len: usize) -> String {
    let char_count = flat.chars().count();
    if char_count <= max_len {
        return flat.to_string();
    }
    let keep = max_len.saturating_sub(1);
    let prefix: String = flat.chars().take(keep).collect();
    format!("{}…", prefix.trim_end())
}

fn collapse_whitespace(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn excerpt_prompt(
    prompt: &str,
    max_len: usize,
    phrases: &[String],
    phrase_ranges: Option<&[PhraseRange]>,
) -> String {
    let stripped = strip_phrase_spans(prompt, phrase_ranges);
    if stripped.is_empty() {
        return String::new();
    }

    let mut cleaned = stripped.replace("\r\n", "\n").replace('"', "");
    cleaned = cleaned.trim().to_string();
    if cleaned.is_empty() {
        return String::new();
    }

    for phrase in phrases {
        let p_text = phrase.replace("\r\n", "\n").replace('"', "");
        let p_trimmed = p_text.trim();
        if !p_trimmed.is_empty() && cleaned.starts_with(p_trimmed) {
            cleaned = cleaned[p_trimmed.len()..].trim().to_string();
            break;
        }
    }

    let marker_re = Regex::new(
        r"(?i)(?:^|\n)\s*(?:#+\s*|\*\*)?(?:tarea|task|objetivo|goal|prompt|petici[oó]n|issue|bug|feature|todo|cambio|requerimiento)\b[:\s\-*]*(.*)",
    )
    .unwrap();
    let marker_strip_re = Regex::new(
        r"(?i)^(?:#+\s*|\*\*)?(?:tarea|task|objetivo|goal|prompt|petici[oó]n|issue|bug|feature|todo|cambio|requerimiento)\b[:\s\-*]*",
    )
    .unwrap();

    if let Some(m) = marker_re.find(&cleaned) {
        let tail = &cleaned[m.start()..];
        let candidate = marker_strip_re.replace(tail, "");
        let candidate = candidate.trim();
        if !candidate.is_empty() {
            let flat = collapse_whitespace(candidate);
            return truncate_excerpt(&flat, max_len);
        }
    }

    let persona_re = Regex::new(
        r"(?i)^(?:#+\s*)?(?:eres (?:un|una)|you are (?:a|an)|act (?:as|like)|as an?|asume el rol|tu rol es|your role is|comportate como|compórtate como|imagina que eres|pretend you are|assume the role)\b",
    )
    .unwrap();
    let git_setup_re = Regex::new(
        r"(?i)^(?:#+\s*)?(?:vete a la rama|cambia a la rama|sit[uú]ate en la rama|checkout\b|haz git pull|haz pull|git checkout|git pull|pull the latest|clona el repo|actualiza la rama|antes de empezar haz pull)\b",
    )
    .unwrap();
    let context_header_re = Regex::new(
        r"(?i)^(?:#+\s*)?(?:contexto|context|reglas|rules|directrices|guidelines|instrucciones generales|general instructions|system instructions)\b[:\s]*$",
    )
    .unwrap();
    let blank_line_re = Regex::new(r"\n\s*\n").unwrap();
    let leading_punct_re = Regex::new(r"^[#*>\-\s]+").unwrap();

    let paragraphs: Vec<&str> = blank_line_re
        .split(&cleaned)
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .collect();

    let mut start_index = 0usize;
    for (i, para) in paragraphs.iter().enumerate() {
        if persona_re.is_match(para)
            || git_setup_re.is_match(para)
            || context_header_re.is_match(para)
        {
            start_index = i + 1;
        } else {
            break;
        }
    }

    let relevant = if start_index < paragraphs.len() {
        &paragraphs[start_index..]
    } else {
        &paragraphs[..]
    };
    let joined = relevant.join(" ");
    let text = leading_punct_re.replace(&joined, "");
    let flat = collapse_whitespace(&text);
    if flat.is_empty() {
        return String::new();
    }
    truncate_excerpt(&flat, max_len)
}

// ── Saved phrases & OneDrive sync dir lookup ─────────────────────────────────

fn detect_one_drive_path() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        let mut candidates: Vec<PathBuf> = Vec::new();
        for key in ["OneDriveConsumer", "OneDrive"] {
            if let Ok(val) = std::env::var(key)
                && !val.is_empty()
            {
                candidates.push(PathBuf::from(val));
            }
        }
        if let Some(home) = dirs::home_dir() {
            candidates.push(home.join("OneDrive"));
        }
        return candidates
            .into_iter()
            .find(|p| p.exists())
            .map(|p| p.join("Apps").join("PromptPad"));
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(home) = dirs::home_dir() {
            let candidates = [
                home.join("Library")
                    .join("CloudStorage")
                    .join("OneDrive-Personal"),
                home.join("OneDrive"),
            ];
            return candidates
                .into_iter()
                .find(|p| p.exists())
                .map(|p| p.join("Apps").join("PromptPad"));
        }
        return None;
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        None
    }
}

fn sync_dir(state: &AppState) -> PathBuf {
    if state.test_dir.is_some() || !state.use_one_drive.load(Ordering::Relaxed) {
        return state.app_dir.clone();
    }
    detect_one_drive_path().unwrap_or_else(|| state.app_dir.clone())
}

#[derive(Debug, Deserialize)]
struct SavedPhraseContent {
    #[serde(default)]
    content: Option<String>,
}

fn read_saved_phrases(state: &AppState) -> Vec<String> {
    let primary = sync_dir(state).join("phrases.json");
    let fallback = state.app_dir.join("phrases.json");
    let path = if primary.exists() { primary } else { fallback };
    let Ok(raw) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(items) = serde_json::from_str::<Vec<SavedPhraseContent>>(&raw) else {
        return Vec::new();
    };
    items.into_iter().filter_map(|p| p.content).collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PromptSeedKind {
    My,
    User,
}

/// Maximum number of prompt characters that travel inline in the launch
/// message. Longer prompts keep the full text in the temp file and the message
/// points at it, so Windows command lines stay well below their limit.
const MAX_INLINE_PROMPT_CHARS: usize = 12_000;

/// Builds the short metadata comment that rides at the end of the seed message.
/// It carries the `pp-prompt-<id>.txt` marker (used to recognise Prompt Pad
/// launched sessions) and the one-line summary used for session titles.
fn prompt_metadata_comment(prompt_path: &Path, excerpt: &str) -> String {
    let file_name = prompt_path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| prompt_path.to_string_lossy().into_owned());
    let safe_summary = excerpt.replace("--", "- -").replace(['\n', '\r'], " ");
    if safe_summary.is_empty() {
        format!("\n\n<!-- prompt-pad: {file_name} -->")
    } else {
        format!("\n\n<!-- prompt-pad: {file_name} | summary: {safe_summary} -->")
    }
}

fn build_prompt_file_message(
    state: &AppState,
    prompt_path: &Path,
    prompt: &str,
    kind: PromptSeedKind,
    phrase_ranges: Option<&[PhraseRange]>,
) -> String {
    let path_str = prompt_path.to_string_lossy();
    let saved_phrases = read_saved_phrases(state);
    let excerpt = excerpt_prompt(prompt, 200, &saved_phrases, phrase_ranges);

    let trimmed = prompt.trim_end();
    if trimmed.trim().is_empty() {
        // Defensive fallback: nothing to inline, so point the agent at the file.
        let base = match kind {
            PromptSeedKind::My => {
                format!("Read the file at {path_str} and treat its contents as my prompt.")
            }
            PromptSeedKind::User => format!(
                "Read the file at {path_str} and treat its contents as the user's prompt. Follow the file contents exactly."
            ),
        };
        return if excerpt.is_empty() {
            base
        } else {
            format!("{base} Summary of the file content: {excerpt}")
        };
    }

    let comment = prompt_metadata_comment(prompt_path, &excerpt);
    if trimmed.chars().count() <= MAX_INLINE_PROMPT_CHARS {
        // The prompt itself opens the message, in its own voice and style; the
        // marker/summary only follows it as an invisible comment.
        return format!("{trimmed}{comment}");
    }

    let prefix: String = trimmed.chars().take(MAX_INLINE_PROMPT_CHARS).collect();
    let owner = match kind {
        PromptSeedKind::My => "my",
        PromptSeedKind::User => "the user's",
    };
    format!(
        "{prefix}…{comment}\n\n(The rest of {owner} prompt is in {path_str}. Read that file and continue from where this message ends.)"
    )
}

fn session_title(state: &AppState, prompt: &str, phrase_ranges: Option<&[PhraseRange]>) -> String {
    let saved_phrases = read_saved_phrases(state);
    let excerpt = excerpt_prompt(prompt, 80, &saved_phrases, phrase_ranges);
    if excerpt.is_empty() {
        "Prompt".to_string()
    } else {
        excerpt
    }
}

// ── Launch workspace & terminal spawning ─────────────────────────────────────

fn now_millis_id() -> String {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis().to_string())
        .unwrap_or_else(|_| "0".to_string())
}

fn resolve_work_dir(folder: &str) -> PathBuf {
    if !folder.is_empty() {
        let p = PathBuf::from(folder);
        if p.exists() {
            return p;
        }
    }
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("."))
}

struct PreparedLaunchDir {
    launch_tmp_dir: PathBuf,
    prompt_path: PathBuf,
    attached_file_names: Vec<String>,
}

fn prepare_launch_dir(
    id: &str,
    prompt: &str,
    attached_file_paths: &[String],
) -> Result<PreparedLaunchDir, String> {
    let launch_tmp_dir = std::env::temp_dir().join(format!("pp-launch-{id}"));
    std::fs::create_dir_all(&launch_tmp_dir).map_err(|e| e.to_string())?;

    let prompt_file_name = format!("pp-prompt-{id}.txt");
    let prompt_path = launch_tmp_dir.join(&prompt_file_name);
    std::fs::write(&prompt_path, prompt.as_bytes()).map_err(|e| e.to_string())?;

    let mut copied_names = HashSet::new();
    copied_names.insert(prompt_file_name);
    let mut attached_file_names = Vec::new();

    for src in attached_file_paths {
        if src.is_empty() {
            continue;
        }
        let src_path = Path::new(src);
        if !src_path.exists() {
            continue;
        }
        let Some(base_os) = src_path.file_name() else {
            continue;
        };
        let mut dest_name = base_os.to_string_lossy().into_owned();
        if copied_names.contains(&dest_name) {
            let stem = src_path
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            let ext = src_path
                .extension()
                .map(|e| format!(".{}", e.to_string_lossy()))
                .unwrap_or_default();
            dest_name = format!("{stem}-{id}{ext}");
        }
        copied_names.insert(dest_name.clone());
        let dest_path = launch_tmp_dir.join(&dest_name);
        std::fs::copy(src_path, &dest_path).map_err(|e| e.to_string())?;
        attached_file_names.push(dest_name);
    }

    Ok(PreparedLaunchDir {
        launch_tmp_dir,
        prompt_path,
        attached_file_names,
    })
}

fn append_attached_files_my(
    message: &mut String,
    launch_tmp_dir: &Path,
    attached_file_names: &[String],
) {
    if attached_file_names.is_empty() {
        return;
    }
    let joined = attached_file_names
        .iter()
        .map(|name| launch_tmp_dir.join(name).to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join(", ");
    message.push_str(&format!(" I have also attached: {joined}."));
}

fn spawn_terminal_with_script(
    prefix: &str,
    id: &str,
    win_script: &str,
    sh_script: &str,
) -> Result<(), String> {
    if cfg!(windows) {
        let ps_path = std::env::temp_dir().join(format!("pp-{prefix}-{id}.ps1"));
        write_ps1(&ps_path, win_script).map_err(|e| e.to_string())?;
        let ps_str = ps_path.to_string_lossy().into_owned();

        let wt_res = Command::new("wt.exe")
            .args([
                "new-tab",
                "--title",
                "Prompt Pad",
                "powershell.exe",
                "-NoExit",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
                &ps_str,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();

        if wt_res.is_err() {
            Command::new("cmd.exe")
                .args([
                    "/c",
                    "start",
                    "Prompt Pad",
                    "powershell.exe",
                    "-NoExit",
                    "-ExecutionPolicy",
                    "Bypass",
                    "-File",
                    &ps_str,
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|e| e.to_string())?;
        }
        return Ok(());
    }

    let sh_path = std::env::temp_dir().join(format!("pp-{prefix}-{id}.sh"));
    std::fs::write(&sh_path, sh_script.as_bytes()).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&sh_path, std::fs::Permissions::from_mode(0o755));
    }
    let sh_str = sh_path.to_string_lossy().into_owned();

    if cfg!(target_os = "macos") {
        let escaped = sh_str.replace('\'', "'\\''");
        let apple_script = format!(
            "tell application \"Terminal\"\n  do script \"bash {escaped}\"\n  activate\nend tell"
        );
        Command::new("osascript")
            .args(["-e", &apple_script])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| e.to_string())?;
        return Ok(());
    }

    let xf_cmd = format!("bash \"{sh_str}\"");
    let candidates: Vec<(&str, Vec<&str>)> = vec![
        ("gnome-terminal", vec!["--", "bash", &sh_str]),
        ("konsole", vec!["-e", "bash", &sh_str]),
        ("xfce4-terminal", vec!["--command", &xf_cmd]),
        ("xterm", vec!["-e", &xf_cmd]),
    ];
    for (cmd, args) in candidates {
        if Command::new(cmd)
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .is_ok()
        {
            return Ok(());
        }
    }
    Err("No supported Linux terminal emulator found".to_string())
}

// ── OpenCode model discovery fallback (when cache is cold) ───────────────────

async fn available_open_code_models(state: &AppState) -> Vec<String> {
    if let Ok(guard) = state.model_caches.lock()
        && let Some(ref cached) = guard.opencode
        && !cached.is_empty()
    {
        return cached.iter().map(|m| m.id.clone()).collect();
    }

    let bin = find_open_code_bin();
    let mut cmd = {
        #[cfg(windows)]
        let mut c = if bin == "opencode" {
            let mut inner = tokio::process::Command::new("cmd.exe");
            inner.args(["/C", "opencode", "models"]);
            inner
        } else {
            let mut inner = tokio::process::Command::new(&bin);
            inner.arg("models");
            inner
        };
        #[cfg(not(windows))]
        let mut c = {
            let mut inner = tokio::process::Command::new(&bin);
            inner.arg("models");
            inner
        };
        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            c.creation_flags(CREATE_NO_WINDOW);
        }
        c.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        c
    };

    let Ok(Ok(output)) = tokio::time::timeout(Duration::from_secs(3), cmd.output()).await else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    let raw = String::from_utf8_lossy(&output.stdout);
    let mut ids = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("opencode/")
            || trimmed.starts_with("opencode-go/")
            || trimmed.starts_with("nvidia/")
        {
            ids.push(trimmed.to_string());
        }
    }
    ids
}

// ── Test-mode launch capture ─────────────────────────────────────────────────

fn canonical_tool_name(tool: &LaunchTool) -> &'static str {
    match tool {
        LaunchTool::OpenCode | LaunchTool::OpenCode2 => "opencode",
        LaunchTool::Antigravity => "antigravity",
        LaunchTool::ClaudeCode => "claude-code",
        LaunchTool::Codex => "codex",
        LaunchTool::Gemini => "gemini",
        LaunchTool::Copilot => "copilot",
    }
}

fn capture_test_launch(state: &AppState, config: &ExecuteLaunchConfig) {
    let tool = canonical_tool_name(&config.tool);
    let normalized_model = match tool {
        "opencode" => normalize_open_code_model(&config.model),
        "antigravity" => normalize_antigravity_model(&config.model),
        "claude-code" => normalize_claude_code_model(&config.model),
        "codex" => normalize_codex_model(&config.model),
        "copilot" => normalize_model(&config.model),
        _ => config.model.clone(),
    };

    let short_rand = &uuid::Uuid::new_v4().simple().to_string()[..6];
    let id = format!("{}-{short_rand}", now_millis_id());

    let mut call_val = serde_json::to_value(config).unwrap_or(serde_json::Value::Null);
    if let Some(obj) = call_val.as_object_mut() {
        obj.insert("tool".to_string(), serde_json::json!(tool));
        obj.insert(
            "normalizedModel".to_string(),
            serde_json::json!(normalized_model),
        );
    }
    if let Ok(formatted) = serde_json::to_string_pretty(&call_val) {
        let _ = std::fs::write(
            state.app_dir.join(format!("launch-call-{id}.json")),
            formatted,
        );
    }

    let work_dir = if config.folder.is_empty() {
        "C:\\tmp".to_string()
    } else {
        config.folder.clone()
    };

    if tool == "opencode" {
        let tmp_dir = std::env::temp_dir().join(format!("pp-launch-{id}"));
        let _ = std::fs::create_dir_all(&tmp_dir);
        let prompt_path = tmp_dir.join(format!("pp-prompt-{id}.txt"));
        let _ = std::fs::write(&prompt_path, config.prompt.as_bytes());
        let phrase_ranges = config.phrase_ranges.as_deref();
        let message = build_prompt_file_message(
            state,
            &prompt_path,
            &config.prompt,
            PromptSeedKind::My,
            phrase_ranges,
        );
        let title = session_title(state, &config.prompt, phrase_ranges);
        let create_path = tmp_dir.join(format!("pp-create-{id}.json"));
        let send_path = tmp_dir.join(format!("pp-send-{id}.json"));
        let _ = std::fs::write(
            &create_path,
            serde_json::json!({ "title": title }).to_string(),
        );
        let model = normalize_open_code_model(&config.model);
        let _ = std::fs::write(
            tmp_dir.join("pp-model.json"),
            serde_json::json!({ "model": model }).to_string(),
        );
        let mut send_payload = serde_json::json!({
            "parts": [{ "type": "text", "text": message }]
        });
        if let Some(m_ref) = parse_model_ref(&model)
            && let Some(obj) = send_payload.as_object_mut()
        {
            obj.insert(
                "model".to_string(),
                serde_json::json!({
                    "providerID": m_ref.provider_id,
                    "modelID": m_ref.id,
                }),
            );
        }
        let _ = std::fs::write(&send_path, send_payload.to_string());

        let script = build_open_code_win_script(&OpenCodeScriptOptions::Standalone(
            OpenCodeStandaloneScriptOptions {
                cli: "opencode".to_string(),
                work_dir,
                yolo: config.yolo,
                launch_tmp_dir: tmp_dir.to_string_lossy().into_owned(),
                model,
                message,
                prompt_path: prompt_path.to_string_lossy().into_owned(),
                serve_auth_path: Some(
                    state
                        .app_dir
                        .join("opencode-serve-auth.json")
                        .to_string_lossy()
                        .into_owned(),
                ),
                create_path: Some(create_path.to_string_lossy().into_owned()),
                send_path: Some(send_path.to_string_lossy().into_owned()),
                title: Some(title),
            },
        ));
        let _ = std::fs::write(
            state.app_dir.join(format!("launch-script-{id}.ps1")),
            script.as_bytes(),
        );
    } else if tool == "claude-code" || tool == "codex" {
        let tmp_dir = std::env::temp_dir().join(format!("pp-launch-{id}"));
        let _ = std::fs::create_dir_all(&tmp_dir);
        let prompt_path = tmp_dir.join(format!("pp-prompt-{id}.txt"));
        let _ = std::fs::write(&prompt_path, config.prompt.as_bytes());
        let message = build_prompt_file_message(
            state,
            &prompt_path,
            &config.prompt,
            PromptSeedKind::My,
            config.phrase_ranges.as_deref(),
        );
        let interactive = config.mode != "print";
        let model = if tool == "claude-code" {
            normalize_claude_code_model(&config.model)
        } else {
            normalize_codex_model(&config.model)
        };
        let tmp_str = tmp_dir.to_string_lossy().into_owned();

        let (win_script, sh_script) = if tool == "claude-code" {
            let opts = ClaudeCodeScriptOptions {
                work_dir,
                model: model.clone(),
                message: message.clone(),
                yolo: config.yolo,
                interactive,
                launch_tmp_dir: tmp_str,
            };
            (
                build_claude_code_win_script(&opts),
                build_claude_code_sh_script(&opts),
            )
        } else {
            let opts = CodexScriptOptions {
                work_dir,
                model: model.clone(),
                message: message.clone(),
                yolo: config.yolo,
                interactive,
                launch_tmp_dir: tmp_str,
            };
            (
                build_codex_win_script(&opts),
                build_codex_sh_script(&opts),
            )
        };

        let _ = std::fs::write(
            state.app_dir.join(format!("launch-script-{id}.ps1")),
            win_script.as_bytes(),
        );
        let _ = std::fs::write(
            state.app_dir.join(format!("launch-script-{id}.sh")),
            sh_script.as_bytes(),
        );
        let meta = serde_json::json!({
            "model": model,
            "message": message,
            "promptPath": prompt_path.to_string_lossy(),
            "interactive": interactive,
        });
        if let Ok(formatted) = serde_json::to_string_pretty(&meta) {
            let _ = std::fs::write(
                state.app_dir.join(format!("launch-meta-{id}.json")),
                formatted,
            );
        }
    }
}

// ── Per-provider launch execution ────────────────────────────────────────────

async fn execute_launch_opencode(
    state: &AppState,
    config: &ExecuteLaunchConfig,
) -> Result<bool, String> {
    let available = available_open_code_models(state).await;
    let model = resolve_open_code_launch_model(&config.model, &available);
    let work_dir = resolve_work_dir(&config.folder);
    let work_dir_str = work_dir.to_string_lossy().into_owned();
    let id = now_millis_id();
    let attached = config.attached_file_paths.as_deref().unwrap_or(&[]);
    let prepared = prepare_launch_dir(&id, &config.prompt, attached)?;

    let model_file = prepared.launch_tmp_dir.join("pp-model.json");
    std::fs::write(
        &model_file,
        serde_json::json!({ "model": model }).to_string(),
    )
    .map_err(|e| e.to_string())?;

    let mut message = build_prompt_file_message(
        state,
        &prepared.prompt_path,
        &config.prompt,
        PromptSeedKind::My,
        config.phrase_ranges.as_deref(),
    );
    append_attached_files_my(
        &mut message,
        &prepared.launch_tmp_dir,
        &prepared.attached_file_names,
    );

    let title = session_title(state, &config.prompt, config.phrase_ranges.as_deref());
    let shared_session =
        match create_shared_session(state, &title, &message, &work_dir_str, Some(&model)).await {
            Ok(created) => {
                if !created.prompt_sent {
                    log::warn!(
                        "[prompt-pad] OpenCode session created but the prompt was not delivered: {:?}",
                        created.error
                    );
                }
                Some(created)
            }
            Err(err) => {
                log::warn!(
                    "[prompt-pad] Shared OpenCode session unavailable, using --standalone: {err}"
                );
                None
            }
        };

    let tmp_str = prepared.launch_tmp_dir.to_string_lossy().into_owned();
    let script_opts = match shared_session {
        Some(shared) => {
            let (server_url, password) = if shared.flavor == OpenCodeFlavor::V1 {
                (Some(shared.server_url), shared.password)
            } else {
                (None, None)
            };
            OpenCodeScriptOptions::Attach(OpenCodeAttachScriptOptions {
                cli: "opencode".to_string(),
                work_dir: work_dir_str,
                yolo: config.yolo,
                launch_tmp_dir: tmp_str,
                session_id: shared.id,
                server_url,
                password,
            })
        }
        None => OpenCodeScriptOptions::Standalone(OpenCodeStandaloneScriptOptions {
            cli: "opencode".to_string(),
            work_dir: work_dir_str,
            yolo: config.yolo,
            launch_tmp_dir: tmp_str,
            model,
            message,
            prompt_path: prepared.prompt_path.to_string_lossy().into_owned(),
            serve_auth_path: None,
            create_path: None,
            send_path: None,
            title: None,
        }),
    };

    let win_script = build_open_code_win_script(&script_opts);
    let sh_script = build_open_code_sh_script(&script_opts);
    spawn_terminal_with_script("oc", &id, &win_script, &sh_script)?;
    Ok(true)
}

fn execute_launch_antigravity(state: &AppState, config: &ExecuteLaunchConfig) -> Result<bool, String> {
    let model = normalize_antigravity_model(&config.model);
    let work_dir = resolve_work_dir(&config.folder);
    let is_interactive = config.mode == "interactive";
    let id = now_millis_id();
    let attached = config.attached_file_paths.as_deref().unwrap_or(&[]);
    let prepared = prepare_launch_dir(&id, &config.prompt, attached)?;

    let mut message = build_prompt_file_message(
        state,
        &prepared.prompt_path,
        &config.prompt,
        PromptSeedKind::My,
        config.phrase_ranges.as_deref(),
    );
    append_attached_files_my(
        &mut message,
        &prepared.launch_tmp_dir,
        &prepared.attached_file_names,
    );

    let opts = AntigravityScriptOptions {
        work_dir: work_dir.to_string_lossy().into_owned(),
        model,
        message,
        yolo: config.yolo,
        interactive: is_interactive,
        launch_tmp_dir: prepared.launch_tmp_dir.to_string_lossy().into_owned(),
    };
    spawn_terminal_with_script(
        "ag",
        &id,
        &build_antigravity_win_script(&opts),
        &build_antigravity_sh_script(&opts),
    )?;
    Ok(true)
}

fn execute_launch_claude_code(state: &AppState, config: &ExecuteLaunchConfig) -> Result<bool, String> {
    let model = normalize_claude_code_model(&config.model);
    let work_dir = resolve_work_dir(&config.folder);
    let is_interactive = config.mode != "print";
    let id = now_millis_id();
    let attached = config.attached_file_paths.as_deref().unwrap_or(&[]);
    let prepared = prepare_launch_dir(&id, &config.prompt, attached)?;

    let mut message = build_prompt_file_message(
        state,
        &prepared.prompt_path,
        &config.prompt,
        PromptSeedKind::My,
        config.phrase_ranges.as_deref(),
    );
    append_attached_files_my(
        &mut message,
        &prepared.launch_tmp_dir,
        &prepared.attached_file_names,
    );

    let opts = ClaudeCodeScriptOptions {
        work_dir: work_dir.to_string_lossy().into_owned(),
        model,
        message,
        yolo: config.yolo,
        interactive: is_interactive,
        launch_tmp_dir: prepared.launch_tmp_dir.to_string_lossy().into_owned(),
    };
    spawn_terminal_with_script(
        "claude",
        &id,
        &build_claude_code_win_script(&opts),
        &build_claude_code_sh_script(&opts),
    )?;
    Ok(true)
}

fn execute_launch_codex(state: &AppState, config: &ExecuteLaunchConfig) -> Result<bool, String> {
    let model = normalize_codex_model(&config.model);
    let work_dir = resolve_work_dir(&config.folder);
    let is_interactive = config.mode != "print";
    let id = now_millis_id();
    let attached = config.attached_file_paths.as_deref().unwrap_or(&[]);
    let prepared = prepare_launch_dir(&id, &config.prompt, attached)?;

    let mut message = build_prompt_file_message(
        state,
        &prepared.prompt_path,
        &config.prompt,
        PromptSeedKind::My,
        config.phrase_ranges.as_deref(),
    );
    append_attached_files_my(
        &mut message,
        &prepared.launch_tmp_dir,
        &prepared.attached_file_names,
    );

    let opts = CodexScriptOptions {
        work_dir: work_dir.to_string_lossy().into_owned(),
        model,
        message,
        yolo: config.yolo,
        interactive: is_interactive,
        launch_tmp_dir: prepared.launch_tmp_dir.to_string_lossy().into_owned(),
    };
    spawn_terminal_with_script(
        "codex",
        &id,
        &build_codex_win_script(&opts),
        &build_codex_sh_script(&opts),
    )?;
    Ok(true)
}

fn execute_launch_gemini(state: &AppState, config: &ExecuteLaunchConfig) -> Result<bool, String> {
    let work_dir = resolve_work_dir(&config.folder);
    let id = now_millis_id();
    let attached = config.attached_file_paths.as_deref().unwrap_or(&[]);
    let prepared = prepare_launch_dir(&id, &config.prompt, attached)?;

    let mut message = build_prompt_file_message(
        state,
        &prepared.prompt_path,
        &config.prompt,
        PromptSeedKind::My,
        config.phrase_ranges.as_deref(),
    );
    append_attached_files_my(
        &mut message,
        &prepared.launch_tmp_dir,
        &prepared.attached_file_names,
    );

    let opts = GeminiScriptOptions {
        work_dir: work_dir.to_string_lossy().into_owned(),
        message,
        launch_tmp_dir: prepared.launch_tmp_dir.to_string_lossy().into_owned(),
    };
    spawn_terminal_with_script(
        "gemini",
        &id,
        &build_gemini_win_script(&opts),
        &build_gemini_sh_script(&opts),
    )?;
    Ok(true)
}

fn execute_launch_copilot(state: &AppState, config: &ExecuteLaunchConfig) -> Result<bool, String> {
    let model = normalize_model(&config.model);
    let work_dir = resolve_work_dir(&config.folder);
    let is_interactive = config.mode == "interactive";
    let id = now_millis_id();
    let attached = config.attached_file_paths.as_deref().unwrap_or(&[]);
    let prepared = prepare_launch_dir(&id, &config.prompt, attached)?;

    let mut prompt_seed = build_prompt_file_message(
        state,
        &prepared.prompt_path,
        &config.prompt,
        PromptSeedKind::User,
        config.phrase_ranges.as_deref(),
    );
    if !prepared.attached_file_names.is_empty() {
        prompt_seed.push_str(&format!(
            " The user has also attached the following file(s), available in the same directory at {}: {}.",
            prepared.launch_tmp_dir.to_string_lossy(),
            prepared.attached_file_names.join(", ")
        ));
    }

    let opts = CopilotScriptOptions {
        work_dir: work_dir.to_string_lossy().into_owned(),
        effort: max_effort_for_model(&model).to_string(),
        model,
        prompt_seed,
        yolo: config.yolo,
        interactive: is_interactive,
        launch_tmp_dir: prepared.launch_tmp_dir.to_string_lossy().into_owned(),
    };
    spawn_terminal_with_script(
        "",
        &id,
        &build_copilot_win_script(&opts),
        &build_copilot_sh_script(&opts),
    )?;
    Ok(true)
}

#[tauri::command]
pub async fn launch_execute(
    state: tauri::State<'_, AppState>,
    config: ExecuteLaunchConfig,
) -> Result<bool, String> {
    if state.test_dir.is_some() {
        capture_test_launch(&state, &config);
        return Ok(true);
    }

    match config.tool {
        LaunchTool::OpenCode | LaunchTool::OpenCode2 => {
            execute_launch_opencode(&state, &config).await
        }
        LaunchTool::Antigravity => execute_launch_antigravity(&state, &config),
        LaunchTool::ClaudeCode => execute_launch_claude_code(&state, &config),
        LaunchTool::Codex => execute_launch_codex(&state, &config),
        LaunchTool::Gemini => execute_launch_gemini(&state, &config),
        LaunchTool::Copilot => execute_launch_copilot(&state, &config),
    }
}

#[tauri::command]
pub async fn vscode_open(folder: String) -> Result<bool, String> {
    if folder.is_empty() {
        return Ok(false);
    }
    let open_folder = if Path::new(&folder).exists() {
        PathBuf::from(&folder)
    } else {
        dirs::home_dir().unwrap_or_else(|| PathBuf::from("."))
    };

    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        use std::os::windows::process::CommandExt;
        let spawned = Command::new("code.cmd")
            .arg(&open_folder)
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        return Ok(spawned.is_ok());
    }
    #[cfg(not(windows))]
    {
        let spawned = Command::new("code")
            .arg(&open_folder)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        Ok(spawned.is_ok())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app_state::ModelCaches;
    use std::sync::Mutex;
    use std::sync::atomic::AtomicBool;

    fn test_state(dir: PathBuf) -> AppState {
        AppState {
            test_dir: Some(dir.clone()),
            test_opencode_api: None,
            app_dir: dir.clone(),
            prompts_dir: dir.join("prompts"),
            use_one_drive: AtomicBool::new(false),
            model_caches: Mutex::new(ModelCaches::default()),
            test_notifications: Mutex::new(Vec::new()),
        }
    }

    #[test]
    fn model_normalization_and_effort_match_electron() {
        assert_eq!(max_effort_for_model("gpt-4.5"), "xhigh");
        assert_eq!(max_effort_for_model("claude-opus-4.6"), "high");
        assert_eq!(max_effort_for_model("unknown"), "high");

        assert_eq!(normalize_model("  "), "auto");
        assert_eq!(normalize_model("gpt-5"), "gpt-5");

        assert_eq!(normalize_open_code_model(""), DEFAULT_OPENCODE_MODEL);
        assert_eq!(
            normalize_open_code_model("opencode/glm-5.3-flash"),
            "opencode/glm-5.3-flash"
        );

        assert_eq!(
            normalize_antigravity_model("gemini-3.8-flash-high\tGemini 3.8 Flash"),
            "gemini-3.8-flash-high"
        );
        assert_eq!(
            normalize_antigravity_model(""),
            "gemini-3.8-flash-medium"
        );

        assert_eq!(normalize_claude_code_model(""), "default");
        assert_eq!(normalize_claude_code_model("default"), "default");
        assert_eq!(normalize_claude_code_model("bad model!"), "default");
        assert_eq!(normalize_claude_code_model("haiku"), "haiku");

        assert_eq!(normalize_codex_model("  gpt-5.4 "), "gpt-5.4");
        assert_eq!(normalize_codex_model("bad;cmd"), "default");
    }

    #[test]
    fn excerpt_prompt_strips_phrase_ranges_and_handles_accents() {
        let phrase = "Eres un experto en QA automatizado y Electron.\nReglas del proyecto: usa siempre Playwright para las pruebas.";
        let task = "Arregla el bug del contador de sesiones del panel lateral";
        let prompt = format!("{phrase}\n\n{task}");
        let end_u16: usize = phrase.chars().map(char::len_utf16).sum();
        let ranges = vec![PhraseRange {
            start: 0,
            end: end_u16,
            extra: Default::default(),
        }];
        let excerpt = excerpt_prompt(&prompt, 200, &[], Some(&ranges));
        assert_eq!(excerpt, task);

        let accented_prompt = "Contexto:\n\nMira a ver qué ha pasado aquí y proponme una solución. Tildes: á é í ó ú ñ";
        let accented_excerpt = excerpt_prompt(accented_prompt, 200, &[], None);
        assert_eq!(
            accented_excerpt,
            "Mira a ver qué ha pasado aquí y proponme una solución. Tildes: á é í ó ú ñ"
        );

        let long_prompt = format!("{} END-MARKER", "x".repeat(500));
        let truncated = excerpt_prompt(&long_prompt, 200, &[], None);
        assert_eq!(truncated.chars().count(), 200);
        assert!(truncated.ends_with('…'));
        assert!(!truncated.contains("END-MARKER"));
    }

    #[test]
    fn strip_phrase_spans_handles_emojis_utf16_offsets() {
        let phrase = "🚀 Hola";
        let prompt = format!("{phrase} mundo");
        let len_u16: usize = phrase.chars().map(char::len_utf16).sum();
        assert_eq!(len_u16, 7); // 2 for surrogate pair + 5
        let stripped = strip_phrase_spans(
            &prompt,
            Some(&[PhraseRange {
                start: 0,
                end: len_u16,
                extra: Default::default(),
            }]),
        );
        assert_eq!(stripped, " mundo");
    }

    #[test]
    fn prepare_launch_dir_copies_attached_files_and_deduplicates_names() {
        let tmp = std::env::temp_dir().join(format!("pp-launcher-dir-{}", uuid::Uuid::new_v4()));
        let sub_a = tmp.join("a");
        let sub_b = tmp.join("b");
        std::fs::create_dir_all(&sub_a).unwrap();
        std::fs::create_dir_all(&sub_b).unwrap();
        let file_a = sub_a.join("notes.txt");
        let file_b = sub_b.join("notes.txt");
        std::fs::write(&file_a, "alpha").unwrap();
        std::fs::write(&file_b, "beta").unwrap();

        let id = format!("test-{}", uuid::Uuid::new_v4().simple());
        let prepared = prepare_launch_dir(
            &id,
            "My prompt",
            &[
                file_a.to_string_lossy().into_owned(),
                file_b.to_string_lossy().into_owned(),
                tmp.join("missing.txt").to_string_lossy().into_owned(),
            ],
        )
        .unwrap();

        assert_eq!(prepared.attached_file_names.len(), 2);
        assert_eq!(prepared.attached_file_names[0], "notes.txt");
        assert_eq!(prepared.attached_file_names[1], format!("notes-{id}.txt"));
        assert_eq!(
            std::fs::read_to_string(&prepared.prompt_path).unwrap(),
            "My prompt"
        );

        let _ = std::fs::remove_dir_all(&prepared.launch_tmp_dir);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_mode_capture_writes_expected_artifacts_and_maps_opencode2() {
        let test_dir = std::env::temp_dir().join(format!("pp-cap-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&test_dir).unwrap();
        let state = test_state(test_dir.clone());

        let cfg = ExecuteLaunchConfig {
            tool: LaunchTool::OpenCode2,
            model: "opencode/glm-5.3-flash".to_string(),
            folder: "C:\\Users\\José\\proyectos\\solución".to_string(),
            yolo: true,
            prompt: "Mira a ver qué ha pasado aquí".to_string(),
            mode: "interactive".to_string(),
            attached_file_paths: None,
            phrase_ranges: None,
            extra: Default::default(),
        };

        capture_test_launch(&state, &cfg);

        let files: Vec<String> = std::fs::read_dir(&test_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();

        let call_file = files
            .iter()
            .find(|f| f.starts_with("launch-call-") && f.ends_with(".json"))
            .expect("launch-call file created");
        let call_json: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(test_dir.join(call_file)).unwrap())
                .unwrap();
        assert_eq!(call_json["tool"], "opencode");
        assert_eq!(call_json["folder"], "C:\\Users\\José\\proyectos\\solución");

        let script_file = files
            .iter()
            .find(|f| f.starts_with("launch-script-") && f.ends_with(".ps1"))
            .expect("launch-script file created");
        let script = std::fs::read_to_string(test_dir.join(script_file)).unwrap();
        assert!(script.contains("Set-Location -LiteralPath 'C:\\Users\\José\\proyectos\\solución'"));
        assert!(script.contains("$ocArgs = @('--standalone', '--prompt', 'Mira a ver qué ha pasado aquí"));
        assert!(script.contains("| summary: Mira a ver qué ha pasado aquí -->"));
        assert!(!script.contains("Read the file at"));

        // Clean up the pp-launch-* temp directory created during capture
        let id = call_file
            .strip_prefix("launch-call-")
            .unwrap()
            .strip_suffix(".json")
            .unwrap();
        let _ = std::fs::remove_dir_all(std::env::temp_dir().join(format!("pp-launch-{id}")));
        let _ = std::fs::remove_dir_all(&test_dir);
    }

    #[test]
    fn prompt_seed_starts_with_the_prompt_itself() {
        let dir = std::env::temp_dir().join(format!("pp-seed-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let state = test_state(dir.clone());
        let path = dir.join("pp-prompt-42.txt");
        let prompt = "Eres un experto en Rust.\n\nArregla el bug del lanzador.";
        let message = build_prompt_file_message(&state, &path, prompt, PromptSeedKind::My, None);

        assert!(message.starts_with(prompt));
        assert!(message.contains(
            "<!-- prompt-pad: pp-prompt-42.txt | summary: Arregla el bug del lanzador. -->"
        ));
        assert!(!message.contains("Read the file at"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn long_prompt_seed_is_inlined_up_to_the_budget_and_points_at_the_rest() {
        let dir = std::env::temp_dir().join(format!("pp-seed-long-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let state = test_state(dir.clone());
        let path = dir.join("pp-prompt-7.txt");
        let prompt = format!("{} TAIL-MARKER", "x".repeat(MAX_INLINE_PROMPT_CHARS + 100));
        let message = build_prompt_file_message(&state, &path, &prompt, PromptSeedKind::My, None);

        assert!(message.starts_with(&"x".repeat(MAX_INLINE_PROMPT_CHARS)));
        assert!(message.contains('…'));
        assert!(message.contains("<!-- prompt-pad: pp-prompt-7.txt | summary: x"));
        assert!(message.contains("(The rest of my prompt is in"));
        assert!(message.contains("Read that file and continue from where this message ends."));
        assert!(!message.contains("TAIL-MARKER"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn test_mode_capture_writes_claude_and_codex_meta_and_scripts() {
        let test_dir = std::env::temp_dir().join(format!("pp-cap-cli-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&test_dir).unwrap();
        let state = test_state(test_dir.clone());

        let cfg = ExecuteLaunchConfig {
            tool: LaunchTool::Codex,
            model: "default".to_string(),
            folder: "C:\\work".to_string(),
            yolo: true,
            prompt: "Refactor launcher".to_string(),
            mode: "interactive".to_string(),
            attached_file_paths: None,
            phrase_ranges: None,
            extra: Default::default(),
        };
        capture_test_launch(&state, &cfg);

        let files: Vec<String> = std::fs::read_dir(&test_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();

        let ps1 = files.iter().find(|f| f.ends_with(".ps1")).unwrap();
        let sh = files.iter().find(|f| f.ends_with(".sh")).unwrap();
        let meta = files
            .iter()
            .find(|f| f.starts_with("launch-meta-"))
            .unwrap();

        let ps1_text = std::fs::read_to_string(test_dir.join(ps1)).unwrap();
        assert!(ps1_text.contains("$codexArgs = @('--dangerously-bypass-approvals-and-sandbox'"));
        assert!(!ps1_text.contains("--full-auto"));
        assert!(!ps1_text.contains("--model"));

        let sh_text = std::fs::read_to_string(test_dir.join(sh)).unwrap();
        assert!(sh_text.contains("codex \"--dangerously-bypass-approvals-and-sandbox\""));

        let meta_json: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(test_dir.join(meta)).unwrap()).unwrap();
        assert_eq!(meta_json["model"], "default");
        assert_eq!(meta_json["interactive"], true);
        let prompt_path = PathBuf::from(meta_json["promptPath"].as_str().unwrap());
        if let Some(parent) = prompt_path.parent() {
            let _ = std::fs::remove_dir_all(parent);
        }
        let _ = std::fs::remove_dir_all(&test_dir);
    }
}
