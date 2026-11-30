# Antigravity Multi-Account Switcher (`agy-accounts`)

[![CI](https://github.com/saumiktewari/antigravity-multi-account/actions/workflows/ci.yml/badge.svg)](https://github.com/saumiktewari/antigravity-multi-account/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/saumiktewari/antigravity-multi-account)](https://github.com/saumiktewari/antigravity-multi-account/releases)
[![crates.io](https://img.shields.io/crates/v/antigravity-multi-account)](https://crates.io/crates/antigravity-multi-account)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

**Use multiple Google accounts with Google Antigravity CLI (`agy`).** `agy-accounts` saves each account once, switches between them in one command, and shows the plan and remaining quota for every account, so you never sign out and back in again.

It is a single small Rust binary for macOS and Linux. No runtime, no daemon, no telemetry.

```console
$ agy-accounts list
   #  ACCOUNT              ALIAS     PLAN   5H    WEEKLY  NEXT RESET
*  1  you@gmail.com        personal  Ultra  96%   99%     in 3h 56m
   2  you@company.com      work      Pro    12%   71%     in 41m
   3  sandbox@gmail.com    test      Free   100%  100%    -

$ agy-accounts switch work
Switched to work (you@company.com, acc_5f1c22d9)
The next agy session will use this account.
```

## Why

Antigravity CLI holds one signed-in Google account at a time. If you have a personal account, a work account and a test account, moving between them means logging out and going through the browser sign-in every time. `agy-accounts` keeps a snapshot of each account's credential in your OS keychain and swaps the live one in place.

## Features

- **One-command switching** by row number, alias, email or account ID, plus `switch -` to jump back to the previous account.
- **Plan and quota at a glance**: plan tier, 5-hour and weekly quota, and the next reset for every saved account.
- **Per-model quota**: `usage` breaks quota down by model group, the same numbers as `agy /usage`.
- **Quota-aware rotation**: `rotate` moves you to the account with the most quota left when the active one is running low.
- **Nothing gets lost**: switching first saves the outgoing account's newest tokens, and an account you never saved is saved automatically before it is replaced.
- **Secrets stay in the keychain**: credentials are stored in the macOS Keychain or the Linux Secret Service, never in a plaintext file unless no keyring exists.
- **Google Cloud pay-as-you-go accounts**: the same Google login can hold a personal profile and separate per-project profiles; `settings.json` follows the active one.
- **Scriptable**: `--json` on every read command and meaningful exit codes.

## Install

**Prebuilt binary** (macOS and Linux, Apple Silicon and x86-64):

```sh
curl -fsSL https://raw.githubusercontent.com/saumiktewari/antigravity-multi-account/main/install.sh | sh
```

**Homebrew:**

```sh
brew install saumiktewari/tap/agy-accounts
```

**With Cargo:**

```sh
cargo install antigravity-multi-account
```

You need Antigravity CLI (`agy`) installed. Windows is not supported yet.

## Quick start

```sh
# 1. Save the account agy is signed in to right now.
agy-accounts add --alias personal

# 2. Add another account. This signs agy out, opens it so you can sign in
#    with the other account, and saves that one when you quit agy.
agy-accounts login --alias work

# 3. See everything, then switch.
agy-accounts list
agy-accounts switch personal
agy-accounts switch -          # back to the previous account
```

A running `agy` session keeps its account in memory, so restart `agy` after switching. `agy-accounts` tells you when one is running.

## Commands

| Command | What it does |
| --- | --- |
| `agy-accounts add [--alias NAME]` | Save the account agy is signed in to |
| `agy-accounts login [--alias NAME]` | Sign in to another account through agy and save it |
| `agy-accounts list [--no-quota]` | List accounts with plan and quota (`ls`) |
| `agy-accounts switch [QUERY \| -]` | Switch account; `-` is the previous one (`use`) |
| `agy-accounts current` | Print the account agy is signed in to |
| `agy-accounts usage [QUERY] [--all]` | Quota per model group |
| `agy-accounts rotate [--threshold N] [--force]` | Switch to the account with the most quota left |
| `agy-accounts alias QUERY NAME` / `--clear` | Set or clear an alias |
| `agy-accounts remove QUERY [--yes]` | Forget a saved account (`rm`) |
| `agy-accounts doctor` | Check storage, the live credential and the agy install |

`QUERY` is a row number, alias, email, account ID, or any unique part of one. Global flags: `--json`, `--no-color` (`NO_COLOR` is honoured).

### Rotating on quota

```sh
agy-accounts rotate               # switch only if the active account is at or below 5%
agy-accounts rotate --threshold 20
agy-accounts rotate --force       # always move to the account with the most quota
```

Exit code `0` means the active account is fine or a switch happened; `2` means no saved account has quota left, and the message says when the first limit resets.

## How it works

Antigravity CLI stores one OAuth credential in the OS keyring (service `gemini`, account `antigravity`), with a file fallback under `~/.gemini/antigravity-cli/`. `agy-accounts`:

1. copies that credential into its own keyring entries (service `agy-accounts`), one per account;
2. on `switch`, saves the outgoing account, backs up the live credential, and writes the chosen snapshot back byte for byte;
3. for quota, calls the same Code Assist endpoints `agy /usage` uses, refreshing an expired access token in memory with the OAuth client found in your installed `agy` binary. No client ID or secret is shipped in this repository.

Only account metadata (email, alias, timestamps) is written to `~/.config/agy-accounts/registry.json`. The only network calls are to Google's OAuth and Code Assist endpoints.

| Platform | Where credentials are kept |
| --- | --- |
| macOS | Keychain, through `/usr/bin/security` (the same mechanism agy uses) |
| Linux with a Secret Service | libsecret, through `secret-tool` |
| Linux without a keyring | `0600` files under `~/.config/agy-accounts/secrets/` |

### Environment variables

| Variable | Purpose |
| --- | --- |
| `AGY_ACCOUNTS_HOME` | Registry directory (default `~/.config/agy-accounts`) |
| `AGY_ACCOUNTS_BACKEND` | Force `keychain`, `secret-tool` or `file` |
| `AGY_ACCOUNTS_AGY_PATH` | Path to the real `agy` binary if it is not on `PATH` or is wrapped by a script |
| `AGY_ACCOUNTS_GEMINI_DIR` | Antigravity state directory (default `~/.gemini`) |
| `AGY_ACCOUNTS_CLIENT_ID`, `AGY_ACCOUNTS_CLIENT_SECRET` | Override the OAuth client used for token refresh |

## FAQ

**How do I use multiple Google accounts with Antigravity CLI?**
Sign in to the first account with `agy`, run `agy-accounts add --alias personal`, then `agy-accounts login --alias work` for each additional account. After that, `agy-accounts switch <alias>` changes accounts without a browser sign-in.

**Does it work with the Antigravity Desktop app?**
Partly. Desktop reads the same keyring credential as the CLI, so it picks up the switched account after a restart. `agy-accounts` does not snapshot Desktop's own profile data (cookies and local storage), so Desktop may still show the previous account's name in places.

**Is it safe?**
Credentials never leave your machine except to Google, and they are kept in your OS keychain. The code is small enough to read in one sitting, and the test suite runs the real binary against a throwaway directory.

**Is this an official Google tool?**
No. See the disclaimer below.

**Does switching log out my other sessions?**
No. Each account keeps its own refresh token, and switching only changes which one agy reads at start-up.

## Development

```sh
cargo test                                   # unit tests + end-to-end tests in a sandbox
cargo clippy --all-targets -- -D warnings
cargo fmt --check
```

The end-to-end tests use the file backend with temporary directories, so they never touch your keychain or your agy login. Issues and pull requests are welcome.

## Status and limitations

- Version 0.1. `add`, `list`, `switch`, `usage`, token refresh and quota are tested on macOS against a real account. The interactive `login` flow and the Linux Secret Service backend are covered by code review and sandbox tests only, so please open an issue if either misbehaves.
- Windows is not supported.
- The quota endpoints are internal to Antigravity and may change without notice. Switching does not depend on them: `list --no-quota` works offline.

## Author

Built by **[Saumik Tewari](https://github.com/saumiktewari)**, a Y Combinator founder building [Swades AI](https://swades.ai). I use Antigravity across several accounts every day and wanted switching to take one command. If this saves you time, a star helps other people find it.

## Acknowledgements

Inspired by [fikrilal/agy-auth](https://github.com/fikrilal/agy-auth), whose documentation of how Antigravity stores credentials made this much quicker to build. This is an independent implementation in Rust.

## Disclaimer

This project is not affiliated with, endorsed by, or supported by Google. "Antigravity" and "Gemini" are trademarks of Google LLC. Quota lookups use the public OAuth client that ships inside Antigravity CLI. Review Google's terms of service and your organisation's policies before using it, especially with work or enterprise accounts. Use at your own risk.

## License

[MIT](LICENSE)
