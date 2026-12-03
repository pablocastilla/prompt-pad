use crate::types::{DayPRs, GitFile, PRStats};
use chrono::{DateTime, Local};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;
use tokio::process::Command;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x08000000;

async fn run_cli(program: &str, args: &[&str], timeout_ms: u64) -> Result<String, String> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let child = cmd
        .spawn()
        .map_err(|e| format!("Failed to spawn {program}: {e}"))?;

    let output = tokio::time::timeout(Duration::from_millis(timeout_ms), child.wait_with_output())
        .await
        .map_err(|_| format!("{program} timed out after {timeout_ms}ms"))?
        .map_err(|e| format!("{program} failed: {e}"))?;

    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        Err(if stderr.is_empty() {
            format!("Command failed with code {:?}", output.status.code())
        } else {
            stderr
        })
    }
}

/// Parses `git status --porcelain` output into `GitFile` entries.
pub fn parse_git_status_output(output: &str) -> Vec<GitFile> {
    let mut files = Vec::new();
    for line in output.split('\n') {
        let cleaned = line.trim_end_matches('\r');
        if cleaned.trim().is_empty() {
            continue;
        }
        let status: String = cleaned.chars().take(2).collect::<String>().trim().to_string();
        let file_path: String = cleaned.chars().skip(3).collect::<String>().trim().to_string();
        files.push(GitFile {
            path: file_path,
            status,
            extra: Default::default(),
        });
    }
    files
}

/// Formats an untracked file as an all-additions unified diff.
pub fn format_untracked_diff(file_path: &str, content: &str) -> String {
    let normalized = content.replace("\r\n", "\n");
    let lines: Vec<&str> = normalized.split('\n').collect();
    let header = format!(
        "--- /dev/null\n+++ b/{file_path}\n@@ -0,0 +1,{} @@\n",
        lines.len()
    );
    let body = lines
        .iter()
        .map(|l| format!("+{l}"))
        .collect::<Vec<_>>()
        .join("\n");
    format!("{header}{body}")
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GhPrItem {
    merged_at: Option<String>,
    #[allow(dead_code)]
    number: Option<u64>,
}

/// Aggregates `gh pr list --json mergedAt,number` output into local-calendar day buckets.
pub fn parse_prs_stats_output(output: &str) -> Result<PRStats, String> {
    let prs: Vec<GhPrItem> =
        serde_json::from_str(output).map_err(|e| format!("Invalid gh JSON: {e}"))?;
    let mut day_count: BTreeMap<String, u64> = BTreeMap::new();

    for pr in prs {
        let Some(merged_at) = pr.merged_at.filter(|s| !s.is_empty()) else {
            continue;
        };
        let Ok(dt) = DateTime::parse_from_rfc3339(&merged_at) else {
            continue;
        };
        let local_date = dt.with_timezone(&Local).format("%Y-%m-%d").to_string();
        *day_count.entry(local_date).or_insert(0) += 1;
    }

    let total: u64 = day_count.values().sum();
    let days = day_count
        .into_iter()
        .map(|(date, count)| DayPRs {
            date,
            count,
            extra: Default::default(),
        })
        .collect();

    Ok(PRStats {
        days,
        total,
        extra: Default::default(),
    })
}

#[tauri::command]
pub async fn git_status(folder: String) -> Vec<GitFile> {
    if folder.is_empty() {
        return Vec::new();
    }
    match run_cli("git", &["-C", &folder, "status", "--porcelain"], 8000).await {
        Ok(output) => parse_git_status_output(&output),
        Err(_) => Vec::new(),
    }
}

#[tauri::command]
pub async fn git_diff(folder: String, file_path: String, status: Option<String>) -> String {
    if folder.is_empty() || file_path.is_empty() {
        return String::new();
    }
    let raw = status.as_deref().unwrap_or("").trim();
    if raw == "?" || raw == "??" {
        let full_path = Path::new(&folder).join(&file_path);
        return match std::fs::read_to_string(full_path) {
            Ok(content) => format_untracked_diff(&file_path, &content),
            Err(_) => String::new(),
        };
    }

    match run_cli("git", &["-C", &folder, "diff", "HEAD", "--", &file_path], 8000).await {
        Ok(out) => out.replace("\r\n", "\n"),
        Err(_) => String::new(),
    }
}

#[tauri::command]
pub async fn prs_stats() -> PRStats {
    let args = [
        "pr",
        "list",
        "--state",
        "merged",
        "--author",
        "@me",
        "--json",
        "mergedAt,number",
        "--limit",
        "1000",
    ];
    match run_cli("gh", &args, 10_000).await {
        Ok(output) => parse_prs_stats_output(&output).unwrap_or_default(),
        Err(_) => PRStats::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_git_porcelain_status_lines() {
        let raw = " M src/App.tsx\r\n?? new-file.ts\nA  added.rs\n\n";
        let files = parse_git_status_output(raw);
        assert_eq!(files.len(), 3);
        assert_eq!(files[0].status, "M");
        assert_eq!(files[0].path, "src/App.tsx");
        assert_eq!(files[1].status, "??");
        assert_eq!(files[1].path, "new-file.ts");
        assert_eq!(files[2].status, "A");
        assert_eq!(files[2].path, "added.rs");
    }

    #[test]
    fn formats_untracked_file_diff() {
        let diff = format_untracked_diff("hello.txt", "line1\r\nline2");
        assert_eq!(
            diff,
            "--- /dev/null\n+++ b/hello.txt\n@@ -0,0 +1,2 @@\n+line1\n+line2"
        );
    }

    #[test]
    fn aggregates_merged_prs_by_day_sorted() {
        let raw = r#"[
            {"mergedAt":"2026-10-05T12:00:00Z","number":1},
            {"mergedAt":"2026-10-05T13:00:00Z","number":2},
            {"mergedAt":"2026-10-03T12:00:00Z","number":3},
            {"mergedAt":null,"number":4}
        ]"#;
        let stats = parse_prs_stats_output(raw).unwrap();
        assert_eq!(stats.total, 3);
        assert_eq!(stats.days.len(), 2);
        assert!(stats.days[0].date < stats.days[1].date);
        assert_eq!(stats.days[0].count, 1);
        assert_eq!(stats.days[1].count, 2);
    }
}
