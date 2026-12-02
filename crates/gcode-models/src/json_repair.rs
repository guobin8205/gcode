use serde_json::{Value, json};

/// 解析模型流式拼接出的工具调用 JSON 参数；
/// 针对国产模型常见的格式瑕疵（Markdown 围栏、字符串内裸换行、尾逗号、缺闭合括号）自动做轻量修复。
pub fn parse_tool_arguments(raw: &str) -> Value {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return json!({});
    }
    if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
        return v;
    }

    let repaired = repair_json_str(trimmed);
    serde_json::from_str::<Value>(&repaired).unwrap_or_else(|_| Value::String(raw.to_string()))
}

fn repair_json_str(input: &str) -> String {
    // 1. 剥离可能包裹在外的 ```json ... ``` 代码块
    let mut s = input.trim();
    if let Some(rest) = s.strip_prefix("```") {
        let after_lang = rest
            .find('\n')
            .map(|i| &rest[i + 1..])
            .unwrap_or(rest);
        s = after_lang.trim_end().strip_suffix("```").unwrap_or(after_lang).trim();
    }

    // 2. 若前面有杂散非 JSON 文本，定位到第一个 '{'
    if !s.starts_with('{')
        && !s.starts_with('[')
        && let Some(pos) = s.find('{')
    {
        s = &s[pos..];
    }

    // 3. 字符串内裸换行转义 + 记录未闭合的引号与括号栈
    let mut normalized = String::with_capacity(s.len() + 16);
    let mut in_string = false;
    let mut escaped = false;
    let mut stack: Vec<char> = Vec::new();

    for ch in s.chars() {
        if in_string {
            if escaped {
                normalized.push(ch);
                escaped = false;
                continue;
            }
            match ch {
                '\\' => {
                    normalized.push(ch);
                    escaped = true;
                }
                '"' => {
                    normalized.push(ch);
                    in_string = false;
                }
                '\n' => normalized.push_str("\\n"),
                '\r' => normalized.push_str("\\r"),
                '\t' => normalized.push_str("\\t"),
                _ => normalized.push(ch),
            }
        } else {
            match ch {
                '"' => {
                    normalized.push(ch);
                    in_string = true;
                }
                '{' => {
                    normalized.push(ch);
                    stack.push('}');
                }
                '[' => {
                    normalized.push(ch);
                    stack.push(']');
                }
                '}' | ']' => {
                    if stack.last() == Some(&ch) {
                        stack.pop();
                    }
                    normalized.push(ch);
                }
                _ => normalized.push(ch),
            }
        }
    }

    if in_string {
        if escaped {
            normalized.push('\\');
        }
        normalized.push('"');
    }

    // 4. 移除字符串外的尾逗号（例如 `{"a": 1,}` -> `{"a": 1}`）
    let mut no_trailing_comma = remove_trailing_commas(&normalized);

    // 5. 补齐缺失的闭合括号
    while let Some(close) = stack.pop() {
        no_trailing_comma.push(close);
    }

    no_trailing_comma
}

fn remove_trailing_commas(src: &str) -> String {
    let chars: Vec<char> = src.chars().collect();
    let mut out = String::with_capacity(src.len());
    let mut in_string = false;
    let mut escaped = false;
    let mut i = 0;

    while i < chars.len() {
        let ch = chars[i];
        if in_string {
            out.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            i += 1;
            continue;
        }

        if ch == '"' {
            in_string = true;
            out.push(ch);
            i += 1;
            continue;
        }

        if ch == ',' {
            let mut j = i + 1;
            while j < chars.len() && chars[j].is_whitespace() {
                j += 1;
            }
            if j < chars.len() && matches!(chars[j], '}' | ']') {
                i += 1;
                continue;
            }
        }

        out.push(ch);
        i += 1;
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repairs_trailing_comma_unescaped_newline_and_missing_brace() {
        let raw = "```json\n{\"path\": \"a.rs\", \"new_content\": \"line1\nline2\",}\n```";
        let v = parse_tool_arguments(raw);
        assert_eq!(v["path"], "a.rs");
        assert_eq!(v["new_content"], "line1\nline2");

        let truncated = "{\"path\": \"b.rs\", \"start_anchor\": \"1:abcd\"";
        let v2 = parse_tool_arguments(truncated);
        assert_eq!(v2["path"], "b.rs");
        assert_eq!(v2["start_anchor"], "1:abcd");
    }
}
