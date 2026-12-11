#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Mutex;

use tauri::{LogicalPosition, LogicalSize, Manager, Rect, Url, WebviewUrl, webview::WebviewBuilder};
use tauri_plugin_dialog::DialogExt;

const EMBEDDED_WEB_LABEL: &str = "embedded_web_preview";

struct ServerUrlState(String);
struct EmbeddedWebState(Mutex<String>);

#[tauri::command]
fn get_server_url(state: tauri::State<'_, ServerUrlState>) -> String {
    state.0.clone()
}

/// 弹出系统原生文件夹选择对话框，返回所选工作区路径。
#[tauri::command]
async fn pick_workspace_folder(app: tauri::AppHandle) -> Option<String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog().file().pick_folder(move |folder| {
        let path = folder.and_then(|f| f.into_path().ok()).map(|p| p.display().to_string());
        let _ = tx.send(path);
    });
    rx.await.ok().flatten()
}

/// 在主窗口右侧预览区嵌入/导航原生 Edge WebView2 子视图（复用系统内核，无 403 / X-Frame-Options 限制）。
/// 注意：Windows 上创建 WebView2 子视图必须在 `async fn` 中执行，否则会阻塞主 UI 线程消息循环导致死锁。
#[tauri::command]
async fn show_embedded_web(
    app: tauri::AppHandle,
    state: tauri::State<'_, EmbeddedWebState>,
    url: String,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
) -> Result<(), String> {
    let trimmed = url.trim();
    if !(trimmed.starts_with("http://") || trimmed.starts_with("https://")) {
        return Err("仅支持 http/https 链接".to_string());
    }
    let parsed = Url::parse(trimmed).map_err(|e| format!("无效 URL: {e}"))?;
    let w = width.max(100.0);
    let h = height.max(100.0);
    let bounds = Rect {
        position: LogicalPosition::new(x.max(0.0), y.max(0.0)).into(),
        size: LogicalSize::new(w, h).into(),
    };

    if let Some(wv) = app.get_webview(EMBEDDED_WEB_LABEL) {
        let _ = wv.set_bounds(bounds);
        let need_nav = {
            let mut last = state.0.lock().unwrap();
            if *last != trimmed {
                *last = trimmed.to_string();
                true
            } else {
                false
            }
        };
        if need_nav {
            wv.navigate(parsed).map_err(|e| format!("导航失败: {e}"))?;
        }
        wv.show().map_err(|e| format!("显示 WebView 失败: {e}"))?;
        return Ok(());
    }

    let window = app
        .get_window("main")
        .or_else(|| app.windows().into_values().next())
        .ok_or_else(|| "未找到主窗口".to_string())?;
    let builder = WebviewBuilder::new(EMBEDDED_WEB_LABEL, WebviewUrl::External(parsed));
    window
        .add_child(
            builder,
            LogicalPosition::new(x.max(0.0), y.max(0.0)),
            LogicalSize::new(w, h),
        )
        .map_err(|e| format!("创建内嵌浏览器视图失败: {e}"))?;
    *state.0.lock().unwrap() = trimmed.to_string();
    Ok(())
}

#[tauri::command]
async fn resize_embedded_web(
    app: tauri::AppHandle,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
) -> Result<(), String> {
    if let Some(wv) = app.get_webview(EMBEDDED_WEB_LABEL) {
        let bounds = Rect {
            position: LogicalPosition::new(x.max(0.0), y.max(0.0)).into(),
            size: LogicalSize::new(width.max(100.0), height.max(100.0)).into(),
        };
        wv.set_bounds(bounds)
            .map_err(|e| format!("调整 WebView 尺寸失败: {e}"))?;
    }
    Ok(())
}

#[tauri::command]
async fn reload_embedded_web(
    app: tauri::AppHandle,
    state: tauri::State<'_, EmbeddedWebState>,
    url: String,
) -> Result<(), String> {
    let trimmed = url.trim();
    let parsed = Url::parse(trimmed).map_err(|e| format!("无效 URL: {e}"))?;
    if let Some(wv) = app.get_webview(EMBEDDED_WEB_LABEL) {
        wv.navigate(parsed).map_err(|e| format!("刷新失败: {e}"))?;
        *state.0.lock().unwrap() = trimmed.to_string();
    }
    Ok(())
}

#[tauri::command]
async fn hide_embedded_web(app: tauri::AppHandle) -> Result<(), String> {
    if let Some(wv) = app.get_webview(EMBEDDED_WEB_LABEL) {
        let _ = wv.hide();
    }
    Ok(())
}

fn resolve_startup_workspace() -> PathBuf {
    if let Some(arg) = std::env::args().nth(1) {
        let p = PathBuf::from(arg);
        if p.is_dir() {
            return p;
        }
    }

    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(PathBuf::from));
    let is_exe_build_dir = |p: &PathBuf| -> bool {
        if let Some(ed) = &exe_dir
            && p == ed
        {
            return true;
        }
        let s = p.to_string_lossy().to_lowercase();
        s.ends_with("\\target\\release")
            || s.ends_with("/target/release")
            || s.ends_with("\\target\\debug")
            || s.ends_with("/target/debug")
    };

    // 优先恢复上次使用的真实项目（过滤掉 exe 所在的 target/release 目录）
    if let Some(home) = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
    {
        let last_ws = home.join(".gcode").join("last_workspace.txt");
        if let Ok(raw) = std::fs::read_to_string(&last_ws) {
            let p = PathBuf::from(raw.trim());
            if p.is_dir() && !is_exe_build_dir(&p) {
                return p;
            }
        }
        let reg = home.join(".gcode").join("workspaces.json");
        if let Ok(raw) = std::fs::read_to_string(&reg)
            && let Ok(list) = serde_json::from_str::<Vec<String>>(&raw)
        {
            for item in list {
                let p = PathBuf::from(item);
                if p.is_dir() && !is_exe_build_dir(&p) {
                    return p;
                }
            }
        }
        let scratch = home.join(".gcode").join("scratch");
        let _ = std::fs::create_dir_all(&scratch);
        return scratch;
    }

    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

fn main() {
    let workspace = resolve_startup_workspace();

    let bind: SocketAddr = "127.0.0.1:0".parse().expect("valid loopback addr");

    // 在 Tauri 进程内直接启动 gcode-server（绑定本地空闲端口，关闭窗口自动退出）
    let server_url = tauri::async_runtime::block_on(async move {
        let (addr, _handle) = gcode_server::start_server(workspace, None, bind)
            .await
            .expect("failed to start embedded gcode-server");
        format!("http://{addr}")
    });

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(ServerUrlState(server_url))
        .manage(EmbeddedWebState(Mutex::new(String::new())))
        .invoke_handler(tauri::generate_handler![
            get_server_url,
            pick_workspace_folder,
            show_embedded_web,
            resize_embedded_web,
            reload_embedded_web,
            hide_embedded_web
        ])
        .run(tauri::generate_context!())
        .expect("error while running gcode desktop application");
}
