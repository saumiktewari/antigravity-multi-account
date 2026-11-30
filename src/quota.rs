//! Plan and quota, read from the same Code Assist backend that `agy /usage` uses.
use crate::credential::Credential;
use crate::{oauth, paths};
use anyhow::{Result, anyhow, bail};
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::{Value, json};
use std::time::Duration;

const ENDPOINT: &str = "https://daily-cloudcode-pa.googleapis.com/v1internal";
const FALLBACK_PROJECT: &str = "default-cli-project";

#[derive(Clone, Debug, Serialize)]
pub struct Bucket {
    /// `5h` or `weekly`.
    pub window: String,
    pub remaining_percent: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<DateTime<Utc>>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Group {
    pub name: String,
    pub buckets: Vec<Bucket>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Quota {
    pub plan: String,
    pub groups: Vec<Group>,
}

impl Quota {
    /// The tightest bucket for a window across all model groups.
    pub fn lowest(&self, window: &str) -> Option<(&Group, &Bucket)> {
        self.groups
            .iter()
            .flat_map(|g| g.buckets.iter().map(move |b| (g, b)))
            .filter(|(_, b)| b.window == window)
            .min_by_key(|(_, b)| (b.remaining_percent, b.resets_at))
    }

    /// Percent left before this account hits any limit, or `None` when no quota data came back.
    pub fn headroom(&self) -> Option<u8> {
        ["5h", "weekly"]
            .iter()
            .filter_map(|w| self.lowest(w))
            .map(|(_, b)| b.remaining_percent)
            .min()
    }
}

fn user_agent() -> String {
    let os = if cfg!(target_os = "macos") {
        "darwin"
    } else {
        std::env::consts::OS
    };
    let arch = match std::env::consts::ARCH {
        "aarch64" => "arm64",
        "x86_64" => "amd64",
        other => other,
    };
    // The backend only returns every quota group to the CLI's User-Agent family.
    let agy = oauth::agy_version().unwrap_or_else(|| "1.5.20".into());
    format!(
        "antigravity/cli/{agy} (agy-accounts/{}; os_type={os}; arch={arch}; auth_method=consumer)",
        env!("CARGO_PKG_VERSION")
    )
}

fn post(method: &str, body: Value, access_token: &str, agent: &str) -> Result<Value> {
    let response = ureq::post(&format!("{ENDPOINT}:{method}"))
        .timeout(Duration::from_secs(20))
        .set("Authorization", &format!("Bearer {access_token}"))
        .set("Accept", "application/json")
        .set("User-Agent", agent)
        .send_json(body);
    match response {
        Ok(response) => Ok(response.into_json()?),
        Err(ureq::Error::Status(401, _)) => bail!("not authorized (sign in to this account again)"),
        Err(ureq::Error::Status(403, _)) => bail!("access denied for this account"),
        Err(ureq::Error::Status(429, _)) => bail!("rate limited by Google, try again shortly"),
        Err(ureq::Error::Status(code, _)) => bail!("quota service returned HTTP {code}"),
        Err(err) => Err(anyhow!("could not reach the quota service: {err}")),
    }
}

fn starting_project(cred: &Credential, is_active: bool) -> String {
    if !cred.project_id.is_empty() {
        return cred.project_id.clone();
    }
    for key in ["ANTIGRAVITY_PROJECT_ID", "GEMINI_DEFAULT_PROJECT"] {
        if let Ok(value) = std::env::var(key)
            && !value.trim().is_empty()
        {
            return value.trim().to_string();
        }
    }
    if is_active {
        // agy caches the signed-in account's default project here.
        let cache = paths::gemini_dir().join("antigravity-cli/cache/default_project_id.txt");
        if let Ok(Some(text)) = paths::read_if_exists(&cache)
            && !text.trim().is_empty()
        {
            return text.trim().to_string();
        }
    }
    FALLBACK_PROJECT.to_string()
}

fn plan_label(assist: &Value, cred: &Credential) -> String {
    let mut label = String::new();
    for key in ["paidTier", "currentTier"] {
        let Some(tier) = assist.get(key).filter(|t| t.is_object()) else {
            continue;
        };
        let id = tier.get("id").and_then(Value::as_str).unwrap_or("").trim();
        let name = tier.get("name").and_then(Value::as_str).unwrap_or("").trim();
        label = match id.to_lowercase().as_str() {
            "free-tier" => "Free".into(),
            "standard-tier" => "Standard".into(),
            "g1-pro-tier" => "Pro".into(),
            "g1-ultra-tier" => "Ultra".into(),
            _ if !name.is_empty() => name.into(),
            _ => id.into(),
        };
        if !label.is_empty() {
            break;
        }
    }
    if cred.auth_method == "gcp" && !cred.project_id.is_empty() && (label.is_empty() || label == "Free") {
        return "PayGo".into();
    }
    label
}

fn window_of(bucket: &Value) -> Option<&'static str> {
    let window = bucket
        .get("window")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_lowercase();
    match window.as_str() {
        "5h" | "5-hour" | "five_hour" | "five-hour" => return Some("5h"),
        "weekly" | "week" => return Some("weekly"),
        _ => {}
    }
    let id = bucket
        .get("bucketId")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_lowercase();
    if id.contains("weekly") {
        Some("weekly")
    } else if id.contains("5h") || id.contains("five") {
        Some("5h")
    } else {
        None
    }
}

/// Turn a `retrieveUserQuotaSummary` response into model groups.
pub fn parse_groups(summary: &Value) -> Vec<Group> {
    let mut groups = Vec::new();
    for group in summary.get("groups").and_then(Value::as_array).into_iter().flatten() {
        let mut buckets = Vec::new();
        for bucket in group.get("buckets").and_then(Value::as_array).into_iter().flatten() {
            let (Some(window), Some(fraction)) = (
                window_of(bucket),
                bucket.get("remainingFraction").and_then(Value::as_f64),
            ) else {
                continue;
            };
            buckets.push(Bucket {
                window: window.to_string(),
                remaining_percent: (fraction.clamp(0.0, 1.0) * 100.0).round() as u8,
                resets_at: bucket
                    .get("resetTime")
                    .and_then(Value::as_str)
                    .and_then(|s| DateTime::parse_from_rfc3339(s.trim()).ok())
                    .map(|d| d.with_timezone(&Utc)),
            });
        }
        if !buckets.is_empty() {
            let name = group
                .get("displayName")
                .and_then(Value::as_str)
                .unwrap_or("Models")
                .to_string();
            groups.push(Group { name, buckets });
        }
    }
    groups
}

/// Fetch plan and quota for one account. Expired access tokens are refreshed in memory only.
pub fn fetch(cred: &Credential, is_active: bool) -> Result<Quota> {
    let access_token = if cred.access_expired() {
        oauth::refresh(&cred.refresh_token)?.access_token
    } else {
        cred.access_token.clone()
    };
    let agent = user_agent();
    let mut project = starting_project(cred, is_active);
    let assist = post(
        "loadCodeAssist",
        json!({
            "cloudaicompanionProject": project,
            "metadata": {
                "ideType": "IDE_UNSPECIFIED",
                "platform": "PLATFORM_UNSPECIFIED",
                "pluginType": "GEMINI",
                "duetProject": project,
            },
        }),
        &access_token,
        &agent,
    )?;
    if let Some(assigned) = assist.get("cloudaicompanionProject").and_then(Value::as_str)
        && !assigned.trim().is_empty()
    {
        project = assigned.trim().to_string();
    }
    let summary = post(
        "retrieveUserQuotaSummary",
        json!({ "project": project }),
        &access_token,
        &agent,
    )?;
    Ok(Quota {
        plan: plan_label(&assist, cred),
        groups: parse_groups(&summary),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Quota {
        let summary = json!({"groups": [
            {"displayName": "Gemini Models", "buckets": [
                {"bucketId": "g-5h", "window": "5h", "remainingFraction": 0.42, "resetTime": "2030-01-01T05:00:00Z"},
                {"bucketId": "g-weekly", "remainingFraction": 0.9},
                {"bucketId": "g-other", "window": "daily", "remainingFraction": 0.1}
            ]},
            {"displayName": "Claude and GPT models", "buckets": [
                {"bucketId": "c-five-hour", "remainingFraction": 0.0, "resetTime": "2030-01-01T03:00:00.5Z"},
                {"bucketId": "c-weekly", "window": "weekly", "remainingFraction": 1.7},
                {"bucketId": "c-5h-unknown", "window": "5h"}
            ]},
            {"displayName": "Empty", "buckets": []}
        ]});
        Quota {
            plan: "Pro".into(),
            groups: parse_groups(&summary),
        }
    }

    #[test]
    fn parses_groups_and_windows() {
        let quota = sample();
        assert_eq!(quota.groups.len(), 2);
        assert_eq!(quota.groups[0].buckets.len(), 2, "unknown windows are dropped");
        assert_eq!(quota.groups[0].buckets[0].remaining_percent, 42);
        assert_eq!(
            quota.groups[1].buckets[1].remaining_percent, 100,
            "fractions are clamped"
        );
    }

    #[test]
    fn lowest_and_headroom_pick_the_tightest_limit() {
        let quota = sample();
        let (group, bucket) = quota.lowest("5h").unwrap();
        assert_eq!(
            (group.name.as_str(), bucket.remaining_percent),
            ("Claude and GPT models", 0)
        );
        assert_eq!(quota.lowest("weekly").unwrap().1.remaining_percent, 90);
        assert_eq!(quota.headroom(), Some(0));
        assert_eq!(Quota::default().headroom(), None);
    }
}
