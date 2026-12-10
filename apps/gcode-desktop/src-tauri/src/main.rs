#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::net::SocketAddr;
use std::path::PathBuf;

use tauri_plugin_dialog::DialogExt;

struct ServerUrlState(String);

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
        .invoke_handler(tauri::generate_handler![
            get_server_url,
            pick_workspace_folder
        ])
        .run(tauri::generate_context!())
        .expect("error while running gcode desktop application");
}
