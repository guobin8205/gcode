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

fn main() {
    let workspace = std::env::args()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));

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
