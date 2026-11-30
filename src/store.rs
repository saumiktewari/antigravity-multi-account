//! The account registry (`registry.json`, metadata only) and the per-account credential
//! snapshots, which live in the secret store under service `agy-accounts`.
use crate::credential::Credential;
use crate::{paths, secrets};
use anyhow::{Context, Result, bail};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub const SERVICE: &str = "agy-accounts";
/// Secret-store slot for the live credential as it was before the last switch.
pub const BACKUP_SLOT: &str = "backup-live";
const VERSION: u32 = 1;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Account {
    pub id: String,
    pub email: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alias: Option<String>,
    pub auth_method: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub project_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub region: String,
    pub added_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_used_at: Option<String>,
}

impl Account {
    /// The name shown to people: alias when set, otherwise email, otherwise the ID.
    pub fn label(&self) -> &str {
        match &self.alias {
            Some(alias) => alias,
            None if !self.email.is_empty() => &self.email,
            None => &self.id,
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Registry {
    pub version: u32,
    #[serde(default)]
    pub active: Option<String>,
    #[serde(default)]
    pub previous: Option<String>,
    #[serde(default)]
    pub accounts: Vec<Account>,
}

impl Default for Registry {
    fn default() -> Self {
        Registry {
            version: VERSION,
            active: None,
            previous: None,
            accounts: Vec::new(),
        }
    }
}

pub fn registry_file() -> PathBuf {
    paths::config_home().join("registry.json")
}

pub fn now() -> String {
    Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

impl Registry {
    pub fn load() -> Result<Registry> {
        let Some(text) = paths::read_if_exists(&registry_file())? else {
            return Ok(Registry::default());
        };
        let registry: Registry =
            serde_json::from_str(&text).with_context(|| format!("{} is corrupted", registry_file().display()))?;
        if registry.version > VERSION {
            bail!(
                "registry was written by a newer agy-accounts (version {}); please upgrade",
                registry.version
            );
        }
        Ok(registry)
    }

    pub fn save(&self) -> Result<()> {
        let mut text = serde_json::to_string_pretty(self)?;
        text.push('\n');
        paths::atomic_write(&registry_file(), text.as_bytes())
    }

    pub fn find(&self, id: &str) -> Option<&Account> {
        self.accounts.iter().find(|a| a.id == id)
    }

    /// Save (or refresh) the snapshot for a credential. Returns the account ID and whether it is new.
    pub fn upsert(&mut self, cred: &Credential, alias: Option<&str>) -> Result<(String, bool)> {
        if let Some(alias) = alias {
            self.check_alias(alias, Some(&cred.id))?;
        }
        secrets::set(SERVICE, &cred.id, &cred.raw)?;
        let created = match self.accounts.iter_mut().find(|a| a.id == cred.id) {
            Some(account) => {
                if !cred.email.is_empty() {
                    account.email = cred.email.clone();
                }
                account.auth_method = cred.auth_method.clone();
                account.project_id = cred.project_id.clone();
                account.region = cred.region.clone();
                if let Some(alias) = alias {
                    account.alias = Some(alias.to_string());
                }
                false
            }
            None => {
                self.accounts.push(Account {
                    id: cred.id.clone(),
                    email: cred.email.clone(),
                    alias: alias.map(str::to_string),
                    auth_method: cred.auth_method.clone(),
                    project_id: cred.project_id.clone(),
                    region: cred.region.clone(),
                    added_at: now(),
                    last_used_at: None,
                });
                true
            }
        };
        Ok((cred.id.clone(), created))
    }

    pub fn check_alias(&self, alias: &str, owner: Option<&str>) -> Result<()> {
        let mut chars = alias.chars();
        let valid = alias.len() <= 32
            && chars.next().is_some_and(|c| c.is_ascii_alphanumeric())
            && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
            && !alias.chars().all(|c| c.is_ascii_digit());
        if !valid {
            bail!("invalid alias \"{alias}\": use letters, digits, '.', '_' or '-' (max 32, not only digits)");
        }
        if let Some(other) = self
            .accounts
            .iter()
            .find(|a| Some(a.id.as_str()) != owner && a.alias.as_deref().is_some_and(|x| x.eq_ignore_ascii_case(alias)))
        {
            bail!(
                "alias \"{alias}\" is already used by {}",
                if other.email.is_empty() {
                    &other.id
                } else {
                    &other.email
                }
            );
        }
        Ok(())
    }

    /// Resolve a query to an account index: row number, ID, alias, email, then a unique substring.
    pub fn resolve(&self, query: &str) -> Result<usize> {
        let q = query.trim().to_lowercase();
        if q.is_empty() {
            bail!("empty account query");
        }
        if let Ok(row) = q.parse::<usize>() {
            if row >= 1 && row <= self.accounts.len() {
                return Ok(row - 1);
            }
            bail!("no account in row {row} (there are {})", self.accounts.len());
        }
        let exact = |f: &dyn Fn(&Account) -> bool| self.accounts.iter().position(f);
        if let Some(i) = exact(&|a| a.id == q)
            .or_else(|| exact(&|a| a.alias.as_deref().is_some_and(|x| x.eq_ignore_ascii_case(&q))))
            .or_else(|| exact(&|a| a.email == q && self.accounts.iter().filter(|b| b.email == q).count() == 1))
        {
            return Ok(i);
        }
        let matches: Vec<usize> = self
            .accounts
            .iter()
            .enumerate()
            .filter(|(_, a)| {
                a.id.contains(&q)
                    || a.email.contains(&q)
                    || a.project_id.to_lowercase().contains(&q)
                    || a.alias.as_deref().is_some_and(|x| x.to_lowercase().contains(&q))
            })
            .map(|(i, _)| i)
            .collect();
        match matches.as_slice() {
            [one] => Ok(*one),
            [] => bail!("no account matches \"{query}\" (run `agy-accounts list`)"),
            many => {
                let names: Vec<String> = many
                    .iter()
                    .map(|&i| format!("{} ({})", i + 1, self.accounts[i].label()))
                    .collect();
                bail!(
                    "\"{query}\" matches several accounts: {}. Use the row number.",
                    names.join(", ")
                )
            }
        }
    }
}

pub fn snapshot(id: &str) -> Result<Option<String>> {
    secrets::get(SERVICE, id)
}

pub fn delete_snapshot(id: &str) -> Result<bool> {
    secrets::delete(SERVICE, id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account(id: &str, email: &str, alias: Option<&str>) -> Account {
        Account {
            id: id.into(),
            email: email.into(),
            alias: alias.map(str::to_string),
            auth_method: "consumer".into(),
            project_id: String::new(),
            region: String::new(),
            added_at: now(),
            last_used_at: None,
        }
    }

    fn registry() -> Registry {
        Registry {
            accounts: vec![
                account("acc_11111111", "work@corp.example", Some("work")),
                account("acc_22222222", "me@home.example", Some("personal")),
                account("acc_33333333", "test@home.example", None),
            ],
            ..Registry::default()
        }
    }

    #[test]
    fn resolves_rows_ids_aliases_and_emails() {
        let reg = registry();
        assert_eq!(reg.resolve("2").unwrap(), 1);
        assert_eq!(reg.resolve("acc_33333333").unwrap(), 2);
        assert_eq!(reg.resolve("WORK").unwrap(), 0);
        assert_eq!(reg.resolve("me@home.example").unwrap(), 1);
        assert_eq!(reg.resolve("corp").unwrap(), 0);
    }

    #[test]
    fn ambiguous_and_missing_queries_fail() {
        let reg = registry();
        assert!(reg.resolve("home.example").unwrap_err().to_string().contains("several"));
        assert!(reg.resolve("nobody").is_err());
        assert!(reg.resolve("9").is_err());
    }

    #[test]
    fn alias_rules() {
        let reg = registry();
        assert!(reg.check_alias("side-project", None).is_ok());
        assert!(reg.check_alias("Work", None).is_err(), "duplicate");
        assert!(reg.check_alias("work", Some("acc_11111111")).is_ok(), "own alias");
        assert!(
            reg.check_alias("123", None).is_err(),
            "numeric aliases collide with row numbers"
        );
        assert!(reg.check_alias("has space", None).is_err());
    }
}
