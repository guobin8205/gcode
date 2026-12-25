use super::*;
use crate::media::{get_file_preview, get_media, post_attachment};

pub(super) fn router(state: Arc<ServerState>, access_token: String) -> Router {
    Router::new()
        .route(
            "/api/health",
            get(|| async { Json(serde_json::json!({ "ok": true })) }),
        )
        .route("/api/state", get(get_state))
        .route("/api/quota", get(get_quota))
        .route(
            "/api/feishu",
            get(get_feishu_status).post(post_feishu_config),
        )
        .route("/api/feishu/test", post(post_feishu_test))
        .route("/api/prompt", post(post_prompt))
        .route("/api/abort", post(post_abort))
        .route("/api/approval", post(post_approval))
        .route("/api/question", post(post_question))
        .route("/api/settings/model", post(post_model))
        .route("/api/settings/mode", post(post_mode))
        .route("/api/settings/reasoning", post(post_reasoning))
        .route("/api/settings/profiles", post(post_upsert_profile))
        .route("/api/settings/profiles/delete", post(post_delete_profile))
        .route("/api/extensions/toggle", post(post_toggle_extension))
        .route("/api/workspace", post(post_workspace))
        .route("/api/workspace/trust", post(post_workspace_trust))
        .route("/api/workspace/no_project", post(post_no_project))
        .route("/api/projects/create", post(post_create_project))
        .route("/api/projects/remove", post(post_remove_project))
        .route("/api/sessions/new", post(post_new_session))
        .route("/api/sessions/switch", post(post_switch_session))
        .route("/api/sessions/open", post(post_open_session))
        .route("/api/sessions/rename", post(post_rename_session))
        .route("/api/sessions/pin", post(post_pin_session))
        .route("/api/sessions/duplicate", post(post_duplicate_session))
        .route("/api/sessions/delete", post(post_delete_session))
        .route("/api/sessions/export", post(post_export_session))
        .route(
            "/api/automations",
            get(get_automations).post(post_upsert_automation),
        )
        .route("/api/automations/toggle", post(post_toggle_automation))
        .route("/api/automations/delete", post(post_delete_automation))
        .route("/api/automations/run", post(post_run_automation))
        .route("/api/reveal", post(post_reveal_path))
        .route("/api/open_url", post(post_open_url))
        .route("/api/web_preview", get(get_web_preview))
        .route("/api/media", get(get_media))
        .route("/api/file", get(get_file_preview))
        .route(
            "/api/attachments",
            post(post_attachment).layer(DefaultBodyLimit::max(16 * 1024 * 1024)),
        )
        .route("/api/turns/undo", post(post_undo))
        .route("/api/turns/fork", post(post_fork))
        .route("/api/compact", post(post_compact))
        .route("/api/handoff", post(post_handoff))
        .route("/api/memory/inbox", get(get_memory_inbox))
        .route("/api/memory/inbox/action", post(post_memory_inbox_action))
        .route("/api/git/changes", get(get_git_changes))
        .route("/api/runs", get(get_runs))
        .route("/api/runs/create", post(post_create_run))
        .route("/api/runs/{run_id}/tasks", post(post_add_run_tasks))
        .route(
            "/api/runs/{run_id}/tasks/{task_id}/spawn",
            post(post_spawn_run_task),
        )
        .route(
            "/api/runs/{run_id}/tasks/{task_id}/log",
            get(get_run_task_log),
        )
        .route(
            "/api/runs/{run_id}/tasks/{task_id}/diff",
            get(get_run_task_diff),
        )
        .route(
            "/api/runs/{run_id}/tasks/{task_id}/steer",
            post(post_run_task_steer),
        )
        .route(
            "/api/runs/{run_id}/tasks/{task_id}/cancel",
            post(post_run_task_cancel),
        )
        .route(
            "/api/runs/{run_id}/tasks/{task_id}/merge",
            post(post_run_task_merge),
        )
        .route("/api/runs/{run_id}/cleanup", post(post_run_cleanup))
        .route(
            "/api/orchestration/config",
            get(get_orchestration_config).post(post_orchestration_config),
        )
        .route(
            "/api/orchestration/coordinator/exit",
            post(post_exit_coordinator),
        )
        .route("/api/browser/frame", get(get_browser_frame))
        .route("/api/browser/input", post(post_browser_input))
        .route("/api/update/check", get(get_update_check))
        .route("/api/update/apply", post(post_update_apply))
        .route("/ws", get(ws_handler))
        .layer(axum::middleware::from_fn_with_state(
            access_token,
            access::require_access,
        ))
        .layer(access::cors())
        .with_state(state)
}
