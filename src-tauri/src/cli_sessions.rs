use chrono::DateTime;
use regex::Regex;
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::UNIX_EPOCH;

use crate::app_state::AppState;
use crate::opencode_sessions::{dismiss_in_file, now_ms, read_hidden_map, restore_in_file};
use crate::session_types::{
    OpenCodeActivity, OpenCodeActivityType, OpenCodeSession, OpenCodeSessionSource,
    OpenCodeSessionStatus, OpenCodeSessionsSnapshot,
};

const RECENT_MS: i64 = 24 * 60 * 60 * 1000;
const ACTIVE_MS: i64 = 90 * 1000;
const STALE_TOOL_MS: i64 = 30 * 60 * 1000;
const MAX_SESSIONS: usize = 80;
const MAX_ACTIVITY: usize = 80;
const MAX_TOOL_TEXT: usize = 6000;
const HEAD_BYTES: usize = 256 * 1024;
const TAIL_BYTES: usize = 768 * 1024;

fn truncate(value: &str, max: usize) -> String {
    if value.chars().count() > max {
        let prefix: String = value.chars().take(max.saturating_sub(1)).collect();
        format!("{}…", prefix.trim_end())
    } else {
        value.to_string()
    }
}

fn head_chars(value: &str, max: usize) -> String {
    if value.chars().count() <= max {
        return value.to_string();
    }
    value.chars().take(max).collect()
}

fn parse_time(value: Option<&Value>) -> i64 {
    match value {
        Some(Value::Number(n)) => n
            .as_f64()
            .filter(|f| f.is_finite())
            .map(|f| f as i64)
            .unwrap_or(0),
        Some(Value::String(s)) => DateTime::parse_from_rfc3339(s.trim())
            .map(|dt| dt.timestamp_millis())
            .unwrap_or(0),
        _ => 0,
    }
}

fn metadata_mtime_ms(meta: &fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn metadata_birthtime_ms(meta: &fs::Metadata) -> i64 {
    meta.created()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn read_utf8_window(file_path: &Path, bytes: usize, from_end: bool) -> Result<String, String> {
    let meta = fs::metadata(file_path).map_err(|e| e.to_string())?;
    let size = meta.len() as usize;
    if size <= bytes {
        let raw = fs::read(file_path).map_err(|e| e.to_string())?;
        return Ok(String::from_utf8_lossy(&raw).into_owned());
    }
    let mut file = File::open(file_path).map_err(|e| e.to_string())?;
    let position = if from_end { size - bytes } else { 0 };
    file.seek(SeekFrom::Start(position as u64))
        .map_err(|e| e.to_string())?;
    let mut buffer = vec![0_u8; bytes];
    let read = file.read(&mut buffer).map_err(|e| e.to_string())?;
    let mut text = String::from_utf8_lossy(&buffer[..read]).into_owned();
    if from_end && let Some(first_break) = text.find('\n') {
        text = text[first_break + 1..].to_string();
    }
    if !from_end && let Some(last_break) = text.rfind('\n') {
        text = text[..last_break].to_string();
    }
    Ok(text)
}

fn parse_jsonl(text: &str) -> Vec<Map<String, Value>> {
    let mut entries = Vec::new();
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(line) {
            entries.push(map);
        }
    }
    entries
}

struct JsonlFile {
    file_path: PathBuf,
    mtime: i64,
}

fn find_recent_jsonl(root: &Path, now: i64) -> Vec<JsonlFile> {
    fn walk(dir: &Path, depth: usize, now: i64, found: &mut Vec<JsonlFile>) {
        if depth > 4 || found.len() > MAX_SESSIONS * 4 {
            return;
        }
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let full = entry.path();
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_dir() {
                let name = entry.file_name();
                let name_str = name.to_string_lossy();
                if matches!(name_str.as_ref(), "subagents" | "tasks" | "plans") {
                    continue;
                }
                walk(&full, depth + 1, now, found);
                continue;
            }
            if !ft.is_file() || full.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                continue;
            }
            if let Ok(meta) = entry.metadata() {
                let mtime = metadata_mtime_ms(&meta);
                if now - mtime <= RECENT_MS {
                    found.push(JsonlFile {
                        file_path: full,
                        mtime,
                    });
                }
            }
        }
    }

    let mut found = Vec::new();
    walk(root, 0, now, &mut found);
    found.sort_by(|a, b| b.mtime.cmp(&a.mtime));
    found.truncate(MAX_SESSIONS);
    found
}

fn text_from_blocks(content: Option<&Value>) -> String {
    let Some(val) = content else {
        return String::new();
    };
    if let Some(s) = val.as_str() {
        return s.to_string();
    }
    let Some(items) = val.as_array() else {
        return String::new();
    };
    let mut parts: Vec<&str> = Vec::new();
    for block in items {
        let Some(obj) = block.as_object() else {
            continue;
        };
        if let Some(s) = obj.get("text").and_then(|v| v.as_str()) {
            parts.push(s);
        } else if let Some(s) = obj.get("content").and_then(|v| v.as_str()) {
            parts.push(s);
        }
    }
    parts.join("\n").trim().to_string()
}

fn seed_aware_text(text: &str) -> String {
    static SEED_RE: OnceLock<Regex> = OnceLock::new();
    static SUMMARY_RE: OnceLock<Regex> = OnceLock::new();
    static COMMENT_RE: OnceLock<Regex> = OnceLock::new();
    static WS_RE: OnceLock<Regex> = OnceLock::new();

    let cleaned = text.replace("\r\n", "\n");
    let cleaned = cleaned.trim();
    if cleaned.is_empty() {
        return String::new();
    }

    let ws_re = WS_RE.get_or_init(|| Regex::new(r"\s+").unwrap());

    // New prompt-first seed: the message opens with the prompt itself and ends
    // with a Prompt Pad metadata comment. Show the prompt, not the metadata.
    if cleaned.contains("pp-prompt-") {
        let comment_re =
            COMMENT_RE.get_or_init(|| Regex::new(r"(?is)\s*<!--\s*prompt-pad:.*?-->").unwrap());
        let without_comment = comment_re.replace_all(cleaned, "");
        if without_comment != cleaned {
            let prompt = without_comment.trim();
            if !prompt.is_empty() {
                return head_chars(prompt, MAX_TOOL_TEXT);
            }
        }
    }

    let seed_re = SEED_RE.get_or_init(|| Regex::new(r"(?i)pp-prompt-|Read the file at").unwrap());
    if seed_re.is_match(cleaned) {
        let summary_re =
            SUMMARY_RE.get_or_init(|| Regex::new(r"(?i)Summary of the file content:\s*(.+)").unwrap());
        if let Some(caps) = summary_re.captures(cleaned)
            && let Some(m) = caps.get(1)
        {
            let collapsed = ws_re.replace_all(m.as_str(), " ");
            return head_chars(collapsed.trim(), 200);
        }
    }
    head_chars(cleaned, MAX_TOOL_TEXT)
}

/// Session titles prefer the compact summary stored in the seed metadata
/// comment; otherwise they fall back to the seed-aware message text.
fn seed_aware_title(text: &str) -> String {
    static COMMENT_SUMMARY_RE: OnceLock<Regex> = OnceLock::new();
    static WS_RE: OnceLock<Regex> = OnceLock::new();

    if let Some(caps) = COMMENT_SUMMARY_RE
        .get_or_init(|| {
            Regex::new(r"(?is)<!--\s*prompt-pad:[^>\n]*\|\s*summary:\s*(.*?)\s*-->").unwrap()
        })
        .captures(text)
        && let Some(summary) = caps.get(1)
    {
        let ws_re = WS_RE.get_or_init(|| Regex::new(r"\s+").unwrap());
        let collapsed = ws_re.replace_all(summary.as_str(), " ");
        let title = head_chars(collapsed.trim(), 200);
        if !title.is_empty() {
            return title;
        }
    }
    seed_aware_text(text)
}

fn claude_user_text(entry: &Map<String, Value>) -> String {
    let content = entry
        .get("message")
        .and_then(|m| m.as_object())
        .and_then(|m| m.get("content"));
    let Some(val) = content else {
        return String::new();
    };
    if let Some(s) = val.as_str() {
        return s.to_string();
    }
    let Some(items) = val.as_array() else {
        return String::new();
    };
    let mut parts: Vec<&str> = Vec::new();
    for block in items {
        if let Some(obj) = block.as_object()
            && obj.get("type").and_then(|t| t.as_str()) == Some("text")
            && let Some(s) = obj.get("text").and_then(|t| t.as_str())
        {
            parts.push(s);
        }
    }
    parts.join("\n")
}

fn first_claude_title(entries: &[Map<String, Value>]) -> String {
    for entry in entries {
        if entry.get("type").and_then(|t| t.as_str()) != Some("user") {
            continue;
        }
        if entry.get("isSidechain").and_then(|v| v.as_bool()) == Some(true) {
            continue;
        }
        let title = seed_aware_title(&claude_user_text(entry));
        if !title.is_empty() {
            return head_chars(&title, 120);
        }
    }
    String::new()
}

fn codex_content(payload: &Map<String, Value>) -> String {
    text_from_blocks(payload.get("content"))
}

fn first_codex_title(entries: &[Map<String, Value>]) -> String {
    for entry in entries {
        let etype = entry.get("type").and_then(|t| t.as_str()).unwrap_or("");
        let empty = Map::new();
        let payload = entry
            .get("payload")
            .and_then(|p| p.as_object())
            .unwrap_or(&empty);
        let ptype = payload.get("type").and_then(|t| t.as_str()).unwrap_or("");
        if etype == "response_item"
            && ptype == "message"
            && payload.get("role").and_then(|r| r.as_str()) == Some("user")
        {
            let title = seed_aware_title(&codex_content(payload));
            if !title.is_empty() {
                return head_chars(&title, 120);
            }
        }
        if etype == "event_msg"
            && ptype == "user_message"
            && let Some(msg) = payload.get("message").and_then(|m| m.as_str())
        {
            let title = seed_aware_title(msg);
            if !title.is_empty() {
                return head_chars(&title, 120);
            }
        }
    }
    String::new()
}

fn tool_input_summary(input: Option<&Value>) -> String {
    let Some(val) = input else {
        return String::new();
    };
    if let Some(s) = val.as_str() {
        return truncate(s, 1000);
    }
    let Some(record) = val.as_object() else {
        return String::new();
    };
    if let Some(command) = record.get("command").or_else(|| record.get("cmd")) {
        if let Some(arr) = command.as_array() {
            let joined: Vec<String> = arr
                .iter()
                .map(|v| match v {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                })
                .collect();
            return truncate(&joined.join(" "), 1000);
        }
        if let Some(s) = command.as_str() {
            return truncate(s, 1000);
        }
    }
    for key in [
        "file_path",
        "path",
        "pattern",
        "query",
        "url",
        "description",
        "prompt",
    ] {
        if let Some(s) = record.get(key).and_then(|v| v.as_str())
            && !s.trim().is_empty()
        {
            return truncate(s.trim(), 1000);
        }
    }
    serde_json::to_string(val)
        .map(|s| truncate(&s, 1000))
        .unwrap_or_default()
}

fn output_text(value: Option<&Value>) -> String {
    let Some(val) = value else {
        return String::new();
    };
    match val {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Array(_) => text_from_blocks(Some(val)),
        Value::Object(obj) => {
            if let Some(s) = obj.get("output").and_then(|v| v.as_str()) {
                return s.to_string();
            }
            if let Some(s) = obj.get("text").and_then(|v| v.as_str()) {
                return s.to_string();
            }
            serde_json::to_string(val).unwrap_or_default()
        }
        other => other.to_string(),
    }
}

fn add_text(
    activity: &mut Vec<OpenCodeActivity>,
    seen: &mut HashSet<String>,
    id: String,
    role: &str,
    text: &str,
) {
    let display = seed_aware_text(text);
    if display.is_empty() {
        return;
    }
    let key = format!("{role}\0{display}");
    if seen.contains(&key) {
        return;
    }
    seen.insert(key);
    activity.push(OpenCodeActivity {
        id,
        role: role.to_string(),
        activity_type: OpenCodeActivityType::Text,
        text: display,
        ..Default::default()
    });
}

fn decode_claude_project_dir(dir_name: &str) -> String {
    if !dir_name.starts_with('-') {
        return String::new();
    }
    format!("/{}", dir_name[1..].replace('-', "/"))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ClaudeKind {
    User,
    Assistant,
    Tool,
    Error,
}

fn parse_claude_file(file_path: &Path, now: i64) -> Option<OpenCodeSession> {
    let meta_fs = fs::metadata(file_path).ok()?;
    let head_text = read_utf8_window(file_path, HEAD_BYTES, false).ok()?;
    let head_entries = parse_jsonl(&head_text);
    let tail_entries = if meta_fs.len() as usize > HEAD_BYTES {
        let tail_text = read_utf8_window(file_path, TAIL_BYTES, true).ok()?;
        parse_jsonl(&tail_text)
    } else {
        head_entries.clone()
    };

    let meta = head_entries
        .iter()
        .chain(tail_entries.iter())
        .find(|e| {
            e.get("sessionId").is_some_and(|v| v.is_string())
                || e.get("cwd").is_some_and(|v| v.is_string())
        })
        .cloned()
        .unwrap_or_default();

    let id = meta
        .get("sessionId")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            file_path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("claude")
                .to_string()
        });

    let directory = meta
        .get("cwd")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            let dir_name = file_path
                .parent()
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str())
                .unwrap_or("");
            decode_claude_project_dir(dir_name)
        });

    let mut activity: Vec<OpenCodeActivity> = Vec::new();
    let mut seen_text: HashSet<String> = HashSet::new();
    let mut pending: HashMap<String, usize> = HashMap::new();
    let mut model = String::new();
    let mut last_ts = metadata_mtime_ms(&meta_fs);
    let mut first_ts: i64 = 0;
    let mut last_event_id = String::new();
    let mut last_kind = ClaudeKind::User;
    let mut last_stop_reason = String::new();
    let mut title = first_claude_title(&head_entries);

    for (i, entry) in tail_entries.iter().enumerate() {
        if entry.get("isSidechain").and_then(|v| v.as_bool()) == Some(true) {
            continue;
        }
        let ts = parse_time(entry.get("timestamp"));
        if ts != 0 {
            last_ts = ts;
            if first_ts == 0 || ts < first_ts {
                first_ts = ts;
            }
        }
        let uuid = entry
            .get("uuid")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .unwrap_or_else(|| format!("{ts}-{i}"));
        if !uuid.is_empty() {
            last_event_id = uuid.clone();
        }

        let etype = entry.get("type").and_then(|t| t.as_str()).unwrap_or("");
        if etype == "user" {
            last_kind = ClaudeKind::User;
            let content = entry
                .get("message")
                .and_then(|m| m.as_object())
                .and_then(|m| m.get("content"));
            if let Some(s) = content.and_then(|c| c.as_str()) {
                if title.is_empty() {
                    title = head_chars(&seed_aware_title(s), 120);
                }
                add_text(
                    &mut activity,
                    &mut seen_text,
                    format!("claude-{uuid}-user"),
                    "user",
                    s,
                );
            } else if let Some(items) = content.and_then(|c| c.as_array()) {
                for (b, block) in items.iter().enumerate() {
                    let Some(obj) = block.as_object() else {
                        continue;
                    };
                    let btype = obj.get("type").and_then(|t| t.as_str()).unwrap_or("");
                    if btype == "tool_result" {
                        let tool_use_id = obj
                            .get("tool_use_id")
                            .and_then(|v| v.as_str())
                            .unwrap_or("");
                        if let Some(idx) = pending.remove(tool_use_id)
                            && let Some(tool) = activity.get_mut(idx)
                        {
                            let out = output_text(obj.get("content"));
                            if !out.is_empty() {
                                tool.output = Some(truncate(&out, MAX_TOOL_TEXT));
                            }
                            let is_err = obj
                                .get("is_error")
                                .and_then(|v| v.as_bool())
                                .unwrap_or(false);
                            tool.status = Some(
                                if is_err { "error" } else { "completed" }.to_string(),
                            );
                            if is_err {
                                last_kind = ClaudeKind::Error;
                            }
                        }
                    } else if btype == "text"
                        && let Some(text) = obj.get("text").and_then(|t| t.as_str())
                    {
                        if title.is_empty() {
                            title = head_chars(&seed_aware_title(text), 120);
                        }
                        add_text(
                            &mut activity,
                            &mut seen_text,
                            format!("claude-{uuid}-user-{b}"),
                            "user",
                            text,
                        );
                    }
                }
            }
        } else if etype == "assistant" {
            last_kind = ClaudeKind::Assistant;
            if let Some(msg) = entry.get("message").and_then(|m| m.as_object()) {
                if let Some(m) = msg.get("model").and_then(|v| v.as_str()) {
                    model = m.to_string();
                }
                if let Some(sr) = msg.get("stop_reason").and_then(|v| v.as_str()) {
                    last_stop_reason = sr.to_string();
                }
                if let Some(items) = msg.get("content").and_then(|c| c.as_array()) {
                    for (b, block) in items.iter().enumerate() {
                        let Some(obj) = block.as_object() else {
                            continue;
                        };
                        let btype = obj.get("type").and_then(|t| t.as_str()).unwrap_or("");
                        if btype == "text"
                            && let Some(text) = obj.get("text").and_then(|t| t.as_str())
                        {
                            add_text(
                                &mut activity,
                                &mut seen_text,
                                format!("claude-{uuid}-text-{b}"),
                                "assistant",
                                text,
                            );
                        } else if btype == "tool_use" {
                            let call_id = obj
                                .get("id")
                                .and_then(|v| v.as_str())
                                .map(str::to_string)
                                .unwrap_or_else(|| format!("{uuid}-{b}"));
                            let tool_name = obj
                                .get("name")
                                .and_then(|v| v.as_str())
                                .filter(|s| !s.is_empty())
                                .unwrap_or("tool")
                                .to_string();
                            let idx = activity.len();
                            activity.push(OpenCodeActivity {
                                id: format!("claude-{call_id}"),
                                role: "assistant".to_string(),
                                activity_type: OpenCodeActivityType::Tool,
                                tool: Some(tool_name),
                                status: Some("completed".to_string()),
                                text: String::new(),
                                input: Some(tool_input_summary(obj.get("input"))),
                                ..Default::default()
                            });
                            pending.insert(call_id, idx);
                            last_kind = ClaudeKind::Tool;
                        }
                    }
                }
            }
        } else if etype == "system" {
            let subtype = entry
                .get("subtype")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let is_api_err = entry
                .get("isApiErrorMessage")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if is_api_err || subtype.to_ascii_lowercase().contains("error") {
                last_kind = ClaudeKind::Error;
            }
        }
    }

    if activity.is_empty() {
        return None;
    }

    let pending_fresh =
        !pending.is_empty() && last_kind != ClaudeKind::Error && now - last_ts < STALE_TOOL_MS;
    let working = pending_fresh
        || match last_kind {
            ClaudeKind::User | ClaudeKind::Tool => now - last_ts < ACTIVE_MS,
            ClaudeKind::Assistant => {
                last_stop_reason == "tool_use" && now - last_ts < ACTIVE_MS
            }
            ClaudeKind::Error => false,
        };
    let status = if last_kind == ClaudeKind::Error {
        OpenCodeSessionStatus::Error
    } else if working {
        OpenCodeSessionStatus::Working
    } else {
        OpenCodeSessionStatus::Completed
    };

    if status == OpenCodeSessionStatus::Working && !pending.is_empty() {
        for idx in pending.values() {
            if let Some(tool) = activity.get_mut(*idx) {
                tool.status = Some("running".to_string());
            }
        }
    }

    if title.is_empty() {
        title = activity
            .iter()
            .find(|a| a.role == "user")
            .map(|a| head_chars(&a.text, 120))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Claude Code".to_string());
    }

    let created_at = if first_ts != 0 {
        first_ts
    } else {
        let meta_ts = parse_time(meta.get("timestamp"));
        if meta_ts != 0 {
            meta_ts
        } else if last_ts != 0 {
            last_ts
        } else {
            metadata_birthtime_ms(&meta_fs)
        }
    };

    let tail_start = activity.len().saturating_sub(MAX_ACTIVITY);
    let tail_activity = activity.split_off(tail_start);

    Some(OpenCodeSession {
        id,
        turn_id: if last_event_id.is_empty() {
            last_ts.to_string()
        } else {
            last_event_id
        },
        title,
        directory,
        parent_id: None,
        model,
        status,
        created_at,
        updated_at: last_ts,
        completed_at: if status == OpenCodeSessionStatus::Working {
            None
        } else {
            Some(last_ts)
        },
        expires_at: None,
        activity: tail_activity,
        source: Some(OpenCodeSessionSource::ClaudeCode),
        ..Default::default()
    })
}

fn codex_tool_input(payload: &Map<String, Value>) -> String {
    let raw_args = payload.get("arguments").or_else(|| payload.get("input"));
    if let Some(Value::String(raw)) = raw_args {
        if let Ok(parsed) = serde_json::from_str::<Value>(raw) {
            return tool_input_summary(Some(&parsed));
        }
        return truncate(raw, 1000);
    }
    tool_input_summary(raw_args)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CodexKind {
    User,
    Assistant,
    Tool,
    Completed,
    Error,
}

fn parse_codex_file(file_path: &Path, now: i64) -> Option<OpenCodeSession> {
    let meta_fs = fs::metadata(file_path).ok()?;
    let head_text = read_utf8_window(file_path, HEAD_BYTES, false).ok()?;
    let head_entries = parse_jsonl(&head_text);
    let tail_entries = if meta_fs.len() as usize > HEAD_BYTES {
        let tail_text = read_utf8_window(file_path, TAIL_BYTES, true).ok()?;
        parse_jsonl(&tail_text)
    } else {
        head_entries.clone()
    };

    let meta_line = head_entries
        .iter()
        .chain(tail_entries.iter())
        .find(|e| e.get("type").and_then(|t| t.as_str()) == Some("session_meta"));
    let empty_map = Map::new();
    let meta = meta_line
        .and_then(|e| e.get("payload"))
        .and_then(|p| p.as_object())
        .unwrap_or(&empty_map);

    let mut id = meta
        .get("id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if id.is_empty() {
        static UUID_RE: OnceLock<Regex> = OnceLock::new();
        let re = UUID_RE.get_or_init(|| {
            Regex::new(r"(?i)([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})")
                .unwrap()
        });
        let fname = file_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("");
        id = re
            .captures(fname)
            .and_then(|c| c.get(1))
            .map(|m| m.as_str().to_string())
            .unwrap_or_else(|| {
                file_path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("codex")
                    .to_string()
            });
    }

    let directory = meta
        .get("cwd")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    let mut activity: Vec<OpenCodeActivity> = Vec::new();
    let mut seen_text: HashSet<String> = HashSet::new();
    let mut pending: HashMap<String, usize> = HashMap::new();
    let mut model = meta
        .get("model")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let mut last_ts = metadata_mtime_ms(&meta_fs);
    let mut last_event_id = String::new();
    let mut last_kind = CodexKind::User;
    let mut title = first_codex_title(&head_entries);

    for (i, entry) in tail_entries.iter().enumerate() {
        let payload = entry
            .get("payload")
            .and_then(|p| p.as_object())
            .unwrap_or(&empty_map);
        let ts = {
            let t1 = parse_time(entry.get("timestamp"));
            if t1 != 0 {
                t1
            } else {
                parse_time(payload.get("timestamp"))
            }
        };
        if ts != 0 {
            last_ts = ts;
        }
        let event_id = payload
            .get("id")
            .or_else(|| payload.get("call_id"))
            .or_else(|| entry.get("uuid"))
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .unwrap_or_else(|| format!("{ts}-{i}"));
        last_event_id = event_id.clone();

        let etype = entry.get("type").and_then(|t| t.as_str()).unwrap_or("");
        if etype == "turn_context" {
            if let Some(m) = payload.get("model").and_then(|v| v.as_str()) {
                model = m.to_string();
            }
            continue;
        }

        if etype == "response_item" {
            let kind = payload.get("type").and_then(|t| t.as_str()).unwrap_or("");
            if kind == "message" {
                let text = codex_content(payload);
                if text.is_empty() {
                    continue;
                }
                let role = match payload.get("role").and_then(|r| r.as_str()) {
                    Some("user") => "user",
                    Some("assistant") => "assistant",
                    _ => continue,
                };
                if role == "user" && title.is_empty() {
                    title = head_chars(&seed_aware_title(&text), 120);
                }
                add_text(
                    &mut activity,
                    &mut seen_text,
                    format!("codex-{event_id}-{role}"),
                    role,
                    &text,
                );
                last_kind = if role == "user" {
                    CodexKind::User
                } else {
                    CodexKind::Assistant
                };
            } else if kind == "function_call" || kind == "custom_tool_call" {
                let call_id = payload
                    .get("call_id")
                    .and_then(|v| v.as_str())
                    .map(str::to_string)
                    .unwrap_or_else(|| event_id.clone());
                let tool_name = payload
                    .get("name")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(if kind == "custom_tool_call" {
                        "tool"
                    } else {
                        "shell"
                    })
                    .to_string();
                let idx = activity.len();
                activity.push(OpenCodeActivity {
                    id: format!("codex-{call_id}"),
                    role: "assistant".to_string(),
                    activity_type: OpenCodeActivityType::Tool,
                    tool: Some(tool_name),
                    status: Some("completed".to_string()),
                    text: String::new(),
                    input: Some(codex_tool_input(payload)),
                    ..Default::default()
                });
                pending.insert(call_id, idx);
                last_kind = CodexKind::Tool;
            } else if kind == "function_call_output" || kind == "custom_tool_call_output" {
                let call_id = payload
                    .get("call_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                if let Some(idx) = pending.remove(call_id)
                    && let Some(tool) = activity.get_mut(idx)
                {
                    let out = output_text(payload.get("output"));
                    if !out.is_empty() {
                        tool.output = Some(truncate(&out, MAX_TOOL_TEXT));
                    }
                    tool.status = Some("completed".to_string());
                }
            }
            continue;
        }

        if etype == "event_msg" {
            let ptype = payload.get("type").and_then(|t| t.as_str()).unwrap_or("");
            match ptype {
                "user_message" => {
                    if let Some(msg) = payload.get("message").and_then(|m| m.as_str()) {
                        if title.is_empty() {
                            title = head_chars(&seed_aware_title(msg), 120);
                        }
                        add_text(
                            &mut activity,
                            &mut seen_text,
                            format!("codex-{event_id}-user-msg"),
                            "user",
                            msg,
                        );
                        last_kind = CodexKind::User;
                    }
                }
                "agent_message" => {
                    if let Some(msg) = payload.get("message").and_then(|m| m.as_str()) {
                        add_text(
                            &mut activity,
                            &mut seen_text,
                            format!("codex-{event_id}-assistant-msg"),
                            "assistant",
                            msg,
                        );
                        last_kind = CodexKind::Assistant;
                    }
                }
                "task_started" => {
                    last_kind = CodexKind::User;
                }
                "task_complete" => {
                    let has_err = match payload.get("error") {
                        None | Some(Value::Null) | Some(Value::Bool(false)) => false,
                        Some(Value::String(s)) => !s.is_empty(),
                        _ => true,
                    };
                    last_kind = if has_err {
                        CodexKind::Error
                    } else {
                        CodexKind::Completed
                    };
                }
                "turn_aborted" | "error" | "stream_error" => {
                    last_kind = CodexKind::Error;
                }
                _ => {}
            }
        }
    }

    if activity.is_empty() {
        return None;
    }

    let pending_fresh = !pending.is_empty()
        && last_kind != CodexKind::Error
        && last_kind != CodexKind::Completed
        && now - last_ts < STALE_TOOL_MS;
    let working = pending_fresh
        || (matches!(last_kind, CodexKind::User | CodexKind::Tool) && now - last_ts < ACTIVE_MS);
    let status = if last_kind == CodexKind::Error {
        OpenCodeSessionStatus::Error
    } else if working {
        OpenCodeSessionStatus::Working
    } else {
        OpenCodeSessionStatus::Completed
    };

    if status == OpenCodeSessionStatus::Working && !pending.is_empty() {
        for idx in pending.values() {
            if let Some(tool) = activity.get_mut(*idx) {
                tool.status = Some("running".to_string());
            }
        }
    }

    if title.is_empty() {
        title = activity
            .iter()
            .find(|a| a.role == "user")
            .map(|a| head_chars(&a.text, 120))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Codex".to_string());
    }

    let parent_id = meta
        .get("forked_from_id")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            meta.get("source")
                .and_then(|src| src.pointer("/subagent/thread_spawn/parent_thread_id"))
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
        .or_else(|| {
            let is_subagent = meta.get("source").is_some_and(|src| {
                src.as_str()
                    .is_some_and(|s| s.eq_ignore_ascii_case("subagent"))
                    || src
                        .as_object()
                        .is_some_and(|obj| obj.contains_key("subagent"))
            });
            is_subagent.then(|| "subagent".to_string())
        });
    let agent = meta
        .get("agent_nickname")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            meta.get("agent_role")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
        })
        .map(str::to_string);

    let created_at = {
        let meta_ts = parse_time(meta.get("timestamp"));
        if meta_ts != 0 {
            meta_ts
        } else if last_ts != 0 {
            last_ts
        } else {
            metadata_birthtime_ms(&meta_fs)
        }
    };

    let tail_start = activity.len().saturating_sub(MAX_ACTIVITY);
    let tail_activity = activity.split_off(tail_start);

    Some(OpenCodeSession {
        id,
        turn_id: if last_event_id.is_empty() {
            last_ts.to_string()
        } else {
            last_event_id
        },
        title,
        directory,
        parent_id,
        agent,
        model,
        status,
        created_at,
        updated_at: last_ts,
        completed_at: if status == OpenCodeSessionStatus::Working {
            None
        } else {
            Some(last_ts)
        },
        expires_at: None,
        activity: tail_activity,
        source: Some(OpenCodeSessionSource::Codex),
        ..Default::default()
    })
}

fn first_existing(candidates: Vec<Option<PathBuf>>) -> Option<PathBuf> {
    candidates
        .into_iter()
        .flatten()
        .find(|p| p.exists())
}

/// Locates Claude Code project transcripts with strict test-mode isolation.
pub fn find_claude_projects_dir(test_dir: Option<&Path>) -> Option<PathBuf> {
    let override_dir = std::env::var("PROMPT_PAD_CLAUDE_PROJECTS")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from);
    if let Some(dir) = test_dir {
        return first_existing(vec![override_dir, Some(dir.join("claude-projects"))]);
    }
    let config_dir = std::env::var("CLAUDE_CONFIG_DIR")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(|s| PathBuf::from(s).join("projects"));
    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
    first_existing(vec![
        override_dir,
        config_dir,
        Some(home.join(".claude").join("projects")),
    ])
}

/// Locates Codex CLI session transcripts with strict test-mode isolation.
pub fn find_codex_sessions_dir(test_dir: Option<&Path>) -> Option<PathBuf> {
    let override_dir = std::env::var("PROMPT_PAD_CODEX_SESSIONS")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from);
    if let Some(dir) = test_dir {
        return first_existing(vec![override_dir, Some(dir.join("codex-sessions"))]);
    }
    let codex_home = std::env::var("CODEX_HOME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(|s| PathBuf::from(s).join("sessions"));
    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
    first_existing(vec![
        override_dir,
        codex_home,
        Some(home.join(".codex").join("sessions")),
    ])
}

fn read_jsonl_sessions(
    root: Option<&Path>,
    state_path: &Path,
    now: i64,
    parser: fn(&Path, i64) -> Option<OpenCodeSession>,
) -> OpenCodeSessionsSnapshot {
    let db_path = root
        .filter(|p| p.exists())
        .map(|p| p.to_string_lossy().to_string());
    let mut result = OpenCodeSessionsSnapshot {
        db_path,
        sessions: Vec::new(),
        hidden_count: 0,
        checked_at: now,
        ..Default::default()
    };
    let Some(root_dir) = root.filter(|p| p.exists()) else {
        return result;
    };
    let hidden = read_hidden_map(state_path);
    for JsonlFile { file_path, .. } in find_recent_jsonl(root_dir, now) {
        let Some(session) = parser(&file_path, now) else {
            continue;
        };
        if hidden.get(&session.id) == Some(&session.turn_id) {
            result.hidden_count += 1;
            continue;
        }
        result.sessions.push(session);
    }
    result.sessions.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    result
}

pub fn read_claude_sessions(
    root: Option<&Path>,
    state_path: &Path,
    now: i64,
) -> OpenCodeSessionsSnapshot {
    read_jsonl_sessions(root, state_path, now, parse_claude_file)
}

pub fn read_codex_sessions(
    root: Option<&Path>,
    state_path: &Path,
    now: i64,
) -> OpenCodeSessionsSnapshot {
    read_jsonl_sessions(root, state_path, now, parse_codex_file)
}

fn claude_hidden_path(state: &AppState) -> PathBuf {
    state.app_dir.join("claude-sessions-hidden.json")
}

fn codex_hidden_path(state: &AppState) -> PathBuf {
    state.app_dir.join("codex-sessions-hidden.json")
}

#[tauri::command]
pub fn claude_sessions_list(
    state: tauri::State<'_, AppState>,
) -> Result<OpenCodeSessionsSnapshot, String> {
    let root = find_claude_projects_dir(state.test_dir.as_deref());
    Ok(read_claude_sessions(
        root.as_deref(),
        &claude_hidden_path(&state),
        now_ms(),
    ))
}

#[tauri::command]
pub fn claude_sessions_dismiss(
    state: tauri::State<'_, AppState>,
    id: String,
    turn_id: String,
) -> Result<(), String> {
    dismiss_in_file(&claude_hidden_path(&state), &id, &turn_id)
}

#[tauri::command]
pub fn claude_sessions_restore(state: tauri::State<'_, AppState>) -> Result<(), String> {
    restore_in_file(&claude_hidden_path(&state))
}

#[tauri::command]
pub fn codex_sessions_list(
    state: tauri::State<'_, AppState>,
) -> Result<OpenCodeSessionsSnapshot, String> {
    let root = find_codex_sessions_dir(state.test_dir.as_deref());
    Ok(read_codex_sessions(
        root.as_deref(),
        &codex_hidden_path(&state),
        now_ms(),
    ))
}

#[tauri::command]
pub fn codex_sessions_dismiss(
    state: tauri::State<'_, AppState>,
    id: String,
    turn_id: String,
) -> Result<(), String> {
    dismiss_in_file(&codex_hidden_path(&state), &id, &turn_id)
}

#[tauri::command]
pub fn codex_sessions_restore(state: tauri::State<'_, AppState>) -> Result<(), String> {
    restore_in_file(&codex_hidden_path(&state))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "pp-test-cli-{name}-{}",
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn prompt_first_seed_shows_the_prompt_and_keeps_the_summary_for_titles() {
        let seed = "Eres un experto.\n\nArregla el bug.\n\n<!-- prompt-pad: pp-prompt-9.txt | summary: Arregla el bug. -->";
        assert_eq!(seed_aware_text(seed), "Eres un experto.\n\nArregla el bug.");
        assert_eq!(seed_aware_title(seed), "Arregla el bug.");

        // Legacy seeds keep collapsing to their summary.
        let legacy = "Read the file at C:\\tmp\\pp-prompt-1.txt and treat its contents as my prompt. Summary of the file content: Add dark mode.";
        assert_eq!(seed_aware_text(legacy), "Add dark mode.");
        assert_eq!(seed_aware_title(legacy), "Add dark mode.");
    }

    #[test]
    fn test_claude_jsonl_parsing_and_dismiss_restore() {
        let dir = temp_dir("claude");
        let proj = dir.join("claude-projects").join("-test-project");
        fs::create_dir_all(&proj).unwrap();
        let file = proj.join("claude-1.jsonl");
        let now = chrono::Utc::now().timestamp_millis();
        let iso = |offset: i64| {
            chrono::DateTime::from_timestamp_millis(now + offset)
                .unwrap()
                .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
        };

        let lines = vec![
            json!({
                "type": "user", "uuid": "u1", "timestamp": iso(-120_000),
                "sessionId": "claude-1", "cwd": "C:\\proj",
                "message": { "role": "user", "content": "Read the file at C:\\tmp\\pp-prompt-1.txt and treat its contents as my prompt. Summary of the file content: Add dark mode." }
            }),
            json!({
                "type": "assistant", "uuid": "a1", "timestamp": iso(-110_000),
                "sessionId": "claude-1", "cwd": "C:\\proj",
                "message": {
                    "role": "assistant", "model": "claude-sonnet-5-5", "stop_reason": "tool_use",
                    "content": [
                        { "type": "text", "text": "Inspecting code." },
                        { "type": "tool_use", "id": "t1", "name": "Bash", "input": { "command": "npm test" } }
                    ]
                }
            }),
            json!({
                "type": "user", "uuid": "u2", "timestamp": iso(-100_000),
                "sessionId": "claude-1", "cwd": "C:\\proj",
                "message": {
                    "role": "user",
                    "content": [{ "type": "tool_result", "tool_use_id": "t1", "content": "12 passing", "is_error": false }]
                }
            }),
            json!({
                "type": "assistant", "uuid": "a2", "timestamp": iso(-90_000),
                "sessionId": "claude-1", "cwd": "C:\\proj",
                "message": {
                    "role": "assistant", "model": "claude-sonnet-5-5", "stop_reason": "end_turn",
                    "content": [{ "type": "text", "text": "All tests pass." }]
                }
            }),
        ];
        fs::write(
            &file,
            lines.iter().map(|l| l.to_string()).collect::<Vec<_>>().join("\n") + "\n",
        ).unwrap();

        let hidden = dir.join("claude-hidden.json");
        let root = find_claude_projects_dir(Some(&dir)).unwrap();
        let snap = read_claude_sessions(Some(&root), &hidden, now);
        assert_eq!(snap.sessions.len(), 1);
        let s = &snap.sessions[0];
        assert_eq!(s.id, "claude-1");
        assert_eq!(s.title, "Add dark mode.");
        assert_eq!(s.status, OpenCodeSessionStatus::Completed);
        assert_eq!(s.model, "claude-sonnet-5-5");
        assert_eq!(s.activity[2].input.as_deref(), Some("npm test"));
        assert_eq!(s.activity[2].output.as_deref(), Some("12 passing"));

        dismiss_in_file(&hidden, &s.id, &s.turn_id).unwrap();
        let snap2 = read_claude_sessions(Some(&root), &hidden, now);
        assert_eq!(snap2.sessions.len(), 0);
        assert_eq!(snap2.hidden_count, 1);

        restore_in_file(&hidden).unwrap();
        let snap3 = read_claude_sessions(Some(&root), &hidden, now);
        assert_eq!(snap3.sessions.len(), 1);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_codex_jsonl_parsing_and_test_isolation() {
        let dir = temp_dir("codex");
        let day = dir.join("codex-sessions").join("2026").join("11").join("19");
        fs::create_dir_all(&day).unwrap();
        let file = day.join("rollout-2026-codex-1.jsonl");
        let now = chrono::Utc::now().timestamp_millis();
        let iso = |offset: i64| {
            chrono::DateTime::from_timestamp_millis(now + offset)
                .unwrap()
                .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
        };

        let lines = vec![
            json!({
                "timestamp": iso(-150_000), "type": "session_meta",
                "payload": { "id": "codex-1", "timestamp": iso(-150_000), "cwd": "C:\\work" }
            }),
            json!({
                "timestamp": iso(-140_000), "type": "turn_context",
                "payload": { "model": "gpt-5.4" }
            }),
            json!({
                "timestamp": iso(-135_000), "type": "response_item",
                "payload": { "type": "message", "role": "user", "content": [{ "type": "input_text", "text": "Fix the build" }] }
            }),
            json!({
                "timestamp": iso(-130_000), "type": "response_item",
                "payload": { "type": "function_call", "name": "shell", "call_id": "c1", "arguments": json!({"command": ["bash", "-lc", "npm run build"]}).to_string() }
            }),
            json!({
                "timestamp": iso(-125_000), "type": "response_item",
                "payload": { "type": "function_call_output", "call_id": "c1", "output": "build ok" }
            }),
            json!({
                "timestamp": iso(-120_000), "type": "response_item",
                "payload": { "type": "message", "role": "assistant", "content": [{ "type": "output_text", "text": "Build fixed." }] }
            }),
            json!({ "timestamp": iso(-115_000), "type": "event_msg", "payload": { "type": "task_complete" } }),
        ];
        fs::write(
            &file,
            lines.iter().map(|l| l.to_string()).collect::<Vec<_>>().join("\n") + "\n",
        ).unwrap();

        let hidden = dir.join("codex-hidden.json");
        let root = find_codex_sessions_dir(Some(&dir)).unwrap();
        let snap = read_codex_sessions(Some(&root), &hidden, now);
        assert_eq!(snap.sessions.len(), 1);
        let s = &snap.sessions[0];
        assert_eq!(s.id, "codex-1");
        assert_eq!(s.title, "Fix the build");
        assert_eq!(s.model, "gpt-5.4");
        assert_eq!(s.status, OpenCodeSessionStatus::Completed);
        assert_eq!(s.activity[1].input.as_deref(), Some("bash -lc npm run build"));
        assert_eq!(s.activity[1].output.as_deref(), Some("build ok"));

        // Strict test isolation: empty test_dir returns None when env override is unset
        let empty = temp_dir("empty-cli");
        if std::env::var("PROMPT_PAD_CLAUDE_PROJECTS").is_err() {
            assert!(find_claude_projects_dir(Some(&empty)).is_none());
        }
        if std::env::var("PROMPT_PAD_CODEX_SESSIONS").is_err() {
            assert!(find_codex_sessions_dir(Some(&empty)).is_none());
        }

        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&empty);
    }

    #[test]
    fn test_codex_subagent_source_sets_parent_id() {
        let dir = temp_dir("codex-subagent");
        let day = dir.join("codex-sessions").join("2026").join("12").join("03");
        fs::create_dir_all(&day).unwrap();
        let file = day.join("rollout-2026-codex-sub.jsonl");
        let now = chrono::Utc::now().timestamp_millis();
        let iso = |offset: i64| {
            chrono::DateTime::from_timestamp_millis(now + offset)
                .unwrap()
                .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
        };

        let lines = vec![
            json!({
                "timestamp": iso(-20_000), "type": "session_meta",
                "payload": {
                    "id": "codex-sub-1",
                    "timestamp": iso(-20_000),
                    "cwd": "C:\\work",
                    "source": { "subagent": { "thread_spawn": { "parent_thread_id": "codex-main-1" } } }
                }
            }),
            json!({
                "timestamp": iso(-15_000), "type": "response_item",
                "payload": { "type": "message", "role": "user", "content": [{ "type": "input_text", "text": "Inspect diff" }] }
            }),
            json!({
                "timestamp": iso(-10_000), "type": "response_item",
                "payload": { "type": "message", "role": "assistant", "content": [{ "type": "output_text", "text": "Looks good." }] }
            }),
            json!({ "timestamp": iso(-5_000), "type": "event_msg", "payload": { "type": "task_complete" } }),
        ];
        fs::write(
            &file,
            lines.iter().map(|l| l.to_string()).collect::<Vec<_>>().join("\n") + "\n",
        ).unwrap();

        let hidden = dir.join("codex-hidden.json");
        let root = find_codex_sessions_dir(Some(&dir)).unwrap();
        let snap = read_codex_sessions(Some(&root), &hidden, now);
        assert_eq!(snap.sessions.len(), 1);
        assert_eq!(snap.sessions[0].parent_id.as_deref(), Some("codex-main-1"));

        let _ = fs::remove_dir_all(&dir);
    }
}
