use crate::app_state::AppState;
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha512};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::OnceLock;
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};

pub const RELEASES_BASE_URL: &str = "https://github.com/pablocastilla/prompt-pad/releases";
pub const RELEASES_FEED_URL: &str = "https://github.com/pablocastilla/prompt-pad/releases.atom";

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LatestYmlFile {
    pub url: String,
    pub sha512: String,
    pub size: Option<u64>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LatestYml {
    pub version: String,
    #[serde(default)]
    pub files: Vec<LatestYmlFile>,
    pub path: Option<String>,
    pub sha512: Option<String>,
    pub release_notes: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct UpdateAvailablePayload {
    version: String,
    release_notes: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct UpdateErrorPayload {
    message: String,
    detail: String,
}

pub fn feed_url() -> String {
    std::env::var("PROMPT_PAD_UPDATE_FEED_URL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| RELEASES_FEED_URL.to_string())
}

fn download_base_url(tag: Option<&str>) -> String {
    if let Ok(custom) = std::env::var("PROMPT_PAD_UPDATE_DOWNLOAD_BASE_URL")
        && !custom.trim().is_empty()
    {
        return custom.trim().trim_end_matches('/').to_string();
    }

    let feed = feed_url();
    if feed != RELEASES_FEED_URL
        && let Some(pos) = feed.rfind('/')
    {
        let prefix = &feed[..pos];
        return match tag {
            Some(t) => format!("{prefix}/download/{t}"),
            None => format!("{prefix}/latest/download"),
        };
    }

    match tag {
        Some(t) => format!("{RELEASES_BASE_URL}/download/{t}"),
        None => format!("{RELEASES_BASE_URL}/latest/download"),
    }
}

/// Extracts unique release tags from GitHub Releases Atom XML.
pub fn get_tags_from_feed(xml: &str) -> Vec<String> {
    static TAG_RE: OnceLock<Regex> = OnceLock::new();
    let re = TAG_RE.get_or_init(|| Regex::new(r#"/releases/tag/([^"'\s<]+)"#).unwrap());
    let mut tags = Vec::new();
    let mut seen = HashSet::new();
    for caps in re.captures_iter(xml) {
        let tag = caps[1].to_string();
        if seen.insert(tag.clone()) {
            tags.push(tag);
        }
    }
    tags
}

/// Parses a stable `vX.Y.Z` or `X.Y.Z` tag into `(major, minor, patch)`.
pub fn parse_version_tag(tag: &str) -> Option<(u64, u64, u64)> {
    static VER_RE: OnceLock<Regex> = OnceLock::new();
    let re = VER_RE.get_or_init(|| Regex::new(r"^v?(\d+)\.(\d+)\.(\d+)$").unwrap());
    let caps = re.captures(tag.trim())?;
    let major = caps[1].parse().ok()?;
    let minor = caps[2].parse().ok()?;
    let patch = caps[3].parse().ok()?;
    Some((major, minor, patch))
}

/// Picks the highest stable `vX.Y.Z` tag regardless of feed order.
pub fn pick_newest_stable_tag(tags: &[String]) -> Option<String> {
    let mut newest: Option<String> = None;
    let mut newest_ver: Option<(u64, u64, u64)> = None;
    for tag in tags {
        let Some(ver) = parse_version_tag(tag) else {
            continue;
        };
        if newest_ver.is_none_or(|cur| ver > cur) {
            newest = Some(tag.clone());
            newest_ver = Some(ver);
        }
    }
    newest
}

pub async fn resolve_newest_stable_tag(client: &reqwest::Client) -> Option<String> {
    let url = feed_url();
    let resp = match client
        .get(&url)
        .header("accept", "application/atom+xml, application/xml, text/xml, */*")
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => r,
        Ok(r) => {
            log::warn!("Could not resolve newest release from feed: HTTP {}", r.status());
            return None;
        }
        Err(e) => {
            log::warn!("Could not resolve newest release from feed: {e}");
            return None;
        }
    };

    match resp.text().await {
        Ok(xml) => pick_newest_stable_tag(&get_tags_from_feed(&xml)),
        Err(e) => {
            log::warn!("Could not read release feed body: {e}");
            None
        }
    }
}

pub fn parse_latest_yml(yaml: &str) -> Result<LatestYml, String> {
    serde_yaml::from_str::<LatestYml>(yaml).map_err(|e| format!("Invalid update manifest: {e}"))
}

pub fn select_update_asset(manifest: &LatestYml, is_macos: bool) -> Option<LatestYmlFile> {
    if !manifest.files.is_empty() {
        let preferred = if is_macos {
            manifest
                .files
                .iter()
                .find(|f| f.url.to_ascii_lowercase().ends_with(".zip"))
        } else {
            manifest
                .files
                .iter()
                .find(|f| f.url.to_ascii_lowercase().ends_with(".exe"))
        };
        return Some(preferred.unwrap_or(&manifest.files[0]).clone());
    }
    match (&manifest.path, &manifest.sha512) {
        (Some(path), Some(sha512)) => Some(LatestYmlFile {
            url: path.clone(),
            sha512: sha512.clone(),
            size: None,
        }),
        _ => None,
    }
}

/// Verifies downloaded bytes against base64-encoded SHA-512 and optional byte length.
pub fn verify_download(bytes: &[u8], expected_sha512: &str, expected_size: Option<u64>) -> Result<(), String> {
    if let Some(size) = expected_size
        && bytes.len() as u64 != size
    {
        return Err(format!(
            "Downloaded installer size mismatch: got {} bytes, expected {size}",
            bytes.len()
        ));
    }

    let digest = Sha512::digest(bytes);
    let actual_b64 = BASE64.encode(digest);
    if actual_b64 != expected_sha512.trim() {
        return Err("Downloaded installer SHA-512 checksum mismatch".to_string());
    }
    Ok(())
}

fn friendly_error_detail(message: &str, manual: bool) -> &'static str {
    let lower = message.to_ascii_lowercase();
    if lower.contains("404") || lower.contains("not found") {
        "This version has not been released yet. You are running the latest available version."
    } else if lower.contains("net::")
        || lower.contains("network")
        || lower.contains("fetch")
        || lower.contains("dns")
        || lower.contains("connect")
        || lower.contains("timed out")
    {
        "A network error occurred. Check your internet connection and try again."
    } else if lower.contains("permission") || lower.contains("access") {
        "Permission denied. Try running the app as administrator."
    } else if lower.contains("certificate") || lower.contains("ssl") || lower.contains("tls") {
        if manual {
            "Certificate error. Check your network configuration."
        } else {
            "A security certificate error occurred. Check your network configuration."
        }
    } else {
        "Please try again later."
    }
}

fn is_test_mode(app: &AppHandle) -> bool {
    app.try_state::<AppState>()
        .map(|s| s.test_dir.is_some())
        .unwrap_or(false)
}

fn spawn_installer_and_quit(app: &AppHandle, installer_path: &Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf))
            .ok_or_else(|| "Unable to locate current executable directory".to_string())?;
        let dir_arg = format!("/D={}", exe_dir.display());
        std::process::Command::new(installer_path)
            .args(["--updated", "/S", "--force-run", &dir_arg])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("Failed to start installer: {e}"))?;
        app.exit(0);
        Ok(())
    }

    #[cfg(target_os = "macos")]
    {
        let current_exe = std::env::current_exe()
            .map_err(|e| format!("Unable to locate current executable: {e}"))?;
        // Find enclosing `.app` bundle
        let app_bundle = current_exe
            .ancestors()
            .find(|p| p.extension().is_some_and(|e| e == "app"))
            .map(Path::to_path_buf)
            .ok_or_else(|| "Not running inside a .app bundle".to_string())?;

        let extract_dir = std::env::temp_dir().join(format!(
            "prompt-pad-extract-{}",
            chrono::Utc::now().timestamp_millis()
        ));
        std::fs::create_dir_all(&extract_dir)
            .map_err(|e| format!("Failed to create extract dir: {e}"))?;

        let status = std::process::Command::new("ditto")
            .args([
                "-xk",
                &installer_path.to_string_lossy(),
                &extract_dir.to_string_lossy(),
            ])
            .status()
            .map_err(|e| format!("Failed to extract update zip: {e}"))?;
        if !status.success() {
            return Err("ditto failed to extract macOS update archive".to_string());
        }

        let new_app = std::fs::read_dir(&extract_dir)
            .ok()
            .and_then(|entries| {
                entries
                    .flatten()
                    .map(|e| e.path())
                    .find(|p| p.extension().is_some_and(|ext| ext == "app"))
            })
            .ok_or_else(|| "No .app bundle found inside update archive".to_string())?;

        let pid = std::process::id();
        let script = format!(
            "while kill -0 {pid} 2>/dev/null; do sleep 0.2; done; rm -rf {target} && ditto {src} {target} && open -n {target} && rm -rf {extract}",
            target = shell_quote(&app_bundle.to_string_lossy()),
            src = shell_quote(&new_app.to_string_lossy()),
            extract = shell_quote(&extract_dir.to_string_lossy()),
        );
        std::process::Command::new("sh")
            .args(["-c", &script])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("Failed to launch macOS update script: {e}"))?;
        app.exit(0);
        Ok(())
    }

    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = (app, installer_path);
        Err("Auto-install is only supported on Windows and macOS".to_string())
    }
}

#[cfg(target_os = "macos")]
fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

async fn run_update_check(app: &AppHandle, manual: bool) {
    let result: Result<Option<LatestYml>, String> = async {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .user_agent("Prompt-Pad-Updater/4.0")
            .build()
            .map_err(|e| format!("HTTP client error: {e}"))?;

        let tag = resolve_newest_stable_tag(&client).await;
        let base = download_base_url(tag.as_deref());
        let yml_name = if cfg!(target_os = "macos") {
            "latest-mac.yml"
        } else {
            "latest.yml"
        };
        let yml_url = format!("{base}/{yml_name}");

        let resp = client
            .get(&yml_url)
            .send()
            .await
            .map_err(|e| format!("Failed to fetch {yml_url}: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("HTTP {} fetching {yml_url}", resp.status()));
        }
        let yml_text = resp
            .text()
            .await
            .map_err(|e| format!("Failed to read {yml_name}: {e}"))?;
        let manifest = parse_latest_yml(&yml_text)?;

        let current_ver = &app.package_info().version;
        let current_tuple = (current_ver.major, current_ver.minor, current_ver.patch);
        let remote_tuple = parse_version_tag(&manifest.version)
            .ok_or_else(|| format!("Invalid remote version: {}", manifest.version))?;

        if remote_tuple <= current_tuple {
            log::info!("Update not available. Current: {current_ver}, remote: {}", manifest.version);
            return Ok(None);
        }

        if manual {
            app.dialog()
                .message(format!(
                    "A new version ({}) is available. It will be downloaded in the background.",
                    manifest.version
                ))
                .title("Update Available")
                .kind(MessageDialogKind::Info)
                .show(|_| {});
        }

        let asset = select_update_asset(&manifest, cfg!(target_os = "macos"))
            .ok_or_else(|| "No installer asset found in update manifest".to_string())?;
        let asset_url = if asset.url.starts_with("http://") || asset.url.starts_with("https://") {
            asset.url.clone()
        } else {
            format!("{base}/{}", asset.url.trim_start_matches('/'))
        };

        let dl_resp = client
            .get(&asset_url)
            .send()
            .await
            .map_err(|e| format!("Failed to download update: {e}"))?;
        if !dl_resp.status().is_success() {
            return Err(format!("HTTP {} downloading update", dl_resp.status()));
        }
        let bytes = dl_resp
            .bytes()
            .await
            .map_err(|e| format!("Failed to read update payload: {e}"))?;

        verify_download(&bytes, &asset.sha512, asset.size)?;

        let file_name = Path::new(&asset.url)
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| "prompt-pad-update.exe".to_string());
        let dest_path: PathBuf = std::env::temp_dir().join(format!(
            "prompt-pad-update-{}-{}",
            manifest.version, file_name
        ));
        std::fs::write(&dest_path, &bytes)
            .map_err(|e| format!("Failed to save downloaded installer: {e}"))?;

        let _ = app.emit(
            "update:available",
            UpdateAvailablePayload {
                version: manifest.version.clone(),
                release_notes: manifest.release_notes.clone(),
            },
        );

        let app_clone = app.clone();
        let ver_str = manifest.version.clone();
        app.dialog()
            .message(format!(
                "A new version ({ver_str}) has been downloaded. Restart to apply?"
            ))
            .title("Update Ready")
            .kind(MessageDialogKind::Info)
            .buttons(MessageDialogButtons::OkCancelCustom(
                "Restart".to_string(),
                "Later".to_string(),
            ))
            .show(move |restart| {
                if restart
                    && let Err(e) = spawn_installer_and_quit(&app_clone, &dest_path)
                {
                    log::error!("Failed to apply update: {e}");
                }
            });

        Ok(Some(manifest))
    }
    .await;

    match result {
        Ok(None) if manual => {
            app.dialog()
                .message("You are running the latest version.")
                .title("No Updates")
                .kind(MessageDialogKind::Info)
                .show(|_| {});
        }
        Ok(_) => {}
        Err(msg) => {
            log::error!("Error in auto-updater: {msg}");
            let detail = friendly_error_detail(&msg, manual).to_string();
            let _ = app.emit(
                "update:error",
                UpdateErrorPayload {
                    message: msg.clone(),
                    detail: detail.clone(),
                },
            );
            if manual {
                app.dialog()
                    .message(format!("Could not check for updates.\n\n{msg}\n\n{detail}"))
                    .title("Update Check Failed")
                    .kind(MessageDialogKind::Error)
                    .show(|_| {});
            }
        }
    }
}

/// Initializes periodic background update checks (disabled in debug builds and test mode).
pub fn setup_auto_updater(app: AppHandle) {
    if cfg!(debug_assertions) || is_test_mode(&app) {
        log::info!("Skipping automatic update checks in development/test mode.");
        return;
    }

    tauri::async_runtime::spawn(async move {
        run_update_check(&app, false).await;
        let mut interval = tokio::time::interval(Duration::from_secs(4 * 60 * 60));
        interval.tick().await; // consume initial immediate tick
        loop {
            interval.tick().await;
            run_update_check(&app, false).await;
        }
    });
}

#[tauri::command]
pub async fn updater_check(app: AppHandle) -> bool {
    let has_feed_override = std::env::var("PROMPT_PAD_UPDATE_FEED_URL")
        .ok()
        .is_some_and(|s| !s.trim().is_empty());

    if (cfg!(debug_assertions) || is_test_mode(&app)) && !has_feed_override {
        log::info!("Skipping manual update check in development/test mode.");
        return true;
    }

    tauri::async_runtime::spawn(async move {
        run_update_check(&app, true).await;
    });
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_FEED_XML: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns="http://www.w3.org/2005/Atom">
  <title>Release notes from prompt-pad</title>
  <entry>
    <link rel="alternate" type="text/html" href="https://github.com/pablocastilla/prompt-pad/releases/tag/v2.51.0"/>
  </entry>
  <entry>
    <link rel="alternate" type="text/html" href="https://github.com/pablocastilla/prompt-pad/releases/tag/v2.50.0"/>
  </entry>
  <entry>
    <link rel="alternate" type="text/html" href="https://github.com/pablocastilla/prompt-pad/releases/tag/v2.49.0-beta.1"/>
  </entry>
</feed>"#;

    #[test]
    fn extracts_and_picks_newest_stable_tag() {
        let tags = get_tags_from_feed(SAMPLE_FEED_XML);
        assert_eq!(tags, vec!["v2.51.0", "v2.50.0", "v2.49.0-beta.1"]);
        assert_eq!(pick_newest_stable_tag(&tags).as_deref(), Some("v2.51.0"));

        let unordered = vec![
            "v2.9.0".to_string(),
            "v2.100.0".to_string(),
            "v2.51.0".to_string(),
            "v3.0.0-rc.1".to_string(),
        ];
        assert_eq!(
            pick_newest_stable_tag(&unordered).as_deref(),
            Some("v2.100.0")
        );
        assert_eq!(parse_version_tag("v2.51.0-beta.1"), None);
        assert_eq!(parse_version_tag("4.0.0"), Some((4, 0, 0)));
    }

    #[test]
    fn parses_latest_yml_and_verifies_sha512_and_size() {
        let yaml = r#"
version: 4.1.0
files:
  - url: Prompt-Pad-Setup-4.1.0.exe
    sha512: test
    size: 1234
path: Prompt-Pad-Setup-4.1.0.exe
sha512: test
releaseNotes: Bug fixes
"#;
        let manifest = parse_latest_yml(yaml).unwrap();
        assert_eq!(manifest.version, "4.1.0");
        let asset = select_update_asset(&manifest, false).unwrap();
        assert_eq!(asset.url, "Prompt-Pad-Setup-4.1.0.exe");
        assert_eq!(asset.size, Some(1234));

        let payload = b"prompt-pad-installer-bytes";
        let expected_sha = BASE64.encode(Sha512::digest(payload));
        verify_download(payload, &expected_sha, Some(payload.len() as u64)).unwrap();

        assert!(verify_download(payload, "wrong-hash", Some(payload.len() as u64)).is_err());
        assert!(verify_download(payload, &expected_sha, Some(999)).is_err());
    }
}
