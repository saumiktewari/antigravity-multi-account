//! The credential agy is using right now: an OS keyring item (service `gemini`, account
//! `antigravity`) with a plain-file fallback under `~/.gemini`.
use crate::paths;
use crate::secrets::{self, Backend};
use crate::store::Account;
use anyhow::Result;
use serde_json::{Value, json};
use std::path::PathBuf;

const LIVE_ACCOUNT: &str = "antigravity";

fn live_service() -> String {
    std::env::var("AGY_ACCOUNTS_LIVE_SERVICE").unwrap_or_else(|_| "gemini".into())
}

pub fn cli_token_file() -> PathBuf {
    std::env::var_os("AGY_ACCOUNTS_TOKEN_FILE")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            paths::gemini_dir()
                .join("antigravity-cli")
                .join("antigravity-oauth-token")
        })
}

/// Antigravity Desktop's file fallback. Only ever updated if it already exists.
pub fn desktop_token_file() -> PathBuf {
    paths::gemini_dir().join("jetski-standalone-oauth-token")
}

pub struct Live {
    pub raw: String,
    pub source: &'static str,
}

pub fn read() -> Result<Option<Live>> {
    if secrets::backend() != Backend::File
        && let Some(raw) = secrets::get(&live_service(), LIVE_ACCOUNT)?
    {
        return Ok(Some(Live { raw, source: "keyring" }));
    }
    Ok(paths::read_if_exists(&cli_token_file())?
        .filter(|raw| !raw.trim().is_empty())
        .map(|raw| Live { raw, source: "file" }))
}

/// Replace the live credential. The keyring is always written when one is in use; plaintext
/// token files are refreshed only where agy already keeps one, so no new plaintext copy appears.
pub fn write(raw: &str) -> Result<()> {
    let file_only = secrets::backend() == Backend::File;
    if !file_only {
        secrets::set(&live_service(), LIVE_ACCOUNT, raw)?;
    }
    if file_only || cli_token_file().exists() {
        paths::atomic_write(&cli_token_file(), raw.as_bytes())?;
    }
    if desktop_token_file().exists() {
        paths::atomic_write(&desktop_token_file(), raw.as_bytes())?;
    }
    Ok(())
}

pub fn clear() -> Result<()> {
    if secrets::backend() != Backend::File {
        secrets::delete(&live_service(), LIVE_ACCOUNT)?;
    }
    for file in [cli_token_file(), desktop_token_file()] {
        match std::fs::remove_file(&file) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }
    }
    Ok(())
}

/// agy reads its Google Cloud project from settings.json; keep that in step with the account.
/// Returns true when the file was changed.
pub fn sync_gcp_settings(account: &Account) -> Result<bool> {
    let file = paths::gemini_dir().join("antigravity-cli").join("settings.json");
    let mut settings = match paths::read_if_exists(&file)? {
        Some(text) if !text.trim().is_empty() => match serde_json::from_str::<Value>(&text) {
            Ok(Value::Object(map)) => map,
            _ => return Ok(false), // never rewrite a settings file we cannot parse
        },
        _ => serde_json::Map::new(),
    };
    if account.auth_method == "gcp" && !account.project_id.is_empty() {
        let location = if account.region.is_empty() {
            "global"
        } else {
            &account.region
        };
        let current = settings.get("gcp");
        let same = current.and_then(|g| g.get("project")).and_then(Value::as_str) == Some(&account.project_id)
            && current.and_then(|g| g.get("location")).and_then(Value::as_str) == Some(location);
        if same {
            return Ok(false);
        }
        let mut gcp = current.and_then(Value::as_object).cloned().unwrap_or_default();
        gcp.insert("project".into(), json!(account.project_id));
        gcp.insert("location".into(), json!(location));
        settings.insert("gcp".into(), Value::Object(gcp));
    } else if settings.shift_remove("gcp").is_none() {
        return Ok(false);
    }
    let mut text = serde_json::to_string_pretty(&Value::Object(settings))?;
    text.push('\n');
    paths::atomic_write(&file, text.as_bytes())?;
    Ok(true)
}
