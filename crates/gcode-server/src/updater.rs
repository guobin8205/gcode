use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const REPO_SLUG: &str = "guobin8205/gcode";
pub const RELEASES_PAGE_URL: &str = "https://github.com/guobin8205/gcode/releases";

#[derive(Debug, Clone, Serialize)]
pub struct UpdateCheckDto {
    pub current_version: String,
    pub latest_version: Option<String>,
    pub has_update: bool,
    pub release_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub release_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub release_notes: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub published_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub download_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub asset_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub asset_size: Option<u64>,
    pub can_self_update: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GhRelease {
    tag_name: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    html_url: Option<String>,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(Debug, Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
}

/// 将 `v0.2.1` / `0.2.1-beta` 规范化为 `(major, minor, patch)` 三元组比较。
pub fn parse_semver(raw: &str) -> Option<(u64, u64, u64)> {
    let cleaned = raw.trim().trim_start_matches(['v', 'V']);
    let core = cleaned.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    let patch = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    Some((major, minor, patch))
}

pub fn is_newer_version(current: &str, latest: &str) -> bool {
    match (parse_semver(current), parse_semver(latest)) {
        (Some(c), Some(l)) => l > c,
        _ => latest.trim().trim_start_matches(['v', 'V']) != current.trim(),
    }
}

fn pick_desktop_asset(assets: &[GhAsset]) -> Option<&GhAsset> {
    if cfg!(windows) {
        assets
            .iter()
            .find(|a| a.name.eq_ignore_ascii_case("gcode-desktop-windows-x64.exe"))
            .or_else(|| {
                assets.iter().find(|a| {
                    let low = a.name.to_ascii_lowercase();
                    low.contains("gcode-desktop") && low.ends_with(".exe")
                })
            })
            .or_else(|| {
                assets.iter().find(|a| {
                    let low = a.name.to_ascii_lowercase();
                    low.contains("windows") && low.ends_with(".zip")
                })
            })
    } else {
        assets.first()
    }
}

fn build_http_client(timeout_secs: u64) -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(timeout_secs))
        .user_agent(format!("gcode/{CURRENT_VERSION}"))
        .build()
        .context("初始化 HTTP 客户端失败")
}

pub async fn check_for_updates() -> UpdateCheckDto {
    let api_url = format!("https://api.github.com/repos/{REPO_SLUG}/releases/latest");
    let base = UpdateCheckDto {
        current_version: CURRENT_VERSION.to_string(),
        latest_version: None,
        has_update: false,
        release_url: RELEASES_PAGE_URL.to_string(),
        release_name: None,
        release_notes: None,
        published_at: None,
        download_url: None,
        asset_name: None,
        asset_size: None,
        can_self_update: false,
        error: None,
    };

    let client = match build_http_client(10) {
        Ok(c) => c,
        Err(e) => {
            return UpdateCheckDto {
                error: Some(e.to_string()),
                ..base
            };
        }
    };

    let resp = match client
        .get(&api_url)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => {
            return UpdateCheckDto {
                error: Some(format!("连接 GitHub Releases 失败: {e}")),
                ..base
            };
        }
    };

    if resp.status() == reqwest::StatusCode::NOT_FOUND {
        return UpdateCheckDto {
            error: Some("仓库尚未发布任何 Release 版本".to_string()),
            ..base
        };
    }

    if resp.status() == reqwest::StatusCode::FORBIDDEN
        || resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS
    {
        // 公司共享公网 IP 常触发 GitHub API 匿名限流（60次/小时），自动回退到免限流的 releases/latest 重定向探测
        if let Some(fallback) = check_via_latest_redirect(&client).await {
            return fallback;
        }
    }

    if !resp.status().is_success() {
        return UpdateCheckDto {
            error: Some(format!("GitHub API 返回 HTTP {}", resp.status().as_u16())),
            ..base
        };
    }

    let rel: GhRelease = match resp.json().await {
        Ok(r) => r,
        Err(e) => {
            return UpdateCheckDto {
                error: Some(format!("解析 Release 数据失败: {e}")),
                ..base
            };
        }
    };

    let latest_clean = rel
        .tag_name
        .trim()
        .trim_start_matches(['v', 'V'])
        .to_string();
    let has_update = is_newer_version(CURRENT_VERSION, &latest_clean);
    let asset = pick_desktop_asset(&rel.assets);
    let can_self_update = cfg!(windows)
        && has_update
        && asset
            .map(|a| a.name.to_ascii_lowercase().ends_with(".exe"))
            .unwrap_or(false);

    UpdateCheckDto {
        current_version: CURRENT_VERSION.to_string(),
        latest_version: Some(latest_clean),
        has_update,
        release_url: rel
            .html_url
            .unwrap_or_else(|| RELEASES_PAGE_URL.to_string()),
        release_name: rel.name,
        release_notes: rel.body,
        published_at: rel.published_at,
        download_url: asset.map(|a| a.browser_download_url.clone()),
        asset_name: asset.map(|a| a.name.clone()),
        asset_size: asset.map(|a| a.size),
        can_self_update,
        error: None,
    }
}

async fn check_via_latest_redirect(client: &reqwest::Client) -> Option<UpdateCheckDto> {
    let latest_url = format!("{RELEASES_PAGE_URL}/latest");
    let resp = client.get(&latest_url).send().await.ok()?;
    let final_url = resp.url().as_str().to_string();
    let tag = final_url
        .split("/releases/tag/")
        .nth(1)?
        .split(['?', '#'])
        .next()?
        .to_string();
    if tag.trim().is_empty() {
        return None;
    }
    let latest_clean = tag.trim().trim_start_matches(['v', 'V']).to_string();
    let has_update = is_newer_version(CURRENT_VERSION, &latest_clean);
    let download_url = if cfg!(windows) {
        Some(format!(
            "{RELEASES_PAGE_URL}/download/{tag}/gcode-desktop-windows-x64.exe"
        ))
    } else {
        None
    };
    Some(UpdateCheckDto {
        current_version: CURRENT_VERSION.to_string(),
        latest_version: Some(latest_clean),
        has_update,
        release_url: final_url,
        release_name: Some(format!("gcode {tag}")),
        release_notes: None,
        published_at: None,
        download_url,
        asset_name: if cfg!(windows) {
            Some("gcode-desktop-windows-x64.exe".to_string())
        } else {
            None
        },
        asset_size: None,
        can_self_update: cfg!(windows) && has_update,
        error: None,
    })
}

/// 下载新版 `gcode-desktop.exe` 并通过独立 PowerShell 脚本原子替换、自动重启客户端。
pub async fn download_and_apply_update(download_url: Option<String>) -> Result<serde_json::Value> {
    if !cfg!(windows) {
        return Err(anyhow!(
            "当前仅 Windows 桌面端支持一键热升级，请前往 Releases 页面手动更新"
        ));
    }

    let url = match download_url.filter(|u| !u.trim().is_empty()) {
        Some(u) => u,
        None => {
            let check = check_for_updates().await;
            if !check.has_update {
                return Err(anyhow!("当前已是最新版本 (v{CURRENT_VERSION})"));
            }
            check
                .download_url
                .ok_or_else(|| anyhow!("最新 Release 未包含可热升级的 Windows .exe 成品"))?
        }
    };

    if !url.starts_with("https://github.com/")
        && !url.starts_with("https://objects.githubusercontent.com/")
        && !url.starts_with("https://release-assets.githubusercontent.com/")
    {
        return Err(anyhow!("仅允许从 GitHub Releases 官方域名下载更新包"));
    }

    let current_exe = std::env::current_exe().context("无法定位当前可执行文件路径")?;
    let exe_dir = current_exe
        .parent()
        .ok_or_else(|| anyhow!("无法定位可执行文件所在目录"))?;
    let staged_exe = exe_dir.join("gcode-desktop.new.exe");
    let backup_exe = exe_dir.join("gcode-desktop.bak.exe");

    let client = build_http_client(180)?;
    let resp = client.get(&url).send().await.context("下载新版本失败")?;
    if !resp.status().is_success() {
        return Err(anyhow!("下载失败，HTTP {}", resp.status().as_u16()));
    }
    let bytes = resp.bytes().await.context("读取更新包数据失败")?;
    if bytes.len() < 1024 * 256 || &bytes[..2] != b"MZ" {
        return Err(anyhow!(
            "下载的文件不是有效的 Windows 可执行程序（PE 校验失败）"
        ));
    }

    fs::write(&staged_exe, &bytes)
        .with_context(|| format!("写入临时更新文件失败: {}", staged_exe.display()))?;

    spawn_windows_self_replace(&current_exe, &staged_exe, &backup_exe)?;

    // 延迟 400ms 退出当前进程，让 HTTP 响应先发回前端
    tokio::spawn(async {
        tokio::time::sleep(Duration::from_millis(400)).await;
        std::process::exit(0);
    });

    Ok(serde_json::json!({
        "ok": true,
        "restarting": true,
        "bytes": bytes.len(),
        "message": "新版本已下载校验完成，正在替换并自动重启 gcode…"
    }))
}

fn spawn_windows_self_replace(
    current_exe: &Path,
    staged_exe: &Path,
    backup_exe: &Path,
) -> Result<()> {
    let script_path =
        std::env::temp_dir().join(format!("gcode_self_update_{}.ps1", std::process::id()));
    let cur = current_exe.display().to_string().replace('\'', "''");
    let stg = staged_exe.display().to_string().replace('\'', "''");
    let bak = backup_exe.display().to_string().replace('\'', "''");
    let pid = std::process::id();

    let script = format!(
        r#"$ErrorActionPreference = 'SilentlyContinue'
$cur = '{cur}'
$stg = '{stg}'
$bak = '{bak}'
for ($i = 0; $i -lt 40; $i++) {{
    if (-not (Get-Process -Id {pid} -ErrorAction SilentlyContinue)) {{ break }}
    Start-Sleep -Milliseconds 250
}}
Start-Sleep -Milliseconds 300
if (Test-Path $bak) {{ Remove-Item -Force $bak }}
if (Test-Path $cur) {{ Move-Item -Force $cur $bak }}
Move-Item -Force $stg $cur
if (Test-Path $cur) {{
    Start-Process -FilePath $cur
}} elseif (Test-Path $bak) {{
    Move-Item -Force $bak $cur
    Start-Process -FilePath $cur
}}
Remove-Item -Force $MyInvocation.MyCommand.Path
"#
    );

    fs::write(&script_path, script).context("写入自更新脚本失败")?;

    let mut cmd = Command::new("powershell");
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd.args([
        "-NoProfile",
        "-ExecutionPolicy",
        "Bypass",
        "-File",
        &script_path.to_string_lossy(),
    ])
    .spawn()
    .context("启动自更新脚本失败")?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_comparison_handles_v_prefix_and_prerelease() {
        assert_eq!(parse_semver("v0.2.1"), Some((0, 2, 1)));
        assert_eq!(parse_semver("1.10.0-rc1"), Some((1, 10, 0)));
        assert!(is_newer_version("0.1.0", "v0.1.1"));
        assert!(is_newer_version("0.1.0", "0.2.0"));
        assert!(!is_newer_version("0.2.0", "v0.2.0"));
        assert!(!is_newer_version("0.2.0", "v0.1.9"));
    }
}
