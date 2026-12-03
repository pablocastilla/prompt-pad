use chrono::DateTime;
use regex::Regex;
use rusqlite::{Connection, OpenFlags};
use serde::Deserialize;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, UNIX_EPOCH};

use crate::app_state::AppState;
use crate::opencode_sessions::{dismiss_in_file, now_ms, restore_in_file, read_hidden_map};
use crate::session_types::{
    OpenCodeActivity, OpenCodeActivityType, OpenCodeSession, OpenCodeSessionSource,
    OpenCodeSessionStatus, OpenCodeSessionsSnapshot,
};

const RECENT_MS: i64 = 24 * 60 * 60 * 1000;
const ACTIVE_MS: i64 = 90 * 1000;
const STALE_RUNNING_MS: i64 = 30 * 60 * 1000;
const MAX_CONVERSATIONS: usize = 250;
const MARKER: &str = "pp-prompt-";

const MAX_TOOL_OUTPUT: usize = 6000;
const MAX_USER_TEXT: usize = 6000;
const MAX_REASONING: usize = 4000;
const MAX_ACTIVITY: usize = 80;
const TRANSCRIPT_WINDOW: usize = 300;

fn is_tool_result_type(t: &str) -> bool {
    matches!(
        t,
        "GENERIC"
            | "RUN_COMMAND"
            | "VIEW_FILE"
            | "LIST_DIRECTORY"
            | "GREP_SEARCH"
            | "SEARCH_WEB"
            | "READ_URL_CONTENT"
            | "CODE_ACTION"
            | "FIND"
            | "INVOKE_SUBAGENT"
            | "GENERATE_IMAGE"
            | "ASK_QUESTION"
            | "ERROR_MESSAGE"
    )
}

#[derive(Default)]
struct MonitorCaches {
    marker_cache: HashMap<String, (u128, bool)>,
    read_failures: HashMap<String, String>,
}

static MONITOR_CACHES: OnceLock<Mutex<MonitorCaches>> = OnceLock::new();

fn caches() -> &'static Mutex<MonitorCaches> {
    MONITOR_CACHES.get_or_init(|| Mutex::new(MonitorCaches::default()))
}

/// Locates Antigravity `conversation_summaries.db` stores with strict test-mode isolation.
pub fn find_antigravity_dbs(test_dir: Option<&Path>) -> Vec<PathBuf> {
    let candidates: Vec<PathBuf> = if let Ok(explicit) = std::env::var("PROMPT_PAD_ANTIGRAVITY_DB")
        && !explicit.trim().is_empty()
    {
        explicit
            .split(';')
            .map(|p| p.trim())
            .filter(|p| !p.is_empty())
            .map(PathBuf::from)
            .collect()
    } else if let Some(dir) = test_dir {
        vec![
            dir.join("conversation_summaries.db"),
            dir.join("antigravity").join("conversation_summaries.db"),
            dir.join("antigravity-cli")
                .join("conversation_summaries.db"),
        ]
    } else {
        let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
        vec![
            home.join(".gemini")
                .join("antigravity")
                .join("conversation_summaries.db"),
            home.join(".gemini")
                .join("antigravity-cli")
                .join("conversation_summaries.db"),
        ]
    };
    candidates.into_iter().filter(|p| p.exists()).collect()
}

fn conversations_dir_for(db_path: &Path) -> PathBuf {
    db_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("conversations")
}

fn head_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    s.chars().take(max_chars).collect()
}

fn unwrap_arg(value: Option<&Value>) -> String {
    let Some(val) = value else {
        return String::new();
    };
    let mut text = match val {
        Value::Null => return String::new(),
        Value::String(s) => s.trim().to_string(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        other => other.to_string(),
    };
    for _ in 0..2 {
        if text.len() >= 2
            && ((text.starts_with('"') && text.ends_with('"'))
                || (text.starts_with('\'') && text.ends_with('\'')))
        {
            text = text[1..text.len() - 1].trim().to_string();
        }
    }
    text
}

fn trim_text(value: &str, max: usize) -> String {
    let text = value.trim();
    if text.chars().count() > max {
        let prefix: String = text.chars().take(max.saturating_sub(1)).collect();
        format!("{}…", prefix.trim_end())
    } else {
        text.to_string()
    }
}

fn trim_tail_text(value: &str, max: usize) -> String {
    let text = value.trim();
    let count = text.chars().count();
    if count > max {
        let keep = max.saturating_sub(1);
        let tail: String = text.chars().skip(count - keep).collect();
        format!("…{}", tail.trim_start())
    } else {
        text.to_string()
    }
}

fn clean_tool_result(content: &str) -> String {
    let normalized = content.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = normalized.split('\n').collect();
    let mut start = 0;
    while start < lines.len() {
        let line = lines[start].trim();
        if line.is_empty()
            || line.starts_with("Created At:")
            || line.starts_with("Completed At:")
        {
            start += 1;
            continue;
        }
        break;
    }
    lines[start..].join("\n").trim().to_string()
}

fn clean_user_prompt(content: Option<&Value>) -> String {
    let raw = content.and_then(|v| v.as_str()).unwrap_or("");
    if raw.trim().is_empty() {
        return String::new();
    }

    static USER_REQ_RE: OnceLock<Regex> = OnceLock::new();
    static META_RE: OnceLock<Regex> = OnceLock::new();
    static SETTINGS_RE: OnceLock<Regex> = OnceLock::new();
    static EPHEMERAL_RE: OnceLock<Regex> = OnceLock::new();
    static UPPER_TAG_RE: OnceLock<Regex> = OnceLock::new();
    static SUMMARY_RE: OnceLock<Regex> = OnceLock::new();

    let user_req_re = USER_REQ_RE
        .get_or_init(|| Regex::new(r"(?is)<USER_REQUEST\b[^>]*>(.*?)</USER_REQUEST>").unwrap());
    let requests: Vec<String> = user_req_re
        .captures_iter(raw)
        .filter_map(|c| c.get(1).map(|m| m.as_str().trim().to_string()))
        .filter(|s| !s.is_empty())
        .collect();

    let mut text = if !requests.is_empty() {
        requests.join("\n\n")
    } else {
        let mut s = raw.to_string();
        let meta_re = META_RE.get_or_init(|| {
            Regex::new(r"(?is)<ADDITIONAL_METADATA\b[^>]*>.*?</ADDITIONAL_METADATA>").unwrap()
        });
        let settings_re = SETTINGS_RE.get_or_init(|| {
            Regex::new(r"(?is)<USER_SETTINGS_CHANGE\b[^>]*>.*?</USER_SETTINGS_CHANGE>").unwrap()
        });
        let ephem_re = EPHEMERAL_RE.get_or_init(|| {
            Regex::new(r"(?is)<EPHEMERAL_MESSAGE\b[^>]*>.*?</EPHEMERAL_MESSAGE>").unwrap()
        });
        let upper_re =
            UPPER_TAG_RE.get_or_init(|| Regex::new(r"</?[A-Z][A-Z0-9_]*\b[^>]*>").unwrap());
        s = meta_re.replace_all(&s, "").to_string();
        s = settings_re.replace_all(&s, "").to_string();
        s = ephem_re.replace_all(&s, "").to_string();
        upper_re.replace_all(&s, "").to_string()
    };

    if text.contains(MARKER) {
        // New prompt-first seed: strip Prompt Pad's trailing metadata comment and
        // show the prompt itself (the old seed carried an English wrapper first).
        static COMMENT_RE: OnceLock<Regex> = OnceLock::new();
        let comment_re = COMMENT_RE
            .get_or_init(|| Regex::new(r"(?is)\s*<!--\s*prompt-pad:.*?-->").unwrap());
        let without_comment = comment_re.replace_all(&text, "");
        if without_comment != text {
            text = without_comment.to_string();
        } else {
            let summary_re = SUMMARY_RE.get_or_init(|| {
                Regex::new(r#"(?s)Summary of the file content:\s*"?(.*?)"?\s*$"#).unwrap()
            });
            if let Some(caps) = summary_re.captures(&text)
                && let Some(m) = caps.get(1)
            {
                let trimmed = m.as_str().trim();
                if !trimmed.is_empty() {
                    text = trimmed.to_string();
                }
            }
        }
    }

    trim_text(&text, MAX_USER_TEXT)
}

fn clean_system_message(content: Option<&Value>) -> String {
    let raw = content.and_then(|v| v.as_str()).unwrap_or("");
    if raw.trim().is_empty() {
        return String::new();
    }
    static PREFIX_RE: OnceLock<Regex> = OnceLock::new();
    static INNER_RE: OnceLock<Regex> = OnceLock::new();
    let prefix_re = PREFIX_RE.get_or_init(|| {
        Regex::new(r"(?is)^\s*The following is a <SYSTEM_MESSAGE>.*?\n\s*\n").unwrap()
    });
    let inner_re = INNER_RE
        .get_or_init(|| Regex::new(r"(?is)<SYSTEM_MESSAGE\b[^>]*>(.*?)</SYSTEM_MESSAGE>").unwrap());

    let body = prefix_re.replace(raw, "");
    let extracted = inner_re
        .captures(&body)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str())
        .unwrap_or(&body);
    trim_text(extracted, MAX_USER_TEXT)
}

#[derive(Deserialize)]
struct TranscriptToolCallFn {
    name: Option<String>,
}

#[derive(Deserialize)]
struct TranscriptToolCall {
    name: Option<String>,
    args: Option<Value>,
    function: Option<TranscriptToolCallFn>,
}

#[derive(Deserialize)]
struct TranscriptEntry {
    step_index: Option<i64>,
    #[serde(rename = "type")]
    entry_type: Option<String>,
    status: Option<String>,
    created_at: Option<String>,
    content: Option<Value>,
    thinking: Option<Value>,
    model: Option<Value>,
    tool_calls: Option<Vec<TranscriptToolCall>>,
}

fn parse_transcript_entry(line: &str) -> Option<TranscriptEntry> {
    serde_json::from_str::<TranscriptEntry>(line).ok()
}

fn child_conversation_id(value: &str) -> String {
    static CHILD_RE: OnceLock<Regex> = OnceLock::new();
    let re = CHILD_RE.get_or_init(|| {
        Regex::new(r#""?conversationId"?\s*[:=]\s*"?([0-9a-fA-F]{8}-[0-9a-fA-F-]{20,})"?"#)
            .unwrap()
    });
    re.captures(value)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string())
        .unwrap_or_default()
}

fn antigravity_tool_input(args: Option<&Value>) -> String {
    let Some(val) = args else {
        return String::new();
    };
    if let Some(obj) = val.as_object() {
        for key in [
            "CommandLine",
            "Command",
            "AbsolutePath",
            "Path",
            "FilePath",
            "Url",
            "URL",
            "query",
            "Query",
        ] {
            let v = unwrap_arg(obj.get(key));
            if !v.is_empty() {
                return v;
            }
        }
        return String::new();
    }
    if val.is_string() {
        return unwrap_arg(Some(val));
    }
    String::new()
}

/// Parses Antigravity timestamps including 7-digit fractional seconds.
pub fn parse_antigravity_time(value: &str) -> i64 {
    static FRAC_RE: OnceLock<Regex> = OnceLock::new();
    static TZ_RE: OnceLock<Regex> = OnceLock::new();

    let trimmed = value.trim();
    if trimmed.is_empty() {
        return 0;
    }
    let with_t = trimmed.replacen(' ', "T", 1);
    let frac_re = FRAC_RE.get_or_init(|| Regex::new(r"(\.\d{3})\d+").unwrap());
    let normalized = frac_re.replace(&with_t, "$1");
    let tz_re = TZ_RE.get_or_init(|| Regex::new(r"([Zz]|[+-]\d{2}:\d{2})$").unwrap());
    let rfc3339 = if tz_re.is_match(&normalized) {
        normalized.into_owned()
    } else {
        format!("{normalized}Z")
    };
    DateTime::parse_from_rfc3339(&rfc3339)
        .map(|dt| dt.timestamp_millis())
        .unwrap_or(0)
}

fn decode_workspace_dir(raw: &str) -> String {
    let Ok(Value::Array(list)) = serde_json::from_str::<Value>(raw) else {
        return String::new();
    };
    let Some(first) = list.first() else {
        return String::new();
    };
    let first_str = match first {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    if first_str.is_empty() {
        return String::new();
    }
    let stripped = first_str.strip_prefix("file://").unwrap_or(&first_str);
    let decoded = urlencoding::decode(stripped)
        .map(|c| c.into_owned())
        .unwrap_or_else(|_| stripped.to_string());
    static WIN_DRIVE_RE: OnceLock<Regex> = OnceLock::new();
    let re = WIN_DRIVE_RE.get_or_init(|| Regex::new(r"^/([a-zA-Z]:)").unwrap());
    re.replace(&decoded, "$1").into_owned()
}

fn file_mtime_nanos(path: &Path) -> Option<u128> {
    fs::metadata(path)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
}

fn file_mtime_ms(path: &Path) -> i64 {
    fs::metadata(path)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn blob_or_text_contains(val: rusqlite::types::ValueRef<'_>, needle: &[u8]) -> bool {
    let bytes = match val {
        rusqlite::types::ValueRef::Blob(b) => b,
        rusqlite::types::ValueRef::Text(t) => t,
        _ => return false,
    };
    bytes.windows(needle.len()).any(|w| w == needle)
}

fn is_prompt_pad_launched(db_path: &Path, conversation_id: &str, conversation_db: &Path) -> bool {
    if let Ok(guard) = caches().lock()
        && let Some((_, true)) = guard.marker_cache.get(conversation_id)
    {
        return true;
    }

    let root_dir = db_path.parent().unwrap_or_else(|| Path::new("."));
    let transcript_path = root_dir
        .join("brain")
        .join(conversation_id)
        .join(".system_generated")
        .join("logs")
        .join("transcript.jsonl");
    if transcript_path.exists()
        && let Ok(mut f) = fs::File::open(&transcript_path)
    {
        let mut buf = [0_u8; 4096];
        if let Ok(n) = f.read(&mut buf)
            && n > 0
            && buf[..n].windows(MARKER.len()).any(|w| w == MARKER.as_bytes())
        {
            if let Ok(mut guard) = caches().lock() {
                guard
                    .marker_cache
                    .insert(conversation_id.to_string(), (0, true));
            }
            return true;
        }
    }

    if !conversation_db.exists() {
        return false;
    }

    let Some(mut mtime) = file_mtime_nanos(conversation_db) else {
        return false;
    };
    let wal_path = PathBuf::from(format!("{}-wal", conversation_db.display()));
    if let Some(wal_mtime) = file_mtime_nanos(&wal_path) {
        mtime = mtime.max(wal_mtime);
    }

    if let Ok(guard) = caches().lock()
        && let Some(&(cached_mtime, cached_marked)) = guard.marker_cache.get(conversation_id)
        && cached_mtime == mtime
    {
        return cached_marked;
    }

    let mut marked = false;
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    if let Ok(conn) = Connection::open_with_flags(conversation_db, flags) {
        let _ = conn.busy_timeout(Duration::from_millis(1000));
        let needle = MARKER.as_bytes();

        if let Ok(mut stmt) = conn.prepare("SELECT data FROM trajectory_metadata_blob")
            && let Ok(mut rows) = stmt.query([])
        {
            while let Ok(Some(row)) = rows.next() {
                if let Ok(val) = row.get_ref(0)
                    && blob_or_text_contains(val, needle)
                {
                    marked = true;
                    break;
                }
            }
        }

        if !marked {
            let mut has_payload = false;
            if let Ok(mut stmt) = conn.prepare("PRAGMA table_info(steps)")
                && let Ok(cols) = stmt.query_map([], |r| r.get::<_, String>(1))
            {
                for col in cols.flatten() {
                    if col == "step_payload" {
                        has_payload = true;
                        break;
                    }
                }
            }
            let sql = if has_payload {
                "SELECT metadata, step_payload FROM steps ORDER BY idx LIMIT 200"
            } else {
                "SELECT metadata FROM steps ORDER BY idx LIMIT 200"
            };
            if let Ok(mut stmt) = conn.prepare(sql)
                && let Ok(mut rows) = stmt.query([])
            {
                while let Ok(Some(row)) = rows.next() {
                    if let Ok(val) = row.get_ref(0)
                        && blob_or_text_contains(val, needle)
                    {
                        marked = true;
                        break;
                    }
                    if has_payload
                        && let Ok(val) = row.get_ref(1)
                        && blob_or_text_contains(val, needle)
                    {
                        marked = true;
                        break;
                    }
                }
            }
        }
    }

    if let Ok(mut guard) = caches().lock() {
        guard
            .marker_cache
            .insert(conversation_id.to_string(), (mtime, marked));
    }
    marked
}

fn note_read_failure(db_path: &Path, err: &str) {
    let key = db_path.to_string_lossy().to_string();
    if let Ok(mut guard) = caches().lock() {
        if guard.read_failures.get(&key).map(String::as_str) == Some(err) {
            return;
        }
        guard.read_failures.insert(key.clone(), err.to_string());
    }
    log::warn!("Antigravity store unreadable ({key}): {err}");
}

fn clear_read_failure(db_path: &Path) {
    let key = db_path.to_string_lossy().to_string();
    if let Ok(mut guard) = caches().lock() {
        guard.read_failures.remove(&key);
    }
}

fn read_boolish(row: &rusqlite::Row<'_>, idx: usize) -> bool {
    match row.get_ref(idx) {
        Ok(rusqlite::types::ValueRef::Integer(i)) => i != 0,
        Ok(rusqlite::types::ValueRef::Real(f)) => f != 0.0,
        Ok(rusqlite::types::ValueRef::Text(bytes)) => {
            let s = String::from_utf8_lossy(bytes).trim().to_lowercase();
            !s.is_empty() && s != "0" && s != "false"
        }
        _ => false,
    }
}

struct SummaryRow {
    conversation_id: String,
    title: String,
    preview: String,
    last_modified_time: String,
    workspace_uris: String,
    agent_name: String,
    parent_conversation_id: String,
    nesting_depth: i64,
    status: String,
    not_fully_idle: bool,
    killed: bool,
}

fn history_dirs(history_path: &Path) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let Ok(raw) = fs::read_to_string(history_path) else {
        return map;
    };
    for line in raw.lines() {
        if line.trim().is_empty() {
            continue;
        }
        if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(line)
            && let (Some(Value::String(id)), Some(Value::String(ws))) =
                (obj.get("conversationId"), obj.get("workspace"))
            && !id.is_empty()
            && !ws.is_empty()
        {
            map.insert(id.clone(), ws.clone());
        }
    }
    map
}

struct ActivityResult {
    activity: Vec<OpenCodeActivity>,
    latest_activity_time: i64,
    model: String,
    running: bool,
}

fn read_activity(db_path: &Path, conversation_id: &str) -> ActivityResult {
    let mut activity: Vec<OpenCodeActivity> = Vec::new();
    let mut head: Vec<OpenCodeActivity> = Vec::new();
    let mut latest_activity_time: i64 = 0;
    let mut model = String::new();
    let mut running = false;
    let mut last_status = String::new();

    let root_dir = db_path.parent().unwrap_or_else(|| Path::new("."));
    let transcript_path = root_dir
        .join("brain")
        .join(conversation_id)
        .join(".system_generated")
        .join("logs")
        .join("transcript.jsonl");

    let collect = |lines: &[&str],
                   target: &mut Vec<OpenCodeActivity>,
                   latest_time: &mut i64,
                   model_out: &mut String,
                   running_out: &mut bool,
                   last_status_out: &mut String| {
        let mut pending_indices: std::collections::VecDeque<usize> =
            std::collections::VecDeque::new();
        for (i, line) in lines.iter().enumerate() {
            let Some(entry) = parse_transcript_entry(line) else {
                continue;
            };
            let step_idx = entry.step_index.unwrap_or(i as i64);
            if let Some(ref created_at) = entry.created_at {
                let entry_time = parse_antigravity_time(created_at);
                if entry_time > *latest_time {
                    *latest_time = entry_time;
                }
            }
            *last_status_out = entry.status.clone().unwrap_or_default();
            let etype = entry.entry_type.as_deref().unwrap_or("");

            if etype == "USER_INPUT" {
                let text = clean_user_prompt(entry.content.as_ref());
                if !text.is_empty() {
                    target.push(OpenCodeActivity {
                        id: format!("agy-{conversation_id}-input-{step_idx}"),
                        role: "user".to_string(),
                        activity_type: OpenCodeActivityType::Text,
                        text,
                        ..Default::default()
                    });
                }
            } else if etype == "SYSTEM_MESSAGE" {
                let text = clean_system_message(entry.content.as_ref());
                if !text.is_empty() {
                    target.push(OpenCodeActivity {
                        id: format!("agy-{conversation_id}-system-{step_idx}"),
                        role: "system".to_string(),
                        activity_type: OpenCodeActivityType::Text,
                        text,
                        ..Default::default()
                    });
                }
            } else if etype == "PLANNER_RESPONSE" {
                if let Some(m) = entry.model.as_ref().and_then(|v| v.as_str())
                    && !m.trim().is_empty()
                {
                    *model_out = m.trim().to_string();
                }
                let thinking = entry
                    .thinking
                    .as_ref()
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim())
                    .unwrap_or("");
                let content = entry
                    .content
                    .as_ref()
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim())
                    .unwrap_or("");
                if !content.is_empty() || !thinking.is_empty() {
                    target.push(OpenCodeActivity {
                        id: format!("agy-{conversation_id}-text-{step_idx}"),
                        role: "assistant".to_string(),
                        activity_type: OpenCodeActivityType::Text,
                        text: if content.is_empty() {
                            String::new()
                        } else {
                            trim_tail_text(content, MAX_USER_TEXT)
                        },
                        reasoning: if thinking.is_empty() {
                            None
                        } else {
                            Some(trim_text(thinking, MAX_REASONING))
                        },
                        ..Default::default()
                    });
                }
                if let Some(ref calls) = entry.tool_calls {
                    for (t, call) in calls.iter().enumerate() {
                        let tool_name = call
                            .name
                            .as_deref()
                            .or_else(|| call.function.as_ref().and_then(|f| f.name.as_deref()))
                            .unwrap_or("tool");
                        let parsed_args: Option<Value> = match &call.args {
                            Some(Value::String(s)) => serde_json::from_str::<Value>(s)
                                .ok()
                                .or_else(|| Some(Value::String(s.clone()))),
                            other => other.clone(),
                        };
                        let obj_opt = parsed_args.as_ref().and_then(|v| v.as_object());
                        let command = antigravity_tool_input(parsed_args.as_ref());
                        let description = obj_opt
                            .and_then(|o| {
                                let a = unwrap_arg(o.get("toolAction"));
                                if !a.is_empty() {
                                    Some(a)
                                } else {
                                    let b = unwrap_arg(o.get("toolSummary"));
                                    if !b.is_empty() { Some(b) } else { None }
                                }
                            })
                            .unwrap_or_default();
                        let idx = target.len();
                        target.push(OpenCodeActivity {
                            id: format!("agy-{conversation_id}-tool-{step_idx}-{t}"),
                            role: "assistant".to_string(),
                            activity_type: OpenCodeActivityType::Tool,
                            text: head_chars(&description, 1000),
                            tool: Some(tool_name.to_string()),
                            status: Some("completed".to_string()),
                            input: Some(head_chars(&command, 1000)),
                            ..Default::default()
                        });
                        pending_indices.push_back(idx);
                    }
                }
            } else if is_tool_result_type(etype)
                && let Some(content_str) = entry.content.as_ref().and_then(|v| v.as_str())
            {
                let tool_idx_opt = pending_indices.pop_front();
                let result = clean_tool_result(content_str);
                if let Some(tool_idx) = tool_idx_opt
                    && !result.is_empty()
                    && let Some(tool) = target.get_mut(tool_idx)
                {
                    tool.output = Some(head_chars(&result, MAX_TOOL_OUTPUT));
                    tool.status = Some(
                        if last_status_out.eq_ignore_ascii_case("ERROR") {
                            "error"
                        } else {
                            "completed"
                        }
                        .to_string(),
                    );
                    let child = child_conversation_id(&result);
                    if !child.is_empty() && child != conversation_id {
                        tool.child_id = Some(child);
                    }
                }
            }
        }
        *running_out =
            !pending_indices.is_empty() || last_status_out.eq_ignore_ascii_case("RUNNING");
    };

    if transcript_path.exists() {
        let mtime = file_mtime_ms(&transcript_path);
        if mtime > latest_activity_time {
            latest_activity_time = mtime;
        }
        if let Ok(content) = fs::read_to_string(&transcript_path) {
            let lines: Vec<&str> = content
                .lines()
                .filter(|l| !l.trim().is_empty())
                .collect();
            let start = lines.len().saturating_sub(TRANSCRIPT_WINDOW);
            let window_lines = &lines[start..];
            if window_lines.len() < lines.len()
                && let Some(first) = parse_transcript_entry(lines[0])
                && matches!(
                    first.entry_type.as_deref(),
                    Some("USER_INPUT") | Some("SYSTEM_MESSAGE")
                )
            {
                collect(
                    &[lines[0]],
                    &mut head,
                    &mut latest_activity_time,
                    &mut model,
                    &mut running,
                    &mut last_status,
                );
            }
            collect(
                window_lines,
                &mut activity,
                &mut latest_activity_time,
                &mut model,
                &mut running,
                &mut last_status,
            );
            if model.is_empty() {
                static MODEL_RE: OnceLock<Regex> = OnceLock::new();
                let re = MODEL_RE.get_or_init(|| Regex::new(r#""model"\s*:\s*"([^"]+)""#).unwrap());
                if let Some(last_cap) = re.captures_iter(&content).last()
                    && let Some(m) = last_cap.get(1)
                {
                    model = m.as_str().to_string();
                }
            }
        }
    }

    if activity.is_empty() && head.is_empty() {
        let conv_db_path = conversations_dir_for(db_path).join(format!("{conversation_id}.db"));
        if conv_db_path.exists() {
            let mtime = file_mtime_ms(&conv_db_path);
            if mtime > latest_activity_time {
                latest_activity_time = mtime;
            }
            let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
            if let Ok(conv_db) = Connection::open_with_flags(&conv_db_path, flags) {
                let _ = conv_db.busy_timeout(Duration::from_millis(500));
                let has_steps = conv_db
                    .query_row(
                        "SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'steps'",
                        [],
                        |r| r.get::<_, String>(0),
                    )
                    .is_ok();
                if has_steps
                    && let Ok(mut stmt) =
                        conv_db.prepare("SELECT idx, metadata FROM steps ORDER BY idx DESC LIMIT 30")
                    && let Ok(rows_iter) = stmt.query_map([], |r| {
                        let idx: i64 = r.get(0)?;
                        let meta_bytes: Option<Vec<u8>> = match r.get_ref(1)? {
                            rusqlite::types::ValueRef::Blob(b) => Some(b.to_vec()),
                            rusqlite::types::ValueRef::Text(t) => Some(t.to_vec()),
                            _ => None,
                        };
                        Ok((idx, meta_bytes))
                    })
                {
                    let mut rows: Vec<(i64, Option<Vec<u8>>)> = rows_iter.flatten().collect();
                    rows.reverse();
                    for (idx, meta_opt) in rows {
                        let Some(bytes) = meta_opt else { continue };
                        let Ok(Value::Object(parsed)) = serde_json::from_slice::<Value>(&bytes)
                        else {
                            continue;
                        };
                        let desc = parsed
                            .get("toolAction")
                            .or_else(|| parsed.get("toolSummary"))
                            .or_else(|| parsed.get("AbsolutePath"))
                            .or_else(|| parsed.get("CommandLine"))
                            .and_then(|v| v.as_str())
                            .unwrap_or("");
                        let command = antigravity_tool_input(Some(&Value::Object(parsed.clone())));
                        if !desc.is_empty() || !command.is_empty() {
                            let tool_name = parsed
                                .get("toolName")
                                .and_then(|v| v.as_str())
                                .filter(|s| !s.is_empty())
                                .unwrap_or_else(|| {
                                    if parsed.contains_key("AbsolutePath") {
                                        "file"
                                    } else {
                                        "tool"
                                    }
                                });
                            activity.push(OpenCodeActivity {
                                id: format!("agy-{conversation_id}-step-{idx}"),
                                role: "assistant".to_string(),
                                activity_type: OpenCodeActivityType::Tool,
                                tool: Some(tool_name.to_string()),
                                status: Some("completed".to_string()),
                                text: head_chars(desc, 1000),
                                input: Some(head_chars(&command, 1000)),
                                ..Default::default()
                            });
                        }
                    }
                }
            }
        }
    }

    let tail_limit = MAX_ACTIVITY.saturating_sub(head.len());
    let tail_start = activity.len().saturating_sub(tail_limit);
    let mut tail: Vec<OpenCodeActivity> = activity[tail_start..].to_vec();

    if head.is_empty()
        && let Some(first_user_pos) = activity
            .iter()
            .position(|a| a.role == "user" || a.role == "system")
        && first_user_pos < tail_start
    {
        let first_user = activity[first_user_pos].clone();
        if tail_limit > 0 {
            let mut combined = Vec::with_capacity(tail_limit);
            combined.push(first_user);
            let keep = tail_limit.saturating_sub(1);
            let skip = tail.len().saturating_sub(keep);
            combined.extend(tail.into_iter().skip(skip));
            tail = combined;
        }
    }

    let mut final_activity = head;
    final_activity.extend(tail);
    ActivityResult {
        activity: final_activity,
        latest_activity_time,
        model,
        running,
    }
}

fn read_root(
    db_path: &Path,
    now: i64,
    hidden: &HashMap<String, String>,
    hidden_ids: &mut HashSet<String>,
) -> Result<Vec<OpenCodeSession>, String> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let db = Connection::open_with_flags(db_path, flags).map_err(|e| e.to_string())?;
    db.busy_timeout(Duration::from_millis(1000))
        .map_err(|e| e.to_string())?;

    let table_cols: HashSet<String> = {
        let mut stmt = db
            .prepare("PRAGMA table_info(conversation_summaries)")
            .map_err(|e| e.to_string())?;
        let mapped = stmt
            .query_map([], |r| r.get::<_, String>(1))
            .map_err(|e| e.to_string())?;
        mapped.collect::<Result<HashSet<_>, _>>().map_err(|e| e.to_string())?
    };

    if table_cols.is_empty() {
        return Err("Missing conversation_summaries table".to_string());
    }

    let has_status = table_cols.contains("status");
    let has_nfi = table_cols.contains("not_fully_idle");
    let has_killed = table_cols.contains("killed");

    let status_expr = if has_status { "status" } else { "'' AS status" };
    let nfi_expr = if has_nfi {
        "not_fully_idle"
    } else {
        "0 AS not_fully_idle"
    };
    let killed_expr = if has_killed {
        "killed"
    } else {
        "0 AS killed"
    };

    let sql = format!(
        "SELECT conversation_id, title, preview, last_modified_time, workspace_uris,
                agent_name, parent_conversation_id, nesting_depth,
                {status_expr}, {nfi_expr}, {killed_expr}
         FROM conversation_summaries
         ORDER BY last_modified_time DESC
         LIMIT 500"
    );

    let rows: Vec<SummaryRow> = {
        let mut stmt = db.prepare(&sql).map_err(|e| e.to_string())?;
        let mapped = stmt
            .query_map([], |r| {
                Ok(SummaryRow {
                    conversation_id: r.get::<_, Option<String>>(0)?.unwrap_or_default(),
                    title: r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                    preview: r.get::<_, Option<String>>(2)?.unwrap_or_default(),
                    last_modified_time: r.get::<_, Option<String>>(3)?.unwrap_or_default(),
                    workspace_uris: r.get::<_, Option<String>>(4)?.unwrap_or_default(),
                    agent_name: r.get::<_, Option<String>>(5)?.unwrap_or_default(),
                    parent_conversation_id: r.get::<_, Option<String>>(6)?.unwrap_or_default(),
                    nesting_depth: r.get::<_, Option<i64>>(7)?.unwrap_or(0),
                    status: r.get::<_, Option<String>>(8)?.unwrap_or_default(),
                    not_fully_idle: read_boolish(r, 9),
                    killed: read_boolish(r, 10),
                })
            })
            .map_err(|e| e.to_string())?;
        mapped.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())?
    };

    let conversations_dir = conversations_dir_for(db_path);
    let root_dir = db_path.parent().unwrap_or_else(|| Path::new("."));
    let h_dirs = history_dirs(&root_dir.join("history.jsonl"));

    let recent: Vec<&SummaryRow> = rows
        .iter()
        .filter(|row| {
            let created_at = parse_antigravity_time(&row.last_modified_time);
            created_at > 0 && now - created_at <= RECENT_MS
        })
        .collect();

    let mut visible: HashSet<String> = HashSet::new();
    for row in &recent {
        let conv_db = conversations_dir.join(format!("{}.db", row.conversation_id));
        if is_prompt_pad_launched(db_path, &row.conversation_id, &conv_db) {
            visible.insert(row.conversation_id.clone());
        }
    }

    if !visible.is_empty() {
        loop {
            let mut changed = false;
            for row in &recent {
                if visible.contains(&row.conversation_id) || row.parent_conversation_id.is_empty() {
                    continue;
                }
                if visible.contains(&row.parent_conversation_id) {
                    visible.insert(row.conversation_id.clone());
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
    }

    let mut sessions: Vec<OpenCodeSession> = Vec::new();
    let mut seen_ids: HashSet<String> = HashSet::new();

    for row in recent {
        if sessions.len() >= MAX_CONVERSATIONS {
            break;
        }
        if !visible.contains(&row.conversation_id) || seen_ids.contains(&row.conversation_id) {
            continue;
        }
        seen_ids.insert(row.conversation_id.clone());

        let created_at = parse_antigravity_time(&row.last_modified_time);
        let turn_id = row.conversation_id.clone();
        if hidden.get(&turn_id).is_some_and(|v| v == &turn_id) {
            hidden_ids.insert(turn_id);
            continue;
        }

        let mut act = read_activity(db_path, &row.conversation_id);
        let updated_at = created_at.max(act.latest_activity_time);

        let has_explicit_running =
            row.status == "CASCADE_RUN_STATUS_RUNNING" || row.not_fully_idle;
        let has_explicit_idle =
            row.status == "CASCADE_RUN_STATUS_IDLE" && !row.not_fully_idle;

        let working = if row.killed {
            false
        } else if has_explicit_running {
            now - updated_at < STALE_RUNNING_MS
        } else if has_explicit_idle {
            (now - updated_at < ACTIVE_MS) || (act.running && now - updated_at < STALE_RUNNING_MS)
        } else {
            now - updated_at < ACTIVE_MS
        };

        if working && !act.activity.is_empty() {
            for item in act.activity.iter_mut().rev() {
                if item.activity_type == OpenCodeActivityType::Tool {
                    if item.output.as_deref().unwrap_or("").is_empty() {
                        item.status = Some("running".to_string());
                    }
                    break;
                }
            }
        }

        let title = if !row.title.is_empty() {
            row.title.clone()
        } else if !row.preview.is_empty() {
            row.preview.clone()
        } else if !row.agent_name.is_empty() {
            row.agent_name.clone()
        } else {
            act.activity
                .iter()
                .find(|a| a.role == "user")
                .map(|a| head_chars(&a.text, 80))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "Antigravity".to_string())
        };

        let decoded_ws = decode_workspace_dir(&row.workspace_uris);
        let directory = if !decoded_ws.is_empty() {
            decoded_ws
        } else {
            h_dirs
                .get(&row.conversation_id)
                .cloned()
                .unwrap_or_default()
        };

        let parent_id = if !row.parent_conversation_id.is_empty() {
            Some(row.parent_conversation_id.clone())
        } else if row.nesting_depth > 0 {
            Some("nested".to_string())
        } else {
            None
        };

        sessions.push(OpenCodeSession {
            id: row.conversation_id.clone(),
            turn_id,
            title,
            directory,
            parent_id,
            agent: if row.agent_name.is_empty() {
                None
            } else {
                Some(row.agent_name.clone())
            },
            model: act.model,
            status: if working {
                OpenCodeSessionStatus::Working
            } else {
                OpenCodeSessionStatus::Completed
            },
            created_at,
            updated_at,
            completed_at: if working { None } else { Some(updated_at) },
            expires_at: None,
            activity: act.activity,
            source: Some(OpenCodeSessionSource::Antigravity),
            ..Default::default()
        });
    }

    Ok(sessions)
}

fn filled(s: &str) -> Option<&str> {
    if s.trim().is_empty() {
        None
    } else {
        Some(s)
    }
}

fn merge_session(a: OpenCodeSession, b: OpenCodeSession) -> OpenCodeSession {
    let (primary, other) = if b.activity.len() > a.activity.len() {
        (b, a)
    } else {
        (a, b)
    };
    let working = primary.status == OpenCodeSessionStatus::Working
        || other.status == OpenCodeSessionStatus::Working;
    let title = filled(&primary.title)
        .or_else(|| filled(&other.title))
        .unwrap_or(&primary.title)
        .to_string();
    let directory = filled(&primary.directory)
        .or_else(|| filled(&other.directory))
        .unwrap_or(&primary.directory)
        .to_string();
    let model = filled(&primary.model)
        .or_else(|| filled(&other.model))
        .unwrap_or(&primary.model)
        .to_string();
    let agent = primary.agent.or(other.agent);
    let parent_id = primary.parent_id.or(other.parent_id);
    let created_at = primary.created_at.max(other.created_at);
    let updated_at = primary.updated_at.max(other.updated_at);
    let completed_at = if working {
        None
    } else {
        primary.completed_at.or(other.completed_at)
    };

    OpenCodeSession {
        title,
        directory,
        agent,
        model,
        parent_id,
        status: if working {
            OpenCodeSessionStatus::Working
        } else {
            primary.status
        },
        created_at,
        updated_at,
        completed_at,
        ..primary
    }
}

/// Reads and merges all Antigravity stores for `db_paths` at timestamp `now`.
pub fn read_antigravity_sessions(
    db_paths: &[PathBuf],
    state_path: &Path,
    now: i64,
) -> OpenCodeSessionsSnapshot {
    let mut result = OpenCodeSessionsSnapshot {
        db_path: db_paths.first().map(|p| p.to_string_lossy().to_string()),
        sessions: Vec::new(),
        hidden_count: 0,
        checked_at: now,
        ..Default::default()
    };
    if db_paths.is_empty() {
        return result;
    }

    let hidden = read_hidden_map(state_path);
    let mut merged: HashMap<String, OpenCodeSession> = HashMap::new();
    let mut hidden_ids: HashSet<String> = HashSet::new();

    for db_path in db_paths {
        match read_root(db_path, now, &hidden, &mut hidden_ids) {
            Ok(sessions) => {
                clear_read_failure(db_path);
                for session in sessions {
                    let id = session.id.clone();
                    if let Some(existing) = merged.remove(&id) {
                        merged.insert(id, merge_session(existing, session));
                    } else {
                        merged.insert(id, session);
                    }
                }
            }
            Err(err) => {
                note_read_failure(db_path, &err);
            }
        }
    }

    let mut sessions: Vec<OpenCodeSession> = merged.into_values().collect();
    sessions.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    result.sessions = sessions;
    result.hidden_count = hidden_ids.len();
    result
}

fn hidden_state_path(state: &AppState) -> PathBuf {
    state.app_dir.join("antigravity-sessions-hidden.json")
}

#[tauri::command]
pub fn antigravity_sessions_list(
    state: tauri::State<'_, AppState>,
) -> Result<OpenCodeSessionsSnapshot, String> {
    let db_paths = find_antigravity_dbs(state.test_dir.as_deref());
    let state_path = hidden_state_path(&state);
    Ok(read_antigravity_sessions(&db_paths, &state_path, now_ms()))
}

#[tauri::command]
pub fn antigravity_sessions_dismiss(
    state: tauri::State<'_, AppState>,
    id: String,
    turn_id: String,
) -> Result<(), String> {
    dismiss_in_file(&hidden_state_path(&state), &id, &turn_id)
}

#[tauri::command]
pub fn antigravity_sessions_restore(state: tauri::State<'_, AppState>) -> Result<(), String> {
    restore_in_file(&hidden_state_path(&state))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "pp-test-agy-{name}-{}",
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn seed_store(
        root: &Path,
        id: &str,
        title: &str,
        age_ms: i64,
        now: i64,
        status: &str,
        marked: bool,
        marker_blob: bool,
        parent: &str,
    ) {
        fs::create_dir_all(root).unwrap();
        let db_path = root.join("conversation_summaries.db");
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS conversation_summaries (
              conversation_id text, title text NOT NULL DEFAULT '', preview text NOT NULL DEFAULT '',
              step_count integer NOT NULL DEFAULT 0, last_modified_time datetime NOT NULL,
              workspace_uris text NOT NULL, status text NOT NULL DEFAULT '', source text NOT NULL DEFAULT '',
              project_id text NOT NULL DEFAULT '', agent_name text NOT NULL DEFAULT '',
              parent_conversation_id text NOT NULL DEFAULT '', nesting_depth integer NOT NULL DEFAULT 0,
              not_fully_idle numeric NOT NULL DEFAULT false, killed numeric NOT NULL DEFAULT false);",
        ).unwrap();

        let ts_dt = chrono::DateTime::from_timestamp_millis(now - age_ms).unwrap();
        let stamp = ts_dt.format("%Y-%m-%d %H:%M:%S%.3f0000+00:00").to_string();
        let nfi = if status == "CASCADE_RUN_STATUS_RUNNING" { 1 } else { 0 };

        conn.execute(
            "INSERT INTO conversation_summaries (conversation_id, title, preview, step_count, last_modified_time, workspace_uris, status, parent_conversation_id, nesting_depth, not_fully_idle, killed)
             VALUES (?, ?, ?, 3, ?, ?, ?, ?, ?, ?, 0)",
            rusqlite::params![
                id,
                title,
                title,
                stamp,
                json!(["file:///c%3A/projects/demo"]).to_string(),
                status,
                parent,
                if parent.is_empty() { 0 } else { 1 },
                nfi
            ],
        ).unwrap();

        let conv_dir = root.join("conversations");
        fs::create_dir_all(&conv_dir).unwrap();
        let conv_db_path = conv_dir.join(format!("{id}.db"));
        let conv = Connection::open(&conv_db_path).unwrap();
        conv.execute_batch(
            "CREATE TABLE IF NOT EXISTS steps (idx integer PRIMARY KEY, metadata blob, step_payload blob);
             CREATE TABLE IF NOT EXISTS trajectory_metadata_blob (id text PRIMARY KEY, data blob);",
        ).unwrap();
        if marked {
            let meta = json!({"AbsolutePath": "C:\\tmp\\pp-prompt-1.txt"}).to_string();
            conv.execute(
                "INSERT INTO steps (idx, metadata) VALUES (0, ?)",
                rusqlite::params![meta.as_bytes()],
            ).unwrap();
        } else if marker_blob {
            let blob = json!({"prompt": "C:\\tmp\\pp-prompt-1.txt"}).to_string();
            conv.execute(
                "INSERT INTO trajectory_metadata_blob (id, data) VALUES ('m', ?)",
                rusqlite::params![blob.as_bytes()],
            ).unwrap();
        }
        drop(conv);
        drop(conn);

        // Backdate conversation DB mtime
        let target_time = UNIX_EPOCH + Duration::from_millis((now - age_ms).max(0) as u64);
        let f = fs::File::options().write(true).open(&conv_db_path).unwrap();
        f.set_modified(target_time).unwrap();
    }

    fn write_transcript(root: &Path, id: &str, lines: Vec<Value>, age_ms: i64, now: i64) {
        let log_dir = root.join("brain").join(id).join(".system_generated").join("logs");
        fs::create_dir_all(&log_dir).unwrap();
        let ts_dt = chrono::DateTime::from_timestamp_millis(now - age_ms).unwrap();
        let ts = ts_dt.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let serialized: Vec<String> = lines
            .into_iter()
            .map(|mut v| {
                if let Some(obj) = v.as_object_mut()
                    && !obj.contains_key("created_at")
                {
                    obj.insert("created_at".to_string(), Value::String(ts.clone()));
                }
                v.to_string()
            })
            .collect();
        let file_path = log_dir.join("transcript.jsonl");
        fs::write(&file_path, serialized.join("\n")).unwrap();
        let target_time = UNIX_EPOCH + Duration::from_millis((now - age_ms).max(0) as u64);
        let f = fs::File::options().write(true).open(&file_path).unwrap();
        f.set_modified(target_time).unwrap();
    }

    #[test]
    fn test_ide_cli_merge_and_running_rules() {
        let dir = temp_dir("merge");
        let ide_root = dir.join("antigravity");
        let cli_root = dir.join("antigravity-cli");
        let hidden = dir.join("hidden.json");
        let now = chrono::Utc::now().timestamp_millis();

        // Mirrored conversation: IDE has empty title + IDLE + no transcript, CLI has title + transcript
        seed_store(&ide_root, "mirrored", "", 0, now, "CASCADE_RUN_STATUS_IDLE", false, true, "");
        seed_store(&cli_root, "mirrored", "CLI Title", 0, now, "CASCADE_RUN_STATUS_IDLE", true, false, "");
        write_transcript(
            &cli_root,
            "mirrored",
            vec![
                json!({"step_index":0,"type":"USER_INPUT","content":"<ADDITIONAL_METADATA>noise</ADDITIONAL_METADATA><USER_REQUEST>Run tests</USER_REQUEST>"}),
                json!({"step_index":1,"type":"PLANNER_RESPONSE","model":"gemini-3","thinking":"Let me think","content":"Running","tool_calls":[{"name":"run_command","args":{"CommandLine":"\"pytest -q\""}}]}),
                json!({"step_index":2,"type":"GENERIC","status":"DONE","content":"Created At: x\nCompleted At: y\n42 passed"}),
            ],
            10_000, // 10s ago -> within 90s grace window
            now,
        );

        // Background RUNNING step 10 mins ago under IDLE summary -> still working (30m cap)
        seed_store(&cli_root, "bg-run", "Background", 10 * 60_000, now, "CASCADE_RUN_STATUS_IDLE", true, false, "");
        write_transcript(
            &cli_root,
            "bg-run",
            vec![
                json!({"step_index":0,"type":"USER_INPUT","content":"<USER_REQUEST>Long job</USER_REQUEST>"}),
                json!({"step_index":1,"type":"PLANNER_RESPONSE","tool_calls":[{"name":"run_command","args":{"CommandLine":"long.sh"}}]}),
                json!({"step_index":2,"type":"GENERIC","status":"RUNNING","content":"Still running"}),
            ],
            10 * 60_000,
            now,
        );

        // Truly finished 10 mins ago -> completed
        seed_store(&cli_root, "done", "Done", 10 * 60_000, now, "CASCADE_RUN_STATUS_IDLE", true, false, "");
        write_transcript(
            &cli_root,
            "done",
            vec![
                json!({"step_index":0,"type":"USER_INPUT","content":"<USER_REQUEST>Quick</USER_REQUEST>"}),
                json!({"step_index":1,"type":"PLANNER_RESPONSE","content":"All done."}),
            ],
            10 * 60_000,
            now,
        );

        // Subagent child without marker inherits visibility from parent
        seed_store(&cli_root, "child-sub", "Subagent", 60_000, now, "CASCADE_RUN_STATUS_RUNNING", false, false, "mirrored");

        let dbs = find_antigravity_dbs(Some(&dir));
        assert_eq!(dbs.len(), 2);

        let snap = read_antigravity_sessions(&dbs, &hidden, now);
        assert_eq!(snap.sessions.len(), 4);

        let mirrored = snap.sessions.iter().find(|s| s.id == "mirrored").unwrap();
        assert_eq!(mirrored.title, "CLI Title");
        assert_eq!(mirrored.directory, "c:/projects/demo");
        assert_eq!(mirrored.model, "gemini-3");
        assert_eq!(mirrored.status, OpenCodeSessionStatus::Working);
        assert_eq!(mirrored.activity[0].text, "Run tests");
        assert_eq!(mirrored.activity[1].reasoning.as_deref(), Some("Let me think"));
        assert_eq!(mirrored.activity[2].input.as_deref(), Some("pytest -q"));
        assert_eq!(mirrored.activity[2].output.as_deref(), Some("42 passed"));

        let bg = snap.sessions.iter().find(|s| s.id == "bg-run").unwrap();
        assert_eq!(bg.status, OpenCodeSessionStatus::Working);

        let done = snap.sessions.iter().find(|s| s.id == "done").unwrap();
        assert_eq!(done.status, OpenCodeSessionStatus::Completed);

        assert!(snap.sessions.iter().any(|s| s.id == "child-sub"));

        // Dismiss mirrored once -> hidden_count is 1 (deduped across IDE + CLI)
        dismiss_in_file(&hidden, "mirrored", "mirrored").unwrap();
        let after_hide = read_antigravity_sessions(&dbs, &hidden, now);
        assert_eq!(after_hide.hidden_count, 1);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_300_step_window_preserves_opening_prompt_and_unreadable_store() {
        let dir = temp_dir("window");
        let root = dir.join("antigravity-cli");
        let hidden = dir.join("hidden.json");
        let now = chrono::Utc::now().timestamp_millis();

        seed_store(&root, "long", "Long run", 1000, now, "CASCADE_RUN_STATUS_RUNNING", true, false, "");
        let mut lines = vec![json!({"step_index":0,"type":"USER_INPUT","content":"<USER_REQUEST>Initial Goal</USER_REQUEST>"})];
        for i in 1..=350 {
            lines.push(json!({"step_index":i,"type":"PLANNER_RESPONSE","content":format!("Step {i}")}));
        }
        write_transcript(&root, "long", lines, 1000, now);

        let bad_db = dir.join("bad.db");
        fs::write(&bad_db, b"not-a-sqlite-db").unwrap();

        let snap = read_antigravity_sessions(&[bad_db, root.join("conversation_summaries.db")], &hidden, now);
        assert_eq!(snap.sessions.len(), 1);
        let s = &snap.sessions[0];
        assert_eq!(s.activity.len(), 80);
        assert_eq!(s.activity[0].role, "user");
        assert_eq!(s.activity[0].text, "Initial Goal");
        assert_eq!(s.activity.last().unwrap().text, "Step 350");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_time_parsing_and_envelopes() {
        assert!(parse_antigravity_time("2026-09-24 08:18:24.1581864+00:00") > 0);
        assert_eq!(clean_tool_result("Created At: a\nCompleted At: b\nCreated At: c\n\nhello\nworld"), "hello\nworld");
        let prompt = clean_user_prompt(Some(&json!("Read the file at C:\\tmp\\pp-prompt-1.txt\nSummary of the file content: \"Build Tauri\"")));
        assert_eq!(prompt, "Build Tauri");
        let prompt = clean_user_prompt(Some(&json!(
            "Eres un experto.\n\nArregla la tabla.\n\n<!-- prompt-pad: pp-prompt-2.txt | summary: Arregla la tabla. -->"
        )));
        assert_eq!(prompt, "Eres un experto.\n\nArregla la tabla.");
    }
}
