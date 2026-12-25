#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::collections::HashSet;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

mod browser_driver;

use tauri::{
    LogicalPosition, LogicalSize, Manager, Rect, Url, WebviewUrl, webview::WebviewBuilder,
};
use tauri_plugin_dialog::DialogExt;

#[derive(serde::Serialize)]
struct ServerConnection {
    url: String,
    token: String,
}
struct EmbeddedWebState(Mutex<HashSet<String>>);

fn web_label(tab_id: &str) -> String {
    let clean: String = tab_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!("web_{clean}")
}

#[tauri::command]
fn get_server_connection(
    webview: tauri::Webview,
    state: tauri::State<'_, ServerConnection>,
) -> Result<ServerConnection, String> {
    if webview.label() != "main" {
        return Err("仅主界面可访问本地服务".into());
    }
    Ok(ServerConnection {
        url: state.url.clone(),
        token: state.token.clone(),
    })
}

/// 弹出系统原生文件夹选择对话框，返回所选工作区路径。
#[tauri::command]
async fn pick_workspace_folder(app: tauri::AppHandle) -> Option<String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog().file().pick_folder(move |folder| {
        let path = folder
            .and_then(|f| f.into_path().ok())
            .map(|p| p.display().to_string());
        let _ = tx.send(path);
    });
    rx.await.ok().flatten()
}

/// 发送系统原生桌面通知（Windows 使用 WinRT ToastNotificationManager，零额外依赖且隐藏控制台窗口）。
#[tauri::command]
async fn send_desktop_notification(title: String, body: String) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = tokio::task::spawn_blocking(move || {
            let escape_xml = |s: &str| {
                s.chars()
                    .take(240)
                    .map(|c| match c {
                        '&' => "&amp;".to_string(),
                        '<' => "&lt;".to_string(),
                        '>' => "&gt;".to_string(),
                        '"' => "&quot;".to_string(),
                        '\'' => "&apos;".to_string(),
                        '\r' | '\n' => " ".to_string(),
                        _ => c.to_string(),
                    })
                    .collect::<String>()
            };
            let t = escape_xml(&title);
            let b = escape_xml(&body);
            let script = format!(
                r#"[Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime] | Out-Null; [Windows.Data.Xml.Dom.XmlDocument, Windows.Data.Xml.Dom.XmlDocument, ContentType = WindowsRuntime] | Out-Null; $xml = New-Object Windows.Data.Xml.Dom.XmlDocument; $xml.LoadXml('<toast><visual><binding template="ToastGeneric"><text>{t}</text><text>{b}</text></binding></visual></toast>'); $toast = [Windows.UI.Notifications.ToastNotification]::new($xml); [Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier('gcode').Show($toast)"#
            );
            let _ = std::process::Command::new("powershell")
                .args(["-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden", "-Command", &script])
                .creation_flags(0x0800_0000)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
        })
        .await;
    }
    #[cfg(not(windows))]
    {
        let _ = (title, body);
    }
}

/// 为每个网页标签页维护独立的 Edge WebView2 子视图：切换标签页零重载、零闪烁、保留滚动与状态。
/// 注意：Windows 上创建 WebView2 子视图必须在 `async fn` 中执行，否则会阻塞主 UI 线程消息循环导致死锁。
#[tauri::command]
async fn show_embedded_web(
    app: tauri::AppHandle,
    state: tauri::State<'_, EmbeddedWebState>,
    driver: tauri::State<'_, Arc<browser_driver::WebView2BrowserDriver>>,
    tab_id: String,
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
    let label = web_label(&tab_id);
    let w = width.max(100.0);
    let h = height.max(100.0);
    let bounds = Rect {
        position: LogicalPosition::new(x.max(0.0), y.max(0.0)).into(),
        size: LogicalSize::new(w, h).into(),
    };

    // 先显示/创建目标标签页的 WebView，再隐藏其他标签页，避免切页时露出底色闪烁
    if let Some(wv) = app.get_webview(&label) {
        let _ = wv.set_bounds(bounds);
        wv.show().map_err(|e| format!("显示 WebView 失败: {e}"))?;
    } else {
        let window = app
            .get_window("main")
            .or_else(|| app.windows().into_values().next())
            .ok_or_else(|| "未找到主窗口".to_string())?;
        let builder = WebviewBuilder::new(&label, WebviewUrl::External(parsed));
        window
            .add_child(
                builder,
                LogicalPosition::new(x.max(0.0), y.max(0.0)),
                LogicalSize::new(w, h),
            )
            .map_err(|e| format!("创建内嵌浏览器视图失败: {e}"))?;
        state.0.lock().unwrap().insert(label.clone());
    }

    let others: Vec<String> = state
        .0
        .lock()
        .unwrap()
        .iter()
        .filter(|l| *l != &label)
        .cloned()
        .collect();
    for other in others {
        if let Some(wv) = app.get_webview(&other) {
            let _ = wv.hide();
        }
    }
    driver.notify_pane_bounds(&tab_id, x.max(0.0), y.max(0.0), w, h);
    Ok(())
}

#[tauri::command]
async fn resize_embedded_web(
    app: tauri::AppHandle,
    driver: tauri::State<'_, Arc<browser_driver::WebView2BrowserDriver>>,
    tab_id: String,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
) -> Result<(), String> {
    let label = web_label(&tab_id);
    let w = width.max(100.0);
    let h = height.max(100.0);
    if let Some(wv) = app.get_webview(&label) {
        let bounds = Rect {
            position: LogicalPosition::new(x.max(0.0), y.max(0.0)).into(),
            size: LogicalSize::new(w, h).into(),
        };
        wv.set_bounds(bounds)
            .map_err(|e| format!("调整 WebView 尺寸失败: {e}"))?;
    }
    driver.notify_pane_bounds(&tab_id, x.max(0.0), y.max(0.0), w, h);
    Ok(())
}

#[tauri::command]
async fn reload_embedded_web(
    app: tauri::AppHandle,
    tab_id: String,
    url: String,
) -> Result<(), String> {
    let trimmed = url.trim();
    let parsed = Url::parse(trimmed).map_err(|e| format!("无效 URL: {e}"))?;
    let label = web_label(&tab_id);
    if let Some(wv) = app.get_webview(&label) {
        wv.navigate(parsed).map_err(|e| format!("刷新失败: {e}"))?;
    }
    Ok(())
}

#[tauri::command]
async fn hide_embedded_web(
    app: tauri::AppHandle,
    state: tauri::State<'_, EmbeddedWebState>,
) -> Result<(), String> {
    let labels: Vec<String> = state.0.lock().unwrap().iter().cloned().collect();
    for label in labels {
        if let Some(wv) = app.get_webview(&label) {
            let _ = wv.hide();
        }
    }
    Ok(())
}

#[tauri::command]
async fn close_embedded_web(
    app: tauri::AppHandle,
    state: tauri::State<'_, EmbeddedWebState>,
    tab_id: String,
) -> Result<(), String> {
    let label = web_label(&tab_id);
    state.0.lock().unwrap().remove(&label);
    if let Some(wv) = app.get_webview(&label) {
        let _ = wv.close();
    }
    Ok(())
}

#[tauri::command]
async fn close_all_embedded_web(
    app: tauri::AppHandle,
    state: tauri::State<'_, EmbeddedWebState>,
) -> Result<(), String> {
    let labels: Vec<String> = state.0.lock().unwrap().drain().collect();
    for label in labels {
        if let Some(wv) = app.get_webview(&label) {
            let _ = wv.close();
        }
    }
    Ok(())
}

#[cfg(windows)]
async fn execute_webview_script(
    app: &tauri::AppHandle,
    tab_id: &str,
    js: &'static str,
    timeout_secs: u64,
) -> Result<String, String> {
    use webview2_com::ExecuteScriptCompletedHandler;
    use windows::core::HSTRING;

    let label = web_label(tab_id);
    let wv = app
        .get_webview(&label)
        .ok_or_else(|| "内嵌网页尚未加载".to_string())?;

    let (tx, rx) = tokio::sync::oneshot::channel::<Result<String, String>>();
    let tx = std::sync::Arc::new(Mutex::new(Some(tx)));
    let tx_clone = tx.clone();

    wv.with_webview(move |platform_wv| {
        let send_err = |msg: String| {
            if let Some(sender) = tx_clone.lock().unwrap().take() {
                let _ = sender.send(Err(msg));
            }
        };
        unsafe {
            let core = match platform_wv.controller().CoreWebView2() {
                Ok(c) => c,
                Err(e) => {
                    send_err(format!("获取 CoreWebView2 失败: {e}"));
                    return;
                }
            };
            let tx_cb = tx_clone.clone();
            let handler = ExecuteScriptCompletedHandler::create(Box::new(move |hr, result| {
                if let Some(sender) = tx_cb.lock().unwrap().take() {
                    match hr {
                        Ok(()) => {
                            let _ = sender.send(Ok(result));
                        }
                        Err(e) => {
                            let _ = sender.send(Err(format!("ExecuteScript 失败: {e}")));
                        }
                    }
                }
                Ok(())
            }));
            let script = HSTRING::from(js);
            if let Err(e) = core.ExecuteScript(&script, &handler) {
                send_err(format!("调用 ExecuteScript 失败: {e}"));
            }
        }
    })
    .map_err(|e| format!("访问 WebView2 失败: {e}"))?;

    tokio::time::timeout(std::time::Duration::from_secs(timeout_secs), rx)
        .await
        .map_err(|_| "执行网页脚本超时".to_string())?
        .map_err(|_| "脚本通道异常关闭".to_string())?
}

/// 直接从已打开的 WebView2 页面 DOM 提取标题与正文并转为阅读版 Markdown（无视 403 / 反爬 / CSP）。
#[tauri::command]
async fn extract_embedded_web_reader(
    app: tauri::AppHandle,
    tab_id: String,
) -> Result<gcode_server::web_preview::WebPreviewDto, String> {
    #[cfg(windows)]
    {
        let js = r#"(() => {
            const root = document.querySelector('article') || document.querySelector('main') || document.body;
            return {
                url: location.href,
                title: document.title || '',
                html: root ? root.innerHTML : ''
            };
        })()"#;

        let raw_json = execute_webview_script(&app, &tab_id, js, 6).await?;

        #[derive(serde::Deserialize)]
        struct DomExtract {
            url: String,
            title: String,
            html: String,
        }
        let extracted: DomExtract =
            serde_json::from_str(&raw_json).map_err(|e| format!("解析 DOM 提取结果失败: {e}"))?;
        gcode_server::web_preview::build_web_preview_from_html(
            &extracted.url,
            Some(&extracted.title),
            &extracted.html,
        )
    }
    #[cfg(not(windows))]
    {
        let _ = (app, tab_id);
        Err("当前平台暂不支持从内嵌 WebView 提取 DOM".to_string())
    }
}

/// 开启或关闭 WebView2 页面内的 Design Mode 元素拾取高亮层。
#[tauri::command]
async fn set_embedded_web_picker(
    app: tauri::AppHandle,
    tab_id: String,
    enabled: bool,
) -> Result<(), String> {
    #[cfg(windows)]
    {
        const ENABLE_JS: &str = r#"(() => {
            if (window.__gcodePickerCleanup) { window.__gcodePickerCleanup(); }
            window.__gcodePickedElement = null;
            window.__gcodePickerCancelled = false;

            const box = document.createElement('div');
            box.id = '__gcode_picker_box';
            Object.assign(box.style, {
                position: 'fixed',
                pointerEvents: 'none',
                zIndex: '2147483647',
                border: '2px solid #38bdf8',
                background: 'rgba(56, 189, 248, 0.14)',
                borderRadius: '3px',
                display: 'none',
                boxSizing: 'border-box',
            });
            const badge = document.createElement('div');
            Object.assign(badge.style, {
                position: 'fixed',
                pointerEvents: 'none',
                zIndex: '2147483647',
                background: '#0f172a',
                color: '#38bdf8',
                border: '1px solid rgba(56,189,248,0.55)',
                fontFamily: 'ui-monospace, Consolas, monospace',
                fontSize: '11px',
                padding: '2px 6px',
                borderRadius: '4px',
                whiteSpace: 'nowrap',
                display: 'none',
            });
            document.documentElement.appendChild(box);
            document.documentElement.appendChild(badge);

            const buildSelector = (el) => {
                if (!el || el.nodeType !== 1) return '';
                if (el.id) return '#' + CSS.escape(el.id);
                const parts = [];
                let cur = el;
                while (cur && cur.nodeType === 1 && parts.length < 4) {
                    let seg = cur.tagName.toLowerCase();
                    if (cur.id) {
                        parts.unshift('#' + CSS.escape(cur.id));
                        break;
                    }
                    const cls = Array.from(cur.classList || []).filter(c => c && !c.startsWith('__gcode')).slice(0, 2);
                    if (cls.length) seg += '.' + cls.map(c => CSS.escape(c)).join('.');
                    parts.unshift(seg);
                    cur = cur.parentElement;
                }
                return parts.join(' > ');
            };

            const cleanup = () => {
                document.removeEventListener('mousemove', onMove, true);
                document.removeEventListener('click', onClick, true);
                document.removeEventListener('keydown', onKey, true);
                box.remove();
                badge.remove();
                window.__gcodePickerCleanup = null;
            };

            const onMove = (e) => {
                const el = document.elementFromPoint(e.clientX, e.clientY);
                if (!el || el === box || el === badge) return;
                const r = el.getBoundingClientRect();
                box.style.display = 'block';
                box.style.left = r.left + 'px';
                box.style.top = r.top + 'px';
                box.style.width = r.width + 'px';
                box.style.height = r.height + 'px';
                const tag = el.tagName.toLowerCase();
                const cls = Array.from(el.classList || []).slice(0, 2).join('.');
                badge.textContent = (cls ? tag + '.' + cls : tag) + ' (' + Math.round(r.width) + 'x' + Math.round(r.height) + ')';
                badge.style.display = 'block';
                badge.style.left = Math.max(4, Math.min(window.innerWidth - 220, r.left)) + 'px';
                badge.style.top = Math.max(4, r.top - 24) + 'px';
            };

            const onClick = (e) => {
                e.preventDefault();
                e.stopPropagation();
                e.stopImmediatePropagation();
                const el = document.elementFromPoint(e.clientX, e.clientY) || e.target;
                const r = el.getBoundingClientRect();
                const cs = window.getComputedStyle(el);
                window.__gcodePickedElement = {
                    url: location.href,
                    tag: el.tagName.toLowerCase(),
                    selector: buildSelector(el),
                    text: (el.innerText || el.textContent || '').trim().slice(0, 300),
                    html: (el.outerHTML || '').slice(0, 1200),
                    width: Math.round(r.width),
                    height: Math.round(r.height),
                    styles: {
                        display: cs.display,
                        position: cs.position,
                        color: cs.color,
                        backgroundColor: cs.backgroundColor,
                        fontSize: cs.fontSize,
                        fontWeight: cs.fontWeight,
                        padding: cs.padding,
                        borderRadius: cs.borderRadius,
                    }
                };
                cleanup();
            };

            const onKey = (e) => {
                if (e.key === 'Escape') {
                    e.preventDefault();
                    window.__gcodePickerCancelled = true;
                    cleanup();
                }
            };

            window.__gcodePickerCleanup = cleanup;
            document.addEventListener('mousemove', onMove, true);
            document.addEventListener('click', onClick, true);
            document.addEventListener('keydown', onKey, true);
            return true;
        })()"#;

        const DISABLE_JS: &str = r#"(() => {
            if (window.__gcodePickerCleanup) { window.__gcodePickerCleanup(); }
            window.__gcodePickedElement = null;
            window.__gcodePickerCancelled = false;
            return true;
        })()"#;

        let _ = execute_webview_script(
            &app,
            &tab_id,
            if enabled { ENABLE_JS } else { DISABLE_JS },
            3,
        )
        .await?;
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = (app, tab_id, enabled);
        Err("当前平台暂不支持 WebView 元素拾取".to_string())
    }
}

/// 轮询 WebView2 中用户通过 Design Mode 拾取的元素结果。
#[tauri::command]
async fn poll_embedded_web_pick(
    app: tauri::AppHandle,
    tab_id: String,
) -> Result<serde_json::Value, String> {
    #[cfg(windows)]
    {
        const POLL_JS: &str = r#"(() => {
            if (window.__gcodePickedElement) {
                const picked = window.__gcodePickedElement;
                window.__gcodePickedElement = null;
                return { status: 'picked', element: picked };
            }
            if (window.__gcodePickerCancelled) {
                window.__gcodePickerCancelled = false;
                return { status: 'cancelled' };
            }
            return { status: 'waiting' };
        })()"#;

        let raw = execute_webview_script(&app, &tab_id, POLL_JS, 2).await?;
        serde_json::from_str(&raw).map_err(|e| format!("解析拾取结果失败: {e}"))
    }
    #[cfg(not(windows))]
    {
        let _ = (app, tab_id);
        Ok(serde_json::json!({ "status": "waiting" }))
    }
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
    let _diagnostics = gcode_server::init_diagnostics();
    let workspace = resolve_startup_workspace();

    let bind: SocketAddr = "127.0.0.1:0".parse().expect("valid loopback addr");

    // 在 Tauri 进程内直接启动 gcode-server（绑定本地空闲端口，关闭窗口自动退出）
    let connection = tauri::async_runtime::block_on(async move {
        let token = gcode_server::new_token();
        let (addr, _handle) = gcode_server::start_server(workspace, None, bind, token.clone())
            .await
            .expect("failed to start embedded gcode-server");
        ServerConnection {
            url: format!("http://{addr}"),
            token,
        }
    });

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            let drv = Arc::new(browser_driver::WebView2BrowserDriver::new(
                app.handle().clone(),
            ));
            app.manage(drv.clone());
            gcode_server::browser::register_browser_driver(drv);
            Ok(())
        })
        .manage(connection)
        .manage(EmbeddedWebState(Mutex::new(HashSet::new())))
        .invoke_handler(tauri::generate_handler![
            get_server_connection,
            pick_workspace_folder,
            send_desktop_notification,
            show_embedded_web,
            resize_embedded_web,
            reload_embedded_web,
            hide_embedded_web,
            close_embedded_web,
            close_all_embedded_web,
            extract_embedded_web_reader,
            set_embedded_web_picker,
            poll_embedded_web_pick
        ])
        .run(tauri::generate_context!())
        .expect("error while running gcode desktop application");
}
