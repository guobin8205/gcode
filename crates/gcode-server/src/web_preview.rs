use std::time::Duration;

use regex::Regex;
use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct WebPreviewDto {
    pub url: String,
    pub title: String,
    pub markdown: String,
    pub truncated: bool,
}

const MAX_MARKDOWN_CHARS: usize = 120_000;

pub async fn fetch_web_preview(raw_url: &str) -> Result<WebPreviewDto, String> {
    let url = raw_url.trim();
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err("仅支持预览 http/https 网页链接".to_string());
    }

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(12))
        .redirect(reqwest::redirect::Policy::limited(6))
        .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36")
        .build()
        .map_err(|e| format!("初始化 HTTP 客户端失败: {e}"))?;

    let resp = client
        .get(url)
        .header(
            "Accept",
            "text/html,application/xhtml+xml,text/markdown,text/plain;q=0.9,*/*;q=0.8",
        )
        .header("Accept-Language", "zh-CN,zh;q=0.9,en;q=0.8")
        .send()
        .await
        .map_err(|e| format!("请求失败: {e}"))?;

    let final_url = resp.url().to_string();
    let status = resp.status();
    if !status.is_success() {
        return Err(format!(
            "目标站点返回 HTTP {}（可能需要登录或存在反爬限制，可点击右上角在系统浏览器打开）",
            status.as_u16()
        ));
    }

    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();

    let body = resp
        .text()
        .await
        .map_err(|e| format!("读取网页内容失败: {e}"))?;

    let (title, mut md) = if content_type.contains("text/plain")
        || content_type.contains("text/markdown")
        || content_type.contains("application/json")
    {
        let fallback_title = url_host_or_path(&final_url);
        let content = if content_type.contains("application/json") {
            format!("```json\n{}\n```", body.trim())
        } else {
            body
        };
        (fallback_title, content)
    } else {
        let title = extract_title(&body).unwrap_or_else(|| url_host_or_path(&final_url));
        let md = html_to_markdown(&body, &final_url);
        (title, md)
    };

    if md.trim().is_empty() {
        return Err(
            "该页面正文由前端脚本动态渲染，无法直接提取静态阅读版，请点击右上角在系统浏览器中打开。"
                .to_string(),
        );
    }

    let truncated = md.chars().count() > MAX_MARKDOWN_CHARS;
    if truncated {
        md = md.chars().take(MAX_MARKDOWN_CHARS).collect();
    }

    Ok(WebPreviewDto {
        url: final_url,
        title,
        markdown: md,
        truncated,
    })
}

fn url_host_or_path(url: &str) -> String {
    reqwest::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_string()))
        .unwrap_or_else(|| url.to_string())
}

fn extract_title(html: &str) -> Option<String> {
    let re = Regex::new(r"(?is)<title[^>]*>(.*?)</title>").ok()?;
    let cap = re.captures(html)?;
    let raw = strip_tags(cap.get(1)?.as_str());
    let cleaned = decode_entities(&raw).split_whitespace().collect::<Vec<_>>().join(" ");
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned)
    }
}

fn html_to_markdown(html: &str, base_url: &str) -> String {
    // 优先提取 <article> 或 <main> 主体区域，减少导航/页脚噪音
    let region = extract_tag_inner(html, "article")
        .or_else(|| extract_tag_inner(html, "main"))
        .or_else(|| extract_tag_inner(html, "body"))
        .unwrap_or_else(|| html.to_string());

    let mut s = region;

    // 剔除脚本、样式、导航、页脚、SVG、表单等非正文块
    for tag in [
        "script", "style", "noscript", "svg", "nav", "footer", "aside", "iframe", "button",
    ] {
        if let Ok(re) = Regex::new(&format!(r"(?is)<{tag}\b[^>]*>.*?</{tag}>")) {
            s = re.replace_all(&s, " ").to_string();
        }
    }
    if let Ok(re) = Regex::new(r"(?is)<!--.*?-->") {
        s = re.replace_all(&s, "").to_string();
    }

    // 代码块 <pre>...</pre>
    if let Ok(re_pre) = Regex::new(r"(?is)<pre\b[^>]*>(.*?)</pre>") {
        s = re_pre
            .replace_all(&s, |caps: &regex::Captures| {
                let inner = decode_entities(&strip_tags(&caps[1]));
                format!("\n\n```\n{}\n```\n\n", inner.trim())
            })
            .to_string();
    }

    // 标题 h1..h6
    for level in 1..=6 {
        let hashes = "#".repeat(level);
        if let Ok(re_h) = Regex::new(&format!(r"(?is)<h{level}\b[^>]*>(.*?)</h{level}>")) {
            s = re_h
                .replace_all(&s, |caps: &regex::Captures| {
                    let txt = collapse_inline(&decode_entities(&strip_tags(&caps[1])));
                    if txt.is_empty() {
                        String::new()
                    } else {
                        format!("\n\n{hashes} {txt}\n\n")
                    }
                })
                .to_string();
        }
    }

    // 超链接 <a href="...">text</a>
    let base = reqwest::Url::parse(base_url).ok();
    if let Ok(re_a) = Regex::new(r#"(?is)<a\b[^>]*href\s*=\s*["']([^"']+)["'][^>]*>(.*?)</a>"#) {
        s = re_a
            .replace_all(&s, |caps: &regex::Captures| {
                let raw_href = decode_entities(caps[1].trim());
                let txt = collapse_inline(&decode_entities(&strip_tags(&caps[2])));
                if txt.is_empty() {
                    return String::new();
                }
                let resolved = resolve_url(base.as_ref(), &raw_href);
                if resolved.starts_with("http://") || resolved.starts_with("https://") {
                    format!("[{txt}]({resolved})")
                } else {
                    txt
                }
            })
            .to_string();
    }

    // 行内代码 <code>...</code>
    if let Ok(re_code) = Regex::new(r"(?is)<code\b[^>]*>(.*?)</code>") {
        s = re_code
            .replace_all(&s, |caps: &regex::Captures| {
                let txt = collapse_inline(&decode_entities(&strip_tags(&caps[1])));
                if txt.is_empty() {
                    String::new()
                } else {
                    format!("`{txt}`")
                }
            })
            .to_string();
    }

    // 列表项与段落/引用换行
    if let Ok(re_li) = Regex::new(r"(?is)<li\b[^>]*>(.*?)</li>") {
        s = re_li
            .replace_all(&s, |caps: &regex::Captures| {
                let txt = collapse_inline(&decode_entities(&strip_tags(&caps[1])));
                if txt.is_empty() {
                    String::new()
                } else {
                    format!("\n- {txt}")
                }
            })
            .to_string();
    }
    if let Ok(re_bq) = Regex::new(r"(?is)<blockquote\b[^>]*>(.*?)</blockquote>") {
        s = re_bq
            .replace_all(&s, |caps: &regex::Captures| {
                let txt = collapse_inline(&decode_entities(&strip_tags(&caps[1])));
                if txt.is_empty() {
                    String::new()
                } else {
                    format!("\n\n> {txt}\n\n")
                }
            })
            .to_string();
    }
    if let Ok(re_br) = Regex::new(r"(?is)<br\s*/?>") {
        s = re_br.replace_all(&s, "\n").to_string();
    }
    if let Ok(re_blk) = Regex::new(r"(?is)</?(?:p|div|section|header|tr|ul|ol|hr)\b[^>]*>") {
        s = re_blk.replace_all(&s, "\n\n").to_string();
    }

    // 清理剩余 HTML 标签与实体
    s = decode_entities(&strip_tags(&s));

    // 规范化空行与首尾空白
    let mut out_lines = Vec::new();
    let mut blank_run = 0usize;
    let mut in_code = false;
    for raw_line in s.lines() {
        let trimmed = raw_line.trim();
        if trimmed.starts_with("```") {
            in_code = !in_code;
            out_lines.push(trimmed.to_string());
            blank_run = 0;
            continue;
        }
        if in_code {
            out_lines.push(raw_line.trim_end().to_string());
            continue;
        }
        if trimmed.is_empty() {
            blank_run += 1;
            if blank_run <= 1 && !out_lines.is_empty() {
                out_lines.push(String::new());
            }
        } else {
            blank_run = 0;
            out_lines.push(trimmed.to_string());
        }
    }

    out_lines.join("\n").trim().to_string()
}

fn extract_tag_inner(html: &str, tag: &str) -> Option<String> {
    let re = Regex::new(&format!(r"(?is)<{tag}\b[^>]*>(.*?)</{tag}>")).ok()?;
    let mut best: Option<String> = None;
    for cap in re.captures_iter(html) {
        let inner = cap.get(1)?.as_str();
        if best.as_ref().is_none_or(|b| inner.len() > b.len()) {
            best = Some(inner.to_string());
        }
    }
    best.filter(|b| b.len() >= 120)
}

fn resolve_url(base: Option<&reqwest::Url>, href: &str) -> String {
    if href.starts_with("http://") || href.starts_with("https://") {
        return href.to_string();
    }
    if let Some(b) = base
        && let Ok(joined) = b.join(href)
    {
        return joined.to_string();
    }
    href.to_string()
}

fn strip_tags(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for ch in s.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out
}

fn collapse_inline(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn decode_entities(s: &str) -> String {
    s.replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&mdash;", "—")
        .replace("&ndash;", "–")
        .replace("&hellip;", "…")
        .replace("&ldquo;", "“")
        .replace("&rdquo;", "”")
        .replace("&lsquo;", "‘")
        .replace("&rsquo;", "’")
}
