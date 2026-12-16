#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use chrono::Local;
use sysinfo::System;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::{Emitter, Manager, RunEvent, WindowEvent};

// ---------------------------------------------------------------------------
// State management structure
// ---------------------------------------------------------------------------

#[derive(Default)]
struct AppState {
    // key: scope (tag), value: "alert" | "ok"
    last_alert_state: Mutex<HashMap<String, String>>,
}

// ---------------------------------------------------------------------------
// Response types
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize)]
struct FetchResponse {
    status: u16,
    body: String,
}

#[derive(Serialize, Deserialize)]
struct LogResponse {
    success: bool,
    message: String,
}

#[derive(Serialize, Deserialize)]
struct SaveImageResponse {
    success: bool,
    path: String,
}

// ---------------------------------------------------------------------------
// Path helpers
// ---------------------------------------------------------------------------

/// AppLocalData directory for Gido: %LOCALAPPDATA%/com.tti.gido
fn get_app_data_dir() -> Result<PathBuf, String> {
    dirs::data_local_dir()
        .ok_or_else(|| "Failed to get local data directory".to_string())
        .map(|d| d.join("com.tti.gido"))
}

fn get_log_dir() -> Result<PathBuf, String> {
    let dir = get_app_data_dir()?.join("logs");
    fs::create_dir_all(&dir)
        .map_err(|e| format!("Failed to create log directory: {}", e))?;
    Ok(dir)
}

fn get_log_file_path() -> Result<PathBuf, String> {
    let log_dir = get_log_dir()?;
    let today = Local::now().format("%Y-%m-%d").to_string();
    Ok(log_dir.join(format!("gido-{}.log", today)))
}

#[tauri::command]
fn get_log_directory() -> Result<String, String> {
    get_log_dir().map(|p| p.to_string_lossy().to_string())
}

/// Delete log files older than `max_age_days` from the log directory.
fn cleanup_old_logs(max_age_days: u64) {
    let log_dir = match get_log_dir() {
        Ok(d) => d,
        Err(_) => return,
    };
    let cutoff = std::time::SystemTime::now()
        .checked_sub(std::time::Duration::from_secs(max_age_days * 86400));
    let cutoff = match cutoff {
        Some(t) => t,
        None => return,
    };
    if let Ok(entries) = fs::read_dir(&log_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("log") {
                if let Ok(meta) = fs::metadata(&path) {
                    if let Ok(modified) = meta.modified() {
                        if modified < cutoff {
                            let _ = fs::remove_file(&path);
                        }
                    }
                }
            }
        }
    }
}

fn get_images_dir() -> Result<PathBuf, String> {
    let dir = get_app_data_dir()?.join("images");
    fs::create_dir_all(&dir)
        .map_err(|e| format!("Failed to create images directory: {}", e))?;
    Ok(dir)
}

fn get_settings_path() -> Result<PathBuf, String> {
    let dir = get_app_data_dir()?;
    fs::create_dir_all(&dir)
        .map_err(|e| format!("Failed to create app data directory: {}", e))?;
    Ok(dir.join("settings.json"))
}

/// Resolve a named settings file path inside the app data directory.
/// Only alphanumeric, hyphen, underscore, and dot are allowed in the filename.
fn get_named_settings_path(filename: &str) -> Result<PathBuf, String> {
    // Validate filename to prevent path traversal
    if filename.is_empty() {
        return Err("Filename must not be empty".to_string());
    }
    if filename.contains("..") {
        return Err("Filename must not contain '..'".to_string());
    }
    let valid = filename.chars().all(|c| c.is_alphanumeric() || c == '-' || c == '_' || c == '.');
    if !valid {
        return Err(format!("Invalid filename: {}", filename));
    }
    let dir = get_app_data_dir()?;
    fs::create_dir_all(&dir)
        .map_err(|e| format!("Failed to create app data directory: {}", e))?;
    Ok(dir.join(filename))
}

// ---------------------------------------------------------------------------
// Slack Webhook sender
// ---------------------------------------------------------------------------

fn get_mall_id_from_settings() -> String {
    let path = match get_settings_path() {
        Ok(p) => p,
        Err(_) => return "unknown".to_string(),
    };
    let content = match fs::read_to_string(&path) {
        Ok(c) => c,
        Err(_) => return "unknown".to_string(),
    };
    let json: serde_json::Value = match serde_json::from_str(&content) {
        Ok(v) => v,
        Err(_) => return "unknown".to_string(),
    };
    json.get("mallId")
        .and_then(|v| v.as_str())
        .unwrap_or("unknown")
        .to_string()
}

fn get_hostname_from_settings() -> String {
    let path = match get_settings_path() {
        Ok(p) => p,
        Err(_) => return "unknown".to_string(),
    };
    let content = match fs::read_to_string(&path) {
        Ok(c) => c,
        Err(_) => return "unknown".to_string(),
    };
    let json: serde_json::Value = match serde_json::from_str(&content) {
        Ok(v) => v,
        Err(_) => return "unknown".to_string(),
    };
    json.get("hostname")
        .and_then(|v| v.as_str())
        .unwrap_or("unknown")
        .to_string()
}

fn get_computer_name() -> String {
    System::host_name().unwrap_or_else(|| "unknown".to_string())
}

fn send_slack_notification(level: &str, tag: &str, message: &str, is_recovery: bool, context_str: &str) {
    let webhook_url = match std::env::var("SLACK_WEBHOOK_URL") {
        Ok(url) if !url.is_empty() => url,
        _ => return, // If no URL is set, do nothing
    };

    let title = if is_recovery {
        format!("RECOVERY: {}", tag)
    } else {
        format!("ALERT: {}", tag)
    };

    let app_version = env!("CARGO_PKG_VERSION");
    let hostname = get_hostname_from_settings();
    let computer_name = get_computer_name();
    let mall_id = get_mall_id_from_settings();

    let payload = serde_json::json!({
        "text": format!(
            "*{title}*\n*Level*: {level}\n*Scope*: {tag}\n*App*: Gido\n*Version*: {app_version}\n*Mall*: {mall_id}\n*Host*: {hostname}\n*Computer*: {computer_name}\n*Message*: {message}\n*Context*: {context_str}"
        )
    });

    // Send HTTP requests asynchronously in a separate thread to avoid blocking log writes
    std::thread::spawn(move || {
        let client = reqwest::blocking::Client::new();
        let _ = client.post(&webhook_url).json(&payload).send();
    });
}

// ---------------------------------------------------------------------------
// Logging command
// ---------------------------------------------------------------------------

/// マウスカーソルの表示を即時更新する
/// WebView はマウスが動くまで CSS の cursor 指定を反映しないため、
/// カーソルを1px動かして元に戻し、マウス移動を発生させてカーソル形状を再評価させる
#[tauri::command]
fn refresh_cursor() {
    #[cfg(target_os = "windows")]
    {
        #[repr(C)]
        struct POINT {
            x: i32,
            y: i32,
        }
        #[link(name = "user32")]
        extern "system" {
            fn GetCursorPos(point: *mut POINT) -> i32;
            fn SetCursorPos(x: i32, y: i32) -> i32;
        }
        std::thread::spawn(|| unsafe {
            let mut p = POINT { x: 0, y: 0 };
            if GetCursorPos(&mut p) == 0 {
                return;
            }
            let nudge_x = if p.x > 0 { p.x - 1 } else { p.x + 1 };
            SetCursorPos(nudge_x, p.y);
            std::thread::sleep(std::time::Duration::from_millis(30));
            SetCursorPos(p.x, p.y);
        });
    }
}

#[tauri::command]
fn write_log(
    level: String,
    tag: String,
    message: String,
    context: Option<String>,
    state: tauri::State<'_, AppState>,
) -> Result<LogResponse, String> {
    let timestamp = Local::now().format("%Y-%m-%d %H:%M:%S%.3f").to_string();
    let context_str = context.unwrap_or_default();
    
    // Slack notification target scopes
    let alert_scopes = [
        "MAP", "SHOPLIST", "VIDEO",
        "DATA_SYNC", "CMS_DELIVERY", "SSE",
        "ASSET_CHECK",
        "SYSTEM", "RENDERER_ERROR", "APP", "UPDATER", "CONFIG",
    ];

    let upper_level = level.to_uppercase();

    // State transition-based Slack alert management
    if alert_scopes.contains(&tag.as_str()) {
        let mut alert_states = match state.last_alert_state.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        let current_state = alert_states.get(&tag).cloned().unwrap_or_else(|| "ok".to_string());
        
        let is_error_level = upper_level == "WARN" || upper_level == "ERROR" || upper_level == "FATAL";
        
        if is_error_level && current_state == "ok" {
            // "ok" -> "alert" (New Alert Issued)
            alert_states.insert(tag.clone(), "alert".to_string());
            send_slack_notification(&upper_level, &tag, &message, false, &context_str);
        } else if upper_level == "INFO" && current_state == "alert" {
            // "alert" -> "ok" (Recovery Notification)
            alert_states.insert(tag.clone(), "ok".to_string());
            send_slack_notification(&upper_level, &tag, &message, true, &context_str);
        }
    }

    // Log String Construction
    let log_entry = if context_str.is_empty() {
        format!("[{}] [{}] [{}] {}\n", timestamp, upper_level, tag, message)
    } else {
        format!(
            "[{}] [{}] [{}] {} | {}\n",
            timestamp, upper_level, tag, message, context_str
        )
    };

    let log_file_path = get_log_file_path()?;
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_file_path)
        .map_err(|e| format!("Failed to open log file: {}", e))?;

    file.write_all(log_entry.as_bytes())
        .map_err(|e| format!("Failed to write log: {}", e))?;

    Ok(LogResponse {
        success: true,
        message: format!("Logged to {}", log_file_path.display()),
    })
}

// ---------------------------------------------------------------------------
// Screenshot: delegate to capture_and_send.ps1 (external process)
//
// Running capture in a separate PowerShell process avoids the WebView2
// DirectComposition race that caused blank/partial images when calling
// PrintWindow from within the Tauri process.  The script handles capture,
// resize, and POSTing to Bridge-Ground directly.
// ---------------------------------------------------------------------------

/// Locate capture_and_send.ps1 at runtime.
/// Production: resource_dir() == installation directory (NSIS).
/// Dev:        falls back to the directory containing the current executable.
fn find_capture_script(app: &tauri::AppHandle) -> Result<std::path::PathBuf, String> {
    let mut candidates: Vec<std::path::PathBuf> = Vec::new();
    if let Ok(dir) = app.path().resource_dir() {
        candidates.push(dir.join("capture_and_send.ps1"));
        candidates.push(dir.join("resources").join("capture_and_send.ps1"));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            candidates.push(parent.join("capture_and_send.ps1"));
            candidates.push(parent.join("resources").join("capture_and_send.ps1"));
        }
    }
    candidates.iter()
        .find(|p| p.exists())
        .cloned()
        .ok_or_else(|| format!(
            "capture_and_send.ps1 not found. Searched: {}",
            candidates.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join("; ")
        ))
}

#[tauri::command]
fn run_capture_script(
    app: tauri::AppHandle,
    bridge_url: String,
    app_id: String,
) -> Result<(), String> {
    let script = find_capture_script(&app)?;

    let output = std::process::Command::new("powershell")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy", "Bypass",
            "-File", script.to_str().unwrap_or(""),
            "-BridgeUrl", &bridge_url,
            "-AppId",     &app_id,
        ])
        .output()
        .map_err(|e| format!("Failed to launch PowerShell: {}", e))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        return Err(format!(
            "Script failed (exit {}): {} {}",
            output.status.code().unwrap_or(-1),
            stderr.trim(),
            stdout.trim(),
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// HTTP proxy (CORS bypass for Bridge API)
// ---------------------------------------------------------------------------

#[tauri::command]
fn fetch_shops_proxy(url: String) -> Result<FetchResponse, String> {
    let client = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(|e| format!("Client build error: {}", e))?;

    let response = client
        .get(&url)
        .header("Cache-Control", "no-cache")
        .header("Pragma", "no-cache")
        .send()
        .map_err(|e| format!("HTTP error: {}", e))?;

    let status = response.status().as_u16();
    let body = response
        .text()
        .map_err(|e| format!("Body read error: {}", e))?;

    Ok(FetchResponse { status, body })
}

// ---------------------------------------------------------------------------
// Settings commands
// ---------------------------------------------------------------------------

#[tauri::command]
fn get_settings() -> Result<String, String> {
    let path = get_settings_path()?;

    if !path.exists() {
        return Ok("{}".to_string());
    }

    fs::read_to_string(&path)
        .map_err(|e| format!("Failed to read settings: {}", e))
}

#[tauri::command]
/// Atomic write: writes to a temporary file then renames to the target path.
/// Prevents data corruption if the app crashes mid-write.
fn atomic_write(path: &std::path::Path, data: &str) -> Result<(), String> {
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, data)
        .map_err(|e| format!("Failed to write temp file: {}", e))?;
    fs::rename(&tmp, path)
        .map_err(|e| format!("Failed to rename temp file: {}", e))?;
    Ok(())
}

#[tauri::command]
fn save_settings(json: String) -> Result<String, String> {
    // Validate JSON before writing
    let _: serde_json::Value = serde_json::from_str(&json)
        .map_err(|e| format!("Invalid JSON: {}", e))?;

    let path = get_settings_path()?;
    atomic_write(&path, &json)?;

    Ok(json)
}

// ---------------------------------------------------------------------------
// Named settings commands (per-mall settings files)
// ---------------------------------------------------------------------------

#[tauri::command]
fn get_named_settings(filename: String) -> Result<String, String> {
    let path = get_named_settings_path(&filename)?;

    if !path.exists() {
        return Ok("{}".to_string());
    }

    fs::read_to_string(&path)
        .map_err(|e| format!("Failed to read named settings '{}': {}", filename, e))
}

#[tauri::command]
fn save_named_settings(filename: String, json: String) -> Result<String, String> {
    // Validate JSON before writing
    let _: serde_json::Value = serde_json::from_str(&json)
        .map_err(|e| format!("Invalid JSON: {}", e))?;

    let path = get_named_settings_path(&filename)?;
    atomic_write(&path, &json)?;

    Ok(json)
}

#[tauri::command]
fn settings_file_exists(filename: String) -> Result<bool, String> {
    let path = get_named_settings_path(&filename)?;
    Ok(path.exists())
}

// ---------------------------------------------------------------------------
// Shop change notification (bypasses state machine, sends Slack directly)
// ---------------------------------------------------------------------------

#[derive(serde::Deserialize)]
struct ShopChangeItem {
    id: String,
    name: String,
}

#[tauri::command]
fn minimize_window(window: tauri::WebviewWindow) -> Result<(), String> {
    window.set_fullscreen(false).map_err(|e| e.to_string())?;
    window.minimize().map_err(|e| e.to_string())?;
    Ok(())
}

#[tauri::command]
fn notify_shop_change(
    added: Vec<ShopChangeItem>,
    removed: Vec<ShopChangeItem>,
) -> Result<(), String> {
    if added.is_empty() && removed.is_empty() {
        return Ok(());
    }
    let mut parts: Vec<String> = Vec::new();
    if !added.is_empty() {
        let list = added.iter().map(|s| format!("{} ({})", s.name, s.id)).collect::<Vec<_>>().join(", ");
        parts.push(format!("追加: {}", list));
    }
    if !removed.is_empty() {
        let list = removed.iter().map(|s| format!("{} ({})", s.name, s.id)).collect::<Vec<_>>().join(", ");
        parts.push(format!("削除: {}", list));
    }
    let message = parts.join(" / ");
    let context = match (added.len(), removed.len()) {
        (a, 0) => format!("追加 {}件", a),
        (0, r) => format!("削除 {}件", r),
        (a, r) => format!("追加 {}件 / 削除 {}件", a, r),
    };
    send_slack_notification("WARN", "SHOPLIST", &message, false, &context);
    Ok(())
}

// ---------------------------------------------------------------------------
// Image file commands (Base64-free: receives raw bytes from frontend)
// ---------------------------------------------------------------------------

#[tauri::command]
fn save_image_file(filename: String, data: Vec<u8>) -> Result<SaveImageResponse, String> {
    let images_dir = get_images_dir()?;

    // Sanitize filename to prevent path traversal
    let safe_name = std::path::Path::new(&filename)
        .file_name()
        .ok_or_else(|| "Invalid filename".to_string())?
        .to_string_lossy()
        .to_string();

    let file_path = images_dir.join(&safe_name);

    fs::write(&file_path, &data)
        .map_err(|e| format!("Failed to write image file: {}", e))?;

    let abs_path = file_path
        .canonicalize()
        .unwrap_or(file_path)
        .to_string_lossy()
        .to_string();

    Ok(SaveImageResponse {
        success: true,
        path: abs_path,
    })
}

#[tauri::command]
fn get_image_path(filename: String) -> Result<String, String> {
    let images_dir = get_images_dir()?;
    let file_path = images_dir.join(&filename);

    if file_path.exists() {
        Ok(file_path
            .canonicalize()
            .unwrap_or(file_path)
            .to_string_lossy()
            .to_string())
    } else {
        Ok(String::new())
    }
}

#[tauri::command]
fn delete_image_file(filename: String) -> Result<bool, String> {
    let images_dir = get_images_dir()?;
    let safe_name = std::path::Path::new(&filename)
        .file_name()
        .ok_or_else(|| "Invalid filename".to_string())?
        .to_string_lossy()
        .to_string();

    let file_path = images_dir.join(&safe_name);

    if file_path.exists() {
        fs::remove_file(&file_path)
            .map_err(|e| format!("Failed to delete image: {}", e))?;
        Ok(true)
    } else {
        Ok(false)
    }
}

/// Read image file as bytes (for local paths from Bridge/CMS)
#[tauri::command]
fn read_image_file(file_path: String) -> Result<Vec<u8>, String> {
    fs::read(&file_path)
        .map_err(|e| format!("Failed to read image file: {}", e))
}

/// Check whether a WEB連携コンテンツ(zip)展開先ファイル exists on disk yet.
/// Used to detect the timing gap between the SSE `item_changed` event arriving and the
/// player having finished extracting the zip (Gido Issue #36,検証観点1).
/// This bypasses the webview `fs:scope` capability (extraction lives outside
/// $APPDATA/$HOME) by doing the check in Rust rather than via the fs plugin.
#[tauri::command]
fn webfeed_entry_exists(path: String) -> bool {
    std::path::Path::new(&path).is_file()
}

// ---------------------------------------------------------------------------
// WEB連携コンテンツの記事再開位置を WonderFlow に合わせる
// ---------------------------------------------------------------------------
//
// 同じSTB上の WonderFlow は、テンプレートの「前回最後に表示した記事」(last_shown_id)を
// `<data_dir>/web_state.json` にプレイリスト項目単位で保存し、ページURLの `#wfseed=` 経由で
// `window.wonderFlow.getState` としてテンプレートへ渡している。Gido は独自の localStorage で
// 再開位置を持っていたため、WonderFlow と表示中の記事がずれていた。
// Gido はこのファイルを読み取り専用で参照し、iframe のURLに同じ `#wfseed=` を付け、
// 下記のブリッジで `window.wonderFlow` を用意することで WonderFlow と同じ記事から再開する。
// いずれかの段階で失敗した場合は何もせず、従来どおりテンプレートの localStorage にフォールバックする。

/// すべてのフレームでページスクリプトより前に実行されるブリッジ。
/// iframe 内かつURLに `#wfseed=<hex(utf8 json)>` がある場合だけ `window.wonderFlow` を定義する
/// (WonderFlow 本体のブリッジと同じ契約)。setState は何もしない
/// (WonderFlow の保存ファイルへは書き込まない。テンプレートは localStorage にも保存する)。
const WONDERFLOW_STATE_BRIDGE_JS: &str = r#"
(function () {
  try {
    if (window.top === window.self || window.wonderFlow) return;
    var m = /[#&]wfseed=([0-9a-fA-F]+)/.exec(window.location.hash || '');
    if (!m || m[1].length % 2 !== 0) return;
    var hex = m[1];
    var bytes = new Uint8Array(hex.length / 2);
    for (var i = 0; i < bytes.length; i++) bytes[i] = parseInt(hex.substr(i * 2, 2), 16);
    var state = JSON.parse(new TextDecoder().decode(bytes));
    if (!state || typeof state !== 'object') return;
    window.wonderFlow = {
      getState: function (key) {
        var v = state[key];
        return typeof v === 'string' ? v : null;
      },
      setState: function () {}
    };
  } catch (e) { /* 失敗時はテンプレートの localStorage にフォールバック */ }
})();
"#;

/// WonderFlow の保存ファイルの場所(WonderFlow の `AppSettings::data_dir()` と同じ規則)。
fn wonderflow_web_state_path() -> std::path::PathBuf {
    let dir = std::env::var("WONDER_FLOW_DATA_DIR")
        .unwrap_or_else(|_| r"C:\SignageData".to_string());
    std::path::Path::new(&dir).join("web_state.json")
}

/// WonderFlow の web_state.json から、指定スコープの値一覧をJSON文字列で返す。
fn read_wonderflow_web_state(scope: &str) -> Option<String> {
    let content = fs::read_to_string(wonderflow_web_state_path()).ok()?;
    let json: serde_json::Value = serde_json::from_str(&content).ok()?;
    let values = json.get("scopes")?.get(scope)?.get("values")?;
    if values.as_object()?.is_empty() {
        return None;
    }
    Some(values.to_string())
}

/// WonderFlow の `/api/timeline` から、`media_id` が一致するアイテムのスコープキー
/// (`schedule_id:event_id:program_id:program_item_index`、WonderFlow の `scope_key_for` と同じ形)を求める。
/// `which` が "next" なら `is_next`、"current" なら `is_current` のアイテムを優先し、
/// 該当が無ければ `media_id` が一致するアイテムが1件だけの場合にそれを使う(曖昧なら None)。
fn find_wonderflow_scope(timeline_json: &serde_json::Value, media_id: &str, which: &str) -> Option<String> {
    let items: Vec<&serde_json::Value> = timeline_json
        .get("timeline")?
        .as_array()?
        .iter()
        .filter(|it| it.get("media_id").and_then(|v| v.as_str()) == Some(media_id))
        .collect();
    let flag = if which == "next" { "is_next" } else { "is_current" };
    let item = items
        .iter()
        .find(|it| it.get(flag).and_then(|v| v.as_bool()) == Some(true))
        .copied()
        .or_else(|| if items.len() == 1 { Some(items[0]) } else { None })?;
    Some(format!(
        "{}:{}:{}:{}",
        item.get("schedule_id")?.as_str()?,
        item.get("event_id")?.as_str()?,
        item.get("program_id").and_then(|v| v.as_str()).unwrap_or(""),
        item.get("program_item_index")?.as_u64()?
    ))
}

/// WEB連携コンテンツの iframe URL に付ける `#wfseed=` の値(hex(utf8 json))を返す。
/// 取得できない場合は理由コードを Err で返す(呼び出し側はログに残し、従来どおりのURLのまま読み込む)。
///   timeline_unavailable / timeline_invalid / item_not_found / no_saved_state
/// メインスレッドを塞がないよう async とする。
#[tauri::command]
async fn wonderflow_webfeed_seed(timeline_url: String, media_id: String, which: String) -> Result<String, String> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(3))
        .build()
        .map_err(|_| "timeline_unavailable".to_string())?;
    let body = client
        .get(&timeline_url)
        .send()
        .await
        .map_err(|_| "timeline_unavailable".to_string())?
        .text()
        .await
        .map_err(|_| "timeline_unavailable".to_string())?;
    let timeline_json: serde_json::Value =
        serde_json::from_str(&body).map_err(|_| "timeline_invalid".to_string())?;
    let scope = find_wonderflow_scope(&timeline_json, &media_id, &which)
        .ok_or_else(|| "item_not_found".to_string())?;
    let values = read_wonderflow_web_state(&scope).ok_or_else(|| "no_saved_state".to_string())?;
    Ok(values.bytes().map(|b| format!("{:02x}", b)).collect())
}

/// メインウィンドウを tauri.conf.json の設定(`create: false`)から作成し、
/// 全フレーム向けに WonderFlow 互換ブリッジを登録する。
fn create_main_window(app: &tauri::App) -> Result<(), Box<dyn std::error::Error>> {
    let config = app
        .config()
        .app
        .windows
        .first()
        .ok_or("no window config in tauri.conf.json")?
        .clone();
    match tauri::WebviewWindowBuilder::from_config(app.handle(), &config)?
        .initialization_script_for_all_frames(WONDERFLOW_STATE_BRIDGE_JS)
        .build()
    {
        Ok(_) => Ok(()),
        Err(e) => {
            // ブリッジ付きで作れなかった場合でも表示を止めないよう、従来どおりの設定だけで作り直す
            let msg = format!("Failed to create main window with webfeed bridge, retrying without it: {}", e);
            eprintln!("[WINDOW] {}", msg);
            write_to_log_file_direct("WINDOW", &msg);
            tauri::WebviewWindowBuilder::from_config(app.handle(), &config)?.build()?;
            Ok(())
        }
    }
}

// ---------------------------------------------------------------------------
// S3 map sync commands
// ---------------------------------------------------------------------------

/// Validate a path component (mall_id or hostname) to prevent traversal.
fn validate_path_component(s: &str, label: &str) -> Result<String, String> {
    if s.is_empty() {
        return Err(format!("{} must not be empty", label));
    }
    // Allow alphanumeric, hyphen, underscore, dot (no slashes, no spaces, no ..)
    if !s.chars().all(|c| c.is_alphanumeric() || c == '-' || c == '_' || c == '.') {
        return Err(format!("{} contains invalid characters: {}", label, s));
    }
    if s == ".." || s.contains("..") {
        return Err(format!("{} must not contain '..': {}", label, s));
    }
    Ok(s.to_string())
}

/// Returns and creates the local medias/{mall_id}/maps directory for a given mall + hostname.
fn get_maps_dir_inner(mall_id: &str, hostname: &str) -> Result<PathBuf, String> {
    let safe_mall = validate_path_component(mall_id, "mall_id")?;
    let safe_host = validate_path_component(hostname, "hostname")?;
    let dir = get_app_data_dir()?
        .join("medias").join(&safe_mall).join("maps")
        .join(&safe_host);
    fs::create_dir_all(&dir)
        .map_err(|e| format!("Failed to create maps dir: {}", e))?;
    Ok(dir)
}

/// Returns the path to the local medias/{mall_id}/maps directory WITHOUT creating it.
/// Returns None if the directory does not exist.
fn get_maps_dir_if_exists(mall_id: &str, hostname: &str) -> Option<PathBuf> {
    let safe_mall = validate_path_component(mall_id, "mall_id").ok()?;
    let safe_host = validate_path_component(hostname, "hostname").ok()?;
    let dir = get_app_data_dir().ok()?
        .join("medias").join(&safe_mall).join("maps")
        .join(&safe_host);
    if dir.is_dir() { Some(dir) } else { None }
}

#[derive(Serialize)]
struct LocalMapEntry {
    /// Filename only (e.g. "1F-map-2026-03-24-14-07-21.webp")
    filename: String,
    /// Absolute path on disk
    abs_path: String,
}

/// Download a single .webp map image from S3 and save it locally.
/// Emits "map-download-progress" events: { phase, percent, message }
/// Old .webp files in the same directory are removed on success.
/// Returns the absolute path of the saved file.
#[tauri::command]
async fn sync_map_from_s3(
    app: tauri::AppHandle,
    mall_id: String,
    hostname: String,
    file_url: String,
    filename: String,
) -> Result<String, String> {
    // Validate filename – only simple webp files allowed
    let safe_name = std::path::Path::new(&filename)
        .file_name()
        .ok_or_else(|| "Invalid filename".to_string())?
        .to_string_lossy()
        .to_string();

    if !safe_name.ends_with(".webp") {
        return Err(format!("Only .webp files are supported, got: {}", safe_name));
    }

    let maps_dir = get_maps_dir_inner(&mall_id, &hostname)?;

    let _ = app.emit("map-download-progress", serde_json::json!({
        "phase": "started", "percent": 0,
        "message": format!("マップ画像をダウンロード中: {}", safe_name)
    }));

    // Download in a blocking thread so we don't block the async executor
    let url = file_url.clone();
    let bytes = tokio::task::spawn_blocking(move || -> Result<Vec<u8>, String> {
        let client = reqwest::blocking::Client::builder()
            .timeout(std::time::Duration::from_secs(60))
            .user_agent("Gido-MediaUpdater/1.0")
            .build()
            .map_err(|e| format!("HTTP client error: {}", e))?;

        let response = client.get(&url).send()
            .map_err(|e| format!("Request failed: {}", e))?;

        if !response.status().is_success() {
            return Err(format!("HTTP {}: {}", response.status(), url));
        }

        response.bytes()
            .map(|b| b.to_vec())
            .map_err(|e| format!("Failed to read response body: {}", e))
    })
    .await
    .map_err(|e| format!("Task join error: {}", e))??;

    // Remove old .webp files for the SAME floor only (e.g. "2F-map-*.webp"),
    // preserving other floors' files.
    // The floor prefix is the first dash-separated token: "2F" from "2F-map-2026-03-24.webp".
    let floor_prefix = safe_name.split('-').next().unwrap_or("").to_string();
    let delete_prefix = if floor_prefix.is_empty() {
        String::new()
    } else {
        format!("{}-map-", floor_prefix)
    };
    if let Ok(entries) = fs::read_dir(&maps_dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.extension().and_then(|e| e.to_str()) == Some("webp") {
                let fname = p.file_name().unwrap_or_default().to_str().unwrap_or("").to_string();
                if delete_prefix.is_empty() || fname.starts_with(&delete_prefix) {
                    let _ = fs::remove_file(&p);
                }
            }
        }
    }

    let target_path = maps_dir.join(&safe_name);
    fs::write(&target_path, &bytes)
        .map_err(|e| format!("Failed to write map file: {}", e))?;

    let abs_path = target_path
        .canonicalize()
        .unwrap_or(target_path)
        .to_string_lossy()
        .to_string();

    let _ = app.emit("map-download-progress", serde_json::json!({
        "phase": "finished", "percent": 100,
        "message": "ダウンロード完了"
    }));

    Ok(abs_path)
}

// ---------------------------------------------------------------------------
// Open-time image sync (medias/open-times/{mall_id}/)
// ---------------------------------------------------------------------------

/// Returns and creates the local medias/{mall_id}/open-times directory for a given mall.
fn get_open_time_dir_inner(mall_id: &str) -> Result<PathBuf, String> {
    let safe_mall = validate_path_component(mall_id, "mall_id")?;
    let dir = get_app_data_dir()?
        .join("medias").join(&safe_mall).join("open-times");
    fs::create_dir_all(&dir)
        .map_err(|e| format!("Failed to create open-times dir: {}", e))?;
    Ok(dir)
}

/// Returns the path to the local medias/{mall_id}/open-times directory WITHOUT creating it.
/// Returns None if the directory does not exist.
fn get_open_time_dir_if_exists(mall_id: &str) -> Option<PathBuf> {
    let safe_mall = validate_path_component(mall_id, "mall_id").ok()?;
    let dir = get_app_data_dir().ok()?
        .join("medias").join(&safe_mall).join("open-times");
    if dir.is_dir() { Some(dir) } else { None }
}

/// Download a single .webp open-time image from S3 and save it locally.
/// Emits "open-time-download-progress" events: { phase, percent, message }
/// Old .webp files in the same directory are removed on success.
/// Returns the absolute path of the saved file.
#[tauri::command]
async fn sync_open_time_from_s3(
    app: tauri::AppHandle,
    mall_id: String,
    file_url: String,
    filename: String,
) -> Result<String, String> {
    let safe_name = std::path::Path::new(&filename)
        .file_name()
        .ok_or_else(|| "Invalid filename".to_string())?
        .to_string_lossy()
        .to_string();

    if !safe_name.ends_with(".webp") {
        return Err(format!("Only .webp files are supported, got: {}", safe_name));
    }

    let open_time_dir = get_open_time_dir_inner(&mall_id)?;

    let _ = app.emit("open-time-download-progress", serde_json::json!({
        "phase": "started", "percent": 0,
        "message": format!("営業時間画像をダウンロード中: {}", safe_name)
    }));

    let url = file_url.clone();
    let bytes = tokio::task::spawn_blocking(move || -> Result<Vec<u8>, String> {
        let client = reqwest::blocking::Client::builder()
            .timeout(std::time::Duration::from_secs(60))
            .user_agent("Gido-MediaUpdater/1.0")
            .build()
            .map_err(|e| format!("HTTP client error: {}", e))?;

        let response = client.get(&url).send()
            .map_err(|e| format!("Request failed: {}", e))?;

        if !response.status().is_success() {
            return Err(format!("HTTP {}: {}", response.status(), url));
        }

        response.bytes()
            .map(|b| b.to_vec())
            .map_err(|e| format!("Failed to read response body: {}", e))
    })
    .await
    .map_err(|e| format!("Task join error: {}", e))??;

    // Remove old .webp files before saving the new one
    if let Ok(entries) = fs::read_dir(&open_time_dir) {
        for entry in entries.flatten() {
            if entry.path().extension().and_then(|e| e.to_str()) == Some("webp") {
                let _ = fs::remove_file(entry.path());
            }
        }
    }

    let target_path = open_time_dir.join(&safe_name);
    fs::write(&target_path, &bytes)
        .map_err(|e| format!("Failed to write open-time file: {}", e))?;

    let abs_path = target_path
        .canonicalize()
        .unwrap_or(target_path)
        .to_string_lossy()
        .to_string();

    let _ = app.emit("open-time-download-progress", serde_json::json!({
        "phase": "finished", "percent": 100,
        "message": "ダウンロード完了"
    }));

    Ok(abs_path)
}

/// Return the .webp file present in the local medias/open-times/{mall_id}/ directory.
/// Used after `sync_open_time_from_s3` to get the asset path for rendering.
#[tauri::command]
fn list_local_open_times(mall_id: String) -> Result<Vec<LocalMapEntry>, String> {
    let open_time_dir = match get_open_time_dir_if_exists(&mall_id) {
        Some(d) => d,
        None => return Ok(vec![]),
    };

    let mut entries: Vec<LocalMapEntry> = vec![];

    if let Ok(read_dir) = fs::read_dir(&open_time_dir) {
        for entry in read_dir.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("webp") {
                let filename = path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_string();
                let abs_path = path
                    .canonicalize()
                    .unwrap_or(path)
                    .to_string_lossy()
                    .to_string();
                entries.push(LocalMapEntry { filename, abs_path });
            }
        }
    }

    Ok(entries)
}

/// Return all .webp files present in the local medias/maps/{mall_id}/{hostname}/ directory.
/// Used after `sync_map_from_s3` to get the asset path for rendering.
#[tauri::command]
fn list_local_maps(mall_id: String, hostname: String) -> Result<Vec<LocalMapEntry>, String> {
    let maps_dir = match get_maps_dir_if_exists(&mall_id, &hostname) {
        Some(d) => d,
        None => return Ok(vec![]),
    };

    let mut entries: Vec<LocalMapEntry> = vec![];

    if let Ok(read_dir) = fs::read_dir(&maps_dir) {
        for entry in read_dir.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("webp") {
                let filename = path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_string();
                let abs_path = path
                    .canonicalize()
                    .unwrap_or(path)
                    .to_string_lossy()
                    .to_string();
                entries.push(LocalMapEntry { filename, abs_path });
            }
        }
    }

    Ok(entries)
}

// ---------------------------------------------------------------------------
// Banner image sync (medias/banners/{layout_id}/{hostname}/)
// ---------------------------------------------------------------------------

/// Returns and creates the local medias/{layout_id}/banners directory for a given layout + hostname.
fn get_banners_dir_inner(layout_id: &str, hostname: &str) -> Result<PathBuf, String> {
    let safe_layout = validate_path_component(layout_id, "layout_id")?;
    let safe_host = validate_path_component(hostname, "hostname")?;
    let dir = get_app_data_dir()?
        .join("medias").join(&safe_layout).join("banners")
        .join(&safe_host);
    fs::create_dir_all(&dir)
        .map_err(|e| format!("Failed to create banners dir: {}", e))?;
    Ok(dir)
}

/// Returns the path to the local banners directory WITHOUT creating it.
fn get_banners_dir_if_exists(layout_id: &str, hostname: &str) -> Option<PathBuf> {
    let safe_layout = validate_path_component(layout_id, "layout_id").ok()?;
    let safe_host = validate_path_component(hostname, "hostname").ok()?;
    let dir = get_app_data_dir().ok()?
        .join("medias").join(&safe_layout).join("banners")
        .join(&safe_host);
    if dir.is_dir() { Some(dir) } else { None }
}

/// Download a single .webp banner image from S3 and save it locally.
/// Emits "banner-download-progress" events: { phase, percent, message }
/// Old .webp files with the same index prefix (banner-N-*.webp) are removed.
/// Returns the absolute path of the saved file.
#[tauri::command]
async fn sync_banner_from_s3(
    app: tauri::AppHandle,
    layout_id: String,
    hostname: String,
    file_url: String,
    filename: String,
) -> Result<String, String> {
    let safe_name = std::path::Path::new(&filename)
        .file_name()
        .ok_or_else(|| "Invalid filename".to_string())?
        .to_string_lossy()
        .to_string();

    if !safe_name.ends_with(".webp") {
        return Err(format!("Only .webp files are supported, got: {}", safe_name));
    }

    let banners_dir = get_banners_dir_inner(&layout_id, &hostname)?;

    let _ = app.emit("banner-download-progress", serde_json::json!({
        "phase": "started", "percent": 0,
        "message": format!("バナー画像をダウンロード中: {}", safe_name)
    }));

    let url = file_url.clone();
    let bytes = tokio::task::spawn_blocking(move || -> Result<Vec<u8>, String> {
        let client = reqwest::blocking::Client::builder()
            .timeout(std::time::Duration::from_secs(60))
            .user_agent("Gido-MediaUpdater/1.0")
            .build()
            .map_err(|e| format!("HTTP client error: {}", e))?;

        let response = client.get(&url).send()
            .map_err(|e| format!("Request failed: {}", e))?;

        if !response.status().is_success() {
            return Err(format!("HTTP {}: {}", response.status(), url));
        }

        response.bytes()
            .map(|b| b.to_vec())
            .map_err(|e| format!("Failed to read response body: {}", e))
    })
    .await
    .map_err(|e| format!("Task join error: {}", e))??;

    // Remove old .webp files for the SAME index only (e.g. "banner-0-*.webp").
    // The index prefix is "banner-N-" from "banner-N-timestamp.webp".
    let index_prefix = {
        // "banner-0-2026-04-13-12-00-00.webp" → parts = ["banner", "0", ...]
        let parts: Vec<&str> = safe_name.splitn(3, '-').collect();
        if parts.len() >= 2 {
            format!("{}-{}-", parts[0], parts[1])
        } else {
            String::new()
        }
    };

    if let Ok(entries) = fs::read_dir(&banners_dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.extension().and_then(|e| e.to_str()) == Some("webp") {
                let fname = p.file_name().unwrap_or_default().to_str().unwrap_or("").to_string();
                if index_prefix.is_empty() || fname.starts_with(&index_prefix) {
                    let _ = fs::remove_file(&p);
                }
            }
        }
    }

    let target_path = banners_dir.join(&safe_name);
    fs::write(&target_path, &bytes)
        .map_err(|e| format!("Failed to write banner file: {}", e))?;

    let abs_path = target_path
        .canonicalize()
        .unwrap_or(target_path)
        .to_string_lossy()
        .to_string();

    let _ = app.emit("banner-download-progress", serde_json::json!({
        "phase": "finished", "percent": 100,
        "message": "ダウンロード完了"
    }));

    Ok(abs_path)
}

/// Return all .webp files in the local medias/banners/{layout_id}/{hostname}/ directory,
/// sorted by filename (so banner-0-*.webp comes before banner-1-*.webp).
#[tauri::command]
fn list_local_banners(layout_id: String, hostname: String) -> Result<Vec<LocalMapEntry>, String> {
    let banners_dir = match get_banners_dir_if_exists(&layout_id, &hostname) {
        Some(d) => d,
        None => return Ok(vec![]),
    };

    let mut entries: Vec<LocalMapEntry> = vec![];

    if let Ok(read_dir) = fs::read_dir(&banners_dir) {
        for entry in read_dir.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("webp") {
                let filename = path.file_name().unwrap_or_default().to_string_lossy().to_string();
                let abs_path = path.canonicalize().unwrap_or(path).to_string_lossy().to_string();
                entries.push(LocalMapEntry { filename, abs_path });
            }
        }
    }

    // Sort by filename so banner-0 < banner-1 < banner-2
    entries.sort_by(|a, b| a.filename.cmp(&b.filename));

    Ok(entries)
}

/// Delete any .webp files in the local banners directory that are NOT in `keep_filenames`.
/// Called after fetching latest.json so that banners removed from the S3 list are purged.
#[tauri::command]
fn cleanup_stale_banners(
    layout_id: String,
    hostname: String,
    keep_filenames: Vec<String>,
) -> Result<u32, String> {
    let banners_dir = match get_banners_dir_if_exists(&layout_id, &hostname) {
        Some(d) => d,
        None => return Ok(0),
    };

    let keep_set: std::collections::HashSet<String> = keep_filenames.into_iter().collect();
    let mut deleted: u32 = 0;

    if let Ok(entries) = fs::read_dir(&banners_dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.extension().and_then(|e| e.to_str()) != Some("webp") {
                continue;
            }
            let fname = p.file_name().unwrap_or_default().to_string_lossy().to_string();
            if !keep_set.contains(&fname) {
                let _ = fs::remove_file(&p);
                deleted += 1;
            }
        }
    }

    Ok(deleted)
}

// ---------------------------------------------------------------------------
// System info command (CPU, memory, GPU, OS)
// ---------------------------------------------------------------------------

#[derive(Serialize)]
struct SystemInfoResponse {
    cpu_name: String,
    cpu_cores: usize,
    cpu_usage: f32,
    memory_total_mb: u64,
    memory_used_mb: u64,
    memory_usage_percent: f64,
    gpu_name: String,
    os_name: String,
    os_version: String,
}

#[tauri::command]
fn get_system_info() -> SystemInfoResponse {
    let mut sys = System::new();
    // First CPU sample (populates CPU list for brand/core count)
    sys.refresh_cpu_all();
    // Wait 200ms between samples for accurate CPU usage measurement
    std::thread::sleep(std::time::Duration::from_millis(200));
    // Second CPU sample (now global_cpu_usage() returns meaningful value)
    sys.refresh_cpu_usage();
    // Memory only (skip processes, disks, networks, components)
    sys.refresh_memory();

    // CPU info
    let cpu_name = sys.cpus().first()
        .map(|c| c.brand().to_string())
        .unwrap_or_else(|| "Unknown".to_string());
    let cpu_cores = sys.cpus().len();
    let cpu_usage = sys.global_cpu_usage();

    // Memory info
    let memory_total_mb = sys.total_memory() / (1024 * 1024);
    let memory_used_mb = sys.used_memory() / (1024 * 1024);
    let memory_usage_percent = if sys.total_memory() > 0 {
        (sys.used_memory() as f64 / sys.total_memory() as f64) * 100.0
    } else {
        0.0
    };

    // GPU info via Windows wmic (cached after first call)
    let gpu_name = get_gpu_name_cached();

    // OS info
    let os_name = System::name().unwrap_or_else(|| "Unknown".to_string());
    let os_version = System::os_version().unwrap_or_else(|| "Unknown".to_string());

    SystemInfoResponse {
        cpu_name,
        cpu_cores,
        cpu_usage,
        memory_total_mb,
        memory_used_mb,
        memory_usage_percent,
        gpu_name,
        os_name,
        os_version,
    }
}

static GPU_NAME_CACHE: OnceLock<String> = OnceLock::new();

fn get_gpu_name_cached() -> String {
    GPU_NAME_CACHE.get_or_init(|| get_gpu_name()).clone()
}

fn get_gpu_name() -> String {
    #[cfg(target_os = "windows")]
    {
        use std::process::Command;
        // Run wmic in a background thread with a 10-second timeout to avoid
        // hanging the caller if the wmic process stalls.
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let result = Command::new("wmic")
                .args(["path", "win32_VideoController", "get", "name"])
                .output();
            let _ = tx.send(result);
        });
        match rx.recv_timeout(std::time::Duration::from_secs(10)) {
            Ok(Ok(out)) if out.status.success() => {
                let text = String::from_utf8_lossy(&out.stdout);
                let name = text.lines()
                    .skip(1)
                    .find(|l| !l.trim().is_empty())
                    .map(|l| l.trim().to_string())
                    .unwrap_or_default();
                if !name.is_empty() {
                    return name;
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                eprintln!("[SYSTEM_INFO] wmic timed out after 10s");
            }
            _ => {}
        }
    }
    "Unknown".to_string()
}

// ---------------------------------------------------------------------------
// WebView Watchdog: frontend pings Rust periodically; if no ping arrives
// within the timeout the WebView is assumed dead and the app restarts.
// ---------------------------------------------------------------------------

static LAST_PING: OnceLock<AtomicI64> = OnceLock::new();
static FORCE_QUIT: AtomicBool = AtomicBool::new(false);
/// Set to true after the first successful webview_ping, so the restart
/// counter file is only reset once per process lifetime.
static WATCHDOG_COUNTER_RESET: AtomicBool = AtomicBool::new(false);
/// When true, the watchdog skips timeout checks. Used during app updates
/// where downloadAndInstall blocks the WebView and prevents ping responses.
static WATCHDOG_PAUSED: AtomicBool = AtomicBool::new(false);

/// Maximum consecutive watchdog-triggered restarts before giving up.
/// Prevents infinite restart loops when the WebView cannot recover.
const MAX_WATCHDOG_RESTARTS: i32 = 5;

fn now_epoch_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

fn get_watchdog_counter_path() -> Result<PathBuf, String> {
    get_app_data_dir().map(|d| d.join("watchdog_restart_count"))
}

fn read_watchdog_counter() -> i32 {
    get_watchdog_counter_path()
        .ok()
        .and_then(|p| fs::read_to_string(&p).ok())
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0)
}

fn write_watchdog_counter(count: i32) {
    if let Ok(path) = get_watchdog_counter_path() {
        let _ = fs::write(&path, count.to_string());
    }
}

#[tauri::command]
fn webview_ping() -> Result<String, String> {
    LAST_PING
        .get_or_init(|| AtomicI64::new(now_epoch_secs()))
        .store(now_epoch_secs(), Ordering::Relaxed);
    // Reset restart counter once on first successful ping (WebView is healthy)
    if !WATCHDOG_COUNTER_RESET.swap(true, Ordering::Relaxed) {
        write_watchdog_counter(0);
    }
    Ok("pong".to_string())
}

/// Pause the watchdog during operations that block the WebView (e.g., app updates).
/// While paused, the watchdog refreshes the last-ping timestamp on each check cycle
/// so it won't trigger a restart when resumed.
#[tauri::command]
fn pause_watchdog() -> Result<String, String> {
    WATCHDOG_PAUSED.store(true, Ordering::Relaxed);
    LAST_PING
        .get_or_init(|| AtomicI64::new(now_epoch_secs()))
        .store(now_epoch_secs(), Ordering::Relaxed);
    Ok("paused".to_string())
}

/// Resume the watchdog after the blocking operation completes.
#[tauri::command]
fn resume_watchdog() -> Result<String, String> {
    LAST_PING
        .get_or_init(|| AtomicI64::new(now_epoch_secs()))
        .store(now_epoch_secs(), Ordering::Relaxed);
    WATCHDOG_PAUSED.store(false, Ordering::Relaxed);
    Ok("resumed".to_string())
}

fn start_webview_watchdog(app_handle: tauri::AppHandle) {
    let handle = Arc::new(app_handle);
    let timeout_secs: i64 = 60;

    // Initialise the ping timestamp
    LAST_PING.get_or_init(|| AtomicI64::new(now_epoch_secs()));

    std::thread::spawn(move || {
        loop {
            std::thread::sleep(std::time::Duration::from_secs(15));
            let last = LAST_PING
                .get()
                .map(|a| a.load(Ordering::Relaxed))
                .unwrap_or(now_epoch_secs());
            let elapsed = now_epoch_secs() - last;

            // Skip timeout check while paused (e.g., during app update download).
            // Keep refreshing the timestamp so we don't see stale elapsed time on resume.
            if WATCHDOG_PAUSED.load(Ordering::Relaxed) {
                LAST_PING
                    .get()
                    .map(|a| a.store(now_epoch_secs(), Ordering::Relaxed));
                continue;
            }

            if elapsed > timeout_secs {
                let count = read_watchdog_counter();
                if count >= MAX_WATCHDOG_RESTARTS {
                    let msg = format!(
                        "Watchdog reached max restarts ({}). Stopping auto-restart. Manual intervention required.",
                        MAX_WATCHDOG_RESTARTS
                    );
                    eprintln!("[WATCHDOG] {}", msg);
                    write_to_log_file_direct("WATCHDOG", &msg);
                    send_slack_notification("FATAL", "WATCHDOG", &msg, false, "");
                    return; // Stop the watchdog thread
                }
                write_watchdog_counter(count + 1);

                let msg = format!(
                    "No WebView ping for {}s (timeout={}s). Restarting app. (attempt {}/{})",
                    elapsed, timeout_secs, count + 1, MAX_WATCHDOG_RESTARTS
                );
                eprintln!("[WATCHDOG] {}", msg);
                write_to_log_file_direct("WATCHDOG", &msg);
                send_slack_notification("FATAL", "WATCHDOG", &msg, false, "");
                // FORCE_QUIT を立てることで on_window_event の prevent_close が
                // スキップされ、ウィンドウ破棄時の TAO パニックを防ぐ。
                FORCE_QUIT.store(true, Ordering::Relaxed);
                // handle.restart() can panic with "cannot move state from Destroyed" when
                // tao's event loop is already torn down (e.g. after a WebView crash).
                // Catch the panic and fall back to process::exit so the OS-level startup
                // mechanism can relaunch us cleanly.
                let restart_result = std::panic::catch_unwind(
                    std::panic::AssertUnwindSafe(|| handle.restart())
                );
                if restart_result.is_err() {
                    write_to_log_file_direct("WATCHDOG", "handle.restart() panicked (tao Destroyed state), falling back to process::exit");
                    std::process::exit(1);
                }
            }
        }
    });
}

// ---------------------------------------------------------------------------
// Focus guard: EVENT_SYSTEM_FOREGROUND hook + periodic TOPMOST enforcement
// (Windows only)
//
// Three-layer protection against other windows appearing above Gido:
// 1. Event hook — catches windows that steal keyboard focus (immediate)
// 2. Timer     — periodic enforcement every 5 seconds:
//    2a. Demote foreign visible TOPMOST windows to NOTOPMOST (EnumWindows)
//    2b. Re-assert our own TOPMOST position
// ---------------------------------------------------------------------------

#[cfg(target_os = "windows")]
mod focus_guard {
    use std::sync::atomic::{AtomicIsize, AtomicBool, Ordering};

    // Win32 type aliases
    type HWND = isize;
    type HWINEVENTHOOK = isize;
    type DWORD = u32;
    type UINT = u32;
    type LONG = i32;
    type BOOL = i32;
    type WPARAM = usize;
    type LPARAM = isize;
    type UINT_PTR = usize;
    type WNDENUMPROC = unsafe extern "system" fn(HWND, LPARAM) -> BOOL;

    // Win32 constants
    const EVENT_SYSTEM_FOREGROUND: DWORD = 0x0003;
    const WINEVENT_OUTOFCONTEXT: DWORD = 0x0000;
    const HWND_TOPMOST: HWND = -1;
    const HWND_NOTOPMOST: HWND = -2;
    const SWP_NOMOVE: UINT = 0x0002;
    const SWP_NOSIZE: UINT = 0x0001;
    const SWP_NOACTIVATE: UINT = 0x0010;
    const SWP_SHOWWINDOW: UINT = 0x0040;
    const WM_TIMER: UINT = 0x0113;
    const GWL_EXSTYLE: i32 = -20;
    const WS_EX_TOPMOST: LONG = 0x0008;
    const TOPMOST_TIMER_ID: UINT_PTR = 1;
    /// Enforce TOPMOST every 5 seconds: demote foreign TOPMOST windows and
    /// re-assert our own position.
    const TOPMOST_INTERVAL_MS: u32 = 5_000;

    #[repr(C)]
    #[allow(non_snake_case)]
    struct MSG {
        hwnd: HWND,
        message: UINT,
        wParam: WPARAM,
        lParam: LPARAM,
        time: DWORD,
        pt_x: LONG,
        pt_y: LONG,
    }

    type WINEVENTPROC = unsafe extern "system" fn(
        HWINEVENTHOOK, DWORD, HWND, LONG, LONG, DWORD, DWORD,
    );

    #[link(name = "user32")]
    extern "system" {
        fn SetWinEventHook(
            event_min: DWORD,
            event_max: DWORD,
            hmod_win_event_proc: isize,
            pfn_win_event_proc: WINEVENTPROC,
            id_process: DWORD,
            id_thread: DWORD,
            dw_flags: DWORD,
        ) -> HWINEVENTHOOK;
        fn GetForegroundWindow() -> HWND;
        fn SetForegroundWindow(hwnd: HWND) -> BOOL;
        fn SetWindowPos(
            hwnd: HWND,
            hwnd_insert_after: HWND,
            x: i32, y: i32, cx: i32, cy: i32,
            u_flags: UINT,
        ) -> BOOL;
        fn GetMessageW(
            msg: *mut MSG,
            hwnd: HWND,
            msg_filter_min: UINT,
            msg_filter_max: UINT,
        ) -> BOOL;
        fn DispatchMessageW(msg: *const MSG) -> isize;
        fn SetTimer(
            hwnd: HWND,
            id_event: UINT_PTR,
            elapse: UINT,
            lp_timer_func: LPARAM,
        ) -> UINT_PTR;
        fn EnumWindows(
            lp_enum_func: WNDENUMPROC,
            l_param: LPARAM,
        ) -> BOOL;
        fn GetWindowLongW(hwnd: HWND, n_index: i32) -> LONG;
        fn IsWindowVisible(hwnd: HWND) -> BOOL;
    }

    /// HWND of the Gido main window (set once at startup).
    static OWN_HWND: AtomicIsize = AtomicIsize::new(0);
    /// Guards against spawning multiple restore threads concurrently.
    static RESTORE_PENDING: AtomicBool = AtomicBool::new(false);

    /// Seconds to wait before restoring focus.
    /// Short-lived popups (e.g. RustDesk connection toast) will have
    /// disappeared by this time, so we only act on persistent windows.
    const RESTORE_DELAY_SECS: u64 = 3;

    /// EnumWindows callback: demote any visible foreign TOPMOST window to
    /// NOTOPMOST so it drops below our window in the Z-order.
    /// lParam carries our own HWND to skip.
    unsafe extern "system" fn enum_demote_topmost(hwnd: HWND, l_param: LPARAM) -> BOOL {
        let own = l_param as HWND;
        if hwnd == own || IsWindowVisible(hwnd) == 0 {
            return 1;
        }
        let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE);
        if (ex_style & WS_EX_TOPMOST) != 0 {
            SetWindowPos(
                hwnd, HWND_NOTOPMOST,
                0, 0, 0, 0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
        1
    }

    /// Layer 1: EVENT_SYSTEM_FOREGROUND callback.
    /// Fires when another process takes keyboard focus.
    unsafe extern "system" fn hook_proc(
        _hook: HWINEVENTHOOK,
        _event: DWORD,
        hwnd: HWND,
        _id_object: LONG,
        _id_child: LONG,
        _event_thread: DWORD,
        _event_time: DWORD,
    ) {
        let own = OWN_HWND.load(Ordering::Relaxed);
        // Ignore if we haven't initialised yet, or it's our own window
        if own == 0 || hwnd == own {
            return;
        }

        // Only one pending restore at a time
        if RESTORE_PENDING.swap(true, Ordering::Relaxed) {
            return;
        }

        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(RESTORE_DELAY_SECS));

            unsafe {
                let fg = GetForegroundWindow();
                if fg != own {
                    SetWindowPos(
                        own, HWND_TOPMOST,
                        0, 0, 0, 0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
                    );
                    SetForegroundWindow(own);
                    super::write_to_log_file_direct(
                        "FOCUS_GUARD",
                        "Restored foreground focus (another window stole focus)",
                    );
                }
            }

            RESTORE_PENDING.store(false, Ordering::Relaxed);
        });
    }

    /// Start the focus guard on a dedicated thread with its own message pump.
    ///
    /// Layer 1: `SetWinEventHook(EVENT_SYSTEM_FOREGROUND)` — immediate
    ///          response when another window steals keyboard focus.
    /// Layer 2: `SetTimer` — periodic TOPMOST enforcement that demotes
    ///          foreign TOPMOST windows (e.g. RustDesk overlays) and
    ///          re-asserts our own TOPMOST position.
    pub fn start(hwnd: isize) {
        OWN_HWND.store(hwnd, Ordering::Relaxed);

        std::thread::spawn(move || {
            unsafe {
                // Layer 1: foreground event hook
                let hook = SetWinEventHook(
                    EVENT_SYSTEM_FOREGROUND,
                    EVENT_SYSTEM_FOREGROUND,
                    0,
                    hook_proc,
                    0, 0,
                    WINEVENT_OUTOFCONTEXT,
                );

                if hook == 0 {
                    eprintln!("[FOCUS_GUARD] Failed to set foreground event hook");
                    super::write_to_log_file_direct(
                        "FOCUS_GUARD",
                        "Failed to set SetWinEventHook for EVENT_SYSTEM_FOREGROUND",
                    );
                    return;
                }

                // Layer 2: periodic TOPMOST enforcement timer
                SetTimer(0, TOPMOST_TIMER_ID, TOPMOST_INTERVAL_MS, 0);

                // Message pump — required for both the event hook and WM_TIMER
                let mut msg: MSG = std::mem::zeroed();
                while GetMessageW(&mut msg, 0, 0, 0) > 0 {
                    if msg.message == WM_TIMER && msg.wParam == TOPMOST_TIMER_ID {
                        // Demote all foreign visible TOPMOST windows first
                        EnumWindows(enum_demote_topmost, hwnd as LPARAM);
                        // Then re-assert our own TOPMOST
                        SetWindowPos(
                            hwnd, HWND_TOPMOST,
                            0, 0, 0, 0,
                            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                        );
                        continue;
                    }
                    DispatchMessageW(&msg);
                }
            }
        });
    }
}

// ---------------------------------------------------------------------------
// App entry point
// ---------------------------------------------------------------------------

/// Write a critical message directly to the log file (bypasses frontend IPC).
/// Used by panic hook and watchdog where the frontend may be unavailable.
fn write_to_log_file_direct(tag: &str, message: &str) {
    if let Ok(path) = get_log_file_path() {
        let timestamp = Local::now().format("%Y-%m-%d %H:%M:%S%.3f").to_string();
        let entry = format!("[{}] [FATAL] [{}] {}\n", timestamp, tag, message);
        if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&path) {
            let _ = file.write_all(entry.as_bytes());
        }
    }
}

/// Install a custom panic hook that logs the panic to the log file and stderr
/// before the process terminates.
fn install_panic_hook() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let payload = if let Some(s) = info.payload().downcast_ref::<&str>() {
            s.to_string()
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "Unknown panic payload".to_string()
        };

        let location = info.location().map_or_else(
            || "unknown location".to_string(),
            |loc| format!("{}:{}:{}", loc.file(), loc.line(), loc.column()),
        );

        let message = format!("PANIC at {}: {}", location, payload);
        eprintln!("[PANIC_HOOK] {}", message);
        write_to_log_file_direct("PANIC", &message);

        send_slack_notification("FATAL", "PANIC", &message, false, &location);

        default_hook(info);
    }));
}

#[tauri::command]
fn quit_app(app: tauri::AppHandle) {
    FORCE_QUIT.store(true, Ordering::Relaxed);
    app.exit(0);
}

/// Create system tray icon with context menu.
/// The tray keeps the process alive even when all windows are closed,
/// allowing the watchdog to recreate the window after a crash.
fn setup_system_tray(app: &tauri::App) -> Result<tauri::tray::TrayIcon, Box<dyn std::error::Error>> {
    let show_item = MenuItem::with_id(app, "show", "表示", true, None::<&str>)?;
    let quit_item = MenuItem::with_id(app, "quit", "終了", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&show_item, &quit_item])?;

    let tray = TrayIconBuilder::new()
        .icon(app.default_window_icon().cloned().unwrap())
        .tooltip(app.config().product_name.as_deref().unwrap_or("Gido"))
        .menu(&menu)
        .on_menu_event(|app, event| {
            match event.id().as_ref() {
                "show" => {
                    if let Some(window) = app.get_webview_window("main") {
                        let _ = window.set_fullscreen(true);
                        let _ = window.show();
                        let _ = window.set_focus();
                    }
                }
                "quit" => {
                    FORCE_QUIT.store(true, Ordering::Relaxed);
                    app.exit(0);
                }
                _ => {}
            }
        })
        .build(app)?;

    Ok(tray)
}

fn main() {
    install_panic_hook();

    // Clean up log files older than 30 days on startup
    cleanup_old_logs(30);

    let builder = tauri::Builder::default()
        .manage(AppState::default())
        .plugin(tauri_plugin_fs::init())
        .plugin(tauri_plugin_process::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_http::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .setup(|app| {
            create_main_window(app)?;
            Ok(())
        })
        .on_window_event(|window, event| {
            // Prevent window from closing — kiosk mode.
            // The app can only be exited via the system tray "終了" menu.
            // FORCE_QUIT が立っている場合(watchdog restart / quit_app)は
            // prevent_close をスキップし、ウィンドウを正常に破棄させる。
            // これにより tao の "cannot move state from Destroyed" パニックを防ぐ。
            match event {
                WindowEvent::CloseRequested { api, .. } => {
                    if !FORCE_QUIT.load(Ordering::Relaxed) {
                        api.prevent_close();
                    }
                }
                WindowEvent::Focused(true) => {
                    // 最小化から復元した際にフルスクリーンを再適用する
                    if !FORCE_QUIT.load(Ordering::Relaxed) {
                        let _ = window.set_fullscreen(true);
                    }
                }
                _ => {}
            }
        })
        .invoke_handler(tauri::generate_handler![
            refresh_cursor,
            write_log,
            get_log_directory,
            run_capture_script,
            fetch_shops_proxy,
            get_settings,
            save_settings,
            get_named_settings,
            save_named_settings,
            settings_file_exists,
            save_image_file,
            get_image_path,
            delete_image_file,
            read_image_file,
            webfeed_entry_exists,
            wonderflow_webfeed_seed,
            get_system_info,
            quit_app,
            webview_ping,
            pause_watchdog,
            resume_watchdog,
            notify_shop_change,
            minimize_window,
            sync_map_from_s3,
            list_local_maps,
            sync_open_time_from_s3,
            list_local_open_times,
            sync_banner_from_s3,
            list_local_banners,
            cleanup_stale_banners,
        ]);

    let app = builder
        .build(tauri::generate_context!())
        .expect("error while building tauri application");

    // Setup system tray — keeps process alive when window is closed/crashed
    let _tray = match setup_system_tray(&app) {
        Ok(tray) => Some(tray),
        Err(e) => {
            eprintln!("[TRAY] Failed to setup system tray: {}", e);
            write_to_log_file_direct("TRAY", &format!("Failed to setup: {}", e));
            None
        }
    };

    start_webview_watchdog(app.handle().clone());

    // Start foreground focus guard (Windows only).
    // Detects when another window steals focus and restores the Gido window
    // after a short delay. Prevents stale RustDesk overlays from persisting.
    #[cfg(target_os = "windows")]
    {
        if let Some(window) = app.get_webview_window("main") {
            match window.hwnd() {
                Ok(hwnd) => {
                    focus_guard::start(hwnd.0 as isize);
                    write_to_log_file_direct("FOCUS_GUARD", "Foreground event hook started");
                }
                Err(e) => {
                    let msg = format!("Failed to get main window HWND: {}", e);
                    eprintln!("[FOCUS_GUARD] {}", msg);
                    write_to_log_file_direct("FOCUS_GUARD", &msg);
                }
            }
        }
    }

    // Re-apply fullscreen shortly after startup to force WebView2 to resync its
    // render surface with the final window bounds. Mirrors the resync that already
    // happens on WindowEvent::Focused(true) (minimize/restore), which is the only
    // other place this app forces a fullscreen re-apply.
    if let Some(window) = app.get_webview_window("main") {
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(300));
            let _ = window.set_fullscreen(true);
        });
    }

    app.run(|_app_handle, event| {
        // Prevent the app from exiting when the last window closes.
        // Only FORCE_QUIT (set by tray "終了" or quit_app command) allows exit.
        if let RunEvent::ExitRequested { api, .. } = &event {
            if !FORCE_QUIT.load(Ordering::Relaxed) {
                api.prevent_exit();
            }
        }
    });
}
#[cfg(test)]
mod wonderflow_seed_tests {
    use super::find_wonderflow_scope;
    use serde_json::json;

    fn item(media: &str, idx: u64, program: Option<&str>, is_current: bool, is_next: bool) -> serde_json::Value {
        json!({
            "schedule_id": "s1", "event_id": "e1", "program_id": program,
            "program_item_index": idx, "media_id": media,
            "is_current": is_current, "is_next": is_next
        })
    }

    #[test]
    fn picks_is_next_item_when_media_appears_multiple_times() {
        let tl = json!({ "timeline": [
            item("m1", 0, Some("p1"), true, false),
            item("m1", 3, Some("p1"), false, true),
        ]});
        assert_eq!(find_wonderflow_scope(&tl, "m1", "next").as_deref(), Some("s1:e1:p1:3"));
        assert_eq!(find_wonderflow_scope(&tl, "m1", "current").as_deref(), Some("s1:e1:p1:0"));
    }

    #[test]
    fn falls_back_to_single_match_and_rejects_ambiguous() {
        let single = json!({ "timeline": [ item("m1", 2, None, false, false) ] });
        assert_eq!(find_wonderflow_scope(&single, "m1", "next").as_deref(), Some("s1:e1::2"));
        let ambiguous = json!({ "timeline": [
            item("m1", 0, Some("p1"), false, false),
            item("m1", 1, Some("p1"), false, false),
        ]});
        assert_eq!(find_wonderflow_scope(&ambiguous, "m1", "next"), None);
        assert_eq!(find_wonderflow_scope(&single, "other", "next"), None);
    }
}
