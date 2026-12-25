use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use gcode_server::browser::{
    AGENT_BROWSER_TAB_ID, BrowserDriver, BrowserLogsDto, ConsoleEntry, NetworkIssue, Result,
    anyhow, async_trait, decode_base64, publish_browser_frame,
};
use serde_json::{Value, json};
use tauri::{
    AppHandle, LogicalPosition, LogicalSize, Manager, Rect, Url, WebviewUrl,
    webview::WebviewBuilder,
};

use crate::web_label;

const MAX_LOG_ENTRIES: usize = 200;

#[derive(Default)]
struct LogStore {
    console: VecDeque<ConsoleEntry>,
    exceptions: VecDeque<String>,
    network_issues: VecDeque<NetworkIssue>,
    request_urls: HashMap<String, String>,
    listeners_attached_for_label: Option<String>,
}

impl LogStore {
    fn clear(&mut self) {
        self.console.clear();
        self.exceptions.clear();
        self.network_issues.clear();
    }

    fn push_console(&mut self, level: String, text: String) {
        if self.console.len() >= MAX_LOG_ENTRIES {
            self.console.pop_front();
        }
        self.console.push_back(ConsoleEntry {
            level,
            text,
            ts_ms: gcode_server::automations::now_ms(),
        });
    }

    fn push_exception(&mut self, text: String) {
        if self.exceptions.len() >= MAX_LOG_ENTRIES {
            self.exceptions.pop_front();
        }
        self.exceptions.push_back(text);
    }

    fn push_network_issue(&mut self, url: String, status: Option<i64>, error: String) {
        if self.network_issues.len() >= MAX_LOG_ENTRIES {
            self.network_issues.pop_front();
        }
        self.network_issues.push_back(NetworkIssue {
            url,
            status,
            error,
            ts_ms: gcode_server::automations::now_ms(),
        });
    }

    fn snapshot(&mut self, clear: bool) -> BrowserLogsDto {
        let dto = BrowserLogsDto {
            console: self.console.iter().cloned().collect(),
            exceptions: self.exceptions.iter().cloned().collect(),
            network_issues: self.network_issues.iter().cloned().collect(),
        };
        if clear {
            self.clear();
        }
        dto
    }
}

pub struct WebView2BrowserDriver {
    app: AppHandle,
    logs: Arc<Mutex<LogStore>>,
    viewport: Arc<Mutex<(u32, u32, f64)>>,
    last_frame_ms: Arc<Mutex<u64>>,
}

impl WebView2BrowserDriver {
    pub fn new(app: AppHandle) -> Self {
        Self {
            app,
            logs: Arc::new(Mutex::new(LogStore::default())),
            viewport: Arc::new(Mutex::new((1334, 750, 1.0))),
            last_frame_ms: Arc::new(Mutex::new(0)),
        }
    }

    /// 兼容调用占位：agent_browser 现在以离屏 1:1 + Screencast 推流运行，不再随右侧面板缩放。
    pub fn notify_pane_bounds(&self, _tab_id: &str, _x: f64, _y: f64, _w: f64, _h: f64) {}

    async fn ensure_offscreen_webview(&self, url: &str, width: u32, height: u32) -> Result<bool> {
        let label = self.target_label();
        if let Some(wv) = self.app.get_webview(&label) {
            let _ = wv.set_bounds(Rect {
                position: LogicalPosition::new(-20000.0, -20000.0).into(),
                size: LogicalSize::new(f64::from(width), f64::from(height)).into(),
            });
            return Ok(true);
        }

        let parsed = Url::parse(url).map_err(|e| anyhow!("无效 URL: {e}"))?;
        let window = self
            .app
            .get_window("main")
            .or_else(|| self.app.windows().into_values().next())
            .ok_or_else(|| anyhow!("未找到主窗口"))?;
        let builder = WebviewBuilder::new(&label, WebviewUrl::External(parsed));
        window
            .add_child(
                builder,
                LogicalPosition::new(-20000.0, -20000.0),
                LogicalSize::new(f64::from(width), f64::from(height)),
            )
            .map_err(|e| anyhow!("创建离屏调试 WebView2 失败: {e}"))?;

        // 等待 WebView2 初始化就绪
        for _ in 0..30 {
            if self.app.get_webview(&label).is_some() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        Ok(false)
    }

    async fn apply_device_metrics(&self, width: u32, height: u32, dpr: f64) -> Result<()> {
        *self.viewport.lock().unwrap() = (width, height, dpr);
        if let Some(wv) = self.app.get_webview(&self.target_label()) {
            let _ = wv.set_bounds(Rect {
                position: LogicalPosition::new(-20000.0, -20000.0).into(),
                size: LogicalSize::new(f64::from(width), f64::from(height)).into(),
            });
        }

        let _ = self
            .call_cdp(
                "Emulation.setDefaultBackgroundColorOverride",
                json!({ "color": { "r": 15, "g": 17, "b": 22, "a": 1 } }),
                5,
            )
            .await;

        self.call_cdp(
            "Emulation.setDeviceMetricsOverride",
            json!({
                "width": width,
                "height": height,
                "deviceScaleFactor": dpr,
                "mobile": false
            }),
            5,
        )
        .await?;

        let _ = self.call_cdp("Page.stopScreencast", json!({}), 3).await;
        let _ = self
            .call_cdp(
                "Page.startScreencast",
                json!({
                    "format": "jpeg",
                    "quality": 82,
                    "maxWidth": width,
                    "maxHeight": height,
                    "everyNthFrame": 1
                }),
                5,
            )
            .await;
        Ok(())
    }

    fn target_label(&self) -> String {
        web_label(AGENT_BROWSER_TAB_ID)
    }

    #[cfg(windows)]
    async fn call_cdp(&self, method: &str, params: Value, timeout_secs: u64) -> Result<Value> {
        use webview2_com::CallDevToolsProtocolMethodCompletedHandler;
        use windows::core::HSTRING;

        let label = self.target_label();
        let wv = self.app.get_webview(&label).ok_or_else(|| {
            anyhow!("内嵌浏览器尚未打开，请先调用 browser(action=\"open\", url=...)")
        })?;

        let method_owned = method.to_string();
        let params_json = params.to_string();
        let (tx, rx) = tokio::sync::oneshot::channel::<std::result::Result<String, String>>();
        let tx = Arc::new(Mutex::new(Some(tx)));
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
                let handler = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(
                    move |hr, result| {
                        if let Some(sender) = tx_cb.lock().unwrap().take() {
                            match hr {
                                Ok(()) => {
                                    let _ = sender.send(Ok(result));
                                }
                                Err(e) => {
                                    let _ = sender.send(Err(format!("CDP 调用失败: {e}")));
                                }
                            }
                        }
                        Ok(())
                    },
                ));
                let m = HSTRING::from(method_owned.as_str());
                let p = HSTRING::from(params_json.as_str());
                if let Err(e) = core.CallDevToolsProtocolMethod(&m, &p, &handler) {
                    send_err(format!(
                        "CallDevToolsProtocolMethod({method_owned}) 失败: {e}"
                    ));
                }
            }
        })
        .map_err(|e| anyhow!("访问 WebView2 失败: {e}"))?;

        let raw = tokio::time::timeout(std::time::Duration::from_secs(timeout_secs), rx)
            .await
            .map_err(|_| anyhow!("CDP `{method}` 执行超时"))?
            .map_err(|_| anyhow!("CDP `{method}` 通道关闭"))?
            .map_err(|e| anyhow!(e))?;

        if raw.trim().is_empty() {
            return Ok(json!({}));
        }
        Ok(serde_json::from_str(&raw).unwrap_or_else(|_| json!({ "raw": raw })))
    }

    #[cfg(not(windows))]
    async fn call_cdp(&self, _method: &str, _params: Value, _timeout_secs: u64) -> Result<Value> {
        Err(anyhow!("当前平台暂不支持 WebView2 CDP 驱动"))
    }

    #[cfg(windows)]
    fn attach_event_listeners(&self) -> Result<()> {
        use webview2_com::DevToolsProtocolEventReceivedEventHandler;
        use windows::core::{HSTRING, PWSTR};

        let label = self.target_label();
        {
            let store = self.logs.lock().unwrap();
            if store.listeners_attached_for_label.as_deref() == Some(label.as_str()) {
                return Ok(());
            }
        }

        let wv = self
            .app
            .get_webview(&label)
            .ok_or_else(|| anyhow!("内嵌浏览器尚未就绪"))?;

        let logs_arc = self.logs.clone();
        let vp_arc = self.viewport.clone();
        let last_frame_arc = self.last_frame_ms.clone();
        let label_for_mark = label.clone();

        wv.with_webview(move |platform_wv| unsafe {
            let Ok(core) = platform_wv.controller().CoreWebView2() else {
                return;
            };

            // 0. Page.screencastFrame（将 1:1 离屏画面实时推送到前端预览框，同时 ACK 保持推流）
            if let Ok(recv) =
                core.GetDevToolsProtocolEventReceiver(&HSTRING::from("Page.screencastFrame"))
            {
                use webview2_com::CallDevToolsProtocolMethodCompletedHandler;
                let core_for_ack = core.clone();
                let vp_for_cb = vp_arc.clone();
                let last_ms = last_frame_arc.clone();
                let handler =
                    DevToolsProtocolEventReceivedEventHandler::create(Box::new(move |_, args| {
                        if let Some(args) = args {
                            let mut ptr = PWSTR::null();
                            if args.ParameterObjectAsJson(&mut ptr).is_ok() && !ptr.is_null() {
                                if let Ok(raw) = ptr.to_string()
                                    && let Ok(v) = serde_json::from_str::<Value>(&raw)
                                {
                                    if let Some(sid) = v.get("sessionId").and_then(|x| x.as_i64()) {
                                        let ack_params = json!({ "sessionId": sid }).to_string();
                                        let noop =
                                            CallDevToolsProtocolMethodCompletedHandler::create(
                                                Box::new(|_, _| Ok(())),
                                            );
                                        let _ = core_for_ack.CallDevToolsProtocolMethod(
                                            &HSTRING::from("Page.screencastFrameAck"),
                                            &HSTRING::from(ack_params.as_str()),
                                            &noop,
                                        );
                                    }
                                    let now = gcode_server::automations::now_ms();
                                    let should_emit = {
                                        let mut guard = last_ms.lock().unwrap();
                                        if now.saturating_sub(*guard) >= 50 {
                                            *guard = now;
                                            true
                                        } else {
                                            false
                                        }
                                    };
                                    if should_emit
                                        && let Some(data) = v.get("data").and_then(|x| x.as_str())
                                        && !data.is_empty()
                                    {
                                        let (w, h, _) = *vp_for_cb.lock().unwrap();
                                        publish_browser_frame(data.to_string(), w, h);
                                    }
                                }
                            }
                        }
                        Ok(())
                    }));
                let mut token = 0i64;
                let _ = recv.add_DevToolsProtocolEventReceived(&handler, &mut token);
            }

            // 1. Runtime.consoleAPICalled
            if let Ok(recv) =
                core.GetDevToolsProtocolEventReceiver(&HSTRING::from("Runtime.consoleAPICalled"))
            {
                let store = logs_arc.clone();
                let handler =
                    DevToolsProtocolEventReceivedEventHandler::create(Box::new(move |_, args| {
                        if let Some(args) = args {
                            let mut ptr = PWSTR::null();
                            if args.ParameterObjectAsJson(&mut ptr).is_ok() && !ptr.is_null() {
                                if let Ok(raw) = ptr.to_string()
                                    && let Ok(v) = serde_json::from_str::<Value>(&raw)
                                {
                                    let level = v
                                        .get("type")
                                        .and_then(|x| x.as_str())
                                        .unwrap_or("log")
                                        .to_string();
                                    let text = v
                                        .get("args")
                                        .and_then(|x| x.as_array())
                                        .map(|arr| {
                                            arr.iter()
                                                .map(|item| {
                                                    item.get("value")
                                                        .map(|val| match val {
                                                            Value::String(s) => s.clone(),
                                                            other => other.to_string(),
                                                        })
                                                        .or_else(|| {
                                                            item.get("description")
                                                                .and_then(|d| d.as_str())
                                                                .map(str::to_string)
                                                        })
                                                        .unwrap_or_default()
                                                })
                                                .collect::<Vec<_>>()
                                                .join(" ")
                                        })
                                        .unwrap_or_default();
                                    if !text.trim().is_empty() {
                                        store.lock().unwrap().push_console(level, text);
                                    }
                                }
                            }
                        }
                        Ok(())
                    }));
                let mut token = 0i64;
                let _ = recv.add_DevToolsProtocolEventReceived(&handler, &mut token);
            }

            // 2. Runtime.exceptionThrown
            if let Ok(recv) =
                core.GetDevToolsProtocolEventReceiver(&HSTRING::from("Runtime.exceptionThrown"))
            {
                let store = logs_arc.clone();
                let handler =
                    DevToolsProtocolEventReceivedEventHandler::create(Box::new(move |_, args| {
                        if let Some(args) = args {
                            let mut ptr = PWSTR::null();
                            if args.ParameterObjectAsJson(&mut ptr).is_ok() && !ptr.is_null() {
                                if let Ok(raw) = ptr.to_string()
                                    && let Ok(v) = serde_json::from_str::<Value>(&raw)
                                {
                                    let detail = v
                                        .pointer("/exceptionDetails/exception/description")
                                        .and_then(|x| x.as_str())
                                        .or_else(|| {
                                            v.pointer("/exceptionDetails/text")
                                                .and_then(|x| x.as_str())
                                        })
                                        .unwrap_or("Uncaught JS exception");
                                    store.lock().unwrap().push_exception(detail.to_string());
                                }
                            }
                        }
                        Ok(())
                    }));
                let mut token = 0i64;
                let _ = recv.add_DevToolsProtocolEventReceived(&handler, &mut token);
            }

            // 3. Network.requestWillBeSent (记录 requestId -> url 供 loadingFailed 查询)
            if let Ok(recv) =
                core.GetDevToolsProtocolEventReceiver(&HSTRING::from("Network.requestWillBeSent"))
            {
                let store = logs_arc.clone();
                let handler =
                    DevToolsProtocolEventReceivedEventHandler::create(Box::new(move |_, args| {
                        if let Some(args) = args {
                            let mut ptr = PWSTR::null();
                            if args.ParameterObjectAsJson(&mut ptr).is_ok() && !ptr.is_null() {
                                if let Ok(raw) = ptr.to_string()
                                    && let Ok(v) = serde_json::from_str::<Value>(&raw)
                                    && let (Some(rid), Some(url)) = (
                                        v.get("requestId").and_then(|x| x.as_str()),
                                        v.pointer("/request/url").and_then(|x| x.as_str()),
                                    )
                                {
                                    let mut s = store.lock().unwrap();
                                    if s.request_urls.len() > 500 {
                                        s.request_urls.clear();
                                    }
                                    s.request_urls.insert(rid.to_string(), url.to_string());
                                }
                            }
                        }
                        Ok(())
                    }));
                let mut token = 0i64;
                let _ = recv.add_DevToolsProtocolEventReceived(&handler, &mut token);
            }

            // 4. Network.responseReceived (记录 HTTP >= 400)
            if let Ok(recv) =
                core.GetDevToolsProtocolEventReceiver(&HSTRING::from("Network.responseReceived"))
            {
                let store = logs_arc.clone();
                let handler =
                    DevToolsProtocolEventReceivedEventHandler::create(Box::new(move |_, args| {
                        if let Some(args) = args {
                            let mut ptr = PWSTR::null();
                            if args.ParameterObjectAsJson(&mut ptr).is_ok() && !ptr.is_null() {
                                if let Ok(raw) = ptr.to_string()
                                    && let Ok(v) = serde_json::from_str::<Value>(&raw)
                                {
                                    let status = v
                                        .pointer("/response/status")
                                        .and_then(|x| x.as_i64())
                                        .unwrap_or(200);
                                    if status >= 400 {
                                        let url = v
                                            .pointer("/response/url")
                                            .and_then(|x| x.as_str())
                                            .unwrap_or("")
                                            .to_string();
                                        let st_text = v
                                            .pointer("/response/statusText")
                                            .and_then(|x| x.as_str())
                                            .unwrap_or("");
                                        store.lock().unwrap().push_network_issue(
                                            url,
                                            Some(status),
                                            format!("HTTP {status} {st_text}").trim().to_string(),
                                        );
                                    }
                                }
                            }
                        }
                        Ok(())
                    }));
                let mut token = 0i64;
                let _ = recv.add_DevToolsProtocolEventReceived(&handler, &mut token);
            }

            // 5. Network.loadingFailed
            if let Ok(recv) =
                core.GetDevToolsProtocolEventReceiver(&HSTRING::from("Network.loadingFailed"))
            {
                let store = logs_arc.clone();
                let handler =
                    DevToolsProtocolEventReceivedEventHandler::create(Box::new(move |_, args| {
                        if let Some(args) = args {
                            let mut ptr = PWSTR::null();
                            if args.ParameterObjectAsJson(&mut ptr).is_ok() && !ptr.is_null() {
                                if let Ok(raw) = ptr.to_string()
                                    && let Ok(v) = serde_json::from_str::<Value>(&raw)
                                {
                                    let rid =
                                        v.get("requestId").and_then(|x| x.as_str()).unwrap_or("");
                                    let err = v
                                        .get("errorText")
                                        .and_then(|x| x.as_str())
                                        .unwrap_or("loadingFailed")
                                        .to_string();
                                    let mut s = store.lock().unwrap();
                                    let url = s.request_urls.get(rid).cloned().unwrap_or_default();
                                    s.push_network_issue(url, None, err);
                                }
                            }
                        }
                        Ok(())
                    }));
                let mut token = 0i64;
                let _ = recv.add_DevToolsProtocolEventReceived(&handler, &mut token);
            }

            logs_arc.lock().unwrap().listeners_attached_for_label = Some(label_for_mark);
        })
        .map_err(|e| anyhow!("订阅 WebView2 CDP 事件失败: {e}"))?;

        Ok(())
    }

    #[cfg(not(windows))]
    fn attach_event_listeners(&self) -> Result<()> {
        Ok(())
    }
}

#[async_trait]
impl BrowserDriver for WebView2BrowserDriver {
    async fn open(&self, url: &str, width: u32, height: u32, dpr: f64) -> Result<Value> {
        let existed_before = self.ensure_offscreen_webview(url, width, height).await?;

        self.logs.lock().unwrap().clear();
        self.attach_event_listeners()?;

        let _ = self.call_cdp("Runtime.enable", json!({}), 5).await;
        let _ = self.call_cdp("Network.enable", json!({}), 5).await;
        let _ = self.call_cdp("Page.enable", json!({}), 5).await;

        self.apply_device_metrics(width, height, dpr).await?;

        if existed_before {
            let _ = self
                .call_cdp("Page.navigate", json!({ "url": url }), 10)
                .await?;
        }

        // 给页面首屏渲染留出短暂稳定时间
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;

        Ok(json!({
            "ok": true,
            "url": url,
            "viewport": { "width": width, "height": height, "dpr": dpr },
            "note": "页面已在离屏 1:1 WebView2 打开并通过 Screencast 实时推送到右侧预览栏，截图为原生满分辨率且零闪烁。"
        }))
    }

    async fn resize(&self, width: u32, height: u32, dpr: f64) -> Result<Value> {
        self.apply_device_metrics(width, height, dpr).await?;
        Ok(json!({
            "ok": true,
            "viewport": { "width": width, "height": height, "dpr": dpr }
        }))
    }

    async fn screenshot(&self) -> Result<Vec<u8>> {
        let res = self
            .call_cdp(
                "Page.captureScreenshot",
                json!({ "format": "png", "fromSurface": true }),
                10,
            )
            .await?;
        let b64 = res
            .get("data")
            .and_then(|x| x.as_str())
            .ok_or_else(|| anyhow!("Page.captureScreenshot 未返回图片数据"))?;
        decode_base64(b64).ok_or_else(|| anyhow!("PNG base64 解码失败"))
    }

    async fn click(&self, x: f64, y: f64, button: &str, click_count: u32) -> Result<Value> {
        self.call_cdp(
            "Input.dispatchMouseEvent",
            json!({ "type": "mouseMoved", "x": x, "y": y }),
            5,
        )
        .await?;
        self.call_cdp(
            "Input.dispatchMouseEvent",
            json!({
                "type": "mousePressed",
                "x": x,
                "y": y,
                "button": button,
                "clickCount": click_count
            }),
            5,
        )
        .await?;
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        self.call_cdp(
            "Input.dispatchMouseEvent",
            json!({
                "type": "mouseReleased",
                "x": x,
                "y": y,
                "button": button,
                "clickCount": click_count
            }),
            5,
        )
        .await?;
        Ok(json!({ "ok": true, "action": "click", "x": x, "y": y, "button": button }))
    }

    async fn drag(&self, x: f64, y: f64, to_x: f64, to_y: f64, steps: u32) -> Result<Value> {
        self.call_cdp(
            "Input.dispatchMouseEvent",
            json!({ "type": "mouseMoved", "x": x, "y": y }),
            5,
        )
        .await?;
        self.call_cdp(
            "Input.dispatchMouseEvent",
            json!({
                "type": "mousePressed",
                "x": x,
                "y": y,
                "button": "left",
                "clickCount": 1
            }),
            5,
        )
        .await?;
        for i in 1..=steps {
            let t = f64::from(i) / f64::from(steps);
            let cx = x + (to_x - x) * t;
            let cy = y + (to_y - y) * t;
            self.call_cdp(
                "Input.dispatchMouseEvent",
                json!({
                    "type": "mouseMoved",
                    "x": cx,
                    "y": cy,
                    "buttons": 1
                }),
                5,
            )
            .await?;
            tokio::time::sleep(std::time::Duration::from_millis(16)).await;
        }
        self.call_cdp(
            "Input.dispatchMouseEvent",
            json!({
                "type": "mouseReleased",
                "x": to_x,
                "y": to_y,
                "button": "left",
                "clickCount": 1
            }),
            5,
        )
        .await?;
        Ok(json!({
            "ok": true,
            "action": "drag",
            "from": [x, y],
            "to": [to_x, to_y],
            "steps": steps
        }))
    }

    async fn key(&self, key: &str, duration_ms: u64) -> Result<Value> {
        self.call_cdp(
            "Input.dispatchKeyEvent",
            json!({ "type": "keyDown", "key": key, "code": key }),
            5,
        )
        .await?;
        tokio::time::sleep(std::time::Duration::from_millis(duration_ms)).await;
        self.call_cdp(
            "Input.dispatchKeyEvent",
            json!({ "type": "keyUp", "key": key, "code": key }),
            5,
        )
        .await?;
        Ok(json!({ "ok": true, "action": "key", "key": key, "duration_ms": duration_ms }))
    }

    async fn eval(&self, expression: &str) -> Result<Value> {
        let res = self
            .call_cdp(
                "Runtime.evaluate",
                json!({
                    "expression": expression,
                    "awaitPromise": true,
                    "returnByValue": true
                }),
                10,
            )
            .await?;
        if let Some(ex) = res.get("exceptionDetails") {
            return Err(anyhow!(
                "JS 执行异常: {}",
                ex.pointer("/exception/description")
                    .and_then(|x| x.as_str())
                    .or_else(|| ex.get("text").and_then(|x| x.as_str()))
                    .unwrap_or("unknown exception")
            ));
        }
        Ok(res
            .pointer("/result/value")
            .cloned()
            .unwrap_or_else(|| res.get("result").cloned().unwrap_or(Value::Null)))
    }

    async fn logs(&self, clear: bool) -> Result<BrowserLogsDto> {
        Ok(self.logs.lock().unwrap().snapshot(clear))
    }

    async fn close(&self) -> Result<()> {
        let label = self.target_label();
        if let Some(wv) = self.app.get_webview(&label) {
            let _ = wv.close();
        }
        self.logs.lock().unwrap().listeners_attached_for_label = None;
        Ok(())
    }
}
