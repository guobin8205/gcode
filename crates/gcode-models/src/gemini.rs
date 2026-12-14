use std::collections::{HashMap, VecDeque};
use std::pin::Pin;
use std::task::{Context, Poll};

use async_trait::async_trait;
use futures::Stream;
use gcode_protocol::{ImageAttachment, Role, TokenUsage, ToolCall, read_image_base64};
use reqwest::Client;
use serde_json::{Map, Value, json};

use crate::provider::{
    ModelError, ModelProvider, ModelRequest, ModelStream, ReasoningEffort, StreamChunk,
    format_error_detail, parse_retry_after_secs,
};
use crate::sse::SseParser;

/// Google Gemini 原生协议（`/v1beta/models/{model}:streamGenerateContent?alt=sse`）适配器。
pub struct GeminiProvider {
    client: Client,
    base_url: String,
    api_key: String,
}

impl GeminiProvider {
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

    pub fn build_stream_url(&self, model_id: &str) -> String {
        let model = model_id
            .trim()
            .strip_prefix("models/")
            .unwrap_or(model_id.trim());
        let base = self.base_url.trim_end_matches('/');
        if base.ends_with("/models") {
            format!("{base}/{model}:streamGenerateContent?alt=sse")
        } else if base.ends_with("/v1beta") || base.ends_with("/v1") {
            format!("{base}/models/{model}:streamGenerateContent?alt=sse")
        } else {
            format!("{base}/v1beta/models/{model}:streamGenerateContent?alt=sse")
        }
    }

    pub fn build_request_body(&self, request: &ModelRequest) -> Value {
        let mut system_parts: Vec<String> = Vec::new();
        let mut call_id_to_name: HashMap<String, String> = HashMap::new();
        let mut contents: Vec<Value> = Vec::new();

        for msg in &request.messages {
            match msg.role {
                Role::System => {
                    if !msg.content.trim().is_empty() {
                        system_parts.push(msg.content.clone());
                    }
                }
                Role::User => {
                    let mut parts = Vec::new();
                    if !msg.content.is_empty() {
                        parts.push(json!({ "text": msg.content }));
                    }
                    append_inline_images(&mut parts, &msg.images);
                    if !parts.is_empty() {
                        push_or_merge_content(&mut contents, "user", parts);
                    }
                }
                Role::Assistant => {
                    let mut parts = Vec::new();
                    if !msg.content.is_empty() {
                        parts.push(json!({ "text": msg.content }));
                    }
                    for tc in &msg.tool_calls {
                        call_id_to_name.insert(tc.id.clone(), tc.name.clone());
                        let args = if tc.arguments.is_object() {
                            tc.arguments.clone()
                        } else {
                            json!({})
                        };
                        parts.push(json!({
                            "functionCall": {
                                "name": tc.name,
                                "args": args,
                            }
                        }));
                    }
                    if !parts.is_empty() {
                        push_or_merge_content(&mut contents, "model", parts);
                    }
                }
                Role::Tool => {
                    let tool_name = msg
                        .tool_call_id
                        .as_deref()
                        .and_then(|id| call_id_to_name.get(id))
                        .cloned()
                        .unwrap_or_else(|| "tool".to_string());
                    let mut parts = vec![json!({
                        "functionResponse": {
                            "name": tool_name,
                            "response": {
                                "result": msg.content,
                            }
                        }
                    })];
                    append_inline_images(&mut parts, &msg.images);
                    push_or_merge_content(&mut contents, "user", parts);
                }
            }
        }

        let mut body = json!({
            "contents": contents,
        });

        if !system_parts.is_empty() {
            body["systemInstruction"] = json!({
                "parts": [{ "text": system_parts.join("\n\n") }]
            });
        }

        if !request.tools.is_empty() {
            let decls: Vec<Value> = request
                .tools
                .iter()
                .map(|t| {
                    let raw_params = Value::Object(
                        t.parameters
                            .iter()
                            .map(|(k, v)| (k.clone(), v.clone()))
                            .collect(),
                    );
                    json!({
                        "name": t.name,
                        "description": t.description,
                        "parameters": sanitize_gemini_schema(raw_params),
                    })
                })
                .collect();
            body["tools"] = json!([{ "functionDeclarations": decls }]);
        }

        let mut gen_cfg = Map::new();
        if supports_gemini_thinking(&request.model_id) {
            let mut thinking = Map::new();
            match request.reasoning_effort {
                Some(ReasoningEffort::Off) => {
                    thinking.insert("thinkingBudget".to_string(), json!(0));
                }
                Some(ReasoningEffort::Low) => {
                    thinking.insert("includeThoughts".to_string(), json!(true));
                    thinking.insert("thinkingBudget".to_string(), json!(1024));
                }
                Some(ReasoningEffort::Medium) => {
                    thinking.insert("includeThoughts".to_string(), json!(true));
                    thinking.insert("thinkingBudget".to_string(), json!(4096));
                }
                Some(ReasoningEffort::High) => {
                    thinking.insert("includeThoughts".to_string(), json!(true));
                    thinking.insert("thinkingBudget".to_string(), json!(16384));
                }
                Some(ReasoningEffort::Auto) | None => {
                    thinking.insert("includeThoughts".to_string(), json!(true));
                }
            }
            gen_cfg.insert("thinkingConfig".to_string(), Value::Object(thinking));
        }
        if !gen_cfg.is_empty() {
            body["generationConfig"] = Value::Object(gen_cfg);
        }

        body
    }
}

fn supports_gemini_thinking(model_id: &str) -> bool {
    let m = model_id.to_lowercase();
    m.contains("2.5") || m.contains("gemini-3") || m.contains("thinking")
}

fn append_inline_images(parts: &mut Vec<Value>, images: &[ImageAttachment]) {
    for img in images {
        if let Ok((mime, b64)) = read_image_base64(&img.path, &img.mime_type) {
            parts.push(json!({
                "inlineData": {
                    "mimeType": mime,
                    "data": b64,
                }
            }));
        }
    }
}

/// Gemini 要求 `contents` 中连续相同角色的消息合并为同一条（尤其是多个并行工具的 `functionResponse`）。
fn push_or_merge_content(contents: &mut Vec<Value>, role: &str, mut parts: Vec<Value>) {
    if let Some(last) = contents.last_mut()
        && last.get("role").and_then(Value::as_str) == Some(role)
        && let Some(existing_parts) = last.get_mut("parts").and_then(Value::as_array_mut)
    {
        existing_parts.append(&mut parts);
        return;
    }
    contents.push(json!({
        "role": role,
        "parts": parts,
    }));
}

/// 递归清洗 JSON Schema，移除 Gemini `functionDeclarations.parameters` 不接受的关键字。
fn sanitize_gemini_schema(val: Value) -> Value {
    match val {
        Value::Object(map) => {
            let mut out = Map::new();
            for (k, v) in map {
                if matches!(
                    k.as_str(),
                    "$schema"
                        | "additionalProperties"
                        | "default"
                        | "const"
                        | "exclusiveMinimum"
                        | "exclusiveMaximum"
                        | "title"
                        | "$defs"
                        | "definitions"
                ) {
                    continue;
                }
                out.insert(k, sanitize_gemini_schema(v));
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(arr.into_iter().map(sanitize_gemini_schema).collect()),
        other => other,
    }
}

#[async_trait]
impl ModelProvider for GeminiProvider {
    async fn stream_chat(&self, request: ModelRequest) -> Result<ModelStream, ModelError> {
        let url = self.build_stream_url(&request.model_id);
        let body = self.build_request_body(&request);

        let mut req_builder = self
            .client
            .post(&url)
            .header("Content-Type", "application/json")
            .header("Accept", "text/event-stream");
        if !self.api_key.trim().is_empty() {
            req_builder = req_builder.header("x-goog-api-key", &self.api_key);
        }

        let resp = req_builder
            .json(&body)
            .send()
            .await
            .map_err(|e| ModelError::Transport(e.to_string()))?;

        let status = resp.status();
        if !status.is_success() {
            let retry_after = parse_retry_after_secs(resp.headers());
            let err_body = resp.text().await.unwrap_or_default();
            let detail = format_error_detail(&err_body);
            let code = status.as_u16();
            if code == 429 {
                return Err(ModelError::RateLimited {
                    retry_after_secs: retry_after,
                    detail,
                });
            }
            if code >= 500 || code == 408 {
                return Err(ModelError::ServerOverloaded {
                    status: code,
                    detail,
                });
            }
            return Err(ModelError::Protocol(format!("HTTP {code}{detail}")));
        }

        let byte_stream = resp.bytes_stream();
        let stream = GeminiSseStream {
            inner: Box::pin(byte_stream),
            parser: SseParser::default(),
            pending: VecDeque::new(),
            last_usage: TokenUsage::default(),
            call_seq: 0,
            finished: false,
        };
        Ok(Box::pin(stream))
    }
}

struct GeminiSseStream {
    inner: Pin<Box<dyn Stream<Item = Result<bytes::Bytes, reqwest::Error>> + Send>>,
    parser: SseParser,
    pending: VecDeque<Result<StreamChunk, ModelError>>,
    last_usage: TokenUsage,
    call_seq: u64,
    finished: bool,
}

impl GeminiSseStream {
    fn handle_event_data(&mut self, data: &str) {
        let trimmed = data.trim();
        if trimmed.is_empty() || trimmed == "[DONE]" {
            return;
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            return;
        };

        if let Some(err) = val.get("error") {
            let msg = err
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("Gemini stream error")
                .to_string();
            self.pending.push_back(Err(ModelError::Protocol(msg)));
            return;
        }

        if let Some(cand) = val
            .get("candidates")
            .and_then(Value::as_array)
            .and_then(|c| c.first())
        {
            if let Some(parts) = cand
                .get("content")
                .and_then(|c| c.get("parts"))
                .and_then(Value::as_array)
            {
                for part in parts {
                    let is_thought = part
                        .get("thought")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    if let Some(text) = part.get("text").and_then(Value::as_str)
                        && !text.is_empty()
                    {
                        if is_thought {
                            self.pending
                                .push_back(Ok(StreamChunk::ReasoningDelta(text.to_string())));
                        } else {
                            self.pending
                                .push_back(Ok(StreamChunk::TextDelta(text.to_string())));
                        }
                    }
                    if let Some(fc) = part.get("functionCall")
                        && let Some(name) = fc.get("name").and_then(Value::as_str)
                    {
                        self.call_seq += 1;
                        let id = fc
                            .get("id")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                            .unwrap_or_else(|| format!("gemini_call_{}", self.call_seq));
                        let arguments = fc.get("args").cloned().unwrap_or_else(|| json!({}));
                        self.pending
                            .push_back(Ok(StreamChunk::ToolCallCompleted(ToolCall {
                                id,
                                name: name.to_string(),
                                arguments,
                            })));
                    }
                }
            }
            if cand.get("finishReason").and_then(Value::as_str) == Some("MAX_TOKENS") {
                self.pending
                    .push_back(Ok(StreamChunk::Truncated("MAX_TOKENS".to_string())));
            }
        }

        if let Some(um) = val.get("usageMetadata") {
            let prompt_tokens = um
                .get("promptTokenCount")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let candidates = um
                .get("candidatesTokenCount")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let thoughts = um
                .get("thoughtsTokenCount")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let cache_hit_tokens = um
                .get("cachedContentTokenCount")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            if prompt_tokens > 0 || candidates > 0 || thoughts > 0 {
                self.last_usage = TokenUsage {
                    prompt_tokens,
                    completion_tokens: candidates + thoughts,
                    cache_hit_tokens,
                    cache_miss_tokens: prompt_tokens.saturating_sub(cache_hit_tokens),
                };
            }
        }
    }
}

impl Stream for GeminiSseStream {
    type Item = Result<StreamChunk, ModelError>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        loop {
            if let Some(item) = self.pending.pop_front() {
                return Poll::Ready(Some(item));
            }
            if self.finished {
                return Poll::Ready(None);
            }

            match self.inner.as_mut().poll_next(cx) {
                Poll::Ready(Some(Ok(bytes))) => {
                    let events = self.parser.push(&bytes);
                    for ev in events {
                        self.handle_event_data(&ev.data);
                    }
                }
                Poll::Ready(Some(Err(e))) => {
                    self.finished = true;
                    return Poll::Ready(Some(Err(ModelError::Transport(e.to_string()))));
                }
                Poll::Ready(None) => {
                    for ev in self.parser.finish() {
                        self.handle_event_data(&ev.data);
                    }
                    self.finished = true;
                    let usage = self.last_usage.clone();
                    self.pending.push_back(Ok(StreamChunk::Done(usage)));
                }
                Poll::Pending => return Poll::Pending,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::{StreamExt, stream};
    use gcode_protocol::{Message, ToolDefinition};
    use std::collections::BTreeMap;

    #[test]
    fn builds_stream_url_for_various_base_formats() {
        let p1 = GeminiProvider::new("https://generativelanguage.googleapis.com", "k");
        assert_eq!(
            p1.build_stream_url("gemini-2.5-pro"),
            "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-pro:streamGenerateContent?alt=sse"
        );
        let p2 = GeminiProvider::new("https://generativelanguage.googleapis.com/v1beta/", "k");
        assert_eq!(
            p2.build_stream_url("models/gemini-2.5-flash"),
            "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-flash:streamGenerateContent?alt=sse"
        );
    }

    #[test]
    fn builds_request_with_system_merged_tools_and_sanitized_schema() {
        let p = GeminiProvider::new("https://generativelanguage.googleapis.com/v1beta", "k");
        let mut params = BTreeMap::new();
        params.insert("type".into(), json!("object"));
        params.insert("additionalProperties".into(), json!(false));
        params.insert(
            "properties".into(),
            json!({
                "path": { "type": "string", "default": "." }
            }),
        );
        let req = ModelRequest {
            model_id: "gemini-2.5-pro".into(),
            messages: vec![
                Message {
                    role: Role::System,
                    content: "You are helpful.".into(),
                    reasoning_content: None,
                    anthropic_blocks: vec![],
                    tool_calls: vec![],
                    tool_call_id: None,
                    images: vec![],
                },
                Message {
                    role: Role::User,
                    content: "List files".into(),
                    reasoning_content: None,
                    anthropic_blocks: vec![],
                    tool_calls: vec![],
                    tool_call_id: None,
                    images: vec![],
                },
                Message {
                    role: Role::Assistant,
                    content: "".into(),
                    reasoning_content: None,
                    anthropic_blocks: vec![],
                    tool_calls: vec![
                        ToolCall {
                            id: "c1".into(),
                            name: "list_dir".into(),
                            arguments: json!({"path": "."}),
                        },
                        ToolCall {
                            id: "c2".into(),
                            name: "read_file".into(),
                            arguments: json!({"path": "a.rs"}),
                        },
                    ],
                    tool_call_id: None,
                    images: vec![],
                },
                Message {
                    role: Role::Tool,
                    content: "a.rs".into(),
                    reasoning_content: None,
                    anthropic_blocks: vec![],
                    tool_calls: vec![],
                    tool_call_id: Some("c1".into()),
                    images: vec![],
                },
                Message {
                    role: Role::Tool,
                    content: "fn main() {}".into(),
                    reasoning_content: None,
                    anthropic_blocks: vec![],
                    tool_calls: vec![],
                    tool_call_id: Some("c2".into()),
                    images: vec![],
                },
            ],
            tools: vec![ToolDefinition {
                name: "list_dir".into(),
                description: "List directory".into(),
                parameters: params,
            }],
            reasoning_effort: Some(ReasoningEffort::Medium),
        };

        let body = p.build_request_body(&req);
        assert_eq!(
            body["systemInstruction"]["parts"][0]["text"],
            "You are helpful."
        );
        // 两条连续 Tool 应合并为一个 user content
        let contents = body["contents"].as_array().unwrap();
        assert_eq!(contents.len(), 3);
        assert_eq!(contents[2]["role"], "user");
        let tool_parts = contents[2]["parts"].as_array().unwrap();
        assert_eq!(tool_parts.len(), 2);
        assert_eq!(tool_parts[0]["functionResponse"]["name"], "list_dir");
        assert_eq!(tool_parts[1]["functionResponse"]["name"], "read_file");

        // additionalProperties 与 default 应被清洗
        let schema = &body["tools"][0]["functionDeclarations"][0]["parameters"];
        assert!(schema.get("additionalProperties").is_none());
        assert!(schema["properties"]["path"].get("default").is_none());
        assert_eq!(
            body["generationConfig"]["thinkingConfig"]["thinkingBudget"],
            4096
        );
    }

    #[tokio::test]
    async fn parses_gemini_sse_thoughts_text_function_calls_and_usage() {
        let chunks = vec![
            Ok(bytes::Bytes::from(
                "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"thinking...\",\"thought\":true},{\"text\":\"Hello\"}]}}]}\n\n",
            )),
            Ok(bytes::Bytes::from(
                "data: {\"candidates\":[{\"content\":{\"parts\":[{\"functionCall\":{\"name\":\"read_file\",\"args\":{\"path\":\"README.md\"}}}]}}],\"usageMetadata\":{\"promptTokenCount\":120,\"candidatesTokenCount\":30,\"thoughtsTokenCount\":15,\"cachedContentTokenCount\":60}}\n\n",
            )),
        ];
        let mut s = GeminiSseStream {
            inner: Box::pin(stream::iter(chunks)),
            parser: SseParser::default(),
            pending: VecDeque::new(),
            last_usage: TokenUsage::default(),
            call_seq: 0,
            finished: false,
        };

        let mut got_thought = String::new();
        let mut got_text = String::new();
        let mut got_calls = Vec::new();
        let mut got_usage = None;

        while let Some(item) = s.next().await {
            match item.unwrap() {
                StreamChunk::ReasoningDelta(t) => got_thought.push_str(&t),
                StreamChunk::TextDelta(t) => got_text.push_str(&t),
                StreamChunk::ToolCallCompleted(tc) => got_calls.push(tc),
                StreamChunk::Done(u) => got_usage = Some(u),
                _ => {}
            }
        }

        assert_eq!(got_thought, "thinking...");
        assert_eq!(got_text, "Hello");
        assert_eq!(got_calls.len(), 1);
        assert_eq!(got_calls[0].name, "read_file");
        assert_eq!(got_calls[0].arguments["path"], "README.md");
        let u = got_usage.unwrap();
        assert_eq!(u.prompt_tokens, 120);
        assert_eq!(u.completion_tokens, 45);
        assert_eq!(u.cache_hit_tokens, 60);
    }
}
