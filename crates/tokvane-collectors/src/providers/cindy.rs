//! Where the Cindy desktop app keeps the logs of the CLIs it runs.
//!
//! The default Claude and Gemini accounts write to the usual `~/.claude` and `~/.gemini`. Codex
//! always runs in a private home, and every additional account gets a directory of its own.
//!
//! Cindy may be signed in to other accounts than the user's own CLIs, and the logs carry no account
//! identity. Quota snapshots are stored per provider, so parsers take only usage and titles from
//! these places; otherwise two accounts would overwrite each other's limits. The exception is a Codex
//! home that uses the account of the user's own Codex login, or whose login is the only one on this
//! device: see [`codex_login_shared_since`].

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use crate::providers::codex_login;

/// Application-data folder names (per release region).
const APP_DATA_DIRS: [&str; 2] = ["Cindy", "CindyGlobal"];

/// Per-user application-data directory as Cindy (Electron) resolves it. macOS never consults
/// environment overrides such as `XDG_CONFIG_HOME`, so neither may this lookup.
fn app_data_base(home: Option<&Path>, appdata_env: Option<&OsStr>) -> Option<PathBuf> {
    if cfg!(target_os = "macos") {
        return home.map(|h| h.join("Library").join("Application Support"));
    }
    appdata_env.filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// Existing or not, the folders Cindy may keep its data in.
pub(crate) fn data_dirs(home: Option<&Path>) -> Vec<PathBuf> {
    let base = app_data_base(home, std::env::var_os("APPDATA").as_deref());
    base.iter()
        .flat_map(|base| APP_DATA_DIRS.iter().map(move |dir| base.join(dir)))
        .collect()
}

fn subdirs(dir: &Path) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|t| t.is_dir()))
        .map(|entry| entry.path())
        .collect();
    dirs.sort();
    dirs
}

/// Homes of additional subscription accounts: `~/.claude-cindy-<owner>-<id>`, `~/.codex-cindy-…`.
pub(crate) fn account_homes(home: &Path, cli: &str) -> Vec<PathBuf> {
    let prefix = format!(".{cli}-cindy-");
    let mut homes = subdirs(home);
    homes.retain(|dir| {
        dir.file_name()
            .and_then(OsStr::to_str)
            .is_some_and(|name| name.starts_with(&prefix))
    });
    homes
}

/// Every private Codex home inside one Cindy data folder.
pub(crate) fn codex_homes(data_dir: &Path) -> Vec<PathBuf> {
    let accounts = subdirs(&data_dir.join("codex-accounts"));
    std::iter::once(data_dir.join("codex-home"))
        .chain(accounts.iter().flat_map(|owner| subdirs(owner)))
        .collect()
}

/// User homes of additional accounts of plugin engines (`agy` runs with one as its `HOME`):
/// `owners/<owner>/plugin-engine-accounts/<plugin>/<engine>/<account>`.
pub(crate) fn engine_account_homes(data_dir: &Path) -> Vec<PathBuf> {
    subdirs(&data_dir.join("owners"))
        .iter()
        .flat_map(|owner| subdirs(&owner.join("plugin-engine-accounts")))
        .flat_map(|plugin| subdirs(&plugin))
        .flat_map(|engine| subdirs(&engine))
        .filter(|account| account.join(".gemini").is_dir())
        .collect()
}

/// Whether a log was written in one of the places above rather than in the user's own CLI home.
pub(crate) fn is_private_log(path: &Path) -> bool {
    const PRIVATE_DIRS: [&str; 3] = ["codex-home", "codex-accounts", "owners"];
    // Case-insensitive: a custom path may spell the folder differently on Windows and macOS.
    let names: Vec<String> = path
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_ascii_lowercase())
        .collect();
    names
        .iter()
        .any(|name| name.starts_with(".codex-cindy-") || name.starts_with(".claude-cindy-"))
        || names.windows(2).any(|w| {
            PRIVATE_DIRS.contains(&w[1].as_str())
                && APP_DATA_DIRS.iter().any(|dir| w[0].eq_ignore_ascii_case(dir))
        })
}

/// Since when the Codex home that wrote `log` is signed in to the account this device's Codex quota
/// belongs to; `None` when it may be another account.
///
/// Cindy either links its `auth.json` to the user's own one or keeps a login of its own, which may well
/// be for the same account: the fingerprints of the two tell. When the user's own CLI is signed out,
/// Cindy's default home counts too, provided its login is the only one here. Anything logged before the
/// link or login was made may come from another account.
pub(crate) fn codex_login_shared_since(log: &Path, own_home: &Path) -> Option<i64> {
    let home = codex_login::home_of(log)?;
    let login = home.join("auth.json");
    let meta = login.symlink_metadata().ok()?;
    if !meta.is_symlink() {
        if let Some(since) = codex_login::same_account_since(home, own_home) {
            return Some(since);
        }
    }
    let is_shared = if meta.is_symlink() {
        login.canonicalize().ok()? == own_home.join("auth.json").canonicalize().ok()?
    } else {
        is_only_codex_login(home, own_home)
    };
    if !is_shared {
        return None;
    }
    let since = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    i64::try_from(since.as_millis()).ok()
}

/// Whether Cindy's default Codex home holds the only Codex login of this user.
fn is_only_codex_login(home: &Path, own_home: &Path) -> bool {
    let is_default_home = home
        .file_name()
        .and_then(OsStr::to_str)
        .is_some_and(|name| name.eq_ignore_ascii_case("codex-home"));
    let (Some(data_dir), Some(user_home)) = (home.parent(), own_home.parent()) else {
        return false;
    };
    if !is_default_home || may_have_codex_login(own_home) {
        return false;
    }
    let siblings = data_dir
        .parent()
        .into_iter()
        .flat_map(|base| APP_DATA_DIRS.iter().map(move |dir| base.join(dir)));
    let this_home = home.canonicalize().ok();
    !account_homes(user_home, "codex")
        .into_iter()
        .chain(siblings.flat_map(|dir| codex_homes(&dir)))
        .filter(|other| other.canonicalize().ok() != this_home)
        .any(|other| may_have_codex_login(&other))
}

/// A login file, or a config that lets Codex keep its login in the system keychain, where it can't be seen.
fn may_have_codex_login(codex_home: &Path) -> bool {
    if codex_home.join("auth.json").symlink_metadata().is_ok() {
        return true;
    }
    match std::fs::read_to_string(codex_home.join("config.toml")) {
        Ok(config) => config.lines().any(|line| {
            line.trim_start()
                .strip_prefix("cli_auth_credentials_store")
                .and_then(|rest| rest.trim_start().strip_prefix('='))
                .is_some_and(|value| {
                    let value = value.trim_start().trim_start_matches(['"', '\'']);
                    !value.starts_with("file")
                })
        }),
        Err(err) => err.kind() != std::io::ErrorKind::NotFound,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_data_base_follows_platform_rules() {
        let home = Path::new("/home/tester");
        let env = Some(OsStr::new("/elsewhere"));
        if cfg!(target_os = "macos") {
            let expected = Some(home.join("Library").join("Application Support"));
            assert_eq!(app_data_base(Some(home), env), expected);
            assert_eq!(app_data_base(Some(home), None), expected);
        } else {
            assert_eq!(app_data_base(Some(home), env), Some(PathBuf::from("/elsewhere")));
            assert_eq!(app_data_base(Some(home), Some(OsStr::new(""))), None);
        }
    }

    #[test]
    fn finds_the_homes_of_additional_accounts() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path();
        let data = home.join("CindyGlobal");
        let claude = home.join(".claude-cindy-0123456789ab-id");
        let codex = data.join("codex-accounts").join("owner").join("linked-1");
        let agy = data.join("owners/o1/plugin-engine-accounts/plugin/agy/cindy-1");
        for made in [&claude, &home.join(".claude"), &codex, &agy.join(".gemini"), &agy.with_file_name("empty")] {
            std::fs::create_dir_all(made).expect("mkdir");
        }

        assert_eq!(account_homes(home, "claude"), vec![claude.clone()]);
        assert!(account_homes(home, "codex").is_empty());
        assert_eq!(codex_homes(&data), [data.join("codex-home"), codex.clone()]);
        assert_eq!(engine_account_homes(&data), vec![agy.clone()]);

        for private in [&claude, &codex, &agy, &data.join("codex-home")] {
            assert!(is_private_log(&private.join("log.jsonl")), "{private:?}");
        }
        assert!(is_private_log(Path::new("/x/cindyglobal/Codex-Home/sessions/rollout-1.jsonl")));
        for own in ["/home/t/.codex/sessions/a.jsonl", "/home/t/.gemini/antigravity-cli/brain/a", "/home/t/Cindy/a"] {
            assert!(!is_private_log(Path::new(own)), "{own}");
        }
    }

    #[test]
    fn a_separate_login_counts_when_it_is_for_the_same_account() {
        use crate::providers::codex_login::tests::auth_json;

        let dir = tempfile::tempdir().expect("tempdir");
        let own = dir.path().join(".codex");
        let data = dir.path().join("CindyGlobal");
        std::fs::create_dir_all(&own).expect("mkdir");
        std::fs::write(own.join("auth.json"), auth_json("ws", "me", "own")).expect("own login");

        for home in [data.join("codex-home"), data.join("codex-accounts/owner/linked-1")] {
            std::fs::create_dir_all(&home).expect("mkdir");
            let log = home.join("sessions/2026/12/30/rollout-1.jsonl");
            let since = |login: &str| {
                // A new file, so its date differs from the one read before.
                let _ = std::fs::remove_file(home.join("auth.json"));
                std::fs::write(home.join("auth.json"), login).expect("login");
                std::thread::sleep(std::time::Duration::from_millis(5));
                codex_login_shared_since(&log, &own)
            };
            assert!(since(&auth_json("ws", "me", "cindy")).is_some_and(|ms| ms > 0), "{home:?}");
            assert_eq!(since(&auth_json("ws", "colleague", "cindy")), None, "{home:?}");
            assert_eq!(since(&auth_json("other-ws", "me", "cindy")), None, "{home:?}");
            assert_eq!(since("{}"), None, "{home:?}");
            assert!(since(&auth_json("ws", "me", "again")).is_some(), "{home:?}");
        }
    }

    #[test]
    fn cindys_login_counts_only_while_it_is_the_only_one() {
        let dir = tempfile::tempdir().expect("tempdir");
        let own = dir.path().join(".codex");
        let base = dir.path().join("data");
        let home = base.join("CindyGlobal").join("codex-home");
        let log = home.join("sessions/2026/12/24/rollout-1.jsonl");
        let extra = base.join("CindyGlobal/codex-accounts/owner/linked-1");
        for made in [&own, &home, &extra] {
            std::fs::create_dir_all(made).expect("mkdir");
        }
        let since = || codex_login_shared_since(&log, &own);
        assert_eq!(since(), None, "Cindy is signed out as well");

        std::fs::write(home.join("auth.json"), "{}").expect("login");
        assert!(since().is_some_and(|ms| ms > 0));

        let others = [
            own.clone(),
            extra.clone(),
            base.join("Cindy").join("codex-home"),
            dir.path().join(".codex-cindy-owner-id"),
        ];
        for other in &others {
            std::fs::create_dir_all(other).expect("mkdir");
            std::fs::write(other.join("auth.json"), "{}").expect("other login");
            assert_eq!(since(), None, "{other:?}");
            std::fs::remove_file(other.join("auth.json")).expect("sign out");
            assert!(since().is_some(), "{other:?}");
        }

        for (store, counts) in [("keyring", false), ("auto", false), ("file", true)] {
            let config = format!("cli_auth_credentials_store = \"{store}\"\n");
            std::fs::write(own.join("config.toml"), config).expect("config");
            assert_eq!(since().is_some(), counts, "{store}");
        }

        // An additional account never stands for the device, even when it is the only login left.
        std::fs::rename(home.join("auth.json"), extra.join("auth.json")).expect("move");
        let extra_log = extra.join("sessions/rollout-2.jsonl");
        assert_eq!(codex_login_shared_since(&extra_log, &own), None);
    }
}
