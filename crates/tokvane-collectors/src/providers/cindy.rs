//! Where the Cindy desktop app keeps the logs of the CLIs it runs.
//!
//! The default Claude and Gemini accounts write to the usual `~/.claude` and `~/.gemini`. Codex
//! always runs in a private home, and every additional account gets a directory of its own.
//!
//! Cindy may be signed in to other accounts than the user's own CLIs, and the logs carry no account
//! identity. Quota snapshots are stored per provider, so parsers take only usage and titles from
//! these places; otherwise two accounts would overwrite each other's limits. The exception is a Codex
//! home that Cindy linked to the user's own Codex login: see [`codex_login_shared_since`].

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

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

/// Since when the Codex home that wrote `log` is signed in through the login file of `own_home`;
/// `None` when it has a login of its own.
///
/// Cindy links its `auth.json` to the user's own one when both use the same account. Anything logged
/// before the link was made may come from another account. Only the link itself and the resolved
/// paths are looked at; the login file is never opened.
pub(crate) fn codex_login_shared_since(log: &Path, own_home: &Path) -> Option<i64> {
    let home = log
        .ancestors()
        .find(|dir| {
            dir.file_name()
                .is_some_and(|name| name == "sessions" || name == "archived_sessions")
        })?
        .parent()?;
    let login = home.join("auth.json");
    let link = login.symlink_metadata().ok().filter(|m| m.is_symlink())?;
    if login.canonicalize().ok()? != own_home.join("auth.json").canonicalize().ok()? {
        return None;
    }
    let linked_at = link.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    i64::try_from(linked_at.as_millis()).ok()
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
}
