//! Which ChatGPT account a Codex home is signed in to.
//!
//! Codex logs carry no account identity, so it is taken from the login file next to them. Only the ids
//! of the workspace and the user are used, and only to compute a one-way fingerprint: tokens, ids and
//! e-mail addresses are never kept, logged or sent anywhere.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::UNIX_EPOCH;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use serde_json::Value;
use tokvane_core::account_quota::compute_account_key;
use tokvane_core::domain::provider_ids;

/// The account a Codex home uses, and since when it is known to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexLogin {
    account_key: String,
    since_ms: i64,
}

impl CodexLogin {
    /// Fingerprint of the account a reading taken at `read_at_ms` belongs to. Earlier readings may come
    /// from the account used before.
    pub(crate) fn account_key_at(&self, read_at_ms: i64) -> Option<&str> {
        (read_at_ms >= self.since_ms).then_some(self.account_key.as_str())
    }
}

/// The Codex home that wrote `log`.
pub(crate) fn home_of(log: &Path) -> Option<&Path> {
    log.ancestors()
        .find(|dir| {
            dir.file_name()
                .is_some_and(|name| name == "sessions" || name == "archived_sessions")
        })?
        .parent()
}

/// `(file date, login)` per login file, so it is only opened after it changed.
type LoginCache = HashMap<PathBuf, (i64, CodexLogin)>;

fn login_cache() -> &'static Mutex<LoginCache> {
    static CACHE: OnceLock<Mutex<LoginCache>> = OnceLock::new();
    CACHE.get_or_init(Mutex::default)
}

/// Login of the Codex home that wrote `log`; `None` when signed out, when using an API key, or when the
/// login is kept in the system keychain.
pub(crate) fn login_for_log(log: &Path) -> Option<CodexLogin> {
    let file = home_of(log)?.join("auth.json");
    let modified = std::fs::metadata(&file).ok()?.modified().ok()?;
    let modified_ms = i64::try_from(modified.duration_since(UNIX_EPOCH).ok()?.as_millis()).ok()?;
    let mut cache = login_cache().lock().unwrap_or_else(|e| e.into_inner());
    let known = cache.get(&file).cloned();
    if let Some((date, login)) = &known {
        if *date == modified_ms {
            return Some(login.clone());
        }
    }
    let account_key = parse_account_key(&std::fs::read(&file).ok()?)?;
    // Codex rewrites the file whenever it renews its tokens; the account stays the same.
    let since_ms = known
        .filter(|(_, login)| login.account_key == account_key)
        .map_or(modified_ms, |(_, login)| login.since_ms.min(modified_ms));
    let login = CodexLogin { account_key, since_ms };
    cache.insert(file, (modified_ms, login.clone()));
    Some(login)
}

/// Members of one workspace have separate quotas, so both the workspace and the user must be known.
fn parse_account_key(auth_json: &[u8]) -> Option<String> {
    let auth: Value = serde_json::from_slice(auth_json).ok()?;
    if auth
        .get("auth_mode")
        .and_then(Value::as_str)
        .is_some_and(|mode| mode.eq_ignore_ascii_case("apikey"))
    {
        return None;
    }
    let tokens = auth.get("tokens")?;
    let payload = tokens.get("id_token")?.as_str()?.split('.').nth(1)?;
    let claims: Value =
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload.trim_end_matches('=')).ok()?).ok()?;
    let openai = claims.get("https://api.openai.com/auth")?;
    let workspace = tokens
        .get("account_id")
        .or_else(|| openai.get("chatgpt_account_id"))?
        .as_str()?;
    let user = openai
        .get("chatgpt_user_id")
        .or_else(|| openai.get("user_id"))?
        .as_str()?;
    compute_account_key(provider_ids::CODEX, &[workspace, user])
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn auth_json(workspace: &str, user: &str, token: &str) -> String {
        let claims = serde_json::json!({
            "email": "me@example.com",
            "https://api.openai.com/auth": { "chatgpt_user_id": user },
        });
        let id_token = format!("e30.{}.sig", URL_SAFE_NO_PAD.encode(claims.to_string()));
        serde_json::json!({
            "auth_mode": "chatgpt",
            "tokens": { "id_token": id_token, "access_token": token, "account_id": workspace },
        })
        .to_string()
    }

    fn write_at(file: &Path, content: &str, ms: u64) {
        std::fs::write(file, content).expect("write login");
        let handle = std::fs::File::options().write(true).open(file).expect("open");
        handle
            .set_modified(UNIX_EPOCH + std::time::Duration::from_millis(ms))
            .expect("date");
    }

    #[test]
    fn fingerprint_needs_workspace_and_user_and_hides_both() {
        let key = |w: &str, u: &str| parse_account_key(auth_json(w, u, "t").as_bytes());
        let mine = key("ws-1", "user-1").expect("key");
        assert!(mine.starts_with("v1:") && !mine.contains("ws-1") && !mine.contains("user-1"));
        assert_eq!(key("ws-1", "user-1"), Some(mine.clone()));
        assert_ne!(key("ws-1", "user-2"), Some(mine.clone()), "colleagues have their own quota");
        assert_ne!(key("ws-2", "user-1"), Some(mine));
        assert_eq!(key("", "user-1"), None);
        let api_key = auth_json("ws-1", "user-1", "t").replace("\"chatgpt\"", "\"apikey\"");
        for unknown in [api_key.as_str(), "{}", "{\"tokens\":{\"id_token\":\"x\"}}", "{\"tok"] {
            assert_eq!(parse_account_key(unknown.as_bytes()), None, "{unknown}");
        }
    }

    #[test]
    fn renewing_tokens_keeps_the_account_while_a_new_login_starts_over() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("auth.json");
        let log = dir.path().join("sessions/2026/12/24/rollout-1.jsonl");
        assert_eq!(login_for_log(&log), None);

        write_at(&file, &auth_json("ws", "a", "t1"), 1_000_000);
        let first = login_for_log(&log).expect("login");
        assert_eq!(first.account_key_at(999_999), None);
        assert!(first.account_key_at(1_000_000).is_some());

        write_at(&file, &auth_json("ws", "a", "t2"), 2_000_000);
        assert_eq!(login_for_log(&log), Some(first.clone()));

        write_at(&file, &auth_json("ws", "b", "t3"), 3_000_000);
        let other = login_for_log(&log).expect("other login");
        assert_ne!(other.account_key, first.account_key);
        assert_eq!(other.account_key_at(2_500_000), None);
    }
}
