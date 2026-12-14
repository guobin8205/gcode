use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use anyhow::{Context, Result};

use crate::state_file::atomic_write;
pub use gcode_protocol::paths::is_project_trusted;
use gcode_protocol::paths::project_trust_location;

/// 授予或撤销工作区信任。仅在用户显式确认后调用。
pub fn set_project_trusted(workspace: &Path, trusted: bool) -> Result<()> {
    let home = gcode_protocol::gcode_home_dir().context("未配置 gcode 用户目录")?;
    write_trust(workspace, &home, trusted)
}

fn write_trust(workspace: &Path, home: &Path, trusted: bool) -> Result<()> {
    if trusted {
        fs::create_dir_all(home)?;
    } else if !home.try_exists()? {
        return Ok(());
    }
    let (path, identity) = project_trust_location(workspace, home)?;
    if trusted {
        atomic_write(&path, &serde_json::to_vec(&identity)?)?;
    } else if let Err(error) = fs::remove_file(path)
        && error.kind() != ErrorKind::NotFound
    {
        return Err(error.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state_file::test_dir;

    #[test]
    fn trust_is_explicit_workspace_specific_and_revocable() {
        let workspace = test_dir();
        let other = test_dir();
        let home = test_dir();
        assert!(!gcode_protocol::paths::read_project_trust(
            &workspace, &home
        ));
        assert!(write_trust(&workspace, &workspace, true).is_err());
        write_trust(&workspace, &home, true).unwrap();
        assert!(gcode_protocol::paths::read_project_trust(
            &workspace.join("."),
            &home
        ));
        assert!(!gcode_protocol::paths::read_project_trust(&other, &home));
        write_trust(&workspace, &home, false).unwrap();
        assert!(!gcode_protocol::paths::read_project_trust(
            &workspace, &home
        ));
    }
}
