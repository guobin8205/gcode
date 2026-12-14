pub mod automation;
pub mod fs;
pub mod hashline;
pub mod registry;
pub mod session_search;
pub mod shell;
pub mod skills;
pub mod todo;
pub mod web;

use std::sync::Arc;

pub use automation::{
    AutomationRunRecord, AutomationStore, AutomationTask, AutomationTool, UpsertAutomationReq,
    compute_next_run_ms,
};
pub use fs::edit::EditFileTool;
pub use fs::list::ListDirTool;
pub use fs::read::ReadFileTool;
pub use fs::search::{GlobTool, GrepTool};
pub use fs::view_image::ViewImageTool;
pub use fs::view_video::ViewVideoTool;
pub use fs::write::WriteFileTool;
pub use hashline::{HashlineAnchor, HashlineError, apply_hashline_replace, format_with_hashlines};
pub use registry::{Tool, ToolContext, ToolOutput, ToolRegistry};
pub use session_search::SessionSearchTool;
pub use shell::{BgTaskTool, ShellTool};
pub use skills::{
    SkillMeta, discover_skills, format_skills_prompt, match_skills_for_turn,
    upsert_skill_with_audit,
};
pub use todo::{TodoItem, TodoTool};
pub use web::{FetchedWebPage, WebFetchTool, WebSearchTool, fetch_public_web};

/// 构建包含核心编码工具的默认确定性注册表（13 个常驻核心工具）。
pub fn default_core_registry() -> ToolRegistry {
    let mut reg = ToolRegistry::default();
    reg.register(Arc::new(ReadFileTool));
    reg.register(Arc::new(ViewImageTool));
    reg.register(Arc::new(ViewVideoTool));
    reg.register(Arc::new(EditFileTool));
    reg.register(Arc::new(WriteFileTool));
    reg.register(Arc::new(ListDirTool));
    reg.register(Arc::new(GrepTool));
    reg.register(Arc::new(GlobTool));
    reg.register(Arc::new(SessionSearchTool));
    reg.register(Arc::new(ShellTool));
    reg.register(Arc::new(BgTaskTool));
    reg.register(Arc::new(TodoTool));
    reg.register(Arc::new(AutomationTool));
    reg.register(Arc::new(WebFetchTool));
    reg.register(Arc::new(WebSearchTool::default()));
    reg
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn core_tools_read_edit_and_grep_work_end_to_end() {
        let dir = std::env::temp_dir().join(format!("gcode_tools_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let reg = default_core_registry();
        let ctx = ToolContext {
            workspace_root: dir.clone(),
            call_id: "c1".to_string(),
        };

        let write_res = reg
            .get("write_file")
            .unwrap()
            .execute(
                ctx.clone(),
                json!({"path": "hello.rs", "content": "fn main() {\n    let x = 1;\n}\n"}),
            )
            .await;
        assert!(!write_res.is_error);

        let read_res = reg
            .get("read_file")
            .unwrap()
            .execute(ctx.clone(), json!({"path": "hello.rs"}))
            .await;
        assert!(!read_res.is_error);
        let line2_anchor = read_res
            .content
            .lines()
            .find(|l| l.starts_with("2:"))
            .unwrap()
            .split('|')
            .next()
            .unwrap()
            .to_string();

        let edit_res = reg
            .get("edit_file")
            .unwrap()
            .execute(
                ctx.clone(),
                json!({"path": "hello.rs", "start_anchor": line2_anchor, "new_content": "    let x = 42;"}),
            )
            .await;
        assert!(!edit_res.is_error);

        let grep_res = reg
            .get("grep")
            .unwrap()
            .execute(ctx, json!({"pattern": "42"}))
            .await;
        assert!(!grep_res.is_error);
        assert!(grep_res.content.contains("hello.rs:2:"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
