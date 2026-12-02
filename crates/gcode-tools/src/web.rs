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
                    images: Vec::new(),
                };
            }
        };

        let url = parsed.url.trim();
        if !url.starts_with("http://") && !url.starts_with("https://") {
            return ToolOutput {
                content: "web_fetch 仅支持 http:// 或 https:// 协议地址".to_string(),
                is_error: true,
                images: Vec::new(),
            };
        }

        let resp = match self.client.get(url).send().await {
            Ok(r) => r,
            Err(e) => {
                return ToolOutput {
                    content: format!("请求失败 ({url}): {e}"),
                    is_error: true,
                    images: Vec::new(),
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
                images: Vec::new(),
            };
        }

        let body = match resp.text().await {
            Ok(t) => t,
            Err(e) => {
                return ToolOutput {
                    content: format!("读取响应正文失败: {e}"),
                    is_error: true,
                    images: Vec::new(),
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
            images: Vec::new(),
        }
    }
}

/// 联网关键词搜索工具：若配置了 `TAVILY_API_KEY` 则走 Tavily 高质量搜索，否则自动使用免 Key 的 DuckDuckGo 轻量检索。
pub struct WebSearchTool {
    client: Client,
}

impl Default for WebSearchTool {
    fn default() -> Self {
        let client = Client::builder()
            .timeout(Duration::from_secs(FETCH_TIMEOUT_SECS))
            .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) gcode/0.1")
            .build()
            .unwrap_or_else(|_| Client::new());
        Self { client }
    }
}

#[derive(Deserialize)]
struct WebSearchArgs {
    query: String,
    #[serde(default = "default_search_limit")]
    limit: usize,
}

fn default_search_limit() -> usize {
    5
}

#[async_trait]
impl Tool for WebSearchTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "web_search".to_string(),
            description: "按关键词联网搜索最新技术文档、报错信息或库用法，返回标题、链接与摘要；需要正文细节时可再配合 `web_fetch` 抓取。".to_string(),
            parameters: build_object_schema(
                vec![
                    ("query", json!({ "type": "string", "description": "搜索关键词" })),
                    ("limit", json!({ "type": "integer", "description": "最多返回条数（默认 5，最大 10）" })),
                ],
                vec!["query"],
            ),
        }
    }

    async fn execute(&self, _ctx: ToolContext, args: Value) -> ToolOutput {
        let parsed: WebSearchArgs = match serde_json::from_value(args) {
            Ok(v) => v,
            Err(e) => {
                return ToolOutput {
                    content: format!("web_search 参数解析失败: {e}"),
                    is_error: true,
                    images: Vec::new(),
                };
            }
        };

        let query = parsed.query.trim();
        if query.is_empty() {
            return ToolOutput {
                content: "搜索关键词不能为空".to_string(),
                is_error: true,
                images: Vec::new(),
            };
        }
        let limit = parsed.limit.clamp(1, 10);

        // 优先使用 Tavily API（若环境变量已配置）
        if let Ok(tavily_key) = std::env::var("TAVILY_API_KEY")
            && !tavily_key.trim().is_empty()
        {
            return self.search_tavily(query, limit, &tavily_key).await;
        }

        self.search_ddg(query, limit).await
    }
}

impl WebSearchTool {
    async fn search_tavily(&self, query: &str, limit: usize, api_key: &str) -> ToolOutput {
        let payload = json!({
            "api_key": api_key,
            "query": query,
            "max_results": limit,
            "include_answer": true,
        });
        let resp = match self
            .client
            .post("https://api.tavily.com/search")
            .json(&payload)
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => {
                return ToolOutput {
                    content: format!("Tavily 搜索请求失败: {e}"),
                    is_error: true,
                    images: Vec::new(),
                };
            }
        };
        if !resp.status().is_success() {
            return ToolOutput {
                content: format!("Tavily 返回 HTTP {}", resp.status()),
                is_error: true,
                images: Vec::new(),
            };
        }
        let Ok(val) = resp.json::<Value>().await else {
            return ToolOutput {
                content: "Tavily 响应 JSON 解析失败".to_string(),
                is_error: true,
                images: Vec::new(),
            };
        };

        let mut lines = vec![format!("[web_search (Tavily): {query}]")];
        if let Some(ans) = val.get("answer").and_then(Value::as_str)
            && !ans.trim().is_empty()
        {
            lines.push(format!("概要: {}", ans.trim()));
        }
        if let Some(results) = val.get("results").and_then(Value::as_array) {
            for (i, item) in results.iter().take(limit).enumerate() {
                let title = item.get("title").and_then(Value::as_str).unwrap_or("(无标题)");
                let url = item.get("url").and_then(Value::as_str).unwrap_or("");
                let content = item.get("content").and_then(Value::as_str).unwrap_or("");
                let snippet: String = content.chars().take(200).collect();
                lines.push(format!("{}. {}\n   URL: {}\n   {}", i + 1, title, url, snippet));
            }
        }
        ToolOutput {
            content: lines.join("\n"),
            is_error: false,
            images: Vec::new(),
        }
    }

    async fn search_ddg(&self, query: &str, limit: usize) -> ToolOutput {
        let resp = match self
            .client
            .post("https://html.duckduckgo.com/html/")
            .form(&[("q", query)])
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => {
                return ToolOutput {
                    content: format!("联网搜索请求失败: {e}"),
                    is_error: true,
                    images: Vec::new(),
                };
            }
        };
        if !resp.status().is_success() {
            return ToolOutput {
                content: format!("搜索引擎返回 HTTP {}", resp.status()),
                is_error: true,
                images: Vec::new(),
            };
        }
        let body = match resp.text().await {
            Ok(t) => t,
            Err(e) => {
                return ToolOutput {
                    content: format!("读取搜索结果失败: {e}"),
                    is_error: true,
                    images: Vec::new(),
                };
            }
        };

        let items = parse_ddg_html_results(&body, limit);
        if items.is_empty() {
            return ToolOutput {
                content: format!("[web_search: {query}]\n未解析到搜索结果（可尝试调整关键词，或配置 TAVILY_API_KEY 获得更稳定结果）。"),
                is_error: false,
                images: Vec::new(),
            };
        }

        let mut lines = vec![format!("[web_search: {query} | 共 {} 条]", items.len())];
        for (i, (title, url, snippet)) in items.into_iter().enumerate() {
            lines.push(format!("{}. {}\n   URL: {}\n   {}", i + 1, title, url, snippet));
        }
        ToolOutput {
            content: lines.join("\n"),
            is_error: false,
            images: Vec::new(),
        }
    }
}

/// 从 DuckDuckGo HTML 页面提取 `(标题, URL, 摘要)` 列表。
pub fn parse_ddg_html_results(html: &str, limit: usize) -> Vec<(String, String, String)> {
    let re_link = Regex::new(r#"(?is)<a[^>]*class="[^"]*result__a[^"]*"[^>]*href="([^"]+)"[^>]*>(.*?)</a>"#).unwrap();
    let re_snippet = Regex::new(r#"(?is)class="[^"]*result__snippet[^"]*"[^>]*>(.*?)</(?:a|div|span)>"#).unwrap();

    let links: Vec<(String, String)> = re_link
        .captures_iter(html)
        .take(limit)
        .map(|cap| {
            let raw_url = cap.get(1).map_or("", |m| m.as_str()).to_string();
            let title = html_to_plain_text(cap.get(2).map_or("", |m| m.as_str()));
            (title, raw_url)
        })
        .collect();
    let snippets: Vec<String> = re_snippet
        .captures_iter(html)
        .take(limit)
        .map(|cap| html_to_plain_text(cap.get(1).map_or("", |m| m.as_str())))
        .collect();

    links
        .into_iter()
        .enumerate()
        .map(|(i, (title, url))| {
            let snip = snippets.get(i).cloned().unwrap_or_default();
            (title, url, snip)
        })
        .collect()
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
