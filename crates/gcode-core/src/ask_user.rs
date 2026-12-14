use std::sync::Arc;

use async_trait::async_trait;
use gcode_protocol::ToolDefinition;
use gcode_tools::fs::build_object_schema;
use gcode_tools::{Tool, ToolContext, ToolOutput};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::governance::QuestionHandler;

#[derive(Deserialize)]
struct AskUserArgs {
    question: String,
    options: Vec<String>,
}

/// 结构化交互提问工具：当需求存在多种方案或关键歧义时，在终端底部弹出选项菜单让用户直接点选。
pub struct AskUserTool {
    handler: Arc<dyn QuestionHandler>,
}

impl AskUserTool {
    pub fn new(handler: Arc<dyn QuestionHandler>) -> Self {
        Self { handler }
    }
}

#[async_trait]
impl Tool for AskUserTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "ask_user".to_string(),
            description: "当需求有歧义或存在多个技术方案需要用户拍板时，弹出简洁的结构化选择题让用户选择（2~6 个选项）。".to_string(),
            parameters: build_object_schema(
                vec![
                    ("question", json!({ "type": "string", "description": "简明清晰的问题描述" })),
                    (
                        "options",
                        json!({
                            "type": "array",
                            "description": "2 到 6 个清晰互斥的候选方案（推荐方案放第一个）",
                            "items": { "type": "string" }
                        }),
                    ),
                ],
                vec!["question", "options"],
            ),
        }
    }

    async fn execute(&self, ctx: ToolContext, args: Value) -> ToolOutput {
        let parsed: AskUserArgs = match serde_json::from_value(args) {
            Ok(v) => v,
            Err(e) => {
                return ToolOutput {
                    content: format!("ask_user 参数解析失败: {e}"),
                    is_error: true,
                    images: Vec::new(),
                };
            }
        };

        if parsed.options.len() < 2 {
            return ToolOutput {
                content: "ask_user 至少需要提供 2 个候选项".to_string(),
                is_error: true,
                images: Vec::new(),
            };
        }

        let options: Vec<String> = parsed.options.into_iter().take(6).collect();
        match self
            .handler
            .ask(&ctx.call_id, &parsed.question, options)
            .await
        {
            Some(choice) => ToolOutput {
                content: format!("用户选择了：{choice}"),
                is_error: false,
                images: Vec::new(),
            },
            None => ToolOutput {
                content: "用户取消了选择".to_string(),
                is_error: true,
                images: Vec::new(),
            },
        }
    }
}
