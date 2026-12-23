//! Read-only, request-scoped Codex authentication for the macOS CLI.
//! Orca owns selection; Codex owns refresh. Neither the account list nor the
//! credential belongs in Pi's registry, auth store, recording or diagnostics.

use crate::error::{Error, Result};
use futures::future::BoxFuture;

pub fn requested(setting: Option<&str>, cli_key: Option<&str>) -> bool {
    cfg!(target_os = "macos")
        && setting == Some("1")
        && cli_key.is_none_or(|key| key.trim().is_empty())
}

pub fn resolve() -> BoxFuture<'static, Result<String>> {
    #[cfg(unix)]
    return Box::pin(managed::borrow());
    #[cfg(not(unix))]
    Box::pin(async { Err(Error::auth("Orca Codex requires macOS")) })
}

#[cfg(unix)]
mod managed {
    use super::{Error, Result};
    use crate::agent_cx::AgentCx;
    use crate::auth::{codex_access_token_from_value, read_managed_auth};
    use crate::providers::openai_responses::extract_chatgpt_account_id;
    use base64::Engine as _;
    use serde_json::Value;
    use std::path::Path;
    use std::process::Stdio;
    use std::time::Duration;
    use uuid::Uuid;

    const CLI: &str = "/Applications/Orca.app/Contents/Resources/bin/orca";
    const ACCOUNTS: &str = "Library/Application Support/orca/codex-accounts";

    fn unavailable() -> Error {
        Error::auth("Select a signed-in managed Codex account in local Orca or unset PI_ORCA_CODEX")
    }

    pub(super) async fn borrow() -> Result<String> {
        let home = std::env::home_dir()
            .filter(|path| path.is_absolute())
            .ok_or_else(unavailable)?;
        borrow_from(Path::new(CLI), home).await
    }

    async fn borrow_from(cli: &Path, home: std::path::PathBuf) -> Result<String> {
        // The launcher honors CLI handoff, shell and remote-routing variables.
        // Use the packaged CLI, never a caller's selected executable or server.
        let output = AgentCx::for_current_or_request()
            .process()
            .command(cli)
            .args(["account", "list", "--agent", "codex", "--json"])
            .current_dir("/")
            .env_clear()
            .env("HOME", &home)
            .env("PATH", "/usr/bin:/bin")
            .env("ORCA_DISABLE_BUN_AOT_RUNTIME", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| unavailable())?
            .wait_with_output_limited(1024 * 1024, Duration::from_secs(5))
            .await
            .map_err(|_| unavailable())?;
        if !output.status.success() {
            return Err(unavailable());
        }
        let roster = serde_json::from_slice(&output.stdout).map_err(|_| unavailable())?;
        asupersync::runtime::spawn_blocking(move || {
            selected_token(&home, &roster, chrono::Utc::now().timestamp())
        })
        .await
    }

    // Orca 1.4.316: the host slot is distinct from WSL, per-chat policy and
    // the system sign-in (null). Only the selected account needs to be usable.
    fn selection(roster: &Value) -> Option<(Uuid, &str)> {
        if !roster.get("ok")?.as_bool()? {
            return None;
        }
        let result = roster.get("result")?;
        let host = result
            .pointer("/activeAccountIdsByRuntime/host")?
            .as_str()?;
        let id = Uuid::parse_str(host).ok()?;
        if id.to_string() != host {
            return None;
        }
        let mut rows = result
            .get("accounts")?
            .as_array()?
            .iter()
            .filter(|row| row.get("id").and_then(Value::as_str) == Some(host));
        let row = rows.next()?;
        if rows.next().is_some()
            || row.get("managedHomeRuntime")?.as_str()? != "host"
            || row
                .get("mismatchedLogin")
                .is_some_and(|v| !v.is_null() && v.as_bool() != Some(false))
            || ["needsSignIn", "invalid"]
                .iter()
                .any(|key| row.get(*key).is_some_and(|v| v.as_bool() != Some(false)))
        {
            return None;
        }
        // Orca derives providerAccountId from tokens.account_id or the
        // ChatGPT claim. workspaceAccountId can be a separate workspace.
        let provider = row.get("providerAccountId")?.as_str()?;
        (!provider.is_empty()).then_some((id, provider))
    }

    fn selected_token(home: &Path, roster: &Value, now: i64) -> Result<String> {
        let (id, provider) = selection(roster).ok_or_else(unavailable)?;
        let path = home
            .join(ACCOUNTS)
            .join(id.to_string())
            .join("home/auth.json");
        let auth = read_managed_auth(&path).ok_or_else(unavailable)?;
        let token = codex_access_token_from_value(&auth).ok_or_else(unavailable)?;
        validate(&token, &auth, provider, now).ok_or_else(|| {
            Error::auth("Invalid or expired managed Codex sign-in. Reauthenticate in Orca.")
        })?;
        Ok(token)
    }

    // Local sanity and consistency checks, not signature verification. The
    // backend authenticates the bearer. Orca's roster UUID is NOT a ChatGPT ID.
    fn validate(token: &str, auth: &Value, provider: &str, now: i64) -> Option<()> {
        if token.split('.').any(|segment| {
            segment.is_empty()
                || !segment
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        }) {
            return None;
        }
        let account = extract_chatgpt_account_id(token)?;
        if account != provider
            || account.len() > 256
            || !account.bytes().all(|byte| byte.is_ascii_graphic())
        {
            return None;
        }
        let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(token.split('.').nth(1)?)
            .ok()?;
        let claims: Value = serde_json::from_slice(&bytes).ok()?;
        if claims.get("exp")?.as_i64()? <= now.saturating_add(30) {
            return None;
        }
        for identity in [
            auth.pointer("/tokens/account_id"),
            auth.pointer("/tokens/accountId"),
            auth.get("account_id"),
            auth.get("accountId"),
        ]
        .into_iter()
        .flatten()
        {
            if !identity.is_null() && identity.as_str()? != account {
                return None;
            }
        }
        Some(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use serde_json::json;

        const A: &str = "11111111-2222-3333-4444-555555555555";
        const B: &str = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";

        fn roster(host: &str) -> Value {
            json!({"ok":true,"result":{
                "activeAccountIdsByRuntime":{"host":host},
                "accounts":[
                    {"id":A,"managedHomeRuntime":"host","providerAccountId":"alpha",
                     "workspaceAccountId":"different-workspace"},
                    {"id":B,"managedHomeRuntime":"host","providerAccountId":"beta"}
                ]
            }})
        }

        fn jwt(account: &str, expiration: i64) -> String {
            let claims = json!({"exp":expiration,"https://api.openai.com/auth":{
                "chatgpt_account_id":account
            }});
            let payload =
                base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(claims.to_string());
            format!("e30.{payload}.sig")
        }

        #[test]
        fn host_selection_must_be_unique_local_and_signed_in() -> anyhow::Result<()> {
            use anyhow::Context as _;

            let mut data = roster(A);
            let row = |data: &mut Value, index: usize, field: &str, value: Value| {
                let account = data
                    .pointer_mut("/result/accounts")?
                    .get_mut(index)?
                    .as_object_mut()?;
                account.insert(field.to_owned(), value);
                Some(())
            };
            row(&mut data, 0, "mismatchedLogin", json!(false)).context("host")?;
            row(&mut data, 1, "needsSignIn", json!(true)).context("other")?;
            assert!(selection(&data).is_some());
            for bad in [Value::Null, json!("../home"), json!(B), json!("system")] {
                *data
                    .pointer_mut("/result/activeAccountIdsByRuntime/host")
                    .context("selection")? = bad;
                assert!(selection(&data).is_none());
            }
            for (field, bad) in [
                ("id", json!(A)),
                ("managedHomeRuntime", json!("wsl")),
                ("providerAccountId", Value::Null),
                ("mismatchedLogin", json!({})),
                ("needsSignIn", json!(true)),
                ("invalid", json!(true)),
            ] {
                let mut data = roster(if field == "id" { A } else { B });
                row(&mut data, 1, field, bad).context("account B")?;
                assert!(selection(&data).is_none(), "{field}");
            }
            Ok(())
        }

        #[test]
        fn bounded_cli_lookup_uses_only_the_selected_managed_home() -> anyhow::Result<()> {
            use std::os::unix::fs::PermissionsExt as _;

            let temp = tempfile::tempdir()?;
            let home = temp.path();
            let cli = home.join("fixture-cli");
            std::fs::write(
                &cli,
                r#"#!/bin/sh
[ "$*" = "account list --agent codex --json" ] || exit 1
[ "$PWD" = / ] && [ "$PATH" = /usr/bin:/bin ] || exit 2
[ -z "$ORCA_CLI_COMMAND$NODE_OPTIONS$CODEX_HOME" ] || exit 3
exec /bin/cat "$HOME/roster"
"#,
            )?;
            std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o700))?;
            let dir = home.join(ACCOUNTS).join(A).join("home");
            std::fs::create_dir_all(&dir)?;
            let token = jwt("alpha", i64::MAX);
            std::fs::write(
                dir.join("auth.json"),
                json!({"tokens":{"access_token":token}}).to_string(),
            )?;
            let runtime = asupersync::runtime::RuntimeBuilder::current_thread().build()?;
            let lookup = || runtime.block_on(borrow_from(&cli, home.to_path_buf()));
            std::fs::write(home.join("roster"), roster(A).to_string())?;
            assert_eq!(lookup()?, token);
            std::fs::write(home.join("roster"), b"bad fixture output")?;
            let error = lookup().expect_err("invalid roster");
            assert!(!error.to_string().contains("fixture"));
            Ok(())
        }

        #[test]
        fn follows_selection_and_refresh_without_writing() -> anyhow::Result<()> {
            let temp = tempfile::tempdir()?;
            let home = temp.path();
            for (id, account, expiry) in [(A, "alpha", 200), (B, "beta", 220), (B, "beta", 240)] {
                let dir = home.join(ACCOUNTS).join(id).join("home");
                std::fs::create_dir_all(&dir)?;
                let path = dir.join("auth.json");
                let token = jwt(account, expiry);
                let auth = json!({"tokens":{"access_token":token,"account_id":account}});
                let raw = serde_json::to_vec(&auth)?;
                std::fs::write(&path, &raw)?;
                let data = roster(id);
                assert_eq!(selected_token(home, &data, 100)?, token);
                assert_eq!(std::fs::read(path)?, raw);
                assert!(selected_token(home, &data, expiry).is_err());
            }
            assert!(!home.join(".pi").exists());
            let mut wrong = roster(A);
            *wrong
                .pointer_mut("/result/accounts/0/providerAccountId")
                .ok_or_else(|| anyhow::anyhow!("fixture has no provider ID"))? = json!("beta");
            let error = selected_token(home, &wrong, 100).expect_err("wrong provider identity");
            assert!(!error.to_string().contains("alpha") && !error.to_string().contains(A));
            Ok(())
        }

        #[test]
        fn rejects_malformed_expired_and_mismatched_credentials() {
            let empty = Value::Null;
            for token in ["opaque", "a.b.", "a..b", "a.b.c.d", "a.b.c\n"] {
                assert!(validate(token, &empty, "alpha", 100).is_none());
            }
            let mismatch = json!({"tokens":{"account_id":"beta"}});
            assert!(validate(&jwt("alpha", 200), &mismatch, "alpha", 100).is_none());
            assert!(validate(&jwt("alpha", 130), &empty, "alpha", 100).is_none());
            assert!(validate(&jwt("a\nb", 200), &empty, "a\nb", 100).is_none());
        }

        #[test]
        fn missing_or_linked_home_does_not_fall_back() -> std::io::Result<()> {
            let temp = tempfile::tempdir()?;
            let home = temp.path();
            assert!(selected_token(home, &roster(A), 100).is_err());
            let dir = home.join(ACCOUNTS).join(A).join("home");
            std::fs::create_dir_all(&dir)?;
            let other = home.join("other.json");
            std::fs::write(
                &other,
                json!({"access_token":jwt("alpha", 200)}).to_string(),
            )?;
            std::os::unix::fs::symlink(other, dir.join("auth.json"))?;
            assert!(selected_token(home, &roster(A), 100).is_err());
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn opt_in_requires_exact_flag_and_no_explicit_key() {
        for setting in [None, Some(""), Some("true"), Some("0"), Some(" 1")] {
            assert!(!super::requested(setting, None));
        }
        assert!(!super::requested(Some("1"), Some("explicit")));
        let supported = cfg!(target_os = "macos");
        assert_eq!(super::requested(Some("1"), None), supported);
    }
}
