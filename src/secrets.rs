//! Secret storage. Three backends:
//!
//! * `keychain`    macOS Keychain through `/usr/bin/security`, the same mechanism agy uses
//! * `secret-tool` Linux Secret Service through libsecret's `secret-tool`
//! * `file`        0600 files under the config directory (fallback, and used by the tests)
use crate::paths;
use anyhow::{Context, Result, bail};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::OnceLock;

const SECURITY: &str = "/usr/bin/security";
const B64_PREFIX: &str = "go-keyring-base64:";
const HEX_PREFIX: &str = "go-keyring-encoded:";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    Keychain,
    SecretTool,
    File,
}

impl Backend {
    pub fn name(self) -> &'static str {
        match self {
            Backend::Keychain => "keychain",
            Backend::SecretTool => "secret-tool",
            Backend::File => "file",
        }
    }
}

pub fn backend() -> Backend {
    static BACKEND: OnceLock<Backend> = OnceLock::new();
    *BACKEND.get_or_init(|| match std::env::var("AGY_ACCOUNTS_BACKEND").ok().as_deref() {
        Some("keychain") => Backend::Keychain,
        Some("secret-tool") => Backend::SecretTool,
        Some("file") => Backend::File,
        Some(other) if !other.is_empty() => {
            eprintln!("agy-accounts: unknown AGY_ACCOUNTS_BACKEND \"{other}\", using file storage");
            Backend::File
        }
        _ if cfg!(target_os = "macos") => Backend::Keychain,
        _ if has_secret_tool() => Backend::SecretTool,
        _ => Backend::File,
    })
}

fn has_secret_tool() -> bool {
    std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_some()
        && Command::new("secret-tool")
            .arg("--version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok()
}

/// agy writes Keychain values through go-keyring, which wraps them in a prefixed encoding.
pub fn decode_keyring_value(value: &str) -> String {
    if let Some(rest) = value.strip_prefix(B64_PREFIX)
        && let Ok(bytes) = STANDARD.decode(rest.trim())
    {
        return String::from_utf8_lossy(&bytes).into_owned();
    }
    if let Some(rest) = value.strip_prefix(HEX_PREFIX) {
        let rest = rest.trim();
        let bytes: Option<Vec<u8>> = (0..rest.len() / 2)
            .map(|i| u8::from_str_radix(rest.get(i * 2..i * 2 + 2)?, 16).ok())
            .collect();
        if let Some(bytes) = bytes {
            return String::from_utf8_lossy(&bytes).into_owned();
        }
    }
    value.to_string()
}

pub fn encode_keyring_value(value: &str) -> String {
    format!("{B64_PREFIX}{}", STANDARD.encode(value.as_bytes()))
}

fn check_name(kind: &str, name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '@' | '-'));
    if !ok {
        bail!("invalid {kind} name for secret storage: {name}");
    }
    Ok(())
}

fn secret_file(service: &str, account: &str) -> PathBuf {
    paths::config_home()
        .join("secrets")
        .join(service)
        .join(account.replace([':', '@'], "_"))
}

fn run_with_stdin(mut command: Command, input: &str) -> Result<std::process::Output> {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    child.stdin.take().context("no stdin")?.write_all(input.as_bytes())?;
    Ok(child.wait_with_output()?)
}

pub fn get(service: &str, account: &str) -> Result<Option<String>> {
    check_name("service", service)?;
    check_name("account", account)?;
    match backend() {
        Backend::Keychain => {
            let out = Command::new(SECURITY)
                .args(["find-generic-password", "-s", service, "-a", account, "-w"])
                .output()
                .context("running /usr/bin/security")?;
            if out.status.code() == Some(44) {
                return Ok(None); // errSecItemNotFound
            }
            if !out.status.success() {
                bail!("keychain read failed: {}", String::from_utf8_lossy(&out.stderr).trim());
            }
            let text = String::from_utf8_lossy(&out.stdout);
            Ok(Some(decode_keyring_value(text.strip_suffix('\n').unwrap_or(&text))))
        }
        Backend::SecretTool => {
            let out = Command::new("secret-tool")
                .args(["lookup", "service", service, "username", account])
                .output()
                .context("running secret-tool")?;
            if !out.status.success() || out.stdout.is_empty() {
                return Ok(None);
            }
            Ok(Some(decode_keyring_value(&String::from_utf8_lossy(&out.stdout))))
        }
        Backend::File => paths::read_if_exists(&secret_file(service, account)),
    }
}

pub fn set(service: &str, account: &str, value: &str) -> Result<()> {
    check_name("service", service)?;
    check_name("account", account)?;
    match backend() {
        Backend::Keychain => {
            // The secret goes over stdin to `security -i`, never on argv where `ps` could see it.
            let encoded = encode_keyring_value(value);
            let mut command = Command::new(SECURITY);
            command.arg("-i");
            let script = format!("add-generic-password -U -s \"{service}\" -a \"{account}\" -w \"{encoded}\"\n");
            let out = run_with_stdin(command, &script).context("running /usr/bin/security")?;
            if !out.status.success() {
                bail!("keychain write failed: {}", String::from_utf8_lossy(&out.stderr).trim());
            }
            if get(service, account)?.as_deref() != Some(value) {
                bail!("keychain write could not be verified");
            }
            Ok(())
        }
        Backend::SecretTool => {
            let mut command = Command::new("secret-tool");
            let label = format!("Password for '{account}' on '{service}'");
            command.args(["store", "--label", &label, "service", service, "username", account]);
            let out = run_with_stdin(command, value).context("running secret-tool")?;
            if !out.status.success() {
                bail!(
                    "secret-tool write failed: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                );
            }
            Ok(())
        }
        Backend::File => paths::atomic_write(&secret_file(service, account), value.as_bytes()),
    }
}

pub fn delete(service: &str, account: &str) -> Result<bool> {
    check_name("service", service)?;
    check_name("account", account)?;
    let quiet = |command: &mut Command| {
        command
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    };
    match backend() {
        Backend::Keychain => Ok(quiet(Command::new(SECURITY).args([
            "delete-generic-password",
            "-s",
            service,
            "-a",
            account,
        ]))),
        Backend::SecretTool => Ok(quiet(
            Command::new("secret-tool").args(["clear", "service", service, "username", account]),
        )),
        Backend::File => match std::fs::remove_file(secret_file(service, account)) {
            Ok(()) => Ok(true),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(err) => Err(err.into()),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyring_encoding_round_trips() {
        let value = r#"{"token":{"access_token":"a"}}"#;
        assert_eq!(decode_keyring_value(&encode_keyring_value(value)), value);
    }

    #[test]
    fn decodes_hex_and_passes_plain_values_through() {
        assert_eq!(decode_keyring_value("go-keyring-encoded:6869"), "hi");
        assert_eq!(decode_keyring_value("{\"plain\":1}"), "{\"plain\":1}");
    }

    #[test]
    fn rejects_names_that_could_break_the_security_script() {
        assert!(check_name("service", "gemini").is_ok());
        assert!(check_name("account", "acc_12ab34cd").is_ok());
        assert!(check_name("account", "a\" -w \"x").is_err());
        assert!(check_name("account", "").is_err());
    }
}
