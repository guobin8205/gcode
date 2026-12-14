use std::collections::HashMap;
use std::pin::Pin;
use std::task::{Context, Poll};

use async_trait::async_trait;
use futures::{Stream, StreamExt};
use gcode_protocol::{ImageAttachment, Role, TokenUsage, ToolCall, read_image_base64};
use reqwest::Client;
use serde_json::{Value, json};

use crate::provider::{
    ModelError, ModelProvider, ModelRequest, ModelStream, ReasoningEffort, StreamChunk,
    format_error_detail, parse_retry_after_secs,
};
use crate::sse::SseParser;

/// OpenAI Responses API（`/responses`，Codex / GPT-5 / o3 等原生协议）适配器。
pub struct OpenAiResponsesProvider {
    client: Client,
    base_url: String,
    api_key: String,
}

impl OpenAiResponsesProvider {
    pub fn new(base_url: impl Into<String>, api_key: impl Into<String>) -> Self {
        let client = Client::builder()
            .build()
            .expect("failed to build reqwest client");
        Self {
            client,
            base_url: base_url.into().trim_end_matches('/').to_string(),
            api_key: api_key.into(),
        }
    }

    pub fn build_request_body(&self, request: &ModelRequest) -> Value {
        let mut instructions_parts: Vec<String> = Vec::new();
        let mut input_items: Vec<Value> = Vec::new();

        for msg in &request.messages {
            match msg.role {
                Role::System => {
                    if !msg.content.trim().is_empty() {
                        instructions_parts.push(msg.content.clone());
                    }
                }
                Role::User => {
                    let content = if msg.images.is_empty() {
                        Value::String(msg.content.clone())
                    } else {
                        build_responses_multimodal_content(&msg.content, &msg.images)
                    };
                    input_items.push(json!({
                        "type": "message",
                        "role": "user",
                        "content": content,
                    }));
                }
                Role::Assistant => {
                    if !msg.content.is_empty() {
                        input_items.push(json!({
                            "type": "message",
                            "role": "assistant",
                            "content": msg.content,
                        }));
                    }
                    for tc in &msg.tool_calls {
                        input_items.push(json!({
                            "type": "function_call",
                            "call_id": tc.id,
                            "name": tc.name,
                            "arguments": tc.arguments.to_string(),
                        }));
                    }
                }
                Role::Tool => {
                    let output = if msg.images.is_empty() {
                        Value::String(msg.content.clone())
                    } else {
                        build_responses_multimodal_content(&msg.content, &msg.images)
                    };
                    input_items.push(json!({
                        "type": "function_call_output",
                        "call_id": msg.tool_call_id.clone().unwrap_or_default(),
                        "output": output,
                    }));
                }
            }
        }

        let mut body = json!({
            "model": request.model_id,
            "input": input_items,
            "stream": true,
        });

        if !instructions_parts.is_empty() {
            body["instructions"] = Value::String(instructions_parts.join("\n\n"));
        }

        if let Some(effort) = request.reasoning_effort {
            match effort {
                ReasoningEffort::Auto | ReasoningEffort::Off => {}
                ReasoningEffort::Low => {
                    body["reasoning"] = json!({ "effort": "low", "summary": "auto" });
                }
                ReasoningEffort::Medium => {
                    body["reasoning"] = json!({ "effort": "medium", "summary": "auto" });
                }
                ReasoningEffort::High => {
                    body["reasoning"] = json!({ "effort": "high", "summary": "auto" });
                }
            }
        }

        if !request.tools.is_empty() {
            let tools: Vec<Value> = request
                .tools
                .iter()
                .map(|t| {
                    json!({
                        "type": "function",
                        "name": t.name,
                        "description": t.description,
                        "parameters": t.parameters,
                    })
                })
                .collect();
            body["tools"] = Value::Array(tools);
        }

        body
    }
}

fn build_responses_multimodal_content(text: &str, images: &[ImageAttachment]) -> Value {
    let mut parts: Vec<Value> = Vec::with_capacity(images.len() + 1);
    let mut notes = String::new();
    for img in images {
        if !img.mime_type.starts_with("image/") {
            continue;
        }
        match read_image_base64(&img.path, &img.mime_type) {
            Ok((_b64, data_url)) => {
                parts.push(json!({
                    "type": "input_image",
                    "image_url": data_url,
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
        out.push(json!({ "type": "input_text", "text": full_text }));
    }
    out.extend(parts);
    Value::Array(out)
}

#[async_trait]
impl ModelProvider for OpenAiResponsesProvider {
    async fn stream_chat(&self, request: ModelRequest) -> Result<ModelStream, ModelError> {
        let url = if self.base_url.ends_with("/responses") {
            self.base_url.clone()
        } else {
            format!("{}/responses", self.base_url)
        };
        let body = self.build_request_body(&request);

        let mut req = self.client.post(&url).json(&body);
        if !self.api_key.is_empty() {
            req = req.bearer_auth(&self.api_key);
        }

        let resp = req
            .send()
            .await
            .map_err(|e| ModelError::Transport(e.to_string()))?;

        let status = resp.status();
        if status.as_u16() == 429 {
            let retry_after_secs = parse_retry_after_secs(resp.headers());
            let detail = resp
                .text()
                .await
                .map(|b| format_error_detail(&b))
                .unwrap_or_default();
            return Err(ModelError::RateLimited {
                retry_after_secs,
                detail,
            });
        }
        if status.is_server_error() {
            let detail = resp
                .text()
                .await
                .map(|b| format_error_detail(&b))
                .unwrap_or_default();
            return Err(ModelError::ServerOverloaded {
                status: status.as_u16(),
                detail,
            });
        }
        if !status.is_success() {
            let err_text = resp.text().await.unwrap_or_default();
            return Err(ModelError::Protocol(format!(
                "HTTP {}: {err_text}",
                status.as_u16()
            )));
        }

        let byte_stream = resp.bytes_stream();
        let stream = ResponsesSseStream {
            inner: Box::pin(byte_stream),
            decoder: SseParser::default(),
            pending: Vec::new(),
            pending_calls: HashMap::new(),
            usage: TokenUsage::default(),
            finished: false,
        };

        Ok(Box::pin(stream))
    }
}

struct PartialResponseCall {
    call_id: String,
    name: String,
    args_buf: String,
}

struct ResponsesSseStream {
    inner: Pin<Box<dyn Stream<Item = Result<bytes::Bytes, reqwest::Error>> + Send>>,
    decoder: SseParser,
    pending: Vec<Result<StreamChunk, ModelError>>,
    pending_calls: HashMap<String, PartialResponseCall>,
    usage: TokenUsage,
    finished: bool,
}

impl ResponsesSseStream {
    fn handle_data(&mut self, data: &str) {
        let trimmed = data.trim();
        if trimmed.is_empty() || trimmed == "[DONE]" {
            return;
        }
        let Ok(v) = serde_json::from_str::<Value>(trimmed) else {
            return;
        };

        let event_type = v.get("type").and_then(|t| t.as_str()).unwrap_or("");
        match event_type {
            "response.output_text.delta" => {
                if let Some(delta) = v.get("delta").and_then(|d| d.as_str())
                    && !delta.is_empty()
                {
                    self.pending
                        .push(Ok(StreamChunk::TextDelta(delta.to_string())));
                }
            }
            "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => {
                if let Some(delta) = v.get("delta").and_then(|d| d.as_str())
                    && !delta.is_empty()
                {
                    self.pending
                        .push(Ok(StreamChunk::ReasoningDelta(delta.to_string())));
                }
            }
            "response.output_item.added" => {
                if let Some(item) = v.get("item")
                    && item.get("type").and_then(|t| t.as_str()) == Some("function_call")
                {
                    let item_id = item
                        .get("id")
                        .and_then(|s| s.as_str())
                        .unwrap_or_default()
                        .to_string();
                    let call_id = item
                        .get("call_id")
                        .and_then(|s| s.as_str())
                        .unwrap_or(&item_id)
                        .to_string();
                    let name = item
                        .get("name")
                        .and_then(|s| s.as_str())
                        .unwrap_or_default()
                        .to_string();
                    if !item_id.is_empty() {
                        self.pending_calls.insert(
                            item_id,
                            PartialResponseCall {
                                call_id,
                                name,
                                args_buf: String::new(),
                            },
                        );
                    }
                }
            }
            "response.function_call_arguments.delta" => {
                if let Some(item_id) = v.get("item_id").and_then(|s| s.as_str())
                    && let Some(delta) = v.get("delta").and_then(|s| s.as_str())
                    && let Some(call) = self.pending_calls.get_mut(item_id)
                {
                    call.args_buf.push_str(delta);
                }
            }
            "response.output_item.done" => {
                if let Some(item) = v.get("item")
                    && item.get("type").and_then(|t| t.as_str()) == Some("function_call")
                {
                    let item_id = item.get("id").and_then(|s| s.as_str()).unwrap_or_default();
                    let removed = self.pending_calls.remove(item_id);
                    let call_id = item
                        .get("call_id")
                        .and_then(|s| s.as_str())
                        .map(str::to_string)
                        .or_else(|| removed.as_ref().map(|r| r.call_id.clone()))
                        .unwrap_or_else(|| item_id.to_string());
                    let name = item
                        .get("name")
                        .and_then(|s| s.as_str())
                        .map(str::to_string)
                        .or_else(|| removed.as_ref().map(|r| r.name.clone()))
                        .unwrap_or_default();
                    let raw_args = item
                        .get("arguments")
                        .and_then(|s| s.as_str())
                        .map(str::to_string)
                        .or_else(|| removed.map(|r| r.args_buf))
                        .unwrap_or_else(|| "{}".to_string());
                    let arguments = crate::json_repair::parse_tool_arguments(&raw_args);
                    if !name.is_empty() {
                        self.pending
                            .push(Ok(StreamChunk::ToolCallCompleted(ToolCall {
                                id: call_id,
                                name,
                                arguments,
                            })));
                    }
                }
            }
            "response.completed" | "response.incomplete" => {
                if let Some(usage) = v.pointer("/response/usage") {
                    self.usage.prompt_tokens = usage
                        .get("input_tokens")
                        .and_then(|n| n.as_u64())
                        .unwrap_or(0);
                    self.usage.completion_tokens = usage
                        .get("output_tokens")
                        .and_then(|n| n.as_u64())
                        .unwrap_or(0);
                    self.usage.cache_hit_tokens = usage
                        .pointer("/input_tokens_details/cached_tokens")
                        .and_then(|n| n.as_u64())
                        .unwrap_or(0);
                }
                let is_incomplete = event_type == "response.incomplete"
                    || v.pointer("/response/status").and_then(|s| s.as_str()) == Some("incomplete");
                if is_incomplete {
                    self.pending_calls.clear();
                    let reason = v
                        .pointer("/response/incomplete_details/reason")
                        .and_then(|r| r.as_str())
                        .unwrap_or("max_output_tokens")
                        .to_string();
                    self.pending.push(Ok(StreamChunk::Truncated(reason)));
                }
                if !self.finished {
                    self.finished = true;
                    self.pending.push(Ok(StreamChunk::Done(self.usage.clone())));
                }
            }
            "error" | "response.failed" => {
                let msg = v
                    .pointer("/error/message")
                    .or_else(|| v.pointer("/response/error/message"))
                    .and_then(|m| m.as_str())
                    .unwrap_or("Responses API error");
                self.pending
                    .push(Err(ModelError::Protocol(msg.to_string())));
            }
            _ => {}
        }
    }
}

impl Stream for ResponsesSseStream {
    type Item = Result<StreamChunk, ModelError>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        loop {
            if !self.pending.is_empty() {
                return Poll::Ready(Some(self.pending.remove(0)));
            }
            if self.finished {
                return Poll::Ready(None);
            }

            match self.inner.as_mut().poll_next_unpin(cx) {
                Poll::Ready(Some(Ok(bytes))) => {
                    let events = self.decoder.push(&bytes);
                    for ev in events {
                        self.handle_data(&ev.data);
                    }
                }
                Poll::Ready(Some(Err(e))) => {
                    self.finished = true;
                    return Poll::Ready(Some(Err(ModelError::Transport(e.to_string()))));
                }
                Poll::Ready(None) => {
                    for ev in self.decoder.push(b"\n\n") {
                        self.handle_data(&ev.data);
                    }
                    if !self.finished {
                        self.finished = true;
                        let usage = self.usage.clone();
                        self.pending.push(Ok(StreamChunk::Done(usage)));
                    }
                }
                Poll::Pending => return Poll::Pending,
            }
        }
    }
}
