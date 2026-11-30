use std::time::Duration;

use async_trait::async_trait;
use gcode_protocol::ToolDefinition;
use regex::Regex;
use reqwest::Client;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::fs::build_object_schema;
use crate::registry::{Tool, ToolContext, ToolOutput};

const FETCH_TIMEOUT_SECS: u64 = 20;

#[derive(Deserialize)]
struct WebFetchArgs {
    url: String,
    #[serde(default = "default_max_chars")]
    max_chars: usize,
}

fn default_max_chars() -> usize {
    12_000
}

/// 只读网页文档抓取工具：请求 HTTP/HTTPS 页面并将 HTML 自动清洗为紧凑纯文本，便于查阅在线文档与报错。
pub struct WebFetchTool {
    client: Client,
}

impl Default for WebFetchTool {
    fn default() -> Self {
        let client = Client::builder()
            .timeout(Duration::from_secs(FETCH_TIMEOUT_SECS))
            .user_agent("gcode/0.1 (+https://github.com/guobin8205/gcode)")
            .build()
            .unwrap_or_else(|_| Client::new());
        Self { client }
    }
}

#[async_trait]
impl Tool for WebFetchTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "web_fetch".to_string(),
            description: "抓取指定 HTTP/HTTPS 网页或在线文档并自动清洗 HTML 标签为纯文本，用于查阅官方 API 文档或报错说明。".to_string(),
            parameters: build_object_schema(
                vec![
                    ("url", json!({ "type": "string", "description": "完整的 http:// 或 https:// 网址" })),
                    ("max_chars", json!({ "type": "integer", "description": "最大返回字符数（默认 12000，上限 30000）" })),
                ],
                vec!["url"],
            ),
        }
    }

    async fn execute(&self, _ctx: ToolContext, args: Value) -> ToolOutput {
        let parsed: WebFetchArgs = match serde_json::from_value(args) {
            Ok(v) => v,
            Err(e) => {
                return ToolOutput {
                    content: format!("web_fetch 参数解析失败: {e}"),
                    is_error: true,
                };
            }
        };

        let url = parsed.url.trim();
        if !url.starts_with("http://") && !url.starts_with("https://") {
            return ToolOutput {
                content: "web_fetch 仅支持 http:// 或 https:// 协议地址".to_string(),
                is_error: true,
            };
        }

        let resp = match self.client.get(url).send().await {
            Ok(r) => r,
            Err(e) => {
                return ToolOutput {
                    content: format!("请求失败 ({url}): {e}"),
                    is_error: true,
                };
            }
        };

        let status = resp.status();
        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_lowercase();

        if !status.is_success() {
            return ToolOutput {
                content: format!("HTTP {status}: {url}"),
                is_error: true,
            };
        }

        let body = match resp.text().await {
            Ok(t) => t,
            Err(e) => {
                return ToolOutput {
                    content: format!("读取响应正文失败: {e}"),
                    is_error: true,
                };
            }
        };

        let cleaned = if content_type.contains("html") || body.trim_start().starts_with('<') {
            html_to_plain_text(&body)
        } else {
            body
        };

        let max_chars = parsed.max_chars.clamp(500, 30_000);
        let total_chars = cleaned.chars().count();
        let snippet: String = cleaned.chars().take(max_chars).collect();
        let suffix = if total_chars > max_chars {
            format!("\n\n...（网页正文共 {total_chars} 字，已截断至前 {max_chars} 字）")
        } else {
            String::new()
        };

        ToolOutput {
            content: format!("[web_fetch {url} | {total_chars} 字]\n{snippet}{suffix}"),
            is_error: false,
        }
    }
}

/// 将 HTML 文本清洗为紧凑可读纯文本：移除 script/style/noscript、剥离标签、解码常见实体并压缩空行。
pub fn html_to_plain_text(html: &str) -> String {
    let re_script = Regex::new(r"(?is)<(script|style|noscript|svg)[^>]*>.*?</(script|style|noscript|svg)>").unwrap();
    let re_block = Regex::new(r"(?i)</?(p|div|br|li|tr|h[1-6]|section|article|pre|blockquote)[^>]*>").unwrap();
    let re_tags = Regex::new(r"(?is)<[^>]+>").unwrap();

    let no_scripts = re_script.replace_all(html, " ");
    let with_newlines = re_block.replace_all(&no_scripts, "\n");
    let stripped = re_tags.replace_all(&with_newlines, " ");

    let decoded = stripped
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'");

    let mut lines = Vec::new();
    let mut prev_empty = false;
    for raw in decoded.lines() {
        let compact: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
        if compact.is_empty() {
            if !prev_empty && !lines.is_empty() {
                lines.push(String::new());
                prev_empty = true;
            }
        } else {
            lines.push(compact);
            prev_empty = false;
        }
    }

    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn html_to_plain_text_strips_scripts_and_tags() {
        let html = "<html><head><style>body{color:red}</style><script>alert(1)</script></head>\
                    <body><h1>Hello &amp; Welcome</h1><p>Line <b>one</b></p><p>Line &lt;2&gt;</p></body></html>";
        let text = html_to_plain_text(html);
        assert!(!text.contains("alert(1)"));
        assert!(!text.contains("color:red"));
        assert!(text.contains("Hello & Welcome"));
        assert!(text.contains("Line one"));
        assert!(text.contains("Line <2>"));
    }
}
