use std::path::Path;
use std::time::Duration;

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
    let bal = json
        .get("data")?
        .get("available_balance")?
        .as_f64()?;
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
