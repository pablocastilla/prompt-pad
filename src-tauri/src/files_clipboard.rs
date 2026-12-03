use crate::app_state::AppState;
use crate::storage::{atomic_write, ensure_app_dirs};
use crate::types::{FileInfo, OpenedFile, PickedFileInfo};
use chrono::Local;
use image::codecs::png::PngEncoder;
use image::{ColorType, ImageEncoder};
use std::fs;
use std::path::Path;
use tauri::{AppHandle, State};
use tauri_plugin_dialog::DialogExt;

#[tauri::command]
pub fn file_save(file_path: String, content: String) -> Result<String, String> {
    atomic_write(Path::new(&file_path), &content)?;
    Ok(file_path)
}

#[tauri::command]
pub async fn file_save_as(
    app: AppHandle,
    state: State<'_, AppState>,
    content: String,
    default_name: Option<String>,
) -> Result<Option<String>, String> {
    let _ = ensure_app_dirs(&state);
    let file_name = default_name
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "prompt.txt".to_string());

    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog()
        .file()
        .set_directory(&state.prompts_dir)
        .set_file_name(&file_name)
        .add_filter("Text", &["txt", "md"])
        .add_filter("All Files", &["*"])
        .save_file(move |fp| {
            let _ = tx.send(fp);
        });

    let chosen = rx.await.map_err(|e| format!("Dialog error: {e}"))?;
    let Some(fp) = chosen else {
        return Ok(None);
    };
    let path = fp
        .into_path()
        .map_err(|e| format!("Invalid save path: {e}"))?;
    atomic_write(&path, &content)?;
    Ok(Some(path.to_string_lossy().to_string()))
}

#[tauri::command]
pub async fn file_open(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<Option<OpenedFile>, String> {
    let _ = ensure_app_dirs(&state);
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog()
        .file()
        .set_directory(&state.prompts_dir)
        .add_filter("Text", &["txt", "md"])
        .add_filter("All Files", &["*"])
        .pick_file(move |fp| {
            let _ = tx.send(fp);
        });

    let chosen = rx.await.map_err(|e| format!("Dialog error: {e}"))?;
    let Some(fp) = chosen else {
        return Ok(None);
    };
    let path = fp
        .into_path()
        .map_err(|e| format!("Invalid file path: {e}"))?;
    let content = fs::read_to_string(&path)
        .map_err(|e| format!("Failed to read {}: {e}", path.display()))?;
    Ok(Some(OpenedFile {
        file_path: path.to_string_lossy().to_string(),
        content,
        extra: Default::default(),
    }))
}

#[tauri::command]
pub fn file_get_prompts_dir(state: State<'_, AppState>) -> String {
    state.prompts_dir.to_string_lossy().to_string()
}

#[tauri::command]
pub fn file_get_info(file_path: String) -> Option<FileInfo> {
    let path = Path::new(&file_path);
    let meta = fs::metadata(path).ok()?;
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    Some(FileInfo {
        name,
        size: meta.len(),
        extra: Default::default(),
    })
}

fn sanitize_ext(ext: &str) -> &str {
    if !ext.is_empty() && ext.bytes().all(|b| b.is_ascii_alphanumeric()) {
        ext
    } else {
        "png"
    }
}

fn encode_rgba_to_png(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, String> {
    let mut png_bytes = Vec::new();
    let encoder = PngEncoder::new(&mut png_bytes);
    encoder
        .write_image(rgba, width, height, ColorType::Rgba8.into())
        .map_err(|e| format!("Failed to encode clipboard image as PNG: {e}"))?;
    Ok(png_bytes)
}

#[tauri::command]
pub fn file_save_blob(
    _state: State<'_, AppState>,
    bytes: Vec<u8>,
    ext: String,
) -> Result<Option<PickedFileInfo>, String> {
    let safe_ext = sanitize_ext(&ext);
    let time_str = Local::now().format("%H-%M-%S").to_string();
    let name = format!("Pasted Image {time_str}.{safe_ext}");
    let dest = std::env::temp_dir().join(&name);

    match fs::write(&dest, &bytes).and_then(|_| fs::metadata(&dest)) {
        Ok(meta) => Ok(Some(PickedFileInfo {
            name,
            path: dest.to_string_lossy().to_string(),
            size: meta.len(),
            extra: Default::default(),
        })),
        Err(_) => Ok(None),
    }
}

#[tauri::command]
pub async fn file_pick_files(app: AppHandle) -> Result<Vec<PickedFileInfo>, String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog().file().pick_files(move |fps| {
        let _ = tx.send(fps);
    });

    let chosen = rx.await.map_err(|e| format!("Dialog error: {e}"))?;
    let Some(paths) = chosen else {
        return Ok(Vec::new());
    };

    let mut out = Vec::new();
    for fp in paths {
        if let Ok(path) = fp.into_path()
            && let Ok(meta) = fs::metadata(&path)
        {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            out.push(PickedFileInfo {
                name,
                path: path.to_string_lossy().to_string(),
                size: meta.len(),
                extra: Default::default(),
            });
        }
    }
    Ok(out)
}

#[tauri::command]
pub async fn dialog_pick_folder(app: AppHandle) -> Result<Option<String>, String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog().file().pick_folder(move |fp| {
        let _ = tx.send(fp);
    });

    let chosen = rx.await.map_err(|e| format!("Dialog error: {e}"))?;
    Ok(chosen
        .and_then(|fp| fp.into_path().ok())
        .map(|p| p.to_string_lossy().to_string()))
}

#[tauri::command]
pub fn clipboard_read_image(_state: State<'_, AppState>) -> Result<Option<PickedFileInfo>, String> {
    let Ok(mut clipboard) = arboard::Clipboard::new() else {
        return Ok(None);
    };
    let Ok(img) = clipboard.get_image() else {
        return Ok(None);
    };
    let Ok(png_bytes) = encode_rgba_to_png(img.width as u32, img.height as u32, &img.bytes) else {
        return Ok(None);
    };

    let now = Local::now();
    let ts = now.timestamp_millis();
    let time_str = now.format("%H-%M-%S").to_string();
    let name = format!("Pasted Image {time_str}.png");
    let dest = std::env::temp_dir().join(format!("prompt-pad-clipboard-{ts}.png"));

    match fs::write(&dest, &png_bytes).and_then(|_| fs::metadata(&dest)) {
        Ok(meta) => Ok(Some(PickedFileInfo {
            name,
            path: dest.to_string_lossy().to_string(),
            size: meta.len(),
            extra: Default::default(),
        })),
        Err(_) => Ok(None),
    }
}

#[tauri::command]
pub fn clipboard_has_image() -> bool {
    let Ok(mut clipboard) = arboard::Clipboard::new() else {
        return false;
    };
    clipboard.get_image().is_ok()
}

#[tauri::command]
pub fn system_locale() -> String {
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetUserDefaultLocaleName(lpLocaleName: *mut u16, cchLocaleName: i32) -> i32;
        }
        let mut buf = [0u16; 85];
        let len = unsafe { GetUserDefaultLocaleName(buf.as_mut_ptr(), buf.len() as i32) };
        if len > 1 {
            let s = String::from_utf16_lossy(&buf[..(len as usize - 1)]);
            if !s.trim().is_empty() {
                return s;
            }
        }
    }

    for key in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Ok(val) = std::env::var(key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() && trimmed != "C" && trimmed != "POSIX" {
                let base = trimmed.split('.').next().unwrap_or(trimmed);
                let base = base.split('@').next().unwrap_or(base);
                return base.replace('_', "-");
            }
        }
    }

    "en-US".to_string()
}

#[tauri::command]
pub fn app_version(app: AppHandle) -> String {
    app.package_info().version.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_rgba_image_as_valid_png() {
        let rgba = [255u8, 0, 0, 255, 0, 255, 0, 255];
        let png = encode_rgba_to_png(2, 1, &rgba).unwrap();
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
        assert!(png.len() > 16);
    }

    #[test]
    fn sanitizes_blob_extension_and_reads_file_info() {
        assert_eq!(sanitize_ext("png"), "png");
        assert_eq!(sanitize_ext("jpg"), "jpg");
        assert_eq!(sanitize_ext("../evil"), "png");
        assert_eq!(sanitize_ext(""), "png");

        let tmp = std::env::temp_dir().join(format!("pp-info-{}.txt", uuid::Uuid::new_v4()));
        fs::write(&tmp, "hello").unwrap();
        let info = file_get_info(tmp.to_string_lossy().to_string()).unwrap();
        assert_eq!(info.size, 5);
        assert!(info.name.starts_with("pp-info-"));
        let _ = fs::remove_file(&tmp);
    }

    #[test]
    fn system_locale_is_non_empty() {
        let loc = system_locale();
        assert!(!loc.trim().is_empty());
    }
}
