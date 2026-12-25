use std::fs;
use std::sync::{Arc, RwLock};

pub use ::anyhow::{Result, anyhow};
pub use async_trait::async_trait;
pub use gcode_protocol::decode_base64;
use gcode_protocol::{ImageAttachment, ToolDefinition};
use gcode_tools::fs::build_object_schema;
use gcode_tools::{Tool, ToolContext, ToolOutput, ToolRegistry};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::broadcast;

use crate::media::attachment_dir;

pub const AGENT_BROWSER_TAB_ID: &str = "agent_browser";

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ConsoleEntry {
    pub level: String,
    pub text: String,
    pub ts_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct NetworkIssue {
    pub url: String,
    pub status: Option<i64>,
    pub error: String,
    pub ts_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct BrowserLogsDto {
    pub console: Vec<ConsoleEntry>,
    pub exceptions: Vec<String>,
    pub network_issues: Vec<NetworkIssue>,
}

/// 由桌面端（Tauri 内嵌 WebView2 CDP）实现的浏览器驱动接口。
#[async_trait]
pub trait BrowserDriver: Send + Sync {
    async fn open(&self, url: &str, width: u32, height: u32, dpr: f64) -> Result<Value>;
    async fn resize(&self, width: u32, height: u32, dpr: f64) -> Result<Value>;
    async fn screenshot(&self) -> Result<Vec<u8>>;
    async fn click(&self, x: f64, y: f64, button: &str, click_count: u32) -> Result<Value>;
    async fn drag(&self, x: f64, y: f64, to_x: f64, to_y: f64, steps: u32) -> Result<Value>;
    async fn key(&self, key: &str, duration_ms: u64) -> Result<Value>;
    async fn eval(&self, expression: &str) -> Result<Value>;
    async fn logs(&self, clear: bool) -> Result<BrowserLogsDto>;
    async fn close(&self) -> Result<()>;
}

static BROWSER_DRIVER: RwLock<Option<Arc<dyn BrowserDriver>>> = RwLock::new(None);
static BROWSER_BROADCAST: RwLock<Option<broadcast::Sender<String>>> = RwLock::new(None);
static LATEST_FRAME: RwLock<Option<BrowserFrameSnapshot>> = RwLock::new(None);

#[derive(Debug, Clone, Serialize)]
pub struct BrowserFrameSnapshot {
    pub data: String,
    pub width: u32,
    pub height: u32,
    pub ts_ms: u64,
}

/// 在 `gcode-desktop` 启动时注册内嵌 WebView2 CDP 驱动。
pub fn register_browser_driver(driver: Arc<dyn BrowserDriver>) {
    *BROWSER_DRIVER.write().unwrap() = Some(driver);
}

pub fn bind_browser_broadcast(tx: broadcast::Sender<String>) {
    *BROWSER_BROADCAST.write().unwrap() = Some(tx);
}

/// 由 `WebView2BrowserDriver` 收到 `Page.screencastFrame` 时调用，广播到前端实时渲染。
pub fn publish_browser_frame(data: String, width: u32, height: u32) {
    let ts_ms = crate::automations::now_ms();
    *LATEST_FRAME.write().unwrap() = Some(BrowserFrameSnapshot {
        data: data.clone(),
        width,
        height,
        ts_ms,
    });
    if let Some(tx) = BROWSER_BROADCAST.read().unwrap().as_ref() {
        let _ = tx.send(
            json!({
                "type": "browser_frame",
                "tab_id": AGENT_BROWSER_TAB_ID,
                "data": data,
                "width": width,
                "height": height,
            })
            .to_string(),
        );
    }
}

pub fn latest_browser_frame() -> Option<BrowserFrameSnapshot> {
    LATEST_FRAME.read().unwrap().clone()
}

pub fn current_driver() -> Option<Arc<dyn BrowserDriver>> {
    BROWSER_DRIVER.read().unwrap().clone()
}

pub fn register_browser_tool(registry: &mut ToolRegistry, broadcast_tx: broadcast::Sender<String>) {
    registry.register(Arc::new(BrowserTool { broadcast_tx }));
}

struct BrowserTool {
    broadcast_tx: broadcast::Sender<String>,
}

#[derive(Deserialize)]
struct BrowserArgs {
    action: String,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    width: Option<u32>,
    #[serde(default)]
    height: Option<u32>,
    #[serde(default)]
    dpr: Option<f64>,
    #[serde(default)]
    x: Option<f64>,
    #[serde(default)]
    y: Option<f64>,
    #[serde(default)]
    to_x: Option<f64>,
    #[serde(default)]
    to_y: Option<f64>,
    #[serde(default)]
    button: Option<String>,
    #[serde(default)]
    click_count: Option<u32>,
    #[serde(default)]
    steps: Option<u32>,
    #[serde(default)]
    key: Option<String>,
    #[serde(default)]
    duration_ms: Option<u64>,
    #[serde(default)]
    expression: Option<String>,
    #[serde(default)]
    clear: Option<bool>,
    #[serde(default)]
    ms: Option<u64>,
}

#[async_trait]
impl Tool for BrowserTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser".to_string(),
            description: "驱动 gcode 桌面端内嵌的 WebView2（原生 CDP）打开、交互、调试和截屏 H5 网页/小游戏：支持指定逻辑分辨率（如 1334x750）、模拟画布坐标点击/拖拽/按键、执行 JS 读取状态、抓取控制台报错与网络 4xx/5xx 失败请求，并将截图直接以多模态图片返回给你与用户核对。".to_string(),
            parameters: build_object_schema(
                vec![
                    (
                        "action",
                        json!({
                            "type": "string",
                            "enum": ["open", "resize", "screenshot", "click", "drag", "key", "eval", "logs", "wait", "close"],
                            "description": "操作类型：open(打开URL并设分辨率)、resize(调整分辨率)、screenshot(截屏并返回图片)、click(点击坐标)、drag(拖拽画布)、key(按键)、eval(执行JS)、logs(获取控制台与网络报错)、wait(等待毫秒)、close(关闭预览)"
                        }),
                    ),
                    ("url", json!({ "type": "string", "description": "action=open 时必填，例如 http://127.0.0.1:5173" })),
                    ("width", json!({ "type": "integer", "description": "逻辑视口宽度（open/resize 默认 1334）" })),
                    ("height", json!({ "type": "integer", "description": "逻辑视口高度（open/resize 默认 750）" })),
                    ("dpr", json!({ "type": "number", "description": "设备像素比（默认 1.0）" })),
                    ("x", json!({ "type": "number", "description": "click/drag 起点 X（视口逻辑像素）" })),
                    ("y", json!({ "type": "number", "description": "click/drag 起点 Y（视口逻辑像素）" })),
                    ("to_x", json!({ "type": "number", "description": "drag 终点 X" })),
                    ("to_y", json!({ "type": "number", "description": "drag 终点 Y" })),
                    ("button", json!({ "type": "string", "enum": ["left", "right", "middle"], "description": "click 鼠标键（默认 left）" })),
                    ("click_count", json!({ "type": "integer", "description": "click 点击次数（1=单击，2=双击，默认 1）" })),
                    ("steps", json!({ "type": "integer", "description": "drag 插值步数（默认 10）" })),
                    ("key", json!({ "type": "string", "description": "key 按键名，如 Space / Enter / ArrowLeft / KeyA" })),
                    ("duration_ms", json!({ "type": "integer", "description": "key 按住时长毫秒（默认 60）" })),
                    ("expression", json!({ "type": "string", "description": "eval 要执行的 JS 表达式（支持 Promise）" })),
                    ("clear", json!({ "type": "boolean", "description": "logs 读取后是否清空缓存（默认 false）" })),
                    ("ms", json!({ "type": "integer", "description": "wait 等待毫秒（50~10000，默认 500）" })),
                ],
                vec!["action"],
            ),
        }
    }

    async fn execute(&self, _ctx: ToolContext, args: Value) -> ToolOutput {
        let parsed: BrowserArgs = match serde_json::from_value(args) {
            Ok(v) => v,
            Err(e) => {
                return ToolOutput {
                    content: format!("browser 参数解析失败: {e}"),
                    is_error: true,
                    images: Vec::new(),
                };
            }
        };

        if parsed.action == "wait" {
            let ms = parsed.ms.unwrap_or(500).clamp(50, 10_000);
            tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
            return ToolOutput {
                content: format!("已等待 {ms}ms"),
                is_error: false,
                images: Vec::new(),
            };
        }

        let Some(driver) = current_driver() else {
            return ToolOutput {
                content: "当前运行环境未挂载桌面端内嵌 WebView2 驱动（请在 gcode-desktop 桌面客户端中使用 browser 工具）。".to_string(),
                is_error: true,
                images: Vec::new(),
            };
        };

        match parsed.action.as_str() {
            "open" => {
                let Some(url) = parsed
                    .url
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    return ToolOutput {
                        content: "browser(open) 缺少 url 参数".into(),
                        is_error: true,
                        images: Vec::new(),
                    };
                };
                if !url.starts_with("http://") && !url.starts_with("https://") {
                    return ToolOutput {
                        content: "仅支持 http:// 或 https:// 地址".into(),
                        is_error: true,
                        images: Vec::new(),
                    };
                }
                let width = parsed.width.unwrap_or(1334).clamp(240, 3840);
                let height = parsed.height.unwrap_or(750).clamp(240, 2160);
                let dpr = parsed.dpr.unwrap_or(1.0).clamp(0.5, 3.0);

                // 通知桌面端自动打开右侧 Screencast 预览标签页，让用户肉眼实时围观
                let _ = self.broadcast_tx.send(
                    json!({
                        "type": "browser_open",
                        "tab_id": AGENT_BROWSER_TAB_ID,
                        "url": url,
                        "width": width,
                        "height": height,
                        "label": format!("H5 调试 ({width}×{height})"),
                    })
                    .to_string(),
                );

                match driver.open(url, width, height, dpr).await {
                    Ok(v) => ToolOutput {
                        content: serde_json::to_string_pretty(&v).unwrap_or_default(),
                        is_error: false,
                        images: Vec::new(),
                    },
                    Err(e) => ToolOutput {
                        content: format!("browser(open) 失败: {e}"),
                        is_error: true,
                        images: Vec::new(),
                    },
                }
            }
            "resize" => {
                let width = parsed.width.unwrap_or(1334).clamp(240, 3840);
                let height = parsed.height.unwrap_or(750).clamp(240, 2160);
                let dpr = parsed.dpr.unwrap_or(1.0).clamp(0.5, 3.0);
                match driver.resize(width, height, dpr).await {
                    Ok(v) => ToolOutput {
                        content: serde_json::to_string_pretty(&v).unwrap_or_default(),
                        is_error: false,
                        images: Vec::new(),
                    },
                    Err(e) => ToolOutput {
                        content: format!("browser(resize) 失败: {e}"),
                        is_error: true,
                        images: Vec::new(),
                    },
                }
            }
            "screenshot" => match driver.screenshot().await {
                Ok(png_bytes) => match save_screenshot_png(&png_bytes) {
                    Ok(path) => ToolOutput {
                        content: format!(
                            "截图已保存（{} 字节）：{}\n请结合附带画面检查布局、渲染与交互状态。",
                            png_bytes.len(),
                            path.display()
                        ),
                        is_error: false,
                        images: vec![ImageAttachment {
                            path: path.to_string_lossy().into_owned(),
                            mime_type: "image/png".to_string(),
                        }],
                    },
                    Err(e) => ToolOutput {
                        content: format!("保存截图失败: {e}"),
                        is_error: true,
                        images: Vec::new(),
                    },
                },
                Err(e) => ToolOutput {
                    content: format!("browser(screenshot) 失败: {e}"),
                    is_error: true,
                    images: Vec::new(),
                },
            },
            "click" => {
                let (Some(x), Some(y)) = (parsed.x, parsed.y) else {
                    return ToolOutput {
                        content: "browser(click) 缺少 x / y 坐标".into(),
                        is_error: true,
                        images: Vec::new(),
                    };
                };
                let button = parsed.button.as_deref().unwrap_or("left");
                let count = parsed.click_count.unwrap_or(1).clamp(1, 3);
                match driver.click(x, y, button, count).await {
                    Ok(v) => ToolOutput {
                        content: serde_json::to_string_pretty(&v).unwrap_or_default(),
                        is_error: false,
                        images: Vec::new(),
                    },
                    Err(e) => ToolOutput {
                        content: format!("browser(click) 失败: {e}"),
                        is_error: true,
                        images: Vec::new(),
                    },
                }
            }
            "drag" => {
                let (Some(x), Some(y), Some(to_x), Some(to_y)) =
                    (parsed.x, parsed.y, parsed.to_x, parsed.to_y)
                else {
                    return ToolOutput {
                        content: "browser(drag) 缺少 x / y / to_x / to_y 坐标".into(),
                        is_error: true,
                        images: Vec::new(),
                    };
                };
                let steps = parsed.steps.unwrap_or(10).clamp(2, 60);
                match driver.drag(x, y, to_x, to_y, steps).await {
                    Ok(v) => ToolOutput {
                        content: serde_json::to_string_pretty(&v).unwrap_or_default(),
                        is_error: false,
                        images: Vec::new(),
                    },
                    Err(e) => ToolOutput {
                        content: format!("browser(drag) 失败: {e}"),
                        is_error: true,
                        images: Vec::new(),
                    },
                }
            }
            "key" => {
                let Some(key) = parsed.key.as_deref().filter(|s| !s.is_empty()) else {
                    return ToolOutput {
                        content: "browser(key) 缺少 key 参数".into(),
                        is_error: true,
                        images: Vec::new(),
                    };
                };
                let duration_ms = parsed.duration_ms.unwrap_or(60).clamp(10, 3000);
                match driver.key(key, duration_ms).await {
                    Ok(v) => ToolOutput {
                        content: serde_json::to_string_pretty(&v).unwrap_or_default(),
                        is_error: false,
                        images: Vec::new(),
                    },
                    Err(e) => ToolOutput {
                        content: format!("browser(key) 失败: {e}"),
                        is_error: true,
                        images: Vec::new(),
                    },
                }
            }
            "eval" => {
                let Some(expr) = parsed
                    .expression
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                else {
                    return ToolOutput {
                        content: "browser(eval) 缺少 expression 参数".into(),
                        is_error: true,
                        images: Vec::new(),
                    };
                };
                match driver.eval(expr).await {
                    Ok(v) => ToolOutput {
                        content: serde_json::to_string_pretty(&v).unwrap_or_default(),
                        is_error: false,
                        images: Vec::new(),
                    },
                    Err(e) => ToolOutput {
                        content: format!("browser(eval) 失败: {e}"),
                        is_error: true,
                        images: Vec::new(),
                    },
                }
            }
            "logs" => {
                let clear = parsed.clear.unwrap_or(false);
                match driver.logs(clear).await {
                    Ok(logs) => ToolOutput {
                        content: serde_json::to_string_pretty(&logs).unwrap_or_default(),
                        is_error: false,
                        images: Vec::new(),
                    },
                    Err(e) => ToolOutput {
                        content: format!("browser(logs) 失败: {e}"),
                        is_error: true,
                        images: Vec::new(),
                    },
                }
            }
            "close" => match driver.close().await {
                Ok(()) => ToolOutput {
                    content: "已关闭内嵌浏览器调试页".into(),
                    is_error: false,
                    images: Vec::new(),
                },
                Err(e) => ToolOutput {
                    content: format!("browser(close) 失败: {e}"),
                    is_error: true,
                    images: Vec::new(),
                },
            },
            other => ToolOutput {
                content: format!("未知 browser action: {other}"),
                is_error: true,
                images: Vec::new(),
            },
        }
    }
}

fn save_screenshot_png(bytes: &[u8]) -> Result<std::path::PathBuf> {
    if bytes.is_empty() {
        return Err(anyhow!("截屏返回空数据"));
    }
    let dir = attachment_dir();
    fs::create_dir_all(&dir)?;
    let name = format!(
        "browser_{}_{}.png",
        chrono::Utc::now().format("%Y%m%d_%H%M%S"),
        &uuid::Uuid::new_v4().simple().to_string()[..6]
    );
    let path = dir.join(name);
    fs::write(&path, bytes)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_logs_dto_serializes_cleanly() {
        let dto = BrowserLogsDto {
            console: vec![ConsoleEntry {
                level: "error".into(),
                text: "Uncaught ReferenceError: foo is not defined".into(),
                ts_ms: 123,
            }],
            exceptions: vec!["TypeError: x is null".into()],
            network_issues: vec![NetworkIssue {
                url: "http://127.0.0.1:5173/assets/hero.png".into(),
                status: Some(404),
                error: "HTTP 404".into(),
                ts_ms: 124,
            }],
        };
        let s = serde_json::to_string(&dto).unwrap();
        assert!(s.contains("hero.png"));
        assert!(s.contains("ReferenceError"));
    }
}
