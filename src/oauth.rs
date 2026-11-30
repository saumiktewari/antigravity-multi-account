//! Refreshing expired access tokens, so quota can be read for accounts that are not active.
//!
//! Google refresh tokens can only be redeemed by the OAuth client that issued them. That client
//! is the public one embedded in the installed `agy` binary, so it is located there at runtime
//! rather than shipped in this repository, then remembered in the secret store.
use crate::{secrets, store};
use anyhow::{Context, Result, anyhow, bail};
use memchr::memmem;
use serde_json::Value;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Mutex;
use std::time::Duration;

const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const CLIENT_SLOT: &str = "oauth-client";

pub struct Refreshed {
    pub access_token: String,
}

/// Locate the agy executable: `AGY_ACCOUNTS_AGY_PATH`, otherwise the first `agy` on `PATH`.
pub fn agy_path() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("AGY_ACCOUNTS_AGY_PATH") {
        return Some(PathBuf::from(path));
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join("agy"))
        .find(|candidate| candidate.is_file())
}

pub fn agy_version() -> Option<String> {
    let out = Command::new(agy_path()?).arg("--version").output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    text.split_whitespace()
        .find(|word| word.chars().next().is_some_and(|c| c.is_ascii_digit()) && word.contains('.'))
        .map(str::to_string)
}

/// Pull OAuth client IDs and secrets out of a binary image.
pub fn scan_clients(data: &[u8]) -> (Vec<String>, Vec<String>) {
    let mut ids = Vec::new();
    let suffix = b".apps.googleusercontent.com";
    for at in memmem::find_iter(data, suffix) {
        let mut start = at;
        while start > 0
            && (data[start - 1].is_ascii_lowercase() || data[start - 1].is_ascii_digit() || data[start - 1] == b'-')
        {
            start -= 1;
        }
        let head = &data[start..at];
        let looks_right = head.len() > 20 && head[0].is_ascii_digit() && head.contains(&b'-');
        if looks_right {
            let id = String::from_utf8_lossy(&data[start..at + suffix.len()]).into_owned();
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
    }
    let mut client_secrets = Vec::new();
    let prefix = b"GOCSPX-";
    for at in memmem::find_iter(data, prefix) {
        let body = &data[at + prefix.len()..];
        let len = body
            .iter()
            .take_while(|b| b.is_ascii_alphanumeric() || **b == b'_' || **b == b'-')
            .count();
        if len >= 28 {
            let secret = String::from_utf8_lossy(&data[at..at + prefix.len() + 28]).into_owned();
            if !client_secrets.contains(&secret) {
                client_secrets.push(secret);
            }
        }
    }
    (ids, client_secrets)
}

fn candidates() -> Result<Vec<(String, String)>> {
    if let (Ok(id), Ok(secret)) = (
        std::env::var("AGY_ACCOUNTS_CLIENT_ID"),
        std::env::var("AGY_ACCOUNTS_CLIENT_SECRET"),
    ) {
        return Ok(vec![(id, secret)]);
    }
    let path = agy_path().context("agy was not found on PATH (set AGY_ACCOUNTS_AGY_PATH)")?;
    let path = std::fs::canonicalize(&path).unwrap_or(path);
    let data = std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
    let (ids, client_secrets) = scan_clients(&data);
    if ids.is_empty() || client_secrets.is_empty() {
        bail!(
            "no OAuth client found in {} (set AGY_ACCOUNTS_AGY_PATH to the real agy binary)",
            path.display()
        );
    }
    Ok(ids
        .iter()
        .flat_map(|id| client_secrets.iter().map(move |s| (id.clone(), s.clone())))
        .collect())
}

/// How many client ID / secret candidates the installed agy exposes. Used by `doctor`.
pub fn candidate_count() -> Result<usize> {
    Ok(candidates()?.len())
}

enum Attempt {
    Ok(Refreshed),
    /// Google answered with an OAuth error code such as `invalid_client` or `invalid_grant`.
    Rejected(String),
}

fn attempt(client_id: &str, client_secret: &str, refresh_token: &str) -> Result<Attempt> {
    let response = ureq::post(TOKEN_URL).timeout(Duration::from_secs(15)).send_form(&[
        ("client_id", client_id),
        ("client_secret", client_secret),
        ("refresh_token", refresh_token),
        ("grant_type", "refresh_token"),
    ]);
    match response {
        Ok(response) => {
            let body: Value = response.into_json()?;
            let access_token = body.get("access_token").and_then(Value::as_str).unwrap_or("");
            if access_token.is_empty() {
                bail!("token endpoint returned no access token");
            }
            Ok(Attempt::Ok(Refreshed {
                access_token: access_token.to_string(),
            }))
        }
        Err(ureq::Error::Status(_, response)) => {
            let body: Value = response.into_json().unwrap_or(Value::Null);
            Ok(Attempt::Rejected(
                body.get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("request_failed")
                    .to_string(),
            ))
        }
        Err(err) => Err(anyhow!("could not reach Google: {err}")),
    }
}

/// Try the OAuth client that worked last time. `Ok(None)` means there is none (any more).
fn try_saved(refresh_token: &str) -> Result<Option<Refreshed>> {
    let Some(saved) = secrets::get(store::SERVICE, CLIENT_SLOT)? else {
        return Ok(None);
    };
    let Some((id, secret)) = saved.split_once('\n') else {
        return Ok(None);
    };
    match attempt(id, secret, refresh_token)? {
        Attempt::Ok(refreshed) => Ok(Some(refreshed)),
        Attempt::Rejected(code) if code == "invalid_grant" => {
            bail!("Google rejected the refresh token; sign in to this account again")
        }
        Attempt::Rejected(_) => {
            secrets::delete(store::SERVICE, CLIENT_SLOT)?; // client rotated; rediscover
            Ok(None)
        }
    }
}

/// Exchange a refresh token for a fresh access token. Nothing is written back to the account.
pub fn refresh(refresh_token: &str) -> Result<Refreshed> {
    static DISCOVERY: Mutex<()> = Mutex::new(());
    if refresh_token.is_empty() {
        bail!("no refresh token; sign in again");
    }
    if let Some(refreshed) = try_saved(refresh_token)? {
        return Ok(refreshed);
    }
    // Only one thread scans the agy binary; the others then reuse what it found.
    let _guard = DISCOVERY.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(refreshed) = try_saved(refresh_token)? {
        return Ok(refreshed);
    }
    let mut last = String::from("no OAuth client candidates");
    for (id, secret) in candidates()? {
        match attempt(&id, &secret, refresh_token)? {
            Attempt::Ok(refreshed) => {
                secrets::set(store::SERVICE, CLIENT_SLOT, &format!("{id}\n{secret}"))?;
                return Ok(refreshed);
            }
            Attempt::Rejected(code) => last = code,
        }
    }
    bail!("could not refresh the access token ({last}); sign in to this account again")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_clients_in_binary_noise() {
        // Fixtures are assembled at runtime so no credential-shaped literal sits in the source.
        let id = format!(
            "{}-{}{}",
            "1".repeat(12),
            "ab01".repeat(8),
            ".apps.googleusercontent.com"
        );
        let secret = format!("{}-{}", "GOCSPX", "Ab1_".repeat(7));
        let mut blob = vec![0u8, 255, 7];
        blob.extend_from_slice(format!("xx\0{id}\0junk {secret} more\0{id}").as_bytes());
        blob.extend_from_slice(format!(" short.apps.googleusercontent.com {}-tooshort ", "GOCSPX").as_bytes());
        let (ids, secrets) = scan_clients(&blob);
        assert_eq!(ids, vec![id]);
        assert_eq!(secrets, vec![secret]);
    }
}
