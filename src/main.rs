//! agy-accounts: a multi-account switcher for Google Antigravity CLI (`agy`).
#[cfg(not(unix))]
compile_error!("agy-accounts supports macOS and Linux only");

mod credential;
mod live;
mod oauth;
mod paths;
mod quota;
mod secrets;
mod store;
mod ui;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use credential::Credential;
use quota::Quota;
use serde_json::{Value, json};
use std::io::{BufRead, IsTerminal, Write};
use std::process::Command;
use store::Registry;
use ui::{Style, cell, paint};

#[derive(Parser)]
#[command(
    name = "agy-accounts",
    version,
    about = "Multi-account switcher for Google Antigravity CLI (agy)",
    after_help = "Typical use:\n  agy-accounts add --alias personal     save the account agy is signed in to\n  agy-accounts login --alias work       sign in to another account and save it\n  agy-accounts list                     accounts with plan and quota\n  agy-accounts switch work              make an account active (then restart agy)\n  agy-accounts switch -                 jump back to the previous account"
)]
struct Cli {
    /// Machine-readable output
    #[arg(long, global = true)]
    json: bool,
    /// Disable colours (NO_COLOR is honoured too)
    #[arg(long, global = true)]
    no_color: bool,
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Save the account agy is currently signed in to
    Add {
        #[arg(long)]
        alias: Option<String>,
    },
    /// Sign in to another account through agy, then save it
    Login {
        #[arg(long)]
        alias: Option<String>,
    },
    /// List saved accounts with plan and remaining quota
    #[command(visible_alias = "ls")]
    List {
        /// Skip the quota lookup (offline, instant)
        #[arg(long)]
        no_quota: bool,
    },
    /// Switch agy to a saved account: row number, alias, email, ID, or "-" for the previous one
    #[command(visible_alias = "use")]
    Switch {
        #[arg(allow_hyphen_values = true)]
        query: Option<String>,
    },
    /// Print the account agy is signed in to
    Current,
    /// Show quota per model group for the active account, one account, or all of them
    Usage {
        query: Option<String>,
        #[arg(long)]
        all: bool,
    },
    /// Switch to the account with the most quota left when the active one is running low
    Rotate {
        /// Switch even if the active account still has quota
        #[arg(long)]
        force: bool,
        /// Remaining percent at or below which an account counts as exhausted
        #[arg(long, default_value_t = 5, value_parser = clap::value_parser!(u8).range(0..=99))]
        threshold: u8,
    },
    /// Set or clear the alias of an account
    Alias {
        query: String,
        alias: Option<String>,
        #[arg(long)]
        clear: bool,
    },
    /// Forget a saved account
    #[command(visible_alias = "rm")]
    Remove {
        query: String,
        /// Do not ask for confirmation
        #[arg(long, short)]
        yes: bool,
    },
    /// Check storage, the live credential and the agy installation
    Doctor,
}

fn main() {
    let cli = Cli::parse();
    ui::init_color(cli.no_color || cli.json);
    let code = match run(cli) {
        Ok(code) => code,
        Err(err) => {
            eprintln!("agy-accounts: {err:#}");
            1
        }
    };
    std::process::exit(code);
}

fn run(cli: Cli) -> Result<i32> {
    let json = cli.json;
    match cli.command {
        Cmd::Add { alias } => cmd_add(alias.as_deref(), json),
        Cmd::Login { alias } => cmd_login(alias.as_deref()),
        Cmd::List { no_quota } => cmd_list(no_quota, json),
        Cmd::Switch { query } => cmd_switch(query.as_deref(), json),
        Cmd::Current => cmd_current(json),
        Cmd::Usage { query, all } => cmd_usage(query.as_deref(), all, json),
        Cmd::Rotate { force, threshold } => cmd_rotate(force, threshold, json),
        Cmd::Alias { query, alias, clear } => cmd_alias(&query, alias.as_deref(), clear),
        Cmd::Remove { query, yes } => cmd_remove(&query, yes),
        Cmd::Doctor => cmd_doctor(),
    }
}

// ---------------------------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------------------------

/// The live credential, parsed. `None` when agy is signed out or the credential is unreadable.
fn live_credential() -> Result<Option<Credential>> {
    Ok(live::read()?.and_then(|l| credential::parse(&l.raw).ok()))
}

/// The credential to use for an account: the live one when it is active (it has the freshest
/// tokens), otherwise the saved snapshot.
fn credential_for(id: &str, live: Option<&Credential>) -> Result<Credential> {
    if let Some(live) = live.filter(|l| l.id == id) {
        return Ok(live.clone());
    }
    let raw = store::snapshot(id)?.context("saved credential is missing; add this account again")?;
    credential::parse(&raw)
}

fn process_running(pattern: &[&str]) -> bool {
    Command::new("pgrep")
        .args(pattern)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn restart_hint() -> String {
    let mut running = Vec::new();
    if process_running(&["-x", "agy"]) {
        running.push("agy");
    }
    if cfg!(target_os = "macos") && process_running(&["-f", "Antigravity.app/Contents/MacOS/"]) {
        running.push("Antigravity Desktop");
    }
    match running.as_slice() {
        [] => "The next agy session will use this account.".into(),
        [one] => format!("{one} is running with the old account in memory. Restart it to switch."),
        many => format!(
            "{} are running with the old account in memory. Restart them to switch.",
            many.join(" and ")
        ),
    }
}

struct Activation {
    from: Option<String>,
    autosaved: Option<String>,
    already_active: bool,
}

/// Make `target_id` the live account. The outgoing account's snapshot is refreshed first so its
/// newest tokens are kept, and an account that was never saved is saved rather than lost.
fn activate(reg: &mut Registry, target_id: &str) -> Result<Activation> {
    let live = live::read()?;
    let mut from = None;
    let mut autosaved = None;
    if let Some(current) = live.as_ref().and_then(|l| credential::parse(&l.raw).ok()) {
        let (id, created) = reg.upsert(&current, None)?;
        if created {
            autosaved = reg.find(&id).map(|a| a.label().to_string());
        }
        from = Some(id);
    }
    let already_active = from.as_deref() == Some(target_id);
    if !already_active {
        let raw = store::snapshot(target_id)?.context("saved credential is missing; add this account again")?;
        let cred = credential::parse(&raw)?;
        if cred.refresh_token.is_empty() && cred.access_expired() {
            bail!("the saved credential has expired and cannot be renewed; sign in to this account again");
        }
        if let Some(live) = &live {
            store_backup(&live.raw)?;
        }
        live::write(&raw)?;
        reg.previous = from.clone();
    }
    let target = reg
        .accounts
        .iter_mut()
        .find(|a| a.id == target_id)
        .context("account disappeared")?;
    target.last_used_at = Some(store::now());
    let target = target.clone();
    live::sync_gcp_settings(&target)?;
    reg.active = Some(target_id.to_string());
    reg.save()?;
    Ok(Activation {
        from,
        autosaved,
        already_active,
    })
}

fn store_backup(raw: &str) -> Result<()> {
    secrets::set(store::SERVICE, store::BACKUP_SLOT, raw)
}

fn fetch_quotas(reg: &Registry, indexes: &[usize], live: Option<&Credential>) -> Vec<Result<Quota, String>> {
    std::thread::scope(|scope| {
        let handles: Vec<_> = indexes
            .iter()
            .map(|&i| {
                let id = reg.accounts[i].id.clone();
                scope.spawn(move || {
                    let is_active = live.is_some_and(|l| l.id == id);
                    credential_for(&id, live)
                        .and_then(|cred| quota::fetch(&cred, is_active))
                        .map_err(|e| format!("{e:#}"))
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().unwrap_or_else(|_| Err("quota lookup crashed".into())))
            .collect()
    })
}

fn window_json(quota: &Quota, window: &str) -> Value {
    match quota.lowest(window) {
        Some((group, bucket)) => json!({
            "remaining_percent": bucket.remaining_percent,
            "resets_at": bucket.resets_at,
            "group": group.name,
        }),
        None => Value::Null,
    }
}

fn confirm(question: &str) -> Result<bool> {
    if !std::io::stdin().is_terminal() {
        bail!("refusing to continue without confirmation; pass --yes");
    }
    print!("{question} [y/N] ");
    std::io::stdout().flush()?;
    let mut answer = String::new();
    std::io::stdin().lock().read_line(&mut answer)?;
    Ok(matches!(answer.trim().to_lowercase().as_str(), "y" | "yes"))
}

// ---------------------------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------------------------

fn cmd_add(alias: Option<&str>, json: bool) -> Result<i32> {
    let live = live::read()?.context("agy is not signed in. Run `agy`, sign in, then try again")?;
    let cred = credential::parse(&live.raw).context("the live agy credential could not be read")?;
    let mut reg = Registry::load()?;
    let (id, created) = reg.upsert(&cred, alias)?;
    if reg.active.as_deref() != Some(&id) {
        reg.previous = reg.active.take().filter(|p| reg.find(p).is_some());
        reg.active = Some(id.clone());
    }
    reg.save()?;
    let account = reg.find(&id).context("account disappeared")?;
    if json {
        println!(
            "{}",
            json!({"id": id, "email": account.email, "alias": account.alias, "created": created})
        );
    } else {
        let verb = if created { "Saved" } else { "Updated" };
        println!(
            "{verb} {} {}",
            paint(account.label(), Style::Bold),
            paint(&format!("({})", describe(account)), Style::Dim)
        );
    }
    Ok(0)
}

fn describe(account: &store::Account) -> String {
    let mut parts = Vec::new();
    if account.alias.is_some() && !account.email.is_empty() {
        parts.push(account.email.clone());
    }
    if account.auth_method == "gcp" && !account.project_id.is_empty() {
        parts.push(format!("gcp:{}", account.project_id));
    }
    parts.push(account.id.clone());
    parts.join(", ")
}

fn cmd_login(alias: Option<&str>) -> Result<i32> {
    if !std::io::stdin().is_terminal() {
        bail!("login is interactive; run it in a terminal");
    }
    let agy = oauth::agy_path().context("agy was not found on PATH (set AGY_ACCOUNTS_AGY_PATH)")?;
    let mut reg = Registry::load()?;
    if let Some(alias) = alias {
        reg.check_alias(alias, None).or_else(|err| {
            // An alias that already exists is fine if the user signs back in to its owner; checked again later.
            if err.to_string().contains("already used") {
                Ok(())
            } else {
                Err(err)
            }
        })?;
    }

    // Keep the current account safe before signing agy out.
    let before = live::read()?;
    let mut from = None;
    if let Some(current) = before.as_ref().and_then(|l| credential::parse(&l.raw).ok()) {
        from = Some(reg.upsert(&current, None)?.0);
        reg.save()?;
    }
    if let Some(before) = &before {
        store_backup(&before.raw)?;
    }
    live::clear()?;

    println!("agy is now signed out. It will open next: sign in with the account you want to add,");
    println!("then quit agy (Ctrl+D or /quit) to finish.\n");
    let status = Command::new(&agy).status();

    let after = live::read()?;
    let Some(cred) = after.as_ref().and_then(|l| credential::parse(&l.raw).ok()) else {
        if let Some(before) = &before {
            live::write(&before.raw)?;
            println!("\nNo sign-in was detected. Your previous account has been restored.");
        } else {
            println!("\nNo sign-in was detected.");
        }
        return Ok(1);
    };
    status.context("could not start agy")?;

    let (id, created) = match reg.upsert(&cred, alias) {
        Ok(result) => result,
        Err(err) => {
            eprintln!("agy-accounts: {err:#}; saving without an alias");
            reg.upsert(&cred, None)?
        }
    };
    if from.as_deref() != Some(&id) {
        reg.previous = from;
    }
    reg.active = Some(id.clone());
    if let Some(account) = reg.accounts.iter_mut().find(|a| a.id == id) {
        account.last_used_at = Some(store::now());
    }
    reg.save()?;
    let account = reg.find(&id).context("account disappeared")?;
    live::sync_gcp_settings(account)?;
    let verb = if created { "Saved" } else { "Signed back in to" };
    println!(
        "\n{verb} {} {}",
        paint(account.label(), Style::Bold),
        paint(&format!("({})", describe(account)), Style::Dim)
    );
    println!("It is now the active account. `agy-accounts switch -` returns to the previous one.");
    Ok(0)
}

fn cmd_list(no_quota: bool, json: bool) -> Result<i32> {
    let reg = Registry::load()?;
    let live = live_credential()?;
    let live_id = live.as_ref().map(|l| l.id.clone());
    if reg.accounts.is_empty() && !json {
        println!("No accounts saved yet. Sign in with agy, then run `agy-accounts add --alias <name>`.");
        return Ok(0);
    }
    let indexes: Vec<usize> = (0..reg.accounts.len()).collect();
    let quotas: Vec<Option<Result<Quota, String>>> = if no_quota {
        indexes.iter().map(|_| None).collect()
    } else {
        fetch_quotas(&reg, &indexes, live.as_ref())
            .into_iter()
            .map(Some)
            .collect()
    };

    if json {
        let rows: Vec<Value> = reg
            .accounts
            .iter()
            .zip(&quotas)
            .enumerate()
            .map(|(i, (a, q))| {
                let mut row = json!({
                    "row": i + 1,
                    "id": a.id,
                    "email": a.email,
                    "alias": a.alias,
                    "active": live_id.as_deref() == Some(&a.id),
                    "auth_method": a.auth_method,
                    "project_id": if a.project_id.is_empty() { Value::Null } else { json!(a.project_id) },
                    "added_at": a.added_at,
                    "last_used_at": a.last_used_at,
                });
                match q {
                    Some(Ok(quota)) => {
                        row["plan"] = json!(quota.plan);
                        row["five_hour"] = window_json(quota, "5h");
                        row["weekly"] = window_json(quota, "weekly");
                    }
                    Some(Err(err)) => row["quota_error"] = json!(err),
                    None => {}
                }
                row
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&rows)?);
        return Ok(0);
    }

    print!("{}", render_accounts(&reg, &quotas, live_id.as_deref()));
    for (i, q) in quotas.iter().enumerate() {
        if let Some(Err(err)) = q {
            println!(
                "{}",
                paint(&format!("  row {}: quota unavailable: {err}", i + 1), Style::Dim)
            );
        }
    }
    if let Some(live) = &live
        && reg.find(&live.id).is_none()
    {
        let who = if live.email.is_empty() {
            "an unsaved account"
        } else {
            &live.email
        };
        println!("\nagy is signed in to {who}, which is not saved. Run `agy-accounts add` to keep it.");
    }
    Ok(0)
}

fn render_accounts(reg: &Registry, quotas: &[Option<Result<Quota, String>>], live_id: Option<&str>) -> String {
    let with_quota = quotas.iter().any(Option::is_some);
    let mut headers = vec![" ", "#", "ACCOUNT", "ALIAS"];
    if with_quota {
        headers.extend(["PLAN", "5H", "WEEKLY", "NEXT RESET"]);
    }
    let mut rows = Vec::new();
    for (i, account) in reg.accounts.iter().enumerate() {
        let active = live_id == Some(&account.id);
        let name_style = if active { Style::Bold } else { Style::Plain };
        let mut email = if account.email.is_empty() {
            account.id.clone()
        } else {
            account.email.clone()
        };
        if account.auth_method == "gcp" && !account.project_id.is_empty() {
            email.push_str(&format!(" [gcp:{}]", account.project_id));
        }
        let mut row = vec![
            cell(if active { "*" } else { "" }, Style::Green),
            cell((i + 1).to_string(), Style::Dim),
            cell(email, name_style),
            cell(account.alias.clone().unwrap_or_default(), Style::Cyan),
        ];
        if with_quota {
            match &quotas[i] {
                Some(Ok(quota)) => {
                    let five = quota.lowest("5h").map(|(_, b)| b);
                    let week = quota.lowest("weekly").map(|(_, b)| b);
                    let percent = |b: Option<&quota::Bucket>| match b {
                        Some(b) => cell(
                            format!("{}%", b.remaining_percent),
                            ui::percent_style(b.remaining_percent),
                        ),
                        None => cell("-", Style::Dim),
                    };
                    // Show the reset of whichever window is tighter.
                    let tight = [five, week].into_iter().flatten().min_by_key(|b| b.remaining_percent);
                    let reset = tight
                        .and_then(|b| b.resets_at)
                        .map(ui::until)
                        .unwrap_or_else(|| "-".into());
                    row.extend([
                        cell(quota.plan.clone(), Style::Plain),
                        percent(five),
                        percent(week),
                        cell(reset, Style::Dim),
                    ]);
                }
                _ => row.extend([
                    cell("?", Style::Dim),
                    cell("-", Style::Dim),
                    cell("-", Style::Dim),
                    cell("-", Style::Dim),
                ]),
            }
        }
        rows.push(row);
    }
    ui::table(&headers, &rows)
}

fn cmd_switch(query: Option<&str>, json: bool) -> Result<i32> {
    let mut reg = Registry::load()?;
    if reg.accounts.is_empty() {
        bail!("no accounts saved yet. Run `agy-accounts add` first");
    }
    let index = match query {
        Some("-") => {
            let previous = reg
                .previous
                .clone()
                .context("there is no previous account to switch back to")?;
            reg.accounts
                .iter()
                .position(|a| a.id == previous)
                .context("the previous account was removed")?
        }
        Some(query) => reg.resolve(query)?,
        None => {
            if json || !std::io::stdin().is_terminal() {
                bail!("say which account to switch to (row number, alias or email)");
            }
            let live_id = live_credential()?.map(|l| l.id);
            let none: Vec<Option<Result<Quota, String>>> = reg.accounts.iter().map(|_| None).collect();
            print!("{}", render_accounts(&reg, &none, live_id.as_deref()));
            print!("\nSwitch to (row, alias or email): ");
            std::io::stdout().flush()?;
            let mut answer = String::new();
            std::io::stdin().lock().read_line(&mut answer)?;
            if answer.trim().is_empty() {
                return Ok(1);
            }
            reg.resolve(&answer)?
        }
    };
    let target_id = reg.accounts[index].id.clone();
    let outcome = activate(&mut reg, &target_id)?;
    let target = reg.find(&target_id).context("account disappeared")?;
    if json {
        println!(
            "{}",
            json!({"id": target.id, "email": target.email, "alias": target.alias, "previous": outcome.from,
                   "already_active": outcome.already_active})
        );
        return Ok(0);
    }
    if let Some(saved) = &outcome.autosaved {
        println!("Saved the account you were signed in to ({saved}) so it is not lost.");
    }
    if outcome.already_active {
        println!("{} is already the active account.", paint(target.label(), Style::Bold));
    } else {
        println!(
            "Switched to {} {}",
            paint(target.label(), Style::Bold),
            paint(&format!("({})", describe(target)), Style::Dim)
        );
        println!("{}", restart_hint());
    }
    Ok(0)
}

fn cmd_current(json: bool) -> Result<i32> {
    let Some(live) = live::read()? else {
        if json {
            println!("null");
        } else {
            println!("agy is not signed in.");
        }
        return Ok(1);
    };
    let cred = credential::parse(&live.raw).context("the live agy credential could not be read")?;
    let reg = Registry::load()?;
    let saved = reg.find(&cred.id);
    if json {
        println!(
            "{}",
            json!({"id": cred.id, "email": cred.email, "alias": saved.and_then(|a| a.alias.clone()),
                   "saved": saved.is_some(), "auth_method": cred.auth_method, "source": live.source,
                   "access_token_expires_at": cred.expiry})
        );
        return Ok(0);
    }
    let name = if cred.email.is_empty() {
        cred.id.clone()
    } else {
        cred.email.clone()
    };
    match saved {
        Some(account) => match &account.alias {
            Some(alias) => println!("{name} ({alias})"),
            None => println!("{name}"),
        },
        None => println!("{name} (not saved; run `agy-accounts add`)"),
    }
    Ok(0)
}

fn cmd_usage(query: Option<&str>, all: bool, json: bool) -> Result<i32> {
    let reg = Registry::load()?;
    let live = live_credential()?;
    let indexes: Vec<usize> = if all {
        (0..reg.accounts.len()).collect()
    } else if let Some(query) = query {
        vec![reg.resolve(query)?]
    } else {
        let live = live
            .as_ref()
            .context("agy is not signed in; name an account or pass --all")?;
        match reg.accounts.iter().position(|a| a.id == live.id) {
            Some(i) => vec![i],
            None => {
                // Signed in but not saved: still answer for the live credential.
                let result = quota::fetch(live, true).map_err(|e| format!("{e:#}"));
                let name = if live.email.is_empty() {
                    live.id.clone()
                } else {
                    live.email.clone()
                };
                return print_usage(&[(name, result)], json);
            }
        }
    };
    if indexes.is_empty() {
        bail!("no accounts saved yet. Run `agy-accounts add` first");
    }
    let quotas = fetch_quotas(&reg, &indexes, live.as_ref());
    let named: Vec<(String, Result<Quota, String>)> = indexes
        .iter()
        .zip(quotas)
        .map(|(&i, q)| {
            let a = &reg.accounts[i];
            let name = match (&a.alias, a.email.is_empty()) {
                (Some(alias), false) => format!("{} ({alias})", a.email),
                _ => a.label().to_string(),
            };
            (name, q)
        })
        .collect();
    print_usage(&named, json)
}

fn print_usage(entries: &[(String, Result<Quota, String>)], json: bool) -> Result<i32> {
    let failed = entries.iter().all(|(_, q)| q.is_err());
    if json {
        let out: Vec<Value> = entries
            .iter()
            .map(|(name, q)| match q {
                Ok(quota) => json!({"account": name, "plan": quota.plan, "groups": quota.groups}),
                Err(err) => json!({"account": name, "error": err}),
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&out)?);
        return Ok(if failed { 1 } else { 0 });
    }
    for (n, (name, q)) in entries.iter().enumerate() {
        if n > 0 {
            println!();
        }
        match q {
            Err(err) => println!(
                "{}  {}",
                paint(name, Style::Bold),
                paint(&format!("quota unavailable: {err}"), Style::Dim)
            ),
            Ok(quota) => {
                let plan = if quota.plan.is_empty() {
                    String::new()
                } else {
                    format!("  {}", quota.plan)
                };
                println!("{}{}", paint(name, Style::Bold), paint(&plan, Style::Cyan));
                if quota.groups.is_empty() {
                    println!("{}", paint("  no quota groups reported", Style::Dim));
                    continue;
                }
                let mut rows = Vec::new();
                for group in &quota.groups {
                    let mut row = vec![cell(format!("  {}", group.name), Style::Plain)];
                    for window in ["5h", "weekly"] {
                        match group.buckets.iter().find(|b| b.window == window) {
                            Some(b) => {
                                row.push(cell(
                                    format!("{}%", b.remaining_percent),
                                    ui::percent_style(b.remaining_percent),
                                ));
                                row.push(cell(
                                    b.resets_at.map(ui::until).unwrap_or_else(|| "-".into()),
                                    Style::Dim,
                                ));
                            }
                            None => row.extend([cell("-", Style::Dim), cell("-", Style::Dim)]),
                        }
                    }
                    rows.push(row);
                }
                print!("{}", ui::table(&["  GROUP", "5H", "RESETS", "WEEKLY", "RESETS"], &rows));
            }
        }
    }
    Ok(if failed { 1 } else { 0 })
}

fn cmd_rotate(force: bool, threshold: u8, json: bool) -> Result<i32> {
    let mut reg = Registry::load()?;
    if reg.accounts.len() < 2 {
        bail!("rotation needs at least two saved accounts");
    }
    let live = live_credential()?;
    let live_id = live.as_ref().map(|l| l.id.clone());
    let indexes: Vec<usize> = (0..reg.accounts.len()).collect();
    let quotas = fetch_quotas(&reg, &indexes, live.as_ref());
    let headroom = |i: usize| quotas[i].as_ref().ok().and_then(Quota::headroom);

    let active = reg.accounts.iter().position(|a| Some(&a.id) == live_id.as_ref());
    let active_left = active.and_then(headroom);
    if !force
        && let (Some(i), Some(left)) = (active, active_left)
        && left > threshold
    {
        if json {
            println!(
                "{}",
                json!({"switched": false, "active": reg.accounts[i].id, "remaining_percent": left})
            );
        } else {
            println!(
                "{} still has {left}% left. Staying put.",
                paint(reg.accounts[i].label(), Style::Bold)
            );
        }
        return Ok(0);
    }
    // Best candidate: the other account with the most headroom above the threshold.
    let best = indexes
        .iter()
        .filter(|&&i| Some(i) != active)
        .filter_map(|&i| headroom(i).map(|left| (left, i)))
        .filter(|(left, _)| *left > threshold)
        .max_by_key(|(left, i)| (*left, std::cmp::Reverse(*i)));
    let Some((left, index)) = best else {
        let soonest = quotas
            .iter()
            .filter_map(|q| q.as_ref().ok())
            .flat_map(|q| q.groups.iter().flat_map(|g| g.buckets.iter()))
            .filter(|b| b.remaining_percent <= threshold)
            .filter_map(|b| b.resets_at)
            .min();
        let when = soonest
            .map(|at| format!(" The first limit resets {}.", ui::until(at)))
            .unwrap_or_default();
        if json {
            println!(
                "{}",
                json!({"switched": false, "reason": "no_account_with_quota", "next_reset": soonest})
            );
        } else {
            println!("No other account has more than {threshold}% quota left.{when}");
        }
        return Ok(2);
    };
    let target_id = reg.accounts[index].id.clone();
    activate(&mut reg, &target_id)?;
    let target = reg.find(&target_id).context("account disappeared")?;
    if json {
        println!(
            "{}",
            json!({"switched": true, "active": target.id, "email": target.email, "remaining_percent": left})
        );
    } else {
        println!("Switched to {} with {left}% left.", paint(target.label(), Style::Bold));
        println!("{}", restart_hint());
    }
    Ok(0)
}

fn cmd_alias(query: &str, alias: Option<&str>, clear: bool) -> Result<i32> {
    let mut reg = Registry::load()?;
    let index = reg.resolve(query)?;
    match (alias, clear) {
        (Some(_), true) => bail!("pass either a new alias or --clear, not both"),
        (None, false) => bail!("give the new alias, or --clear to remove it"),
        (Some(alias), false) => {
            let id = reg.accounts[index].id.clone();
            reg.check_alias(alias, Some(&id))?;
            reg.accounts[index].alias = Some(alias.to_string());
            reg.save()?;
            println!("{} is now \"{alias}\".", describe_plain(&reg.accounts[index]));
        }
        (None, true) => {
            reg.accounts[index].alias = None;
            reg.save()?;
            println!("Cleared the alias of {}.", describe_plain(&reg.accounts[index]));
        }
    }
    Ok(0)
}

fn describe_plain(account: &store::Account) -> &str {
    if account.email.is_empty() {
        &account.id
    } else {
        &account.email
    }
}

fn cmd_remove(query: &str, yes: bool) -> Result<i32> {
    let mut reg = Registry::load()?;
    let index = reg.resolve(query)?;
    let account = reg.accounts[index].clone();
    if !yes && !confirm(&format!("Forget {} ({})?", account.label(), describe(&account)))? {
        println!("Nothing removed.");
        return Ok(1);
    }
    store::delete_snapshot(&account.id)?;
    reg.accounts.remove(index);
    if reg.active.as_deref() == Some(&account.id) {
        reg.active = None;
    }
    if reg.previous.as_deref() == Some(&account.id) {
        reg.previous = None;
    }
    reg.save()?;
    println!("Removed {}.", account.label());
    if live_credential()?.is_some_and(|l| l.id == account.id) {
        println!("agy itself is still signed in to it. Switch to another account to change that.");
    }
    Ok(0)
}

fn cmd_doctor() -> Result<i32> {
    let mut problems = 0;
    let mut line = |label: &str, value: String, ok: bool| {
        let mark = if ok {
            paint("ok", Style::Green)
        } else {
            paint("!!", Style::Red)
        };
        println!("{mark}  {label:<18} {value}");
        if !ok {
            problems += 1;
        }
    };
    line("secret storage", secrets::backend().name().to_string(), true);
    line("registry", store::registry_file().display().to_string(), true);
    match Registry::load() {
        Ok(reg) => {
            let missing = reg
                .accounts
                .iter()
                .filter(|a| !matches!(store::snapshot(&a.id), Ok(Some(_))))
                .count();
            let detail = if missing == 0 {
                String::new()
            } else {
                format!(", {missing} with a missing credential")
            };
            line(
                "saved accounts",
                format!("{}{detail}", reg.accounts.len()),
                missing == 0,
            );
        }
        Err(err) => line("saved accounts", format!("{err:#}"), false),
    }
    match live::read() {
        Ok(Some(live)) => match credential::parse(&live.raw) {
            Ok(cred) => {
                let who = if cred.email.is_empty() {
                    cred.id.clone()
                } else {
                    cred.email.clone()
                };
                let token = match (cred.access_expired(), cred.refresh_token.is_empty()) {
                    (false, _) => "access token valid",
                    (true, false) => "access token expired, refresh token present",
                    (true, true) => "expired with no refresh token",
                };
                line(
                    "live credential",
                    format!("{who} via {} ({token})", live.source),
                    !(cred.access_expired() && cred.refresh_token.is_empty()),
                );
            }
            Err(err) => line("live credential", format!("unreadable: {err:#}"), false),
        },
        Ok(None) => line("live credential", "agy is signed out".into(), false),
        Err(err) => line("live credential", format!("{err:#}"), false),
    }
    match oauth::agy_path() {
        Some(path) => {
            let version = oauth::agy_version().unwrap_or_else(|| "unknown version".into());
            line("agy", format!("{} ({version})", path.display()), true);
            match oauth::candidate_count() {
                Ok(_) => line("token refresh", "OAuth client found in agy".into(), true),
                Err(err) => line("token refresh", format!("{err:#}"), false),
            }
        }
        None => line("agy", "not found on PATH".into(), false),
    }
    if process_running(&["-x", "agy"]) {
        println!("    agy is running; it keeps its account in memory until restarted.");
    }
    Ok(if problems == 0 { 0 } else { 1 })
}
