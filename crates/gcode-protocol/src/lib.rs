pub mod event;
pub mod media;
pub mod message;
pub mod paths;
pub mod rpc;

pub use event::{EventKind, FeedbackSignal, SessionEvent, TokenUsage};
pub use media::{
    ImageAttachment, MAX_IMAGE_BYTES, decode_base64, encode_base64, image_mime_from_path,
    media_mime_from_path, mime_type_for_image_ext, mime_type_for_media_ext, read_image_base64,
    resolve_media_path,
};
pub use message::{Message, Role, ToolCall, ToolDefinition};
pub use paths::{
    gcode_home_dir, migrate_legacy_workspace_state, workspace_project_key, workspace_sessions_dir,
    workspace_state_dir, workspace_state_dir_with_home,
};
pub use rpc::{ClientCommand, ServerNotification};
