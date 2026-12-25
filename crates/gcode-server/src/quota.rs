use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use chrono::DateTime;
use gcode_models::{list_available_profiles, resolve_profile};
use serde::Serialize;
use serde_json::Value;
use tokio::sync::RwLock;

const CACHE_TTL_MS: u64 = 120_000;

#[derive(Debug, Clone, Serialize)]
pub struct QuotaLimitDto {
    pub label: String,
    pub percentage: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_reset_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reset_text: Option<String>,
    /// `"ok"` | `"warn"` | `"danger"`
    pub level: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct QuotaItemDto {
    pub profile: String,
    /// `"deepseek"` | `"zhipu"` | `"moonshot"`
    pub provider_kind: String,
    /// 紧凑摘要，直接展示在底栏，例如 `"余额 ¥42.50"` 或 `"5h 28% · 周 12%"`
    pub label: String,
    /// `"ok"` | `"warn"` | `"danger"`
    pub level: String,
    /// 悬停与展开详情说明
    pub detail: String,
    #[serde(default)]
    pub limits: Vec<QuotaLimitDto>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub balance: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub currency: Option<String>,
    pub updated_at_ms: u64,
}

struct CachedQuotas {
    fetched_at_ms: u64,
    items: Vec<QuotaItemDto>,
}

pub struct QuotaCache {
    inner: RwLock<Option<CachedQuotas>>,
    client: reqwest::Client,
}

impl Default for QuotaCache {
    fn default() -> Self {
        Self::new()
    }
}

impl QuotaCache {
    pub fn new() -> Self {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(8))
            .build()
            .unwrap_or_default();
        Self {
            inner: RwLock::new(None),
            client,
        }
    }

    pub async fn get_or_refresh(&self, workspace: &Path, force: bool) -> Vec<QuotaItemDto> {
        let now = gcode_tools::automation::now_ms();
        if !force
            && let Some(cached) = self.inner.read().await.as_ref()
            && now.saturating_sub(cached.fetched_at_ms) < CACHE_TTL_MS
        {
            return cached.items.clone();
        }

        let profiles = list_available_profiles(workspace);
        let mut tasks = Vec::new();
        for name in profiles {
            let Ok(cfg) = resolve_profile(workspace, &name) else {
                continue;
            };
            let api_key = cfg.api_key.trim().to_string();
            if api_key.is_empty() {
                continue;
            }
            let base = cfg.base_url.to_lowercase();
            let kind = if base.contains("deepseek.com") {
                "deepseek"
            } else if base.contains("open.bigmodel.cn")
                || base.contains("dev.bigmodel.cn")
                || base.contains("api.z.ai")
            {
                "zhipu"
            } else if base.contains("api.moonshot.cn") || base.contains("api.moonshot.ai") {
                "moonshot"
            } else {
                continue;
            };

            let client = self.client.clone();
            let base_url = cfg.base_url.clone();
            tasks.push(tokio::spawn(async move {
                match kind {
                    "deepseek" => fetch_deepseek_balance(&client, &name, &api_key, now).await,
                    "zhipu" => fetch_zhipu_quota(&client, &name, &base_url, &api_key, now).await,
                    "moonshot" => {
                        fetch_moonshot_balance(&client, &name, &base_url, &api_key, now).await
                    }
                    _ => None,
                }
            }));
        }

        // 并发采集本机外援 CLI 额度：Antigravity (agy usage --json) 与 Codex (~/.codex/sessions)
        tasks.push(tokio::spawn(
            async move { fetch_antigravity_quota(now).await },
        ));
        tasks.push(tokio::spawn(async move { fetch_codex_quota(now).await }));

        let mut items = Vec::new();
        for handle in tasks {
            if let Ok(Some(item)) = handle.await {
                items.push(item);
            }
        }

        *self.inner.write().await = Some(CachedQuotas {
            fetched_at_ms: now,
            items: items.clone(),
        });
        items
    }
}

fn format_reset_countdown(next_reset_ms: u64, now_ms: u64) -> Option<String> {
    if next_reset_ms <= now_ms {
        return None;
    }
    let diff_min = (next_reset_ms - now_ms) / 60_000;
    let rh = diff_min / 60;
    let rm = diff_min % 60;
    if rh >= 24 {
        Some(format!("{}d{}h后重置", rh / 24, rh % 24))
    } else if rh >= 1 {
        Some(format!("{rh}h{rm}m后重置"))
    } else {
        Some(format!("{diff_min}m后重置"))
    }
}

async fn fetch_deepseek_balance(
    client: &reqwest::Client,
    profile: &str,
    api_key: &str,
    now: u64,
) -> Option<QuotaItemDto> {
    let resp = client
        .get("https://api.deepseek.com/user/balance")
        .header("Authorization", format!("Bearer {api_key}"))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let json: Value = resp.json().await.ok()?;
    let infos = json.get("balance_infos")?.as_array()?;
    let chosen = infos
        .iter()
        .find(|i| i.get("currency").and_then(|c| c.as_str()) == Some("CNY"))
        .or_else(|| infos.first())?;
    let currency = chosen
        .get("currency")
        .and_then(|c| c.as_str())
        .unwrap_or("CNY")
        .to_string();
    let total_balance: f64 = chosen
        .get("total_balance")
        .and_then(|v| {
            v.as_str()
                .and_then(|s| s.parse::<f64>().ok())
                .or_else(|| v.as_f64())
        })
        .unwrap_or(0.0);
    let sym = if currency == "USD" { "$" } else { "¥" };
    let level = if total_balance > 20.0 {
        "ok"
    } else if total_balance > 5.0 {
        "warn"
    } else {
        "danger"
    };
    let label = format!("余额 {sym}{total_balance:.2}");
    let detail = format!("DeepSeek ({profile}) 账户余额：{sym}{total_balance:.2} {currency}");
    Some(QuotaItemDto {
        profile: profile.to_string(),
        provider_kind: "deepseek".to_string(),
        label,
        level: level.to_string(),
        detail,
        limits: Vec::new(),
        balance: Some(total_balance),
        currency: Some(currency),
        updated_at_ms: now,
    })
}

async fn fetch_zhipu_quota(
    client: &reqwest::Client,
    profile: &str,
    base_url: &str,
    api_key: &str,
    now: u64,
) -> Option<QuotaItemDto> {
    let lower = base_url.to_lowercase();
    let domain = if lower.contains("open.bigmodel.cn") || lower.contains("dev.bigmodel.cn") {
        "https://open.bigmodel.cn"
    } else {
        "https://api.z.ai"
    };
    let url = format!("{domain}/api/monitor/usage/quota/limit");
    let resp = client
        .get(&url)
        .header("Authorization", api_key)
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let json: Value = resp.json().await.ok()?;
    let limits_arr = json.get("data")?.get("limits")?.as_array()?;

    let mut limits = Vec::new();
    let mut parts = Vec::new();
    let mut detail_parts = Vec::new();
    let mut min_remain: u32 = 100;

    for lim in limits_arr {
        if lim.get("type").and_then(|t| t.as_str()) != Some("TOKENS_LIMIT") {
            continue;
        }
        let used_pct = lim
            .get("percentage")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0)
            .round()
            .clamp(0.0, 100.0) as u32;
        let remain_pct = 100u32.saturating_sub(used_pct);
        min_remain = min_remain.min(remain_pct);
        let unit = lim.get("unit").and_then(|u| u.as_u64()).unwrap_or(0);
        let label = match unit {
            3 => "5h".to_string(),
            6 => "周".to_string(),
            _ => "限额".to_string(),
        };
        let next_reset_ms = lim.get("nextResetTime").and_then(|v| v.as_u64());
        let reset_text = next_reset_ms.and_then(|ts| format_reset_countdown(ts, now));
        let level = if remain_pct > 50 {
            "ok"
        } else if remain_pct > 20 {
            "warn"
        } else {
            "danger"
        };
        parts.push(format!("{label} 剩{remain_pct}%"));
        if let Some(rt) = &reset_text {
            detail_parts.push(format!("{label} 剩余 {remain_pct}%（{rt}）"));
        } else {
            detail_parts.push(format!("{label} 剩余 {remain_pct}%"));
        }
        limits.push(QuotaLimitDto {
            label,
            percentage: remain_pct,
            next_reset_ms,
            reset_text,
            level: level.to_string(),
        });
    }

    if limits.is_empty() {
        return None;
    }
    let overall_level = if min_remain > 50 {
        "ok"
    } else if min_remain > 20 {
        "warn"
    } else {
        "danger"
    };
    Some(QuotaItemDto {
        profile: profile.to_string(),
        provider_kind: "zhipu".to_string(),
        label: parts.join(" · "),
        level: overall_level.to_string(),
        detail: format!("{profile}：{}", detail_parts.join("；")),
        limits,
        balance: None,
        currency: None,
        updated_at_ms: now,
    })
}

async fn fetch_moonshot_balance(
    client: &reqwest::Client,
    profile: &str,
    base_url: &str,
    api_key: &str,
    now: u64,
) -> Option<QuotaItemDto> {
    let lower = base_url.to_lowercase();
    let host = if lower.contains("api.moonshot.ai") {
        "https://api.moonshot.ai"
    } else {
        "https://api.moonshot.cn"
    };
    let url = format!("{host}/v1/users/me/balance");
    let resp = client
        .get(&url)
        .header("Authorization", format!("Bearer {api_key}"))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let json: Value = resp.json().await.ok()?;
    let bal = json.get("data")?.get("available_balance")?.as_f64()?;
    let currency = if host.ends_with(".ai") { "USD" } else { "CNY" };
    let sym = if currency == "USD" { "$" } else { "¥" };
    let level = if bal > 20.0 {
        "ok"
    } else if bal > 5.0 {
        "warn"
    } else {
        "danger"
    };
    Some(QuotaItemDto {
        profile: profile.to_string(),
        provider_kind: "moonshot".to_string(),
        label: format!("余额 {sym}{bal:.2}"),
        level: level.to_string(),
        detail: format!("Kimi ({profile}) 可用余额：{sym}{bal:.2} {currency}"),
        limits: Vec::new(),
        balance: Some(bal),
        currency: Some(currency.to_string()),
        updated_at_ms: now,
    })
}

fn remaining_level(remaining_pct: u32) -> &'static str {
    if remaining_pct <= 10 {
        "danger"
    } else if remaining_pct <= 25 {
        "warn"
    } else {
        "ok"
    }
}

fn worst_level(limits: &[QuotaLimitDto]) -> &'static str {
    if limits.iter().any(|l| l.level == "danger") {
        "danger"
    } else if limits.iter().any(|l| l.level == "warn") {
        "warn"
    } else {
        "ok"
    }
}

fn resolve_agy_executable() -> Option<PathBuf> {
    if let Ok(local_app) = std::env::var("LOCALAPPDATA") {
        let candidate = PathBuf::from(local_app)
            .join("agy")
            .join("bin")
            .join("agy.exe");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        for rel in [".local/bin/agy", ".agy/bin/agy"] {
            let candidate = PathBuf::from(&home).join(rel);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    Some(PathBuf::from("agy"))
}

/// 通过本机 `agy usage --json` 采集 Antigravity (Gemini / Claude&GPT) 剩余额度。
async fn fetch_antigravity_quota(now: u64) -> Option<QuotaItemDto> {
    let exe = resolve_agy_executable()?;
    let mut cmd = tokio::process::Command::new(exe);
    cmd.args(["usage", "--json"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        cmd.creation_flags(0x0800_0000);
    }

    let output = tokio::time::timeout(Duration::from_secs(6), cmd.output())
        .await
        .ok()?
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let raw = String::from_utf8_lossy(&output.stdout);
    parse_antigravity_usage_json(&raw, now)
}

fn parse_antigravity_usage_json(raw: &str, now: u64) -> Option<QuotaItemDto> {
    let json: Value = serde_json::from_str(raw.trim()).ok()?;
    let groups = json
        .get("command")?
        .get("data")?
        .get("groups")?
        .as_array()?;

    let mut limits = Vec::new();
    let mut summary_parts = Vec::new();

    for group in groups {
        let group_name = group.get("name").and_then(Value::as_str).unwrap_or("");
        let prefix = if group_name.to_lowercase().contains("gemini") {
            "Gemini"
        } else if group_name.to_lowercase().contains("claude") {
            "Claude/GPT"
        } else {
            group_name
        };
        let Some(buckets) = group.get("buckets").and_then(Value::as_array) else {
            continue;
        };
        // 按 5h 优先、周次之排序
        let mut ordered: Vec<&Value> = buckets.iter().collect();
        ordered.sort_by_key(|b| {
            let w = b.get("window").and_then(Value::as_str).unwrap_or("");
            if w == "5h" {
                0
            } else if w == "weekly" {
                1
            } else {
                2
            }
        });

        for b in ordered {
            let Some(frac) = b.get("remaining_fraction").and_then(Value::as_f64) else {
                continue;
            };
            let pct = (frac.clamp(0.0, 1.0) * 100.0).round() as u32;
            let win = b.get("window").and_then(Value::as_str).unwrap_or("");
            let win_label = match win {
                "5h" => "5h",
                "weekly" => "周",
                other => other,
            };
            let next_reset_ms = b
                .get("reset_time")
                .and_then(Value::as_str)
                .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                .map(|dt| dt.timestamp_millis().max(0) as u64);
            let reset_text = next_reset_ms.and_then(|ms| format_reset_countdown(ms, now));
            let label = format!("{prefix} {win_label}");
            if prefix == "Gemini" && summary_parts.len() < 2 {
                summary_parts.push(format!("{win_label} 剩 {pct}%"));
            }
            limits.push(QuotaLimitDto {
                label,
                percentage: pct,
                next_reset_ms,
                reset_text,
                level: remaining_level(pct).to_string(),
            });
        }
    }

    if limits.is_empty() {
        return None;
    }
    let label = if !summary_parts.is_empty() {
        summary_parts.join(" · ")
    } else {
        format!("剩 {}%", limits[0].percentage)
    };
    let detail = limits
        .iter()
        .map(|l| match &l.reset_text {
            Some(r) => format!("{} 剩 {}%（{}）", l.label, l.percentage, r),
            None => format!("{} 剩 {}%", l.label, l.percentage),
        })
        .collect::<Vec<_>>()
        .join(" | ");

    Some(QuotaItemDto {
        profile: "Antigravity (agy)".to_string(),
        provider_kind: "antigravity".to_string(),
        label,
        level: worst_level(&limits).to_string(),
        detail: format!("Antigravity CLI 账号余量：{detail}"),
        limits,
        balance: None,
        currency: None,
        updated_at_ms: now,
    })
}

/// 从本机 `~/.codex/sessions/` 最新会话 JSONL 尾部读取 Codex 真实 `rate_limits`（零网络、零子进程）。
async fn fetch_codex_quota(now: u64) -> Option<QuotaItemDto> {
    tokio::task::spawn_blocking(move || read_codex_quota_blocking(now))
        .await
        .ok()
        .flatten()
}

fn collect_recent_jsonl_files(dir: &Path, out: &mut Vec<(SystemTime, PathBuf)>, depth: usize) {
    if depth > 5 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_recent_jsonl_files(&path, out, depth + 1);
        } else if path.extension().and_then(|e| e.to_str()) == Some("jsonl")
            && let Ok(meta) = entry.metadata()
            && let Ok(mtime) = meta.modified()
        {
            out.push((mtime, path));
        }
    }
}

fn read_codex_quota_blocking(now: u64) -> Option<QuotaItemDto> {
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)?;
    let sessions_dir = home.join(".codex").join("sessions");
    if !sessions_dir.is_dir() {
        return None;
    }

    let mut files = Vec::new();
    collect_recent_jsonl_files(&sessions_dir, &mut files, 0);
    files.sort_by(|a, b| b.0.cmp(&a.0));

    // 检查最近 5 个会话文件尾部（每文件只读最后 128KB），找到最新一条含 rate_limits 的记录
    for (_, path) in files.into_iter().take(5) {
        let Ok(mut f) = File::open(&path) else {
            continue;
        };
        let Ok(len) = f.metadata().map(|m| m.len()) else {
            continue;
        };
        let tail_bytes = len.min(131_072);
        if f.seek(SeekFrom::End(-(tail_bytes as i64))).is_err() {
            continue;
        }
        let mut buf = Vec::with_capacity(tail_bytes as usize);
        if f.read_to_end(&mut buf).is_err() {
            continue;
        }
        let text = String::from_utf8_lossy(&buf);
        for line in text.lines().rev() {
            if !line.contains("\"rate_limits\"") {
                continue;
            }
            if let Some(item) = parse_codex_rate_limits_line(line, now) {
                return Some(item);
            }
        }
    }
    None
}

fn parse_codex_rate_limits_line(line: &str, now: u64) -> Option<QuotaItemDto> {
    let val: Value = serde_json::from_str(line.trim()).ok()?;
    let rl = val.get("payload")?.get("rate_limits")?;
    if !rl.is_object() {
        return None;
    }

    let mut limits = Vec::new();
    for (key, default_label) in [("primary", "5h"), ("secondary", "周")] {
        let Some(win) = rl.get(key).filter(|v| v.is_object()) else {
            continue;
        };
        let Some(used) = win.get("used_percent").and_then(Value::as_f64) else {
            continue;
        };
        let remaining = (100.0 - used).clamp(0.0, 100.0).round() as u32;
        let win_mins = win
            .get("window_minutes")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let label = match win_mins {
            240..=360 => "5h".to_string(),
            9000..=11000 => "周".to_string(),
            m if m >= 1440 => format!("{}d", m / 1440),
            m if m >= 60 => format!("{}h", m / 60),
            _ => default_label.to_string(),
        };
        let next_reset_ms = win.get("resets_at").and_then(Value::as_u64).map(|sec| {
            if sec > 10_000_000_000 {
                sec
            } else {
                sec * 1000
            }
        });
        let reset_text = next_reset_ms.and_then(|ms| format_reset_countdown(ms, now));
        limits.push(QuotaLimitDto {
            label,
            percentage: remaining,
            next_reset_ms,
            reset_text,
            level: remaining_level(remaining).to_string(),
        });
    }

    if limits.is_empty() {
        return None;
    }

    let plan = rl
        .get("plan_type")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(|s| {
            let mut chars = s.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
                None => String::new(),
            }
        });
    let profile = match plan {
        Some(p) => format!("Codex ({p})"),
        None => "Codex".to_string(),
    };
    let label = limits
        .iter()
        .map(|l| format!("{} 剩 {}%", l.label, l.percentage))
        .collect::<Vec<_>>()
        .join(" · ");
    let detail = limits
        .iter()
        .map(|l| match &l.reset_text {
            Some(r) => format!("{} 剩 {}%（{}）", l.label, l.percentage, r),
            None => format!("{} 剩 {}%", l.label, l.percentage),
        })
        .collect::<Vec<_>>()
        .join(" | ");

    Some(QuotaItemDto {
        profile,
        provider_kind: "codex".to_string(),
        label,
        level: worst_level(&limits).to_string(),
        detail: format!("Codex CLI 最近会话余量：{detail}"),
        limits,
        balance: None,
        currency: None,
        updated_at_ms: now,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_antigravity_usage_json() {
        let raw = r#"{"status":"SUCCESS","command":{"name":"usage","data":{"groups":[{"name":"Gemini Models","buckets":[{"window":"weekly","remaining_fraction":0.674,"reset_time":"2026-12-24T06:34:21Z"},{"window":"5h","remaining_fraction":0.941,"reset_time":"2026-12-23T06:35:35Z"}]},{"name":"Claude and GPT models","buckets":[{"window":"weekly","remaining_fraction":1}]}]}}}"#;
        let item = parse_antigravity_usage_json(raw, 1_798_000_000_000).expect("parsed agy quota");
        assert_eq!(item.provider_kind, "antigravity");
        assert_eq!(item.limits.len(), 3);
        assert_eq!(item.limits[0].label, "Gemini 5h");
        assert_eq!(item.limits[0].percentage, 94);
        assert_eq!(item.limits[1].label, "Gemini 周");
        assert_eq!(item.limits[1].percentage, 67);
        assert_eq!(item.label, "5h 剩 94% · 周 剩 67%");
    }

    #[test]
    fn parses_codex_rate_limits_line() {
        let line = r#"{"type":"event_msg","payload":{"type":"token_count","rate_limits":{"primary":{"used_percent":14.0,"window_minutes":300,"resets_at":1798009500},"secondary":{"used_percent":2.0,"window_minutes":10080,"resets_at":1798528025},"plan_type":"plus"}}}"#;
        let item =
            parse_codex_rate_limits_line(line, 1_798_000_000_000).expect("parsed codex quota");
        assert_eq!(item.provider_kind, "codex");
        assert_eq!(item.profile, "Codex (Plus)");
        assert_eq!(item.limits.len(), 2);
        assert_eq!(item.limits[0].label, "5h");
        assert_eq!(item.limits[0].percentage, 86);
        assert_eq!(item.limits[1].label, "周");
        assert_eq!(item.limits[1].percentage, 98);
        assert_eq!(item.label, "5h 剩 86% · 周 剩 98%");
    }
}
