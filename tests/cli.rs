//! End-to-end tests. Each one runs the real binary against a throwaway home directory with the
//! file backend, so nothing touches the OS keyring or a real agy installation.
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

struct Sandbox {
    root: PathBuf,
}

impl Sandbox {
    fn new(name: &str) -> Sandbox {
        let root = std::env::temp_dir().join(format!("agy-accounts-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("gemini/antigravity-cli")).unwrap();
        Sandbox { root }
    }

    fn token_file(&self) -> PathBuf {
        self.root.join("gemini/antigravity-cli/antigravity-oauth-token")
    }

    fn settings_file(&self) -> PathBuf {
        self.root.join("gemini/antigravity-cli/settings.json")
    }

    /// Pretend agy is signed in with this credential.
    fn sign_in(&self, raw: &str) {
        std::fs::write(self.token_file(), raw).unwrap();
    }

    fn live(&self) -> String {
        std::fs::read_to_string(self.token_file()).unwrap()
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_agy-accounts"))
            .args(args)
            .env("AGY_ACCOUNTS_HOME", self.root.join("config"))
            .env("AGY_ACCOUNTS_GEMINI_DIR", self.root.join("gemini"))
            .env("AGY_ACCOUNTS_BACKEND", "file")
            .env("AGY_ACCOUNTS_AGY_PATH", self.root.join("no-agy-here"))
            .env_remove("AGY_ACCOUNTS_TOKEN_FILE")
            .env("NO_COLOR", "1")
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap()
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.run(args);
        assert!(
            out.status.success(),
            "{args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    fn fails(&self, args: &[&str]) -> String {
        let out = self.run(args);
        assert!(!out.status.success(), "{args:?} unexpectedly succeeded");
        String::from_utf8(out.stderr).unwrap()
    }

    fn list(&self) -> Vec<Value> {
        serde_json::from_str(&self.ok(&["list", "--no-quota", "--json"])).unwrap()
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn cred(email: &str) -> String {
    // Deliberately odd spacing: switching must restore the document byte for byte.
    format!(
        "{{\"token\": {{\"access_token\":\"at-{email}\",\"token_type\":\"Bearer\",\"refresh_token\":\"rt-{email}\",\"expiry\":\"2099-01-01T00:00:00Z\"}},\n \"auth_method\":\"consumer\",\"id_token_email\":\"{email}\",\"writer_id\":\"w\"}}"
    )
}

fn gcp_cred(email: &str, project: &str) -> String {
    format!(
        r#"{{"token":{{"access_token":"at","refresh_token":"rt-gcp-{email}","expiry":"2099-01-01T00:00:00Z"}},"auth_method":"gcp","project_id":"{project}","region":"us","id_token_email":"{email}"}}"#
    )
}

fn two_accounts(name: &str) -> Sandbox {
    let sb = Sandbox::new(name);
    sb.sign_in(&cred("a@example.com"));
    sb.ok(&["add", "--alias", "alpha"]);
    sb.sign_in(&cred("b@example.com"));
    sb.ok(&["add", "--alias", "beta"]);
    sb
}

fn mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[test]
fn add_saves_accounts_and_tracks_the_active_one() {
    let sb = two_accounts("add");
    let rows = sb.list();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["email"], "a@example.com");
    assert_eq!(rows[0]["alias"], "alpha");
    assert_eq!(rows[0]["active"], false);
    assert_eq!(rows[1]["active"], true);
    // Adding the same account again updates it instead of duplicating it.
    assert!(sb.ok(&["add"]).starts_with("Updated"));
    assert_eq!(sb.list().len(), 2);
}

#[test]
fn switch_restores_the_exact_credential_and_toggles_back() {
    let sb = two_accounts("switch");
    let out = sb.ok(&["switch", "alpha"]);
    assert!(out.contains("Switched to alpha"), "{out}");
    assert_eq!(sb.live(), cred("a@example.com"));
    assert_eq!(mode(&sb.token_file()), 0o600);

    sb.ok(&["switch", "-"]);
    assert_eq!(sb.live(), cred("b@example.com"));
    sb.ok(&["switch", "-"]);
    assert_eq!(sb.live(), cred("a@example.com"));

    sb.ok(&["switch", "2"]);
    assert_eq!(sb.live(), cred("b@example.com"));
    sb.ok(&["switch", "a@example.com"]);
    assert_eq!(sb.live(), cred("a@example.com"));
    assert!(sb.ok(&["switch", "alpha"]).contains("already the active account"));
    assert!(sb.ok(&["current"]).contains("a@example.com (alpha)"));
}

#[test]
fn switching_keeps_tokens_agy_refreshed_in_the_meantime() {
    let sb = two_accounts("refresh");
    // agy rotates beta's access token while it is the live account.
    let rotated = cred("b@example.com").replace("at-b@example.com", "at-rotated");
    sb.sign_in(&rotated);
    sb.ok(&["switch", "alpha"]);
    sb.ok(&["switch", "beta"]);
    assert_eq!(sb.live(), rotated);
}

#[test]
fn an_unsaved_live_account_is_saved_before_switching_away() {
    let sb = two_accounts("autosave");
    sb.sign_in(&cred("c@example.com"));
    let out = sb.ok(&["switch", "alpha"]);
    assert!(out.contains("c@example.com"), "{out}");
    assert_eq!(sb.list().len(), 3);
    sb.ok(&["switch", "-"]);
    assert_eq!(sb.live(), cred("c@example.com"));
}

#[test]
fn bad_queries_and_aliases_are_rejected() {
    let sb = two_accounts("errors");
    assert!(sb.fails(&["switch", "nobody"]).contains("no account matches"));
    assert!(sb.fails(&["switch", "example.com"]).contains("several"));
    assert!(sb.fails(&["switch", "7"]).contains("no account in row 7"));
    assert!(sb.fails(&["alias", "alpha", "beta"]).contains("already used"));
    assert!(sb.fails(&["switch"]).contains("say which account"));
    assert_eq!(
        sb.live(),
        cred("b@example.com"),
        "failed commands must not touch the live credential"
    );
}

#[test]
fn alias_and_remove() {
    let sb = two_accounts("alias");
    sb.ok(&["alias", "alpha", "main"]);
    assert_eq!(sb.list()[0]["alias"], "main");
    sb.ok(&["alias", "main", "--clear"]);
    assert_eq!(sb.list()[0]["alias"], Value::Null);

    assert!(sb.fails(&["remove", "a@example.com"]).contains("--yes"));
    sb.ok(&["remove", "a@example.com", "--yes"]);
    let rows = sb.list();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["email"], "b@example.com");
    assert!(sb.fails(&["switch", "-"]).contains("previous"));
}

#[test]
fn gcp_accounts_are_separate_and_drive_settings_json() {
    let sb = Sandbox::new("gcp");
    std::fs::write(sb.settings_file(), "{\"model\":\"x\",\"colorScheme\":\"dark\"}").unwrap();
    sb.sign_in(&cred("a@example.com"));
    sb.ok(&["add", "--alias", "personal"]);
    sb.sign_in(&gcp_cred("a@example.com", "proj-1"));
    sb.ok(&["add", "--alias", "paygo"]);
    assert_eq!(
        sb.list().len(),
        2,
        "same email, different GCP project, is a second account"
    );

    let settings = || -> Value { serde_json::from_str(&std::fs::read_to_string(sb.settings_file()).unwrap()).unwrap() };
    sb.ok(&["switch", "personal"]);
    assert_eq!(settings().get("gcp"), None);
    sb.ok(&["switch", "paygo"]);
    assert_eq!(
        settings()["gcp"],
        serde_json::json!({"project": "proj-1", "location": "us"})
    );
    assert_eq!(settings()["model"], "x");
    sb.ok(&["switch", "personal"]);
    let after = std::fs::read_to_string(sb.settings_file()).unwrap();
    assert!(
        after.find("model").unwrap() < after.find("colorScheme").unwrap(),
        "key order is preserved"
    );
    assert_eq!(settings().get("gcp"), None);
}

#[test]
fn signed_out_states_are_reported() {
    let sb = Sandbox::new("signedout");
    assert!(sb.fails(&["add"]).contains("not signed in"));
    assert!(sb.ok(&["list", "--no-quota"]).contains("No accounts saved yet"));
    let out = sb.run(&["current"]);
    assert_eq!(out.status.code(), Some(1));
    sb.sign_in("this is not a credential");
    assert!(sb.fails(&["add"]).contains("could not be read"));
}

#[test]
fn registry_holds_no_secrets_and_is_private() {
    let sb = two_accounts("privacy");
    let registry = sb.root.join("config/registry.json");
    let text = std::fs::read_to_string(&registry).unwrap();
    assert!(
        !text.contains("rt-") && !text.contains("at-"),
        "tokens leaked into the registry"
    );
    assert_eq!(mode(&registry), 0o600);
}

#[test]
fn rotate_needs_two_accounts() {
    let sb = Sandbox::new("rotate");
    sb.sign_in(&cred("a@example.com"));
    sb.ok(&["add"]);
    assert!(sb.fails(&["rotate"]).contains("at least two"));
}
