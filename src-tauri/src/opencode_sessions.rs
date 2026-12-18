use chrono::{Datelike, Local, TimeZone};
use regex::Regex;
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use crate::app_state::AppState;
use crate::session_types::{
    OpenCodeActivity, OpenCodeActivityType, OpenCodeSession, OpenCodeSessionSource,
    OpenCodeSessionStatus, OpenCodeSessionsSnapshot,
};
use crate::types::{OpenCodeDayCost, OpenCodeModelCost, OpenCodeStats};

const RETENTION_MS: i64 = 30 * 60 * 1000;
const STALE_MS: i64 = 5 * 60 * 1000;
const MAX_AGE_MS: i64 = 24 * 60 * 60 * 1000;
const MAX_TOOL_TEXT: usize = 8000;

static CLOCK_OVERRIDE_MS: AtomicI64 = AtomicI64::new(-1);

/// Current wall-clock timestamp in milliseconds, or the test clock override when active.
pub fn now_ms() -> i64 {
    let override_ms = CLOCK_OVERRIDE_MS.load(Ordering::Relaxed);
    if override_ms >= 0 {
        override_ms
    } else {
        chrono::Utc::now().timestamp_millis()
    }
}

/// Sets or clears (`None`) the controlled test clock (only effective when `state.test_dir.is_some()`).
#[tauri::command]
pub fn test_set_clock_ms(state: tauri::State<'_, AppState>, ms: Option<i64>) -> Result<(), String> {
    if state.test_dir.is_some() {
        CLOCK_OVERRIDE_MS.store(ms.unwrap_or(-1), Ordering::Relaxed);
    }
    Ok(())
}

/// Locates `opencode.db` while enforcing strict test-mode isolation.
pub fn find_open_code_db(test_dir: Option<&Path>) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(explicit) = std::env::var("PROMPT_PAD_OPENCODE_DB") {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            candidates.push(PathBuf::from(trimmed));
        }
    }

    if let Some(dir) = test_dir {
        candidates.push(dir.join("opencode.db"));
    } else {
        let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
        let xdg_data = std::env::var("XDG_DATA_HOME")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".local").join("share"));
        candidates.push(xdg_data.join("opencode").join("opencode.db"));

        if let Ok(appdata) = std::env::var("APPDATA")
            && !appdata.trim().is_empty()
        {
            candidates.push(PathBuf::from(appdata).join("opencode").join("opencode.db"));
        }

        candidates.push(
            home.join("Library")
                .join("Application Support")
                .join("opencode")
                .join("opencode.db"),
        );
    }

    candidates.into_iter().find(|p| p.exists())
}

fn head_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    s.chars().take(max_chars).collect()
}

fn tail_chars(s: &str, max_chars: usize) -> String {
    let total = s.chars().count();
    if total <= max_chars {
        return s.to_string();
    }
    s.chars().skip(total - max_chars).collect()
}

/// Drops Prompt Pad's trailing metadata comment so the board shows the prompt
/// itself; legacy seeds still collapse to their one-line summary.
fn seed_aware_text(text: &str) -> String {
    static COMMENT_RE: OnceLock<Regex> = OnceLock::new();
    static SUMMARY_RE: OnceLock<Regex> = OnceLock::new();

    let cleaned = text.replace("\r\n", "\n");
    if cleaned.contains("pp-prompt-") {
        let comment_re =
            COMMENT_RE.get_or_init(|| Regex::new(r"(?is)\s*<!--\s*prompt-pad:.*?-->").unwrap());
        let without_comment = comment_re.replace_all(&cleaned, "");
        if without_comment != cleaned {
            return without_comment.trim().to_string();
        }
        let summary_re = SUMMARY_RE
            .get_or_init(|| Regex::new(r"(?i)Summary of the file content:\s*(.+)").unwrap());
        if let Some(caps) = summary_re.captures(&cleaned)
            && let Some(m) = caps.get(1)
        {
            return m.as_str().trim().to_string();
        }
    }
    cleaned
}

fn parse_object(data: Option<&str>) -> Map<String, Value> {
    let Some(raw) = data else {
        return Map::new();
    };
    if raw.trim().is_empty() {
        return Map::new();
    }
    match serde_json::from_str::<Value>(raw) {
        Ok(Value::Object(map)) => map,
        _ => Map::new(),
    }
}

fn is_truthy(val: Option<&Value>) -> bool {
    match val {
        None | Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Number(n)) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        _ => true,
    }
}

fn non_empty_str(val: Option<&Value>) -> Option<&str> {
    match val {
        Some(Value::String(s)) if !s.trim().is_empty() => Some(s.as_str()),
        _ => None,
    }
}

fn as_i64(val: Option<&Value>) -> Option<i64> {
    match val {
        Some(Value::Number(n)) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        _ => None,
    }
}

/// Extracts the command or arguments a tool ran with.
pub fn tool_input_text(value: &Map<String, Value>) -> String {
    let input = value
        .get("state")
        .and_then(|s| s.as_object())
        .and_then(|s| s.get("input"));
    let Some(input_val) = input else {
        return String::new();
    };
    if let Some(s) = input_val.as_str() {
        return head_chars(s, MAX_TOOL_TEXT);
    }
    let Some(obj) = input_val.as_object() else {
        return String::new();
    };
    for key in ["command", "filePath", "pattern", "query", "url", "path"] {
        if let Some(s) = non_empty_str(obj.get(key)) {
            return head_chars(s, MAX_TOOL_TEXT);
        }
    }
    if let Ok(json) = serde_json::to_string(input_val)
        && !json.is_empty()
        && json != "{}"
    {
        return head_chars(&json, MAX_TOOL_TEXT);
    }
    String::new()
}

fn content_text(content: Option<&Value>) -> String {
    let Some(Value::Array(items)) = content else {
        return String::new();
    };
    let mut texts: Vec<&str> = Vec::new();
    for part in items {
        if let Some(s) = part.as_str() {
            if !s.trim().is_empty() {
                texts.push(s);
            }
        } else if let Some(s) = part
            .as_object()
            .and_then(|o| o.get("text"))
            .and_then(|t| t.as_str())
            && !s.trim().is_empty()
        {
            texts.push(s);
        }
    }
    texts.join("\n")
}

/// Extracts the captured output or error message from a tool call state.
pub fn tool_output_text(value: &Map<String, Value>) -> String {
    let Some(state) = value.get("state").and_then(|s| s.as_object()) else {
        return String::new();
    };
    let content_str = content_text(state.get("content"));
    let meta_output = state
        .get("metadata")
        .and_then(|m| m.as_object())
        .and_then(|m| m.get("output"));

    let candidates: [Option<Value>; 4] = [
        state.get("error").cloned(),
        if content_str.is_empty() {
            None
        } else {
            Some(Value::String(content_str))
        },
        state.get("output").cloned(),
        meta_output.cloned(),
    ];

    for cand in candidates.into_iter().flatten() {
        if let Some(s) = cand.as_str() {
            if !s.trim().is_empty() {
                return head_chars(s, MAX_TOOL_TEXT);
            }
        } else if let Some(obj) = cand.as_object() {
            let message = obj
                .get("data")
                .and_then(|d| d.as_object())
                .and_then(|d| d.get("message"))
                .or_else(|| obj.get("message"))
                .and_then(|m| m.as_str());
            if let Some(msg) = message
                && !msg.trim().is_empty()
            {
                return head_chars(msg, MAX_TOOL_TEXT);
            }
        }
    }
    String::new()
}

fn subagent_result_text(value: &str) -> String {
    static OPEN_RE: OnceLock<Regex> = OnceLock::new();
    static CLOSE_RE: OnceLock<Regex> = OnceLock::new();
    let open_re = OPEN_RE.get_or_init(|| Regex::new(r"(?is)^\s*<subagent\b[^>]*>\s*").unwrap());
    let close_re = CLOSE_RE.get_or_init(|| Regex::new(r"(?is)\s*</subagent>\s*$").unwrap());
    let s = open_re.replace(value, "");
    let s = close_re.replace(&s, "");
    s.trim().to_string()
}

fn subagent_input_summary(input: Option<&Map<String, Value>>) -> String {
    let Some(inp) = input else {
        return String::new();
    };
    let mut parts: Vec<&str> = Vec::new();
    if let Some(agent) = non_empty_str(inp.get("agent")) {
        parts.push(agent);
    }
    if let Some(desc) = non_empty_str(inp.get("description")) {
        parts.push(desc);
    }
    parts.join(" · ")
}

fn content_activity(content: Option<&Value>, role: &str, message_id: &str) -> Vec<OpenCodeActivity> {
    let Some(Value::Array(items)) = content else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (index, raw) in items.iter().enumerate() {
        let Some(part) = raw.as_object() else {
            continue;
        };
        let ptype = part.get("type").and_then(|v| v.as_str()).unwrap_or("");
        if ptype == "text" {
            if let Some(text) = part.get("text").and_then(|v| v.as_str()) {
                let display = seed_aware_text(text);
                if !display.trim().is_empty() {
                    out.push(OpenCodeActivity {
                        id: format!("{message_id}:{index}"),
                        role: role.to_string(),
                        activity_type: OpenCodeActivityType::Text,
                        text: if role == "user" {
                            head_chars(&display, 6000)
                        } else {
                            tail_chars(&display, 6000)
                        },
                        ..Default::default()
                    });
                }
            }
        } else if ptype == "tool" {
            let empty_map = Map::new();
            let state = part
                .get("state")
                .and_then(|v| v.as_object())
                .unwrap_or(&empty_map);
            let name = part
                .get("name")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("tool")
                .to_string();
            let input_obj = state.get("input").and_then(|v| v.as_object());
            let input = if name == "subagent" {
                subagent_input_summary(input_obj)
            } else {
                let mut wrapper = Map::new();
                wrapper.insert("state".to_string(), Value::Object(state.clone()));
                tool_input_text(&wrapper)
            };
            let raw_output = {
                let mut wrapper = Map::new();
                wrapper.insert("state".to_string(), Value::Object(state.clone()));
                tool_output_text(&wrapper)
            };
            let output = if name == "subagent" {
                subagent_result_text(&raw_output)
            } else {
                raw_output
            };
            let title_raw = state
                .get("title")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    input_obj
                        .and_then(|i| i.get("description"))
                        .and_then(|v| v.as_str())
                })
                .unwrap_or("");
            let title = head_chars(title_raw, 1000);
            let child_id = if name == "subagent" {
                state
                    .get("metadata")
                    .and_then(|m| m.as_object())
                    .and_then(|m| m.get("sessionID"))
                    .and_then(|v| v.as_str())
                    .or_else(|| {
                        input_obj
                            .and_then(|i| i.get("sessionID"))
                            .and_then(|v| v.as_str())
                    })
                    .map(str::to_string)
            } else {
                None
            };
            let status = state
                .get("status")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("pending")
                .to_string();
            out.push(OpenCodeActivity {
                id: format!("{message_id}:{index}"),
                role: role.to_string(),
                activity_type: OpenCodeActivityType::Tool,
                text: title,
                tool: Some(name),
                status: Some(status),
                input: Some(input),
                output: Some(output),
                child_id,
                ..Default::default()
            });
        }
    }
    out
}

pub(crate) fn read_hidden_map(path: &Path) -> HashMap<String, String> {
    let Ok(raw) = fs::read_to_string(path) else {
        return HashMap::new();
    };
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&raw) else {
        return HashMap::new();
    };
    map.into_iter()
        .filter_map(|(k, v)| v.as_str().map(|s| (k, s.to_string())))
        .collect()
}

pub(crate) fn save_hidden_map(path: &Path, hidden: &HashMap<String, String>) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let tmp = PathBuf::from(format!("{}.tmp", path.display()));
    let json = serde_json::to_string_pretty(hidden).map_err(|e| e.to_string())?;
    fs::write(&tmp, json).map_err(|e| e.to_string())?;
    fs::rename(&tmp, path).map_err(|e| e.to_string())?;
    Ok(())
}

pub(crate) fn dismiss_in_file(path: &Path, id: &str, turn_id: &str) -> Result<(), String> {
    if id.chars().count() > 256 || turn_id.chars().count() > 256 {
        return Err("Invalid session".to_string());
    }
    let mut hidden = read_hidden_map(path);
    hidden.insert(id.to_string(), turn_id.to_string());
    save_hidden_map(path, &hidden)
}

pub(crate) fn restore_in_file(path: &Path) -> Result<(), String> {
    save_hidden_map(path, &HashMap::new())
}

fn hidden_state_path(state: &AppState) -> PathBuf {
    state.app_dir.join("opencode-sessions-hidden.json")
}

struct SessionRow {
    id: String,
    title: String,
    directory: String,
    parent_id: Option<String>,
    agent: Option<String>,
    time_created: i64,
    time_updated: i64,
    message_id: Option<String>,
    message_updated: Option<i64>,
    data: Option<String>,
}

struct SessionV2Row {
    id: String,
    slug: Option<String>,
    title: Option<String>,
    directory: Option<String>,
    parent_id: Option<String>,
    agent: Option<String>,
    model: Option<String>,
    time_created: i64,
    time_updated: i64,
    time_idle: Option<i64>,
    time_archived: Option<i64>,
}

struct SessionV2MessageRow {
    id: String,
    msg_type: String,
    data: String,
    time_created: i64,
}

fn open_readonly_db(path: &Path) -> Result<Connection, String> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(path, flags).map_err(|e| e.to_string())?;
    conn.busy_timeout(Duration::from_millis(1000))
        .map_err(|e| e.to_string())?;
    Ok(conn)
}

fn table_columns(conn: &Connection, table: &str) -> Result<HashSet<String>, String> {
    let mut stmt = conn
        .prepare(&format!("PRAGMA table_info(\"{table}\")"))
        .map_err(|e| e.to_string())?;
    let cols = stmt
        .query_map([], |row| row.get::<_, String>(1))
        .map_err(|e| e.to_string())?
        .collect::<Result<HashSet<String>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(cols)
}

fn is_terminal_finish(data: &Map<String, Value>) -> bool {
    let completed_is_num = data
        .get("time")
        .and_then(|t| t.as_object())
        .and_then(|t| t.get("completed"))
        .is_some_and(|v| v.is_number());
    let finish = data.get("finish").and_then(|f| f.as_str()).unwrap_or("");
    completed_is_num && matches!(finish, "stop" | "length" | "content-filter")
}

/// Reads OpenCode v1 & v2 sessions from `db_path` at timestamp `now`.
pub fn read_opencode_sessions(
    db_path: Option<&Path>,
    state_path: &Path,
    now: i64,
) -> Result<OpenCodeSessionsSnapshot, String> {
    let db_path_str = db_path.map(|p| p.to_string_lossy().to_string());
    let mut result = OpenCodeSessionsSnapshot {
        db_path: db_path_str,
        sessions: Vec::new(),
        hidden_count: 0,
        checked_at: now,
        ..Default::default()
    };
    let Some(path) = db_path else {
        return Ok(result);
    };

    let mut db = open_readonly_db(path)?;
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Deferred)
        .map_err(|e| e.to_string())?;

    let columns = table_columns(&tx, "session")?;
    if !["id", "title", "directory", "time_created", "time_updated"]
        .iter()
        .all(|c| columns.contains(*c))
    {
        return Err("Unsupported OpenCode session schema".to_string());
    }

    let parent_col = if columns.contains("parent_id") {
        "s.parent_id"
    } else {
        "NULL AS parent_id"
    };
    let agent_col = if columns.contains("agent") {
        "s.agent"
    } else {
        "NULL AS agent"
    };
    let where_archived = if columns.contains("time_archived") {
        "WHERE s.time_archived IS NULL"
    } else {
        ""
    };

    let sql = format!(
        "SELECT s.id, s.title, s.directory, {parent_col}, {agent_col},
           s.time_created, s.time_updated, m.id AS message_id, m.time_updated AS message_updated, m.data
         FROM session s LEFT JOIN message m ON m.id = (
           SELECT id FROM message WHERE session_id = s.id ORDER BY time_created DESC, id DESC LIMIT 1
         )
         {where_archived}
         ORDER BY s.time_created DESC, s.id"
    );

    let rows: Vec<SessionRow> = {
        let mut stmt = tx.prepare(&sql).map_err(|e| e.to_string())?;
        let mapped = stmt
            .query_map([], |row| {
                Ok(SessionRow {
                    id: row.get::<_, String>(0)?,
                    title: row.get::<_, Option<String>>(1)?.unwrap_or_default(),
                    directory: row.get::<_, Option<String>>(2)?.unwrap_or_default(),
                    parent_id: row.get::<_, Option<String>>(3)?,
                    agent: row.get::<_, Option<String>>(4)?,
                    time_created: row.get::<_, Option<i64>>(5)?.unwrap_or(0),
                    time_updated: row.get::<_, Option<i64>>(6)?.unwrap_or(0),
                    message_id: row.get::<_, Option<String>>(7)?,
                    message_updated: row.get::<_, Option<i64>>(8)?,
                    data: row.get::<_, Option<String>>(9)?,
                })
            })
            .map_err(|e| e.to_string())?;
        mapped.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())?
    };

    let mut user_query = tx
        .prepare(
            "SELECT id FROM message WHERE session_id = ?
             AND json_valid(data) AND json_extract(data, '$.role') = 'user'
             ORDER BY time_created DESC, id DESC LIMIT 1",
        )
        .map_err(|e| e.to_string())?;
    let mut latest_parts = tx
        .prepare("SELECT MAX(time_updated) AS updated FROM part WHERE message_id = ?")
        .map_err(|e| e.to_string())?;
    let mut messages_stmt = tx
        .prepare("SELECT id, data FROM message WHERE session_id = ? ORDER BY time_created DESC, id DESC LIMIT 12")
        .map_err(|e| e.to_string())?;
    let mut parts_stmt = tx
        .prepare("SELECT id, data FROM part WHERE message_id = ? ORDER BY id DESC LIMIT 80")
        .map_err(|e| e.to_string())?;

    let hidden = read_hidden_map(state_path);
    let mut child_by_title: HashMap<String, String> = HashMap::new();
    for candidate in &rows {
        if let Some(ref pid) = candidate.parent_id
            && !pid.is_empty()
            && !candidate.title.is_empty()
        {
            child_by_title.insert(
                format!("{pid}\0{}", candidate.title.trim().to_lowercase()),
                candidate.id.clone(),
            );
        }
    }

    for row in &rows {
        let data = parse_object(row.data.as_deref());
        let role = data.get("role").and_then(|r| r.as_str()).unwrap_or("");
        let has_error = is_truthy(data.get("error"));
        let terminal = role == "assistant" && (has_error || is_terminal_finish(&data));
        let completed_at = if terminal {
            Some(
                as_i64(
                    data.get("time")
                        .and_then(|t| t.as_object())
                        .and_then(|t| t.get("completed")),
                )
                .or(row.message_updated)
                .unwrap_or(row.time_updated),
            )
        } else {
            None
        };
        if let Some(c) = completed_at
            && now >= c + RETENTION_MS
        {
            continue;
        }
        let part_time: Option<i64> = match row.message_id {
            Some(ref mid) => latest_parts
                .query_row([mid], |r| r.get::<_, Option<i64>>(0))
                .optional()
                .map_err(|e| e.to_string())?
                .flatten(),
            None => None,
        };
        let msg_or_created = row
            .message_updated
            .filter(|&v| v != 0)
            .unwrap_or(row.time_created);
        let updated_at = msg_or_created.max(part_time.unwrap_or(0));
        if completed_at.is_none() && now - updated_at > MAX_AGE_MS {
            continue;
        }
        let turn_id = user_query
            .query_row([&row.id], |r| r.get::<_, String>(0))
            .optional()
            .map_err(|e| e.to_string())?
            .unwrap_or_else(|| row.id.clone());

        if hidden.get(&row.id).is_some_and(|v| v == &turn_id || v == &row.id) {
            result.hidden_count += 1;
            continue;
        }

        let status = if terminal {
            if has_error {
                OpenCodeSessionStatus::Error
            } else {
                OpenCodeSessionStatus::Completed
            }
        } else if now - updated_at >= STALE_MS {
            OpenCodeSessionStatus::Unknown
        } else if role == "assistant" {
            OpenCodeSessionStatus::Working
        } else if role == "user" || row.message_id.is_none() {
            OpenCodeSessionStatus::Waiting
        } else {
            OpenCodeSessionStatus::Unknown
        };

        let mut activity: Vec<OpenCodeActivity> = Vec::new();
        let mut model = String::new();

        let mut msg_rows: Vec<(String, String)> = messages_stmt
            .query_map([&row.id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                ))
            })
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        msg_rows.reverse();

        for (msg_id, msg_data) in msg_rows {
            let info = parse_object(Some(&msg_data));
            if let Some(model_id) = non_empty_str(info.get("modelID")) {
                let provider = non_empty_str(info.get("providerID"));
                model = match provider {
                    Some(p) => format!("{p}/{model_id}"),
                    None => model_id.to_string(),
                };
            } else if let Some(model_obj) = info.get("model").and_then(|m| m.as_object())
                && let Some(model_id) = non_empty_str(model_obj.get("modelID"))
            {
                let provider = non_empty_str(model_obj.get("providerID"));
                model = match provider {
                    Some(p) => format!("{p}/{model_id}"),
                    None => model_id.to_string(),
                };
            }

            let info_role = info
                .get("role")
                .and_then(|r| r.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("assistant");

            let mut part_rows: Vec<(String, String)> = parts_stmt
                .query_map([&msg_id], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                    ))
                })
                .map_err(|e| e.to_string())?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())?;
            part_rows.reverse();

            for (part_id, part_data) in part_rows {
                let value = parse_object(Some(&part_data));
                let ptype = value.get("type").and_then(|t| t.as_str()).unwrap_or("");
                if ptype == "text" {
                    if let Some(text) = value.get("text").and_then(|t| t.as_str()) {
                        let display = seed_aware_text(text);
                        if !display.trim().is_empty() {
                            activity.push(OpenCodeActivity {
                                id: part_id,
                                role: info_role.to_string(),
                                activity_type: OpenCodeActivityType::Text,
                                text: if info_role == "user" {
                                    head_chars(&display, 6000)
                                } else {
                                    tail_chars(&display, 6000)
                                },
                                ..Default::default()
                            });
                        }
                    }
                } else if ptype == "tool" {
                    let name = value
                        .get("tool")
                        .and_then(|t| t.as_str())
                        .filter(|s| !s.is_empty())
                        .unwrap_or("tool")
                        .to_string();
                    let state_obj = value.get("state").and_then(|s| s.as_object());
                    let input_obj = state_obj.and_then(|s| s.get("input")).and_then(|i| i.as_object());
                    let command = if name == "subagent" {
                        subagent_input_summary(input_obj)
                    } else {
                        tool_input_text(&value)
                    };
                    let raw_output = tool_output_text(&value);
                    let output = if name == "subagent" {
                        subagent_result_text(&raw_output)
                    } else {
                        raw_output
                    };
                    let title_raw = state_obj
                        .and_then(|s| s.get("title"))
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                        .or_else(|| {
                            input_obj
                                .and_then(|i| i.get("description"))
                                .and_then(|v| v.as_str())
                        })
                        .unwrap_or("");
                    let title = head_chars(title_raw, 1000);
                    let child_id = if name == "subagent" {
                        state_obj
                            .and_then(|s| s.get("metadata"))
                            .and_then(|m| m.as_object())
                            .and_then(|m| m.get("sessionID"))
                            .and_then(|v| v.as_str())
                            .map(str::to_string)
                            .or_else(|| {
                                input_obj
                                    .and_then(|i| i.get("sessionID"))
                                    .and_then(|v| v.as_str())
                                    .map(str::to_string)
                            })
                            .or_else(|| {
                                if title.trim().is_empty() {
                                    None
                                } else {
                                    child_by_title
                                        .get(&format!("{}\0{}", row.id, title.trim().to_lowercase()))
                                        .cloned()
                                }
                            })
                    } else {
                        None
                    };
                    let tool_status = state_obj
                        .and_then(|s| s.get("status"))
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                        .unwrap_or("pending")
                        .to_string();
                    activity.push(OpenCodeActivity {
                        id: part_id,
                        role: info_role.to_string(),
                        activity_type: OpenCodeActivityType::Tool,
                        text: title,
                        tool: Some(name),
                        status: Some(tool_status),
                        input: Some(command),
                        output: Some(output),
                        child_id,
                        ..Default::default()
                    });
                }
            }

            if is_truthy(info.get("error")) {
                let err_msg = info
                    .get("error")
                    .and_then(|e| e.as_object())
                    .and_then(|e| {
                        e.get("data")
                            .and_then(|d| d.as_object())
                            .and_then(|d| d.get("message"))
                            .or_else(|| e.get("name"))
                    })
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("Error");
                activity.push(OpenCodeActivity {
                    id: format!("{msg_id}-error"),
                    role: "assistant".to_string(),
                    activity_type: OpenCodeActivityType::Text,
                    text: head_chars(err_msg, 1000),
                    ..Default::default()
                });
            }
        }

        let start_idx = activity.len().saturating_sub(80);
        let tail_activity = activity.split_off(start_idx);

        result.sessions.push(OpenCodeSession {
            id: row.id.clone(),
            turn_id,
            title: row.title.clone(),
            directory: row.directory.clone(),
            parent_id: row.parent_id.clone(),
            agent: row.agent.clone().filter(|s| !s.is_empty()),
            model,
            status,
            created_at: row.time_created,
            updated_at,
            completed_at,
            expires_at: completed_at.map(|c| c + RETENTION_MS),
            activity: tail_activity,
            source: Some(OpenCodeSessionSource::OpenCode),
            ..Default::default()
        });
    }

    drop(user_query);
    drop(latest_parts);
    drop(messages_stmt);
    drop(parts_stmt);

    read_v2(&tx, now, &mut result, &hidden)?;

    result
        .sessions
        .sort_by(|a, b| b.created_at.cmp(&a.created_at).then_with(|| a.id.cmp(&b.id)));
    Ok(result)
}

fn read_v2(
    db: &Connection,
    now: i64,
    result: &mut OpenCodeSessionsSnapshot,
    hidden: &HashMap<String, String>,
) -> Result<(), String> {
    let tables: HashSet<String> = {
        let mut stmt = db
            .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
            .map_err(|e| e.to_string())?;
        let mapped = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(|e| e.to_string())?;
        mapped.collect::<Result<HashSet<_>, _>>().map_err(|e| e.to_string())?
    };

    if !tables.contains("session_v2") || !tables.contains("session_message") {
        return Ok(());
    }

    let columns = table_columns(db, "session_v2")?;
    let agent_col = if columns.contains("agent") {
        "agent"
    } else {
        "'' AS agent"
    };
    let model_col = if columns.contains("model") {
        "model"
    } else {
        "NULL AS model"
    };

    let sql = format!(
        "SELECT id, slug, title, directory, parent_id, {agent_col}, {model_col},
           time_created, time_updated, time_idle, time_archived
         FROM session_v2
         ORDER BY time_created DESC, id
         LIMIT 400"
    );

    let rows: Vec<SessionV2Row> = {
        let mut stmt = db.prepare(&sql).map_err(|e| e.to_string())?;
        let mapped = stmt
            .query_map([], |r| {
                Ok(SessionV2Row {
                    id: r.get::<_, String>(0)?,
                    slug: r.get::<_, Option<String>>(1)?,
                    title: r.get::<_, Option<String>>(2)?,
                    directory: r.get::<_, Option<String>>(3)?,
                    parent_id: r.get::<_, Option<String>>(4)?,
                    agent: r.get::<_, Option<String>>(5)?,
                    model: r.get::<_, Option<String>>(6)?,
                    time_created: r.get::<_, Option<i64>>(7)?.unwrap_or(0),
                    time_updated: r.get::<_, Option<i64>>(8)?.unwrap_or(0),
                    time_idle: r.get::<_, Option<i64>>(9)?,
                    time_archived: r.get::<_, Option<i64>>(10)?,
                })
            })
            .map_err(|e| e.to_string())?;
        mapped.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())?
    };

    let mut user_query = db
        .prepare("SELECT id FROM session_message WHERE session_id = ? AND type = 'user' ORDER BY time_created DESC, seq DESC LIMIT 1")
        .map_err(|e| e.to_string())?;
    let mut messages_stmt = db
        .prepare("SELECT id, type, data, time_created FROM session_message WHERE session_id = ? ORDER BY time_created DESC, seq DESC LIMIT 20")
        .map_err(|e| e.to_string())?;

    // OpenCode 2.3+ externalizes assistant parts into `session_part` and leaves
    // `session_message.data.content` empty. Older databases have no part table,
    // so the inline content path stays as the fallback.
    let part_columns = if tables.contains("session_part") {
        table_columns(db, "session_part")?
    } else {
        HashSet::new()
    };
    let has_session_part = ["message_id", "ordinal", "data"]
        .iter()
        .all(|c| part_columns.contains(*c));
    let mut parts_stmt = if has_session_part {
        let type_col = if part_columns.contains("type") {
            "type"
        } else {
            "NULL AS type"
        };
        Some(
            db.prepare(&format!(
                "SELECT ordinal, {type_col}, data FROM session_part WHERE message_id = ? ORDER BY ordinal ASC"
            ))
            .map_err(|e| e.to_string())?,
        )
    } else {
        None
    };

    let mut child_by_title: HashMap<String, String> = HashMap::new();
    for candidate in &rows {
        if let Some(ref pid) = candidate.parent_id
            && !pid.is_empty()
            && let Some(ref title) = candidate.title
            && !title.is_empty()
        {
            child_by_title.insert(
                format!("{pid}\0{}", title.trim().to_lowercase()),
                candidate.id.clone(),
            );
        }
    }

    for row in &rows {
        if row.time_archived.is_some_and(|v| v != 0) {
            continue;
        }
        if result.sessions.iter().any(|s| s.id == row.id) {
            continue;
        }

        let mut message_rows: Vec<SessionV2MessageRow> = messages_stmt
            .query_map([&row.id], |r| {
                Ok(SessionV2MessageRow {
                    id: r.get::<_, String>(0)?,
                    msg_type: r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                    data: r.get::<_, Option<String>>(2)?.unwrap_or_default(),
                    time_created: r.get::<_, Option<i64>>(3)?.unwrap_or(0),
                })
            })
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        message_rows.reverse();

        let last = message_rows
            .iter()
            .rev()
            .find(|m| m.msg_type != "compaction" && m.msg_type != "system");

        let last_data = last
            .map(|m| parse_object(Some(&m.data)))
            .unwrap_or_default();
        let idle = if last.is_some_and(|m| m.msg_type == "idle") {
            Some(&last_data)
        } else {
            None
        };
        let last_has_error = is_truthy(last_data.get("error"));
        let terminal = idle.is_some()
            || (last.is_some_and(|m| m.msg_type == "assistant")
                && (last_has_error || is_terminal_finish(&last_data)));
        let failed = last_has_error
            || idle.is_some_and(|i| {
                non_empty_str(i.get("outcome")).is_some_and(|outcome| outcome != "succeeded")
            });

        let last_time_obj = last_data.get("time").and_then(|t| t.as_object());
        let completed_at = if terminal {
            Some(
                as_i64(last_time_obj.and_then(|t| t.get("completed")))
                    .or_else(|| as_i64(last_time_obj.and_then(|t| t.get("created"))))
                    .or_else(|| last.map(|m| m.time_created))
                    .or(row.time_idle)
                    .unwrap_or(row.time_updated),
            )
        } else {
            None
        };
        if let Some(c) = completed_at
            && now >= c + RETENTION_MS
        {
            continue;
        }
        let updated_at = row
            .time_created
            .max(row.time_updated)
            .max(as_i64(last_time_obj.and_then(|t| t.get("created"))).unwrap_or(0))
            .max(as_i64(last_time_obj.and_then(|t| t.get("completed"))).unwrap_or(0));
        if completed_at.is_none() && now - updated_at > MAX_AGE_MS {
            continue;
        }

        let turn_id = user_query
            .query_row([&row.id], |r| r.get::<_, String>(0))
            .optional()
            .map_err(|e| e.to_string())?
            .unwrap_or_else(|| row.id.clone());

        if hidden.get(&row.id).is_some_and(|v| v == &turn_id || v == &row.id) {
            result.hidden_count += 1;
            continue;
        }

        let status = if terminal {
            if failed {
                OpenCodeSessionStatus::Error
            } else {
                OpenCodeSessionStatus::Completed
            }
        } else if now - updated_at >= STALE_MS {
            OpenCodeSessionStatus::Unknown
        } else if last.is_some_and(|m| {
            matches!(m.msg_type.as_str(), "assistant" | "synthetic" | "system")
        }) {
            OpenCodeSessionStatus::Working
        } else {
            OpenCodeSessionStatus::Waiting
        };

        let mut activity: Vec<OpenCodeActivity> = Vec::new();
        let mut model = String::new();
        let session_model = parse_object(row.model.as_deref());
        if let Some(id_str) = non_empty_str(session_model.get("id")) {
            let provider = non_empty_str(session_model.get("providerID"));
            model = match provider {
                Some(p) => format!("{p}/{id_str}"),
                None => id_str.to_string(),
            };
        }

        for msg in &message_rows {
            let info = parse_object(Some(&msg.data));
            if let Some(model_obj) = info.get("model").and_then(|m| m.as_object())
                && let Some(id_str) = non_empty_str(model_obj.get("id"))
            {
                let provider = non_empty_str(model_obj.get("providerID"));
                model = match provider {
                    Some(p) => format!("{p}/{id_str}"),
                    None => id_str.to_string(),
                };
            }

            if msg.msg_type == "user" {
                let text = info
                    .get("text")
                    .and_then(|t| t.as_str())
                    .map(str::to_string)
                    .unwrap_or_else(|| content_text(info.get("content")));
                if !text.trim().is_empty() {
                    activity.push(OpenCodeActivity {
                        id: msg.id.clone(),
                        role: "user".to_string(),
                        activity_type: OpenCodeActivityType::Text,
                        text: tail_chars(&text, 6000),
                        ..Default::default()
                    });
                }
            } else if msg.msg_type == "assistant" {
                let inline_content = info.get("content");
                let has_inline_content = inline_content
                    .and_then(|c| c.as_array())
                    .is_some_and(|items| !items.is_empty());
                if has_inline_content {
                    activity.extend(content_activity(inline_content, "assistant", &msg.id));
                } else if let Some(stmt) = parts_stmt.as_mut() {
                    let part_rows = stmt
                        .query_map([&msg.id], |r| {
                            Ok((
                                r.get::<_, Option<i64>>(0)?,
                                r.get::<_, Option<String>>(1)?,
                                r.get::<_, Option<String>>(2)?,
                            ))
                        })
                        .map_err(|e| e.to_string())?;
                    let mut part_values: Vec<Value> = Vec::new();
                    for part_row in part_rows {
                        let (ordinal, part_type, part_data) =
                            part_row.map_err(|e| e.to_string())?;
                        let mut part = parse_object(part_data.as_deref());
                        if !part.contains_key("type")
                            && let Some(t) = part_type.as_deref().filter(|s| !s.is_empty())
                        {
                            part.insert("type".to_string(), Value::String(t.to_string()));
                        }
                        if !part.is_empty() {
                            if let Some(ord) = ordinal
                                && !part.contains_key("ordinal")
                            {
                                part.insert("ordinal".to_string(), Value::from(ord));
                            }
                            part_values.push(Value::Object(part));
                        }
                    }
                    if !part_values.is_empty() {
                        activity.extend(content_activity(
                            Some(&Value::Array(part_values)),
                            "assistant",
                            &msg.id,
                        ));
                    }
                }
            } else if msg.msg_type == "synthetic" {
                let meta = info.get("metadata").and_then(|m| m.as_object());
                if meta.and_then(|m| m.get("source")).and_then(|v| v.as_str()) == Some("subagent")
                    && let Some(raw_text) = info.get("text").and_then(|v| v.as_str())
                {
                    let text = subagent_result_text(raw_text);
                    let already_shown = activity.iter().any(|item| {
                        item.activity_type == OpenCodeActivityType::Tool
                            && item.tool.as_deref() == Some("subagent")
                            && item.output.as_deref() == Some(text.as_str())
                    });
                    if !text.is_empty() && !already_shown {
                        let role = meta
                            .and_then(|m| m.get("agent"))
                            .and_then(|v| v.as_str())
                            .filter(|s| !s.is_empty())
                            .unwrap_or("subagent")
                            .to_string();
                        activity.push(OpenCodeActivity {
                            id: msg.id.clone(),
                            role,
                            activity_type: OpenCodeActivityType::Text,
                            text: tail_chars(&text, 6000),
                            ..Default::default()
                        });
                    }
                }
            }

            if is_truthy(info.get("error")) {
                let err_msg = info
                    .get("error")
                    .and_then(|e| e.as_object())
                    .and_then(|e| {
                        e.get("data")
                            .and_then(|d| d.as_object())
                            .and_then(|d| d.get("message"))
                            .or_else(|| e.get("name"))
                    })
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("Error");
                activity.push(OpenCodeActivity {
                    id: format!("{}-error", msg.id),
                    role: "assistant".to_string(),
                    activity_type: OpenCodeActivityType::Text,
                    text: head_chars(err_msg, 1000),
                    ..Default::default()
                });
            }
        }

        for item in &mut activity {
            if item.activity_type != OpenCodeActivityType::Tool
                || item.tool.as_deref() != Some("subagent")
                || item.child_id.is_some()
            {
                continue;
            }
            if !item.text.trim().is_empty()
                && let Some(matched) =
                    child_by_title.get(&format!("{}\0{}", row.id, item.text.trim().to_lowercase()))
            {
                item.child_id = Some(matched.clone());
            }
        }

        let start_idx = activity.len().saturating_sub(80);
        let tail_activity = activity.split_off(start_idx);

        let title = row
            .title
            .as_deref()
            .filter(|s| !s.is_empty())
            .or(row.slug.as_deref().filter(|s| !s.is_empty()))
            .unwrap_or("OpenCode 2")
            .to_string();

        result.sessions.push(OpenCodeSession {
            id: row.id.clone(),
            turn_id,
            title,
            directory: row.directory.clone().unwrap_or_default(),
            parent_id: row.parent_id.clone(),
            agent: row.agent.clone().filter(|s| !s.is_empty()),
            model,
            status,
            created_at: row.time_created,
            updated_at,
            completed_at,
            expires_at: completed_at.map(|c| c + RETENTION_MS),
            activity: tail_activity,
            source: Some(OpenCodeSessionSource::OpenCode),
            ..Default::default()
        });
    }

    Ok(())
}

#[tauri::command]
pub fn opencode_sessions_list(
    state: tauri::State<'_, AppState>,
) -> Result<OpenCodeSessionsSnapshot, String> {
    let db_path = find_open_code_db(state.test_dir.as_deref());
    let state_path = hidden_state_path(&state);
    read_opencode_sessions(db_path.as_deref(), &state_path, now_ms())
}

#[tauri::command]
pub fn opencode_sessions_dismiss(
    state: tauri::State<'_, AppState>,
    id: String,
    turn_id: String,
) -> Result<(), String> {
    dismiss_in_file(&hidden_state_path(&state), &id, &turn_id)
}

#[tauri::command]
pub fn opencode_sessions_restore(state: tauri::State<'_, AppState>) -> Result<(), String> {
    restore_in_file(&hidden_state_path(&state))
}

// ── OpenCode Statistics ──────────────────────────────────────────────────────

struct StatsSessionRow {
    id: String,
    time_created: i64,
    cost: f64,
    tokens_in: u64,
    tokens_out: u64,
    model: Option<String>,
}

fn read_stats_sessions(
    db: &Connection,
    table: &str,
    since_ms: i64,
) -> Result<Vec<StatsSessionRow>, String> {
    let columns = table_columns(db, table)?;
    if !columns.contains("id") || !columns.contains("time_created") {
        return Ok(Vec::new());
    }
    let cost_col = if columns.contains("cost") {
        "\"cost\""
    } else {
        "0"
    };
    let tin_col = if columns.contains("tokens_input") {
        "\"tokens_input\""
    } else {
        "0"
    };
    let tout_col = if columns.contains("tokens_output") {
        "\"tokens_output\""
    } else {
        "0"
    };
    let model_col = if columns.contains("model") {
        "\"model\""
    } else {
        "NULL"
    };

    let sql = format!(
        "SELECT id, time_created, {cost_col} AS cost, {tin_col} AS tokens_in, {tout_col} AS tokens_out, {model_col} AS model
         FROM \"{table}\"
         WHERE time_created >= ?"
    );
    let mut stmt = db.prepare(&sql).map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([since_ms], |row| {
            let id: String = row.get(0)?;
            let time_created: i64 = row.get::<_, Option<i64>>(1)?.unwrap_or(0);
            let cost: f64 = row.get::<_, Option<f64>>(2)?.unwrap_or(0.0);
            let tokens_in: u64 = row
                .get::<_, Option<i64>>(3)?
                .map(|v| v.max(0) as u64)
                .unwrap_or(0);
            let tokens_out: u64 = row
                .get::<_, Option<i64>>(4)?
                .map(|v| v.max(0) as u64)
                .unwrap_or(0);
            let model: Option<String> = match row.get_ref(5)? {
                rusqlite::types::ValueRef::Text(bytes) => {
                    Some(String::from_utf8_lossy(bytes).to_string())
                }
                _ => None,
            };
            Ok(StatsSessionRow {
                id,
                time_created,
                cost: if cost.is_finite() { cost } else { 0.0 },
                tokens_in,
                tokens_out,
                model,
            })
        })
        .map_err(|e| e.to_string())?;
    rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
}

fn parse_stats_model_id(raw: Option<&str>) -> String {
    let Some(s) = raw else {
        return "unknown".to_string();
    };
    if s.is_empty() {
        return "unknown".to_string();
    }
    if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(s) {
        if let Some(id) = non_empty_str(obj.get("id")) {
            return id.to_string();
        }
        if let Some(id) = non_empty_str(obj.get("modelID")) {
            return id.to_string();
        }
    }
    s.to_string()
}

fn local_date_key(ms: i64) -> String {
    match Local.timestamp_millis_opt(ms).single() {
        Some(dt) => format!("{:04}-{:02}-{:02}", dt.year(), dt.month(), dt.day()),
        None => {
            let utc = chrono::DateTime::from_timestamp_millis(ms).unwrap_or_default();
            format!("{:04}-{:02}-{:02}", utc.year(), utc.month(), utc.day())
        }
    }
}

fn local_midnight_29_days_ago_ms(now: i64) -> i64 {
    let dt = Local
        .timestamp_millis_opt(now)
        .single()
        .unwrap_or_else(Local::now);
    let target_date = dt.date_naive() - chrono::Duration::days(29);
    let naive_midnight = target_date
        .and_hms_opt(0, 0, 0)
        .expect("valid midnight time");
    Local
        .from_local_datetime(&naive_midnight)
        .earliest()
        .or_else(|| Local.from_local_datetime(&naive_midnight).latest())
        .map(|d| d.timestamp_millis())
        .unwrap_or(now - 29 * 24 * 60 * 60 * 1000)
}

/// Computes 30-day OpenCode cost/token/session statistics from `db_path`.
pub fn compute_opencode_stats(db_path: Option<&Path>, now: i64) -> Result<OpenCodeStats, String> {
    let Some(path) = db_path else {
        return Ok(OpenCodeStats {
            days: Vec::new(),
            total_cost: 0.0,
            total_sessions: 0,
            db_path: None,
            ..Default::default()
        });
    };

    let db = open_readonly_db(path)
        .map_err(|e| format!("Failed to read OpenCode database: {e}"))?;
    let since_ms = local_midnight_29_days_ago_ms(now);

    let existing: HashSet<String> = {
        let mut stmt = db
            .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
            .map_err(|e| format!("Failed to read OpenCode database: {e}"))?;
        let mapped = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(|e| format!("Failed to read OpenCode database: {e}"))?;
        mapped
            .collect::<Result<HashSet<_>, _>>()
            .map_err(|e| format!("Failed to read OpenCode database: {e}"))?
    };

    let mut by_id: HashMap<String, StatsSessionRow> = HashMap::new();
    for table in ["session", "session_v2"] {
        if !existing.contains(table) {
            continue;
        }
        let rows = read_stats_sessions(&db, table, since_ms)
            .map_err(|e| format!("Failed to read OpenCode database: {e}"))?;
        for row in rows {
            by_id.insert(row.id.clone(), row);
        }
    }

    let mut days_map: HashMap<String, OpenCodeDayCost> = HashMap::new();
    let mut total_cost = 0.0;
    let mut total_sessions = 0_u64;

    for row in by_id.into_values() {
        let date = local_date_key(row.time_created);
        let day = days_map.entry(date.clone()).or_insert_with(|| OpenCodeDayCost {
            date,
            cost: 0.0,
            sessions: 0,
            tokens_in: 0,
            tokens_out: 0,
            models: Vec::new(),
            ..Default::default()
        });

        day.cost += row.cost;
        day.sessions += 1;
        day.tokens_in += row.tokens_in;
        day.tokens_out += row.tokens_out;

        total_cost += row.cost;
        total_sessions += 1;

        let model_id = parse_stats_model_id(row.model.as_deref());
        if let Some(model) = day.models.iter_mut().find(|m| m.model_id == model_id) {
            model.cost += row.cost;
            model.sessions += 1;
            model.tokens_in += row.tokens_in;
            model.tokens_out += row.tokens_out;
        } else {
            day.models.push(OpenCodeModelCost {
                model_id,
                cost: row.cost,
                sessions: 1,
                tokens_in: row.tokens_in,
                tokens_out: row.tokens_out,
                ..Default::default()
            });
        }
    }

    let mut days_list: Vec<OpenCodeDayCost> = days_map.into_values().collect();
    days_list.sort_by(|a, b| a.date.cmp(&b.date));
    for day in &mut days_list {
        day.models.sort_by(|a, b| b.cost.total_cmp(&a.cost));
    }

    Ok(OpenCodeStats {
        days: days_list,
        total_cost,
        total_sessions,
        db_path: Some(path.to_string_lossy().to_string()),
        ..Default::default()
    })
}

#[tauri::command]
pub fn stats_opencode(state: tauri::State<'_, AppState>) -> Result<OpenCodeStats, String> {
    let db_path = find_open_code_db(state.test_dir.as_deref());
    compute_opencode_stats(db_path.as_deref(), now_ms())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "pp-test-oc-{name}-{}",
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn setup_v1_v2_db(db_path: &Path) -> Connection {
        let conn = Connection::open(db_path).unwrap();
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE session (
               id TEXT PRIMARY KEY, title TEXT, directory TEXT, parent_id TEXT,
               cost REAL, tokens_input INTEGER, tokens_output INTEGER, model TEXT,
               time_created INTEGER, time_updated INTEGER, time_archived INTEGER
             );
             CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, time_updated INTEGER, data TEXT);
             CREATE TABLE part (id TEXT PRIMARY KEY, message_id TEXT, session_id TEXT, time_created INTEGER, time_updated INTEGER, data TEXT);
             CREATE TABLE session_v2 (
               id TEXT PRIMARY KEY, slug TEXT, title TEXT, directory TEXT, parent_id TEXT,
               agent TEXT, model TEXT, cost REAL, tokens_input INTEGER, tokens_output INTEGER,
               time_created INTEGER, time_updated INTEGER, time_idle INTEGER, time_archived INTEGER
             );
             CREATE TABLE session_message (
               id TEXT PRIMARY KEY, session_id TEXT, type TEXT, seq INTEGER,
               time_created INTEGER, time_updated INTEGER, data TEXT
             );",
        )
        .unwrap();
        conn
    }

    #[test]
    fn prompt_pad_seed_comment_is_hidden_from_the_board() {
        let seed = "Eres un experto.\n\nArregla el panel.\n\n<!-- prompt-pad: pp-prompt-4.txt | summary: Arregla el panel. -->";
        assert_eq!(seed_aware_text(seed), "Eres un experto.\n\nArregla el panel.");
        assert_eq!(
            seed_aware_text("Read the file at C:\\tmp\\pp-prompt-1.txt. Summary of the file content: Add dark mode."),
            "Add dark mode."
        );
    }

    #[test]
    fn test_v1_statuses_tools_and_30m_boundary() {
        let dir = temp_dir("v1-boundary");
        let db_path = dir.join("opencode.db");
        let hidden_path = dir.join("hidden.json");
        let conn = setup_v1_v2_db(&db_path);
        let now = 1_700_000_000_000_i64;

        // Active working
        conn.execute(
            "INSERT INTO session (id, title, directory, parent_id, time_created, time_updated) VALUES (?, ?, ?, NULL, ?, ?)",
            rusqlite::params!["active", "Active", "C:\\p\\active", now - 2000, now - 1000],
        ).unwrap();
        conn.execute(
            "INSERT INTO message VALUES (?, ?, ?, ?, ?)",
            rusqlite::params!["active-u", "active", now - 2000, now - 2000, json!({"role":"user"}).to_string()],
        ).unwrap();
        conn.execute(
            "INSERT INTO message VALUES (?, ?, ?, ?, ?)",
            rusqlite::params!["active-a", "active", now - 1000, now - 1000, json!({"role":"assistant","modelID":"m1","providerID":"opencode"}).to_string()],
        ).unwrap();
        conn.execute(
            "INSERT INTO part VALUES (?, ?, ?, ?, ?, ?)",
            rusqlite::params!["active-t", "active-a", "active", now - 1000, now - 1000, json!({"type":"tool","tool":"bash","state":{"status":"completed","input":{"command":"python a.py"},"output":"ok"}}).to_string()],
        ).unwrap();

        // Completed right at `now - 10_000`
        let completed_at = now - 10_000;
        conn.execute(
            "INSERT INTO session (id, title, directory, parent_id, time_created, time_updated) VALUES (?, ?, ?, NULL, ?, ?)",
            rusqlite::params!["done", "Done", "C:\\p\\done", completed_at - 1000, completed_at],
        ).unwrap();
        conn.execute(
            "INSERT INTO message VALUES (?, ?, ?, ?, ?)",
            rusqlite::params!["done-a", "done", completed_at, completed_at, json!({"role":"assistant","finish":"stop","time":{"completed":completed_at}}).to_string()],
        ).unwrap();

        // Waiting
        conn.execute(
            "INSERT INTO session (id, title, directory, parent_id, time_created, time_updated) VALUES (?, ?, ?, NULL, ?, ?)",
            rusqlite::params!["wait", "Wait", "C:\\p\\wait", now - 500, now - 500],
        ).unwrap();
        conn.execute(
            "INSERT INTO message VALUES (?, ?, ?, ?, ?)",
            rusqlite::params!["wait-u", "wait", now - 500, now - 500, json!({"role":"user"}).to_string()],
        ).unwrap();

        // Error
        conn.execute(
            "INSERT INTO session (id, title, directory, parent_id, time_created, time_updated) VALUES (?, ?, ?, NULL, ?, ?)",
            rusqlite::params!["err", "Err", "C:\\p\\err", now - 300, now - 300],
        ).unwrap();
        conn.execute(
            "INSERT INTO message VALUES (?, ?, ?, ?, ?)",
            rusqlite::params!["err-a", "err", now - 300, now - 300, json!({"role":"assistant","error":{"name":"Abort","data":{"message":"Cancelled"}}}).to_string()],
        ).unwrap();

        // Stale unknown (6 min ago)
        conn.execute(
            "INSERT INTO session (id, title, directory, parent_id, time_created, time_updated) VALUES (?, ?, ?, NULL, ?, ?)",
            rusqlite::params!["unk", "Unk", "C:\\p\\unk", now - 360_000, now - 360_000],
        ).unwrap();
        conn.execute(
            "INSERT INTO message VALUES (?, ?, ?, ?, ?)",
            rusqlite::params!["unk-a", "unk", now - 360_000, now - 360_000, json!({"role":"assistant"}).to_string()],
        ).unwrap();

        drop(conn);

        let snap = read_opencode_sessions(Some(&db_path), &hidden_path, now).unwrap();
        assert_eq!(snap.sessions.len(), 5);
        let status_of = |id: &str| snap.sessions.iter().find(|s| s.id == id).unwrap().status;
        assert_eq!(status_of("active"), OpenCodeSessionStatus::Working);
        assert_eq!(status_of("done"), OpenCodeSessionStatus::Completed);
        assert_eq!(status_of("wait"), OpenCodeSessionStatus::Waiting);
        assert_eq!(status_of("err"), OpenCodeSessionStatus::Error);
        assert_eq!(status_of("unk"), OpenCodeSessionStatus::Unknown);

        let active = snap.sessions.iter().find(|s| s.id == "active").unwrap();
        assert_eq!(active.model, "opencode/m1");
        assert_eq!(active.activity[0].input.as_deref(), Some("python a.py"));
        assert_eq!(active.activity[0].output.as_deref(), Some("ok"));

        // Exactly 1ms before 30m boundary -> still present; at 30m boundary -> expired
        let before = read_opencode_sessions(Some(&db_path), &hidden_path, completed_at + RETENTION_MS - 1).unwrap();
        assert!(before.sessions.iter().any(|s| s.id == "done"));
        let at_boundary = read_opencode_sessions(Some(&db_path), &hidden_path, completed_at + RETENTION_MS).unwrap();
        assert!(!at_boundary.sessions.iter().any(|s| s.id == "done"));

        // Dismiss & restore
        dismiss_in_file(&hidden_path, "active", "active-u").unwrap();
        let after_dismiss = read_opencode_sessions(Some(&db_path), &hidden_path, now).unwrap();
        assert_eq!(after_dismiss.hidden_count, 1);
        assert!(!after_dismiss.sessions.iter().any(|s| s.id == "active"));
        restore_in_file(&hidden_path).unwrap();
        let after_restore = read_opencode_sessions(Some(&db_path), &hidden_path, now).unwrap();
        assert_eq!(after_restore.hidden_count, 0);
        assert!(after_restore.sessions.iter().any(|s| s.id == "active"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_v2_subagents_idle_writeback_dedup_and_missing_cols() {
        let dir = temp_dir("v2-subagents");
        let db_path = dir.join("opencode.db");
        let hidden_path = dir.join("hidden.json");
        let conn = setup_v1_v2_db(&db_path);
        let now = 1_700_000_000_000_i64;

        conn.execute(
            "INSERT INTO session_v2 (id, slug, title, directory, parent_id, agent, model, time_created, time_updated, time_idle, time_archived)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, NULL)",
            rusqlite::params!["parent", "parent", "Parent", "C:\\p", Option::<String>::None, "build", json!({"id":"m","providerID":"p"}).to_string(), now - 20000, now, Option::<i64>::None],
        ).unwrap();
        conn.execute(
            "INSERT INTO session_v2 (id, slug, title, directory, parent_id, agent, model, time_created, time_updated, time_idle, time_archived)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, NULL)",
            rusqlite::params!["child", "child", "Critique PR", "C:\\p", "parent", "pr-critic", json!({"id":"m","providerID":"p"}).to_string(), now - 15000, now - 1000, now - 1000],
        ).unwrap();

        conn.execute(
            "INSERT INTO session_message VALUES (?, ?, ?, ?, ?, ?, ?)",
            rusqlite::params!["p1", "parent", "user", 1, now - 19000, now - 19000, json!({"text":"Review it"}).to_string()],
        ).unwrap();
        conn.execute(
            "INSERT INTO session_message VALUES (?, ?, ?, ?, ?, ?, ?)",
            rusqlite::params![
                "p2", "parent", "assistant", 2, now - 10000, now - 10000,
                json!({
                    "content": [{
                        "type": "tool", "name": "subagent",
                        "state": {
                            "status": "completed",
                            "input": { "agent": "pr-critic", "description": "Critique PR", "prompt": "SECRET" },
                            "metadata": { "sessionID": "child" },
                            "content": [{ "type": "text", "text": "<subagent sessionID=\"child\">Verdict: BLOCK</subagent>" }]
                        }
                    }]
                }).to_string()
            ],
        ).unwrap();
        // Duplicate synthetic write-back should be suppressed
        conn.execute(
            "INSERT INTO session_message VALUES (?, ?, ?, ?, ?, ?, ?)",
            rusqlite::params![
                "p3", "parent", "synthetic", 3, now - 9000, now - 9000,
                json!({
                    "metadata": { "source": "subagent", "agent": "pr-critic" },
                    "text": "<subagent sessionID=\"child\">Verdict: BLOCK</subagent>"
                }).to_string()
            ],
        ).unwrap();
        conn.execute(
            "INSERT INTO session_message VALUES (?, ?, ?, ?, ?, ?, ?)",
            rusqlite::params!["c1", "child", "idle", 1, now - 1000, now - 1000, json!({"outcome":"succeeded","time":{"created":now-1000}}).to_string()],
        ).unwrap();

        let snap = read_opencode_sessions(Some(&db_path), &hidden_path, now).unwrap();
        let parent = snap.sessions.iter().find(|s| s.id == "parent").unwrap();
        assert_eq!(parent.status, OpenCodeSessionStatus::Working);
        assert_eq!(parent.activity.len(), 2); // user + subagent tool (synthetic deduped)
        assert_eq!(parent.activity[1].child_id.as_deref(), Some("child"));
        assert_eq!(parent.activity[1].input.as_deref(), Some("pr-critic · Critique PR"));
        assert_eq!(parent.activity[1].output.as_deref(), Some("Verdict: BLOCK"));
        let child = snap.sessions.iter().find(|s| s.id == "child").unwrap();
        assert_eq!(child.status, OpenCodeSessionStatus::Completed);
        assert_eq!(child.agent.as_deref(), Some("pr-critic"));

        // Older schema missing agent and model columns in session_v2
        conn.execute_batch("ALTER TABLE session_v2 DROP COLUMN agent; ALTER TABLE session_v2 DROP COLUMN model;").unwrap();
        drop(conn);
        let snap2 = read_opencode_sessions(Some(&db_path), &hidden_path, now).unwrap();
        assert_eq!(snap2.sessions.len(), 2);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_v2_session_part_externalized_activity() {
        let dir = temp_dir("v2-session-part");
        let db_path = dir.join("opencode.db");
        let hidden_path = dir.join("hidden.json");
        let conn = setup_v1_v2_db(&db_path);
        let now = 1_700_000_000_000_i64;
        conn.execute_batch(
            "CREATE TABLE session_part (
               message_id TEXT NOT NULL, session_id TEXT, ordinal INTEGER NOT NULL,
               type TEXT NOT NULL, call_id TEXT, time_created INTEGER, time_updated INTEGER,
               data TEXT NOT NULL, PRIMARY KEY (message_id, ordinal)
             );",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session_v2 (id, slug, title, directory, parent_id, agent, model, time_created, time_updated, time_idle, time_archived)
             VALUES (?, ?, ?, ?, NULL, ?, ?, ?, ?, NULL, NULL)",
            rusqlite::params![
                "ext",
                "ext",
                "Externalized session",
                "C:\\p\\ext",
                "build",
                json!({"id": "deepseek", "providerID": "opencode-go"}).to_string(),
                now - 20_000,
                now - 5_000
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session_message VALUES (?, ?, ?, ?, ?, ?, ?)",
            rusqlite::params!["ext-u", "ext", "user", 1, now - 19_000, now - 19_000, json!({"text": "Run the checks"}).to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session_message VALUES (?, ?, ?, ?, ?, ?, ?)",
            rusqlite::params![
                "ext-a", "ext", "assistant", 2, now - 10_000, now - 10_000,
                json!({
                    "agent": "build",
                    "model": {"id": "deepseek", "providerID": "opencode-go"},
                    "content": [],
                    "finish": "stop",
                    "time": {"created": now - 10_000, "completed": now - 6_000}
                }).to_string()
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session_part VALUES (?, ?, ?, ?, NULL, ?, ?, ?)",
            rusqlite::params!["ext-a", "ext", 0, "reasoning", now - 9_000, now - 9_000, json!({"type": "reasoning", "text": "HIDDEN REASONING"}).to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session_part VALUES (?, ?, ?, ?, NULL, ?, ?, ?)",
            rusqlite::params!["ext-a", "ext", 1, "text", now - 8_000, now - 8_000, json!({"type": "text", "text": "All checks passed."}).to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session_part VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            rusqlite::params![
                "ext-a", "ext", 2, "tool", "call_1", now - 7_000, now - 7_000,
                json!({
                    "type": "tool",
                    "name": "shell",
                    "state": {
                        "status": "completed",
                        "input": {"command": "cargo test"},
                        "content": [{"type": "text", "text": "12 passed"}]
                    }
                }).to_string()
            ],
        )
        .unwrap();

        let snap = read_opencode_sessions(Some(&db_path), &hidden_path, now).unwrap();
        let session = snap.sessions.iter().find(|s| s.id == "ext").unwrap();
        assert_eq!(session.status, OpenCodeSessionStatus::Completed);
        assert_eq!(session.model, "opencode-go/deepseek");
        assert_eq!(session.activity.len(), 3); // user + text + tool (reasoning skipped)
        assert_eq!(session.activity[0].text, "Run the checks");
        assert_eq!(session.activity[1].text, "All checks passed.");
        let tool = &session.activity[2];
        assert_eq!(tool.tool.as_deref(), Some("shell"));
        assert_eq!(tool.input.as_deref(), Some("cargo test"));
        assert_eq!(tool.output.as_deref(), Some("12 passed"));
        assert!(session
            .activity
            .iter()
            .all(|a| !a.text.contains("HIDDEN REASONING")));

        // Older schema without a session_part table still reads inline content.
        conn.execute_batch("DROP TABLE session_part;").unwrap();
        conn.execute(
            "INSERT INTO session_message VALUES (?, ?, ?, ?, ?, ?, ?)",
            rusqlite::params![
                "ext-a2", "ext", "assistant", 3, now - 4_000, now - 4_000,
                json!({"content": [{"type": "text", "text": "Inline fallback"}]}).to_string()
            ],
        )
        .unwrap();
        drop(conn);
        let snap2 = read_opencode_sessions(Some(&db_path), &hidden_path, now).unwrap();
        let session2 = snap2.sessions.iter().find(|s| s.id == "ext").unwrap();
        assert!(session2
            .activity
            .iter()
            .any(|a| a.text == "Inline fallback"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_stats_v1_v2_dedup_and_older_schema() {
        let dir = temp_dir("stats");
        let db_path = dir.join("opencode.db");
        let conn = setup_v1_v2_db(&db_path);
        let now = chrono::Utc::now().timestamp_millis();

        // Same session in both tables: v2 wins
        conn.execute(
            "INSERT INTO session (id, title, time_created, time_updated, cost, tokens_input, tokens_output, model) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            rusqlite::params!["s1", "S1", now - 1000, now - 1000, 1.0, 100, 10, json!({"id":"legacy"}).to_string()],
        ).unwrap();
        conn.execute(
            "INSERT INTO session_v2 (id, title, time_created, time_updated, cost, tokens_input, tokens_output, model) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            rusqlite::params!["s1", "S1", now - 1000, now - 1000, 1.0, 100, 10, json!({"id":"v2-model"}).to_string()],
        ).unwrap();
        conn.execute(
            "INSERT INTO session (id, title, time_created, time_updated, cost, tokens_input, tokens_output, model) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            rusqlite::params!["s2", "S2", now - 500, now - 500, 2.5, 200, 50, "plain-model"],
        ).unwrap();
        drop(conn);

        let stats = compute_opencode_stats(Some(&db_path), now).unwrap();
        assert_eq!(stats.total_sessions, 2);
        assert!((stats.total_cost - 3.5).abs() < 1e-9);
        assert_eq!(stats.days.len(), 1);
        assert_eq!(stats.days[0].models[0].model_id, "plain-model");
        assert_eq!(stats.days[0].models[1].model_id, "v2-model");

        // Older schema without cost/tokens/model
        let db2 = dir.join("old.db");
        let conn2 = Connection::open(&db2).unwrap();
        conn2.execute_batch("CREATE TABLE session_v2 (id TEXT PRIMARY KEY, title TEXT, time_created INTEGER, time_updated INTEGER);").unwrap();
        conn2.execute("INSERT INTO session_v2 VALUES ('old1', 'Old', ?, ?)", rusqlite::params![now, now]).unwrap();
        drop(conn2);
        let stats2 = compute_opencode_stats(Some(&db2), now).unwrap();
        assert_eq!(stats2.total_sessions, 1);
        assert_eq!(stats2.total_cost, 0.0);
        assert_eq!(stats2.days[0].models[0].model_id, "unknown");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_unsupported_schema_and_isolation() {
        let dir = temp_dir("schema-err");
        let db_path = dir.join("opencode.db");
        let hidden_path = dir.join("hidden.json");
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch("CREATE TABLE session (id TEXT);").unwrap();
        drop(conn);

        let err = read_opencode_sessions(Some(&db_path), &hidden_path, now_ms()).unwrap_err();
        assert!(err.contains("Unsupported OpenCode session schema"));

        // Test isolation: when test_dir has no opencode.db and no env override, returns None
        let empty_dir = temp_dir("empty-isolation");
        // Only check when PROMPT_PAD_OPENCODE_DB is not set in environment
        if std::env::var("PROMPT_PAD_OPENCODE_DB").is_err() {
            assert!(find_open_code_db(Some(&empty_dir)).is_none());
            assert_eq!(find_open_code_db(Some(&dir)), Some(db_path.clone()));
        }

        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&empty_dir);
    }
}
