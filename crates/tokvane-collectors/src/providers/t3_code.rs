//! Where the T3 Code desktop app keeps the Antigravity ACP logs, state database, and managed `agy`
//! binary.
//!
//! T3 Code launches `agy acp` with an isolated `--gemini-dir`:
//! `~/.t3/userdata/providers/antigravity/<account-hash>` and `--app-data-dir antigravity-acp`, so
//! session transcripts live under `<account-hash>/antigravity-acp/brain/` instead of `~/.gemini/`.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// Per-user T3 Code userdata folder (`~/.t3/userdata`).
pub(crate) fn userdata_dir(home: &Path) -> PathBuf {
    home.join(".t3").join("userdata")
}

/// T3 Code state databases (`~/.t3/userdata/statev2.sqlite`) that record thread titles.
pub(crate) fn state_databases(home: Option<&Path>) -> Vec<PathBuf> {
    home.map(|h| vec![userdata_dir(h).join("statev2.sqlite")])
        .unwrap_or_default()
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

/// Antigravity transcript roots managed by T3 Code:
/// `~/.t3/userdata/providers/antigravity/<account>/<app-data>/brain`.
///
/// By default T3 Code passes `--app-data-dir antigravity-acp`, and we also pick up any sibling
/// app-data directory under an account folder that contains a `brain` directory.
pub(crate) fn antigravity_roots(home: &Path) -> Vec<PathBuf> {
    let accounts_dir = userdata_dir(home).join("providers").join("antigravity");
    let mut roots = Vec::new();
    for account in subdirs(&accounts_dir) {
        let default_app_dir = account.join("antigravity-acp");
        let default_brain = default_app_dir.join("brain");
        if default_brain.is_dir() || default_app_dir.is_dir() {
            roots.push(default_brain);
        }
        for app_dir in subdirs(&account) {
            if app_dir.file_name().and_then(OsStr::to_str) == Some("antigravity-acp") {
                continue;
            }
            let brain = app_dir.join("brain");
            if brain.is_dir() {
                roots.push(brain);
            }
        }
    }
    roots.sort();
    roots.dedup();
    roots
}

/// Lowest-priority fallback for official `agy` binaries managed by T3 Code under
/// `~/.t3/tools/antigravity-acp/<platform>/versions/<release-id>/<bin>`.
pub(crate) fn resolve_managed_agy_binary(home: &Path, bin_names: &[&str]) -> Option<PathBuf> {
    let root = home.join(".t3").join("tools").join("antigravity-acp");
    for platform_dir in subdirs(&root) {
        if let Ok(raw) = std::fs::read_to_string(platform_dir.join("active.json")) {
            if let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) {
                if let Some(release_id) = val
                    .get("releaseId")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && !s.contains(['/', '\\']))
                {
                    let release_dir = platform_dir.join("versions").join(release_id);
                    for bin_name in bin_names {
                        let candidate = release_dir.join(bin_name);
                        if candidate.is_file() {
                            return Some(candidate);
                        }
                    }
                }
            }
        }

        let mut version_dirs = subdirs(&platform_dir.join("versions"));
        version_dirs.reverse();
        for version_dir in version_dirs {
            for bin_name in bin_names {
                let candidate = version_dir.join(bin_name);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_t3_code_antigravity_brain_roots_across_accounts() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path();
        let providers = home
            .join(".t3")
            .join("userdata")
            .join("providers")
            .join("antigravity");

        let acp_brain = providers.join("acc-a").join("antigravity-acp").join("brain");
        let acp_pending = providers.join("acc-b").join("antigravity-acp");
        let custom_brain = providers.join("acc-b").join("antigravity-custom").join("brain");
        let config_only = providers.join("acc-b").join("config");
        for path in [&acp_brain, &acp_pending, &custom_brain, &config_only] {
            std::fs::create_dir_all(path).expect("mkdir");
        }

        let mut expected = vec![
            acp_brain,
            acp_pending.join("brain"),
            custom_brain,
        ];
        expected.sort();
        assert_eq!(antigravity_roots(home), expected);
    }

    #[test]
    fn resolves_active_t3_code_managed_agy_binary() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path();
        let platform = home
            .join(".t3")
            .join("tools")
            .join("antigravity-acp")
            .join("win32-x64");
        let active_dir = platform.join("versions").join("rel-active");
        let other_dir = platform.join("versions").join("rel-z-other");
        for d in [&active_dir, &other_dir] {
            std::fs::create_dir_all(d).expect("mkdir");
            std::fs::write(d.join("agy.exe"), b"stub").expect("write stub");
        }
        std::fs::write(
            platform.join("active.json"),
            r#"{"releaseId":"rel-active"}"#,
        )
        .expect("write active.json");

        assert_eq!(
            resolve_managed_agy_binary(home, &["agy.exe", "agy.cmd"]),
            Some(active_dir.join("agy.exe"))
        );
    }
}
