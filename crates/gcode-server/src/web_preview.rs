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
    let page = gcode_tools::web::fetch_public_web(raw_url).await?;
    let final_url = page.final_url;
    let body = page.body;
    let content_type = page.content_type.unwrap_or_default().to_ascii_lowercase();

    let (title, md) = if content_type.contains("text/plain")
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
        return build_web_preview_from_html(&final_url, None, &body);
    };

    finalize_web_preview(&final_url, title, md)
}

/// 直接从浏览器（如内嵌 WebView2）已渲染好的 DOM HTML 生成阅读版 Markdown，绕过 403 / 反爬 / JS 渲染限制。
pub fn build_web_preview_from_html(
    url: &str,
    title_override: Option<&str>,
    html: &str,
) -> Result<WebPreviewDto, String> {
    let title = title_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| extract_title(html))
        .unwrap_or_else(|| url_host_or_path(url));
    let md = html_to_markdown(html, url);
    finalize_web_preview(url, title, md)
}

fn finalize_web_preview(url: &str, title: String, mut md: String) -> Result<WebPreviewDto, String> {
    if md.trim().is_empty() {
        return Err(
            "当前页面未提取到可读正文内容，请等待网页加载完成后重试，或切回网页版查看。"
                .to_string(),
        );
    }

    let truncated = md.chars().count() > MAX_MARKDOWN_CHARS;
    if truncated {
        md = md.chars().take(MAX_MARKDOWN_CHARS).collect();
    }

    Ok(WebPreviewDto {
        url: url.to_string(),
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
    let cleaned = decode_entities(&raw)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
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

    // 视频 <video> / <source> 保留为视频 Markdown 标记
    let base = reqwest::Url::parse(base_url).ok();
    if let Ok(re_vid) = Regex::new(r#"(?is)<video\b[^>]*>(.*?)</video>"#) {
        let re_src = Regex::new(r#"(?is)\bsrc\s*=\s*["']([^"']+)["']"#).ok();
        s = re_vid
            .replace_all(&s, |caps: &regex::Captures| {
                let full = &caps[0];
                if let Some(ref rs) = re_src
                    && let Some(m) = rs.captures(full)
                {
                    let resolved = resolve_url(base.as_ref(), decode_entities(m[1].trim()).trim());
                    if resolved.starts_with("http://") || resolved.starts_with("https://") {
                        return format!("\n\n![video]({resolved})\n\n");
                    }
                }
                String::new()
            })
            .to_string();
    }

    // 图片 <img src="..." / data-src="..."> 保留为标准 Markdown 图片（跳过 base64 占位图）
    if let Ok(re_img) = Regex::new(r#"(?is)<img\b[^>]*>"#) {
        let re_src =
            Regex::new(r#"(?is)\b(?:data-src|data-original|src)\s*=\s*["']([^"']+)["']"#).ok();
        let re_alt = Regex::new(r#"(?is)\balt\s*=\s*["']([^"']*)["']"#).ok();
        s = re_img
            .replace_all(&s, |caps: &regex::Captures| {
                let tag = &caps[0];
                let Some(ref rs) = re_src else {
                    return String::new();
                };
                let Some(m) = rs.captures(tag) else {
                    return String::new();
                };
                let raw_src = decode_entities(m[1].trim());
                if raw_src.is_empty() || raw_src.starts_with("data:") {
                    return String::new();
                }
                let resolved = resolve_url(base.as_ref(), &raw_src);
                if !(resolved.starts_with("http://") || resolved.starts_with("https://")) {
                    return String::new();
                }
                let alt = re_alt
                    .as_ref()
                    .and_then(|ra| ra.captures(tag))
                    .map(|c| collapse_inline(&decode_entities(&c[1])))
                    .unwrap_or_default();
                format!("\n\n![{alt}]({resolved})\n\n")
            })
            .to_string();
    }

    // 超链接 <a href="...">text</a>（若内部已转为图片则直接保留图片）
    if let Ok(re_a) = Regex::new(r#"(?is)<a\b[^>]*href\s*=\s*["']([^"']+)["'][^>]*>(.*?)</a>"#) {
        s = re_a
            .replace_all(&s, |caps: &regex::Captures| {
                let inner_raw = &caps[2];
                if inner_raw.contains("![") {
                    return inner_raw.to_string();
                }
                let raw_href = decode_entities(caps[1].trim());
                let txt = collapse_inline(&decode_entities(&strip_tags(inner_raw)));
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
