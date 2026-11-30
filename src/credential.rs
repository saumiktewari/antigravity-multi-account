//! The Antigravity credential document. It is treated as opaque and written back byte for byte;
//! only identity and expiry are read from it.
use anyhow::{Context, Result, bail};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{DateTime, Utc};
use serde_json::Value;
use sha2::{Digest, Sha256};

pub fn sha256_hex(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[derive(Clone, Debug)]
pub struct Credential {
    pub raw: String,
    pub id: String,
    pub email: String,
    pub auth_method: String,
    pub project_id: String,
    pub region: String,
    pub access_token: String,
    pub refresh_token: String,
    pub expiry: Option<DateTime<Utc>>,
}

fn text(value: &Value, key: &str) -> String {
    value.get(key).and_then(Value::as_str).unwrap_or("").trim().to_string()
}

fn jwt_claims(jwt: &str) -> Value {
    jwt.split('.')
        .nth(1)
        .and_then(|part| URL_SAFE_NO_PAD.decode(part.trim_end_matches('=')).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or(Value::Null)
}

/// Parse a raw credential, rejecting anything that is not a usable Antigravity credential.
pub fn parse(raw: &str) -> Result<Credential> {
    let doc: Value = serde_json::from_str(raw).context("credential is not valid JSON")?;
    let token = doc
        .get("token")
        .filter(|t| t.is_object())
        .context("credential has no token block")?;
    let access_token = text(token, "access_token");
    let refresh_token = text(token, "refresh_token");
    if access_token.is_empty() && refresh_token.is_empty() {
        bail!("credential has neither an access token nor a refresh token");
    }

    let claims = jwt_claims(&text(&doc, "id_token"));
    let mut email = text(&claims, "email");
    if email.is_empty() {
        email = text(&doc, "id_token_email");
    }
    let email = email.to_lowercase();
    let mut auth_method = text(&doc, "auth_method").to_lowercase();
    if auth_method.is_empty() {
        auth_method = "consumer".into();
    }
    let project_id = text(&doc, "project_id");

    // Identity is the Google account, scoped by GCP project so one Google login can hold a
    // personal profile and separate pay-as-you-go project profiles side by side.
    let mut identity = if !email.is_empty() {
        email.clone()
    } else if !text(&claims, "sub").is_empty() {
        text(&claims, "sub")
    } else {
        let secret = if refresh_token.is_empty() {
            &access_token
        } else {
            &refresh_token
        };
        format!("rt:{}", sha256_hex(secret))
    };
    if auth_method == "gcp" && !project_id.is_empty() {
        identity.push_str(&format!(":gcp:{project_id}"));
    }

    Ok(Credential {
        raw: raw.to_string(),
        id: format!("acc_{}", &sha256_hex(&identity)[..8]),
        email,
        auth_method,
        project_id,
        region: text(&doc, "region"),
        access_token,
        refresh_token,
        expiry: DateTime::parse_from_rfc3339(&text(token, "expiry"))
            .ok()
            .map(|d| d.with_timezone(&Utc)),
    })
}

impl Credential {
    /// True when the access token is missing or within a minute of expiring.
    pub fn access_expired(&self) -> bool {
        if self.access_token.is_empty() {
            return true;
        }
        match self.expiry {
            Some(expiry) => expiry - chrono::Duration::seconds(60) <= Utc::now(),
            None => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc(email: &str, extra: &str) -> String {
        format!(
            r#"{{"token":{{"access_token":"at","token_type":"Bearer","refresh_token":"rt-{email}","expiry":"2099-01-01T00:00:00.123456+05:30"}},"id_token_email":"{email}"{extra}}}"#
        )
    }

    #[test]
    fn reads_identity_and_expiry() {
        let cred = parse(&doc("Me@Example.com", r#","auth_method":"consumer""#)).unwrap();
        assert_eq!(cred.email, "me@example.com");
        assert_eq!(cred.auth_method, "consumer");
        assert!(cred.id.starts_with("acc_") && cred.id.len() == 12);
        assert!(!cred.access_expired());
    }

    #[test]
    fn same_email_is_the_same_account_and_gcp_projects_are_separate() {
        let personal = parse(&doc("me@example.com", "")).unwrap();
        let again = parse(&doc("ME@example.com", "")).unwrap();
        let gcp = parse(&doc("me@example.com", r#","auth_method":"gcp","project_id":"proj-1""#)).unwrap();
        assert_eq!(personal.id, again.id);
        assert_ne!(personal.id, gcp.id);
    }

    #[test]
    fn prefers_the_id_token_email() {
        let claims = URL_SAFE_NO_PAD.encode(r#"{"email":"jwt@example.com","sub":"123"}"#);
        let raw = format!(
            r#"{{"token":{{"refresh_token":"rt"}},"id_token":"h.{claims}.s","id_token_email":"other@example.com"}}"#
        );
        assert_eq!(parse(&raw).unwrap().email, "jwt@example.com");
    }

    #[test]
    fn rejects_unusable_documents() {
        assert!(parse("not json").is_err());
        assert!(parse(r#"{"auth_method":"consumer"}"#).is_err());
        assert!(parse(r#"{"token":{"token_type":"Bearer"}}"#).is_err());
    }

    #[test]
    fn expired_access_token_is_detected() {
        let raw = r#"{"token":{"access_token":"at","refresh_token":"rt","expiry":"2020-01-01T00:00:00Z"}}"#;
        assert!(parse(raw).unwrap().access_expired());
    }
}
