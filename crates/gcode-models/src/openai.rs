use std::collections::BTreeMap;

use async_trait::async_trait;
use futures::StreamExt;
use gcode_protocol::{ImageAttachment, Message, Role, TokenUsage, ToolCall, read_image_base64};
use reqwest::Client;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::config::ProviderConfig;
use crate::provider::{
    ModelError, ModelProvider, ModelRequest, ModelStream, StreamChunk, format_error_detail,
    parse_retry_after_secs,
};
use crate::sse::SseParser;

/// OpenAI 兼容协议适配器，支持 DeepSeek `reasoning_content`、流式工具分片与缓存统计。
pub struct OpenAiCompatibleProvider {
    client: Client,
    config: ProviderConfig,
}

impl OpenAiCompatibleProvider {
    pub fn new(config: ProviderConfig) -> Self {
        Self {
            client: Client::new(),
            config,
        }
    }

    fn endpoint(&self) -> String {
        let base = self.config.base_url.trim_end_matches('/');
        if base.ends_with("/chat/completions") {
            base.to_string()
        } else {
            format!("{base}/chat/completions")
        }
    }

    pub fn build_payload(&self, request: &ModelRequest) -> Value {
        let mut messages: Vec<Value> = Vec::with_capacity(request.messages.len());
        let mut pending_tool_images: Vec<ImageAttachment> = Vec::new();
        let flush_tool_images = |pending: &mut Vec<ImageAttachment>, out: &mut Vec<Value>| {
            if pending.is_empty() {
                return;
            }
            let imgs = std::mem::take(pending);
            let content = build_openai_multimodal_content(
                "以下是工具返回的图片附件，请结合前一条工具结果查看：",
                &imgs,
            );
            out.push(json!({
                "role": "user",
                "content": content,
            }));
        };
        for msg in &request.messages {
            if msg.role != Role::Tool {
                flush_tool_images(&mut pending_tool_images, &mut messages);
            }
            messages.push(serialize_openai_message(msg));
            if msg.role == Role::Tool && !msg.images.is_empty() {
                pending_tool_images.extend(
                    msg.images
                        .iter()
                        .filter(|img| img.mime_type.starts_with("image/"))
                        .cloned(),
                );
            }
        }
        flush_tool_images(&mut pending_tool_images, &mut messages);

        let mut body = json!({
            "model": request.model_id,
            "messages": messages,
            "stream": true,
            "stream_options": { "include_usage": true },
        });

        if !request.tools.is_empty() {
            let tools: Vec<Value> = request
                .tools
                .iter()
                .map(|t| {
                    json!({
                        "type": "function",
                        "function": {
                            "name": t.name,
                            "description": t.description,
                            "parameters": t.parameters,
                        }
                    })
                })
                .collect();
            body["tools"] = Value::Array(tools);
        }

        if let Some(effort) = request.reasoning_effort {
            use crate::adapter::ModelFamily;
            use crate::provider::ReasoningEffort;
            let family = crate::config::infer_model_family(&request.model_id, &self.config.base_url);
            match (family, effort) {
                // Auto：所有模型均不强行附加厂商私有字段，保持最高兼容性
                (_, ReasoningEffort::Auto) => {}
                // OpenAI (o1/o3/GPT-5)：标准 reasoning_effort
                (ModelFamily::OpenAi, ReasoningEffort::Low) => {
                    body["reasoning_effort"] = Value::String("low".to_string());
                }
                (ModelFamily::OpenAi, ReasoningEffort::Medium) => {
                    body["reasoning_effort"] = Value::String("medium".to_string());
                }
                (ModelFamily::OpenAi, ReasoningEffort::High) => {
                    body["reasoning_effort"] = Value::String("high".to_string());
                }
                (ModelFamily::OpenAi, ReasoningEffort::Off) => {}
                // DeepSeek (V4.1 / Reasoner)：仅接受 low / high / xhigh / max，不支持 medium
                (ModelFamily::DeepSeek, ReasoningEffort::Low) => {
                    body["reasoning_effort"] = Value::String("low".to_string());
                }
                (ModelFamily::DeepSeek, ReasoningEffort::Medium | ReasoningEffort::High) => {
                    body["reasoning_effort"] = Value::String("high".to_string());
                }
                (ModelFamily::DeepSeek, ReasoningEffort::Off) => {
                    body["thinking"] = json!({ "type": "disabled" });
                }
                // 智谱 GLM / Kimi：采用 thinking: { type: "enabled" | "disabled" }，不发送 reasoning_effort
                (ModelFamily::Glm | ModelFamily::Kimi, ReasoningEffort::Off) => {
                    body["thinking"] = json!({ "type": "disabled" });
                }
                (
                    ModelFamily::Glm | ModelFamily::Kimi,
                    ReasoningEffort::Low | ReasoningEffort::Medium | ReasoningEffort::High,
                ) => {
                    body["thinking"] = json!({ "type": "enabled" });
                }
                // Anthropic / Generic 走 Chat Completions 兼容网关时保守处理，避免触发未知字段 400
                (ModelFamily::Anthropic | ModelFamily::Generic, _) => {}
            }
        }

        body
    }
}

fn build_openai_multimodal_content(text: &str, images: &[ImageAttachment]) -> Value {
    let mut parts: Vec<Value> = Vec::with_capacity(images.len() + 1);
    let mut notes = String::new();
    for img in images {
        if !img.mime_type.starts_with("image/") {
            continue;
        }
        match read_image_base64(&img.path, &img.mime_type) {
            Ok((_b64, data_url)) => {
                parts.push(json!({
                    "type": "image_url",
                    "image_url": { "url": data_url },
                }));
            }
            Err(err) => {
                notes.push_str(&format!("\n[图片不可用: {err}]"));
            }
        }
    }
    let full_text = if notes.is_empty() {
        text.to_string()
    } else {
        format!("{text}{notes}")
    };
    if parts.is_empty() {
        return Value::String(full_text);
    }
    let mut out = Vec::with_capacity(parts.len() + 1);
    if !full_text.is_empty() {
        out.push(json!({ "type": "text", "text": full_text }));
    }
    out.extend(parts);
    Value::Array(out)
}

fn serialize_openai_message(msg: &Message) -> Value {
    let role = match msg.role {
        Role::System => "system",
        Role::User => "user",
        Role::Assistant => "assistant",
        Role::Tool => "tool",
    };

    let content_val = if msg.role == Role::User && !msg.images.is_empty() {
        build_openai_multimodal_content(&msg.content, &msg.images)
    } else {
        Value::String(msg.content.clone())
    };

    let mut obj = json!({
        "role": role,
        "content": content_val,
    });

    if let Some(reasoning) = &msg.reasoning_content {
        obj["reasoning_content"] = Value::String(reasoning.clone());
    }
    if let Some(call_id) = &msg.tool_call_id {
        obj["tool_call_id"] = Value::String(call_id.clone());
    }
    if !msg.tool_calls.is_empty() {
        let calls: Vec<Value> = msg
            .tool_calls
            .iter()
            .map(|c| {
                json!({
                    "id": c.id,
                    "type": "function",
                    "function": {
                        "name": c.name,
                        "arguments": serde_json::to_string(&c.arguments).unwrap_or_else(|_| "{}".to_string()),
                    }
                })
            })
            .collect();
        obj["tool_calls"] = Value::Array(calls);
    }

    obj
}

#[derive(Default)]
struct PartialToolCall {
    id: String,
    name: String,
    arguments_buf: String,
}

#[derive(Default)]
pub struct OpenAiStreamAccumulator {
    pending_tools: BTreeMap<usize, PartialToolCall>,
    latest_usage: TokenUsage,
}

impl OpenAiStreamAccumulator {
    pub fn feed_data(&mut self, data: &str) -> Result<Vec<StreamChunk>, ModelError> {
        if data == "[DONE]" {
            return Ok(self.flush());
        }

        let chunk: OpenAiChunk =
            serde_json::from_str(data).map_err(|e| ModelError::Protocol(format!("SSE JSON 解析失败: {e}")))?;
        let mut out = Vec::new();

        if let Some(usage) = chunk.usage {
            let cache_hit = usage
                .prompt_cache_hit_tokens
                .or_else(|| usage.prompt_tokens_details.as_ref().and_then(|d| d.cached_tokens))
                .unwrap_or(0);
            let cache_miss = usage
                .prompt_cache_miss_tokens
                .unwrap_or_else(|| usage.prompt_tokens.saturating_sub(cache_hit));
            self.latest_usage = TokenUsage {
                prompt_tokens: usage.prompt_tokens,
                completion_tokens: usage.completion_tokens,
                cache_hit_tokens: cache_hit,
                cache_miss_tokens: cache_miss,
            };
        }

        for choice in chunk.choices {
            if let Some(delta) = choice.delta {
                if let Some(reasoning) = delta.reasoning_content.or(delta.reasoning)
                    && !reasoning.is_empty()
                {
                    out.push(StreamChunk::ReasoningDelta(reasoning));
                }
                if let Some(content) = delta.content
                    && !content.is_empty()
                {
                    out.push(StreamChunk::TextDelta(content));
                }
                for tc in delta.tool_calls {
                    let entry = self.pending_tools.entry(tc.index.unwrap_or(0)).or_default();
                    if let Some(id) = tc.id {
                        entry.id = id;
                    }
                    if let Some(func) = tc.function {
                        if let Some(name) = func.name {
                            entry.name.push_str(&name);
                        }
                        if let Some(args) = func.arguments {
                            entry.arguments_buf.push_str(&args);
                        }
                    }
                }
            }

            match choice.finish_reason.as_deref() {
                Some("tool_calls") => {
                    out.extend(self.drain_tools());
                }
                Some("length") => {
                    // 输出被截断时，未闭合的工具参数 JSON 可能残缺，直接丢弃并显式上报截断事件
                    self.pending_tools.clear();
                    out.push(StreamChunk::Truncated("length".to_string()));
                }
                _ => {}
            }
        }

        Ok(out)
    }

    pub fn flush(&mut self) -> Vec<StreamChunk> {
        let mut out = self.drain_tools();
        out.push(StreamChunk::Done(self.latest_usage.clone()));
        out
    }

    fn drain_tools(&mut self) -> Vec<StreamChunk> {
        let pending = std::mem::take(&mut self.pending_tools);
        pending
            .into_values()
            .filter(|t| !t.name.is_empty())
            .map(|t| {
                let arguments = crate::json_repair::parse_tool_arguments(&t.arguments_buf);
                StreamChunk::ToolCallCompleted(ToolCall {
                    id: t.id,
                    name: t.name,
                    arguments,
                })
            })
            .collect()
    }
}

#[derive(Debug, Deserialize)]
struct OpenAiChunk {
    #[serde(default)]
    choices: Vec<OpenAiChoice>,
    usage: Option<OpenAiUsage>,
}

#[derive(Debug, Deserialize)]
struct OpenAiChoice {
    delta: Option<OpenAiDelta>,
    finish_reason: Option<String>,
}

#[derive(Debug, Deserialize)]
struct OpenAiDelta {
    content: Option<String>,
    reasoning_content: Option<String>,
    reasoning: Option<String>,
    #[serde(default)]
    tool_calls: Vec<OpenAiToolCallDelta>,
}

#[derive(Debug, Deserialize)]
struct OpenAiToolCallDelta {
    index: Option<usize>,
    id: Option<String>,
    function: Option<OpenAiFunctionDelta>,
}

#[derive(Debug, Deserialize)]
struct OpenAiFunctionDelta {
    name: Option<String>,
    arguments: Option<String>,
}

#[derive(Debug, Deserialize)]
struct OpenAiUsage {
    #[serde(default)]
    prompt_tokens: u64,
    #[serde(default)]
    completion_tokens: u64,
    prompt_cache_hit_tokens: Option<u64>,
    prompt_cache_miss_tokens: Option<u64>,
    prompt_tokens_details: Option<PromptTokensDetails>,
}

#[derive(Debug, Deserialize)]
struct PromptTokensDetails {
    cached_tokens: Option<u64>,
}

#[async_trait]
impl ModelProvider for OpenAiCompatibleProvider {
    async fn stream_chat(&self, request: ModelRequest) -> Result<ModelStream, ModelError> {
        let payload = self.build_payload(&request);
        let resp = self
            .client
            .post(self.endpoint())
            .bearer_auth(&self.config.api_key)
            .json(&payload)
            .send()
            .await
            .map_err(|e| ModelError::Transport(e.to_string()))?;

        let status = resp.status();
        if status.as_u16() == 429 {
            let retry_after_secs = parse_retry_after_secs(resp.headers());
            let body = resp.text().await.unwrap_or_default();
            return Err(ModelError::RateLimited {
                retry_after_secs,
                detail: format_error_detail(&body),
            });
        }
        if matches!(status.as_u16(), 500 | 502 | 503 | 504 | 529) {
            let body = resp.text().await.unwrap_or_default();
            return Err(ModelError::ServerOverloaded {
                status: status.as_u16(),
                detail: format_error_detail(&body),
            });
        }
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(ModelError::Protocol(format!("HTTP {status}: {body}")));
        }

        let (tx, rx) = mpsc::unbounded_channel();
        let mut byte_stream = resp.bytes_stream();

        tokio::spawn(async move {
            let mut parser = SseParser::default();
            let mut acc = OpenAiStreamAccumulator::default();
            let mut done_emitted = false;

            while let Some(item) = byte_stream.next().await {
                match item {
                    Ok(bytes) => {
                        for sse in parser.push(&bytes) {
                            match acc.feed_data(&sse.data) {
                                Ok(chunks) => {
                                    for c in chunks {
                                        if matches!(c, StreamChunk::Done(_)) {
                                            done_emitted = true;
                                        }
                                        if tx.send(Ok(c)).is_err() {
                                            return;
                                        }
                                    }
                                }
                                Err(e) => {
                                    let _ = tx.send(Err(e));
                                    return;
                                }
                            }
                        }
                    }
                    Err(e) => {
                        let _ = tx.send(Err(ModelError::Transport(e.to_string())));
                        return;
                    }
                }
            }

            if !done_emitted {
                for sse in parser.finish() {
                    if let Ok(chunks) = acc.feed_data(&sse.data) {
                        for c in chunks {
                            if matches!(c, StreamChunk::Done(_)) {
                                done_emitted = true;
                            }
                            let _ = tx.send(Ok(c));
                        }
                    }
                }
                if !done_emitted {
                    for c in acc.flush() {
                        let _ = tx.send(Ok(c));
                    }
                }
            }
        });

        Ok(Box::pin(tokio_stream_from_rx(rx)))
    }
}

pub(crate) fn tokio_stream_from_rx(
    rx: mpsc::UnboundedReceiver<Result<StreamChunk, ModelError>>,
) -> impl futures::Stream<Item = Result<StreamChunk, ModelError>> {
    futures::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accumulates_deepseek_reasoning_tool_calls_and_cache_usage() {
        let mut acc = OpenAiStreamAccumulator::default();
        let frames = [
            r#"{"choices":[{"delta":{"reasoning_content":"先查文件"}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","function":{"name":"read_file","arguments":"{\"path\":"}}]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"src/main.rs\"}"}}]},"finish_reason":"tool_calls"}]}"#,
            r#"{"choices":[],"usage":{"prompt_tokens":1000,"completion_tokens":50,"prompt_cache_hit_tokens":960}}"#,
        ];

        let mut chunks = Vec::new();
        for f in frames {
            chunks.extend(acc.feed_data(f).unwrap());
        }
        chunks.extend(acc.feed_data("[DONE]").unwrap());

        assert!(matches!(&chunks[0], StreamChunk::ReasoningDelta(s) if s == "先查文件"));
        assert!(matches!(
            &chunks[1],
            StreamChunk::ToolCallCompleted(tc) if tc.id == "call_1" && tc.name == "read_file" && tc.arguments["path"] == "src/main.rs"
        ));
        assert!(matches!(
            &chunks[2],
            StreamChunk::Done(u) if u.cache_hit_tokens == 960 && u.cache_miss_tokens == 40
        ));
    }
}
