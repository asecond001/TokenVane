//! Session names that desktop apps keep in a database of their own instead of in the session log.
//!
//! Databases are opened read-only, and nothing but the session id and its name is read.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use rusqlite::{Connection, OpenFlags};
use tokvane_core::domain::{provider_ids, SessionTitleRecord};

use crate::providers::{cindy, now_ms, t3_code, user_home_dir};
use crate::watcher::open_shared_readonly;

/// Apps write to their database all the time; between log changes this is often enough.
const MIN_READ_INTERVAL: Duration = Duration::from_secs(10);

type SessionNames = Vec<(&'static str, String, String)>;
type FileStamp = Option<(u64, SystemTime)>;

/// Remembers which databases changed and which names were already saved.
#[derive(Default)]
pub(crate) struct AppTitles {
    cindy_dirs: Vec<PathBuf>,
    t3_dbs: Vec<PathBuf>,
    stamps: HashMap<PathBuf, [FileStamp; 2]>,
    saved: HashMap<String, String>,
    disabled: Vec<String>,
    last_read: Option<Instant>,
}

impl AppTitles {
    /// Also reads the names of sessions the Cindy and T3 Code desktop apps run.
    pub(crate) fn with_host_apps() -> Self {
        let home = user_home_dir();
        Self {
            cindy_dirs: cindy::data_dirs(home.as_deref()),
            t3_dbs: t3_code::state_databases(home.as_deref()),
            ..Default::default()
        }
    }

    #[cfg(test)]
    fn with_cindy_dir(dir: &Path) -> Self {
        Self {
            cindy_dirs: vec![dir.to_path_buf()],
            ..Default::default()
        }
    }

    #[cfg(test)]
    fn with_t3_db(path: &Path) -> Self {
        Self {
            t3_dbs: vec![path.to_path_buf()],
            ..Default::default()
        }
    }

    pub(crate) fn is_due(&self) -> bool {
        self.last_read.is_none_or(|at| at.elapsed() >= MIN_READ_INTERVAL)
    }

    /// Whether nothing was read yet since the app started.
    pub(crate) fn is_first_read(&self) -> bool {
        self.last_read.is_none()
    }

    /// Names that are new or changed since they were last [saved](Self::mark_saved), of all but the
    /// `disabled` providers. `beside_logs` are names the caller found next to or inside logs.
    pub(crate) fn changed(
        &mut self,
        antigravity_roots: &[PathBuf],
        beside_logs: Vec<SessionTitleRecord>,
        disabled: Vec<String>,
    ) -> Vec<SessionTitleRecord> {
        self.last_read = Some(Instant::now());
        if self.disabled != disabled {
            self.disabled = disabled;
            self.stamps.clear();
        }
        let mut found: HashMap<String, SessionTitleRecord> =
            beside_logs.into_iter().map(|r| (r.session_key.clone(), r)).collect();
        let mut read = |path: PathBuf, source: &str, names: fn(&Connection) -> rusqlite::Result<SessionNames>| {
            let stamp = [file_stamp(&path), file_stamp(&side_file(&path, "-wal"))];
            if stamp[0].is_none() || self.stamps.get(&path) == Some(&stamp) {
                return;
            }
            let rows = match read_only(&path, names) {
                Ok(rows) => rows,
                Err(err) => {
                    tracing::debug!(path = %path.display(), %err, "could not read session names");
                    return;
                }
            };
            self.stamps.insert(path, stamp);
            for (provider_id, session_id, title) in rows {
                let session_key = format!("{provider_id}:{session_id}");
                found.insert(
                    session_key.clone(),
                    SessionTitleRecord {
                        session_key,
                        provider_id: provider_id.to_string(),
                        title,
                        source: source.to_string(),
                        updated_at_ms: now_ms(),
                    },
                );
            }
        };
        for path in antigravity_databases(antigravity_roots) {
            read(path, "explicit", antigravity_names);
        }
        // Last, so that the name shown in Cindy or T3 Code is kept for a session known to both.
        for path in self.cindy_dirs.iter().flat_map(|dir| cindy_databases(dir)) {
            read(path, "host", cindy_names);
        }
        for path in self.t3_dbs.clone() {
            read(path, "host", t3_code_names);
        }
        found.retain(|key, record| {
            !self.disabled.contains(&record.provider_id)
                && self.saved.get(key) != Some(&saved_form(record))
        });
        found.into_values().collect()
    }

    pub(crate) fn mark_saved(&mut self, records: Vec<SessionTitleRecord>) {
        for record in records {
            let form = saved_form(&record);
            self.saved.insert(record.session_key, form);
        }
    }

    /// Reads everything again next time.
    pub(crate) fn forget(&mut self) {
        self.stamps.clear();
    }
}

fn saved_form(record: &SessionTitleRecord) -> String {
    format!("{}:{}", record.source, record.title)
}

fn side_file(db: &Path, suffix: &str) -> PathBuf {
    let mut name = db.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

fn file_stamp(path: &Path) -> FileStamp {
    let meta = std::fs::metadata(path).ok().filter(|m| m.is_file())?;
    Some((meta.len(), meta.modified().ok()?))
}

/// `conversation_summaries.db` lies next to the `brain` folder that holds the transcripts.
fn antigravity_databases(roots: &[PathBuf]) -> Vec<PathBuf> {
    roots
        .iter()
        .filter_map(|root| root.parent())
        .map(|dir| dir.join("conversation_summaries.db"))
        .collect()
}

/// `cindy-<profile>.db`, one per signed-in user.
fn cindy_databases(data_dir: &Path) -> Vec<PathBuf> {
    let mut databases: Vec<PathBuf> = std::fs::read_dir(data_dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("cindy-") && name.ends_with(".db"))
        })
        .collect();
    databases.sort();
    databases
}

/// Runs `query` without writing to the database or leaving files in the folder of the app.
///
/// SQLite creates the `-wal` and `-shm` files of a WAL database even for a read-only connection. While
/// the app is running both exist and `readonly_shm` keeps SQLite from creating the latter. Once the app
/// has closed the database they are gone, and it is read as a file that nobody writes to. If the app quits at the very moment of a
/// read, an empty `-wal` may stay behind, which SQLite clears the next time the app opens the database.
fn read_only<T>(
    path: &Path,
    query: fn(&Connection) -> rusqlite::Result<T>,
) -> Result<T, Box<dyn std::error::Error>> {
    let before = file_stamp(path);
    let wal_mode = uses_wal(path);
    let has_wal = file_stamp(&side_file(path, "-wal")).is_some_and(|(len, _)| len > 0);
    let has_shm = side_file(path, "-shm").exists();
    let closed = wal_mode && !has_wal && !has_shm;
    let options = if closed { "immutable=1" } else { "readonly_shm=1" };
    if wal_mode && !closed && !has_shm {
        return Err("the app closed the database without tidying up".into());
    }
    let conn = Connection::open_with_flags(
        format!("{}?{options}", file_uri(path)),
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_URI,
    )?;
    conn.busy_timeout(Duration::from_millis(250))?;
    let result = query(&conn)?;
    if closed && file_stamp(path) != before {
        return Err("the app opened the database meanwhile".into());
    }
    Ok(result)
}

/// The file format version for reading, byte 19 of the header, is 2 in WAL mode.
fn uses_wal(path: &Path) -> bool {
    let mut header = [0u8; 20];
    open_shared_readonly(path)
        .and_then(|mut file| file.read_exact(&mut header))
        .is_ok_and(|()| header[19] == 2)
}

fn file_uri(path: &Path) -> String {
    let mut plain = path.to_string_lossy().into_owned();
    if cfg!(windows) {
        plain = plain.replace('\\', "/");
    }
    let escaped = plain.replace('%', "%25").replace('?', "%3f").replace('#', "%23");
    let root = if escaped.starts_with('/') { "" } else { "/" };
    format!("file://{root}{escaped}")
}

fn has_table(conn: &Connection, table: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
        [table],
        |row| row.get(0),
    )
}

fn has_column(conn: &Connection, table: &str, column: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM pragma_table_info(?1) WHERE name = ?2)",
        [table, column],
        |row| row.get(0),
    )
}

fn antigravity_names(conn: &Connection) -> rusqlite::Result<SessionNames> {
    conn.prepare(
        "SELECT conversation_id, title FROM conversation_summaries WHERE TRIM(title) != ''",
    )?
    .query_map([], |row| Ok((provider_ids::ANTIGRAVITY, row.get(0)?, row.get(1)?)))?
    .collect()
}

/// Cindy stores the id its engine gave the session, which is the one in the engine's log. A session
/// nobody has named yet carries a placeholder.
fn cindy_names(conn: &Connection) -> rusqlite::Result<SessionNames> {
    let or_empty = |column: &'static str| -> rusqlite::Result<&'static str> {
        Ok(if has_column(conn, "sessions", column)? { column } else { "''" })
    };
    let mut stmt = conn.prepare(&format!(
        "SELECT agent_kind, COALESCE({provider}, ''), sdk_session_id, title FROM sessions
         WHERE TRIM(COALESCE(sdk_session_id, '')) != '' AND TRIM(title) != ''
           AND COALESCE({title_source}, '') != 'default'
           AND title NOT IN ('New Maker', 'New CCS')
         ORDER BY updated_at",
        provider = or_empty("provider_id")?,
        title_source = or_empty("title_source")?,
    ))?;
    let rows = stmt.query_map([], |row| {
        let (agent_kind, engine): (String, String) = (row.get(0)?, row.get(1)?);
        let provider_id = match agent_kind.as_str() {
            "cc" => Some(provider_ids::CLAUDE_CODE),
            "codex" => Some(provider_ids::CODEX),
            // Plugin engines: `acp-plugin:<plugin>:<engine>`.
            "acp" if engine.ends_with(":agy") => Some(provider_ids::ANTIGRAVITY),
            _ => None,
        };
        Ok(match provider_id {
            Some(provider_id) => Some((provider_id, row.get(2)?, row.get(3)?)),
            None => None,
        })
    })?;
    rows.filter_map(Result::transpose).collect()
}

/// T3 Code stores thread titles in `orchestration_v2_projection_threads` and links them to each
/// provider's native session/conversation id in `orchestration_v2_projection_provider_threads`.
/// Imported historical threads (`import:*`) are skipped so they never overwrite titles managed by
/// the user's standalone CLI.
fn t3_code_names(conn: &Connection) -> rusqlite::Result<SessionNames> {
    if !has_table(conn, "orchestration_v2_projection_threads")?
        || !has_table(conn, "orchestration_v2_projection_provider_threads")?
    {
        return Ok(Vec::new());
    }
    let mut stmt = conn.prepare(
        "SELECT pt.provider, pt.provider_thread_id, COALESCE(pt.payload_json, ''), t.title
         FROM orchestration_v2_projection_threads t
         JOIN orchestration_v2_projection_provider_threads pt
           ON pt.thread_id = t.thread_id
         WHERE t.deleted_at IS NULL
           AND t.thread_id NOT LIKE 'import:%'
           AND TRIM(COALESCE(t.title, '')) != ''
         ORDER BY t.updated_at ASC",
    )?;
    let rows = stmt.query_map([], |row| {
        let provider: String = row.get(0)?;
        let provider_thread_id: String = row.get(1)?;
        let payload_json: String = row.get(2)?;
        let title: String = row.get(3)?;
        let provider_id = match provider.as_str() {
            "antigravity" => Some(provider_ids::ANTIGRAVITY),
            "codex" => Some(provider_ids::CODEX),
            "claudeAgent" | "claude_code" | "claude-code" => Some(provider_ids::CLAUDE_CODE),
            _ => None,
        };
        let Some(provider_id) = provider_id else {
            return Ok(None);
        };
        if title.trim().eq_ignore_ascii_case("new thread") {
            return Ok(None);
        }
        let native_id = serde_json::from_str::<serde_json::Value>(&payload_json)
            .ok()
            .and_then(|val| {
                val.pointer("/nativeThreadRef/nativeId")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
            })
            .or_else(|| {
                provider_thread_id
                    .rsplit_once(":native-thread:")
                    .map(|(_, id)| id.trim())
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
            });
        Ok(native_id.map(|sid| (provider_id, sid, title)))
    })?;
    rows.filter_map(Result::transpose).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokvane_core::Storage;

    fn titles_of(records: &[SessionTitleRecord]) -> Vec<(&str, &str, &str)> {
        let mut titles: Vec<_> = records
            .iter()
            .map(|r| (r.session_key.as_str(), r.source.as_str(), r.title.as_str()))
            .collect();
        titles.sort();
        titles
    }

    #[test]
    fn reads_the_names_cindy_shows_and_follows_renames() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = Connection::open(dir.path().join("cindy-user1.db")).expect("open");
        db.execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE sessions (id TEXT, title TEXT, sdk_session_id TEXT, agent_kind TEXT,
                                    provider_id TEXT, title_source TEXT, updated_at INTEGER);
             INSERT INTO sessions VALUES
               ('1', '优化构建时间', 'claude-1', 'cc', 'anthropic', 'auto', 1),
               ('2', 'Worker · reviewer', 'codex-1', 'codex', 'openai', NULL, 2),
               ('3', '修复热力图', 'agy-1', 'acp', 'acp-plugin:_root__cindy-antigravity-acp:agy', 'user', 3),
               ('4', 'Other engine', 'other-1', 'acp', 'acp-plugin:_root__other:engine', 'auto', 4),
               ('5', 'Draft', 'claude-2', 'cc', 'anthropic', 'default', 5),
               ('6', 'New Maker', 'claude-3', 'cc', 'anthropic', NULL, 6),
               ('7', 'Not started', NULL, 'cc', NULL, 'user', 7);",
        )
        .expect("seed");

        let mut titles = AppTitles::with_cindy_dir(dir.path());
        let first = titles.changed(&[], Vec::new(), Vec::new());
        assert_eq!(
            titles_of(&first),
            [
                ("antigravity:agy-1", "host", "修复热力图"),
                ("claude_code:claude-1", "host", "优化构建时间"),
                ("codex:codex-1", "host", "Worker · reviewer"),
            ]
        );
        titles.mark_saved(first);
        assert!(titles.changed(&[], Vec::new(), Vec::new()).is_empty());

        db.execute("UPDATE sessions SET title = '缩短构建时间' WHERE id = '1'", [])
            .expect("rename");
        assert_eq!(
            titles_of(&titles.changed(&[], Vec::new(), Vec::new())),
            [("claude_code:claude-1", "host", "缩短构建时间")]
        );

        // Names skipped while a tool is switched off are read once it is on again.
        let without_codex = titles.changed(&[], Vec::new(), vec!["codex".to_string()]);
        assert!(without_codex.iter().all(|t| t.provider_id != "codex"));
        titles.saved.clear();
        assert_eq!(titles.changed(&[], Vec::new(), Vec::new()).len(), 3);
    }

    #[test]
    fn reads_databases_whose_app_is_closed_or_older() {
        let dir = tempfile::tempdir().expect("tempdir");
        let app = dir.path().join("50% #1").join("antigravity");
        std::fs::create_dir_all(app.join("brain")).expect("mkdir");
        let summaries = Connection::open(app.join("conversation_summaries.db")).expect("open");
        summaries
            .execute_batch(
                "PRAGMA journal_mode = WAL;
                 CREATE TABLE conversation_summaries (conversation_id TEXT, title TEXT);
                 INSERT INTO conversation_summaries VALUES ('a', 'Fix heatmap'), ('b', '');",
            )
            .expect("seed");
        let old = Connection::open(dir.path().join("cindy-old.db")).expect("open");
        old.execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE sessions (title TEXT, sdk_session_id TEXT, agent_kind TEXT, updated_at INTEGER);
             INSERT INTO sessions VALUES ('Old name', 'c', 'cc', 1), ('New CCS', 'd', 'cc', 2);",
        )
        .expect("seed");
        drop((summaries, old));
        assert!(!side_file(&app.join("conversation_summaries.db"), "-wal").exists());
        std::fs::write(dir.path().join("cindy-broken.db"), "not a database").expect("write");

        let names = AppTitles::with_cindy_dir(dir.path()).changed(&[app.join("brain")], Vec::new(), Vec::new());
        assert_eq!(
            titles_of(&names),
            [
                ("antigravity:a", "explicit", "Fix heatmap"),
                ("claude_code:c", "host", "Old name"),
            ]
        );
        let files = std::fs::read_dir(&app).expect("list").count();
        assert_eq!(files, 2, "reading must not leave files behind");
    }

    #[test]
    fn file_uris_escape_what_would_end_the_path() {
        if cfg!(windows) {
            assert_eq!(file_uri(Path::new(r"C:\a b\50%#?.db")), "file:///C:/a b/50%25%23%3f.db");
        } else {
            assert_eq!(file_uri(Path::new("/a b/50%#?.db")), "file:///a b/50%25%23%3f.db");
        }
    }

    #[test]
    fn names_shown_by_the_app_win_over_what_the_log_says() {
        let storage = Storage::open_in_memory().expect("db");
        let save = |source: &str, title: &str, updated_at_ms: i64| {
            storage
                .upsert_session_titles(&[SessionTitleRecord {
                    session_key: "claude_code:s".to_string(),
                    provider_id: provider_ids::CLAUDE_CODE.to_string(),
                    title: title.to_string(),
                    source: source.to_string(),
                    updated_at_ms,
                }])
                .expect("save")
        };
        // Each better source replaces the previous one even when its timestamp is older.
        assert_eq!(save("derived", "first message", 100), 1);
        assert_eq!(save("generated", "AI name", 90), 1);
        assert_eq!(save("derived", "earlier message", 1), 0);
        assert_eq!(save("generated", "Newer AI name", 95), 1);
        assert_eq!(save("explicit", "My name", 80), 1);
        assert_eq!(save("host", "Name in Cindy", 70), 1);
        assert_eq!(save("explicit", "Renamed in the CLI", 200), 0);
        assert_eq!(save("host", "Renamed in Cindy", 75), 1);
        assert_eq!(save("background", "Guardian review", 1), 1);
        assert_eq!(save("host", "Name in Cindy", 300), 0);
    }

    #[test]
    fn reads_t3_code_thread_titles_and_prefers_them_over_conversation_summaries() {
        let dir = tempfile::tempdir().expect("tempdir");
        let app = dir.path().join("antigravity-acp");
        std::fs::create_dir_all(app.join("brain")).expect("mkdir");
        let summaries = Connection::open(app.join("conversation_summaries.db")).expect("open");
        summaries
            .execute_batch(
                "PRAGMA journal_mode = WAL;
                 CREATE TABLE conversation_summaries (conversation_id TEXT, title TEXT);
                 INSERT INTO conversation_summaries VALUES
                   ('conv-agy-1', 'Configure T3 Code interaction mode'),
                   ('conv-agy-2', 'Standalone summary');",
            )
            .expect("seed summaries");

        let t3_db_path = dir.path().join("statev2.sqlite");
        let t3_db = Connection::open(&t3_db_path).expect("open t3");
        t3_db
            .execute_batch(
                r#"PRAGMA journal_mode = WAL;
                   CREATE TABLE orchestration_v2_projection_threads (
                     thread_id TEXT PRIMARY KEY,
                     title TEXT NOT NULL,
                     updated_at TEXT NOT NULL,
                     deleted_at TEXT
                   );
                   CREATE TABLE orchestration_v2_projection_provider_threads (
                     provider_thread_id TEXT PRIMARY KEY,
                     thread_id TEXT NOT NULL,
                     provider TEXT NOT NULL,
                     payload_json TEXT
                   );
                   INSERT INTO orchestration_v2_projection_threads VALUES
                     ('t-1', 'T3 Code Antigravity 活动识别', '2027-01-01T13:55:42Z', NULL),
                     ('t-2', 'GPT Astra visual UI audit', '2027-01-01T13:52:13Z', NULL),
                     ('t-3', 'Claude helper thread', '2027-01-01T13:50:00Z', NULL),
                     ('t-4', 'New thread', '2027-01-01T13:56:00Z', NULL),
                     ('t-5', 'Deleted thread', '2027-01-01T13:56:00Z', '2027-01-01T13:57:00Z'),
                     ('import:codex:old-1', 'Imported title', '2026-11-16T00:00:00Z', NULL);
                   INSERT INTO orchestration_v2_projection_provider_threads VALUES
                     ('provider-thread:abc', 't-1', 'antigravity', '{"nativeThreadRef":{"driver":"antigravity","nativeId":"conv-agy-1"}}'),
                     ('provider-thread:codex-1', 't-2', 'codex', '{"nativeThreadRef":{"driver":"codex","nativeId":"codex-sess-1"}}'),
                     ('provider-thread:provider:claudeAgent:native-thread:claude-sess-1', 't-3', 'claudeAgent', '{}'),
                     ('provider-thread:new', 't-4', 'antigravity', '{"nativeThreadRef":{"nativeId":"conv-new"}}'),
                     ('provider-thread:del', 't-5', 'antigravity', '{"nativeThreadRef":{"nativeId":"conv-del"}}'),
                     ('provider-thread:imp', 'import:codex:old-1', 'codex', '{"nativeThreadRef":{"nativeId":"old-1"}}');"#,
            )
            .expect("seed t3");

        let mut titles = AppTitles::with_t3_db(&t3_db_path);
        let first = titles.changed(&[app.join("brain")], Vec::new(), Vec::new());
        assert_eq!(
            titles_of(&first),
            [
                ("antigravity:conv-agy-1", "host", "T3 Code Antigravity 活动识别"),
                ("antigravity:conv-agy-2", "explicit", "Standalone summary"),
                ("claude_code:claude-sess-1", "host", "Claude helper thread"),
                ("codex:codex-sess-1", "host", "GPT Astra visual UI audit"),
            ]
        );
        titles.mark_saved(first);
        assert!(titles.changed(&[app.join("brain")], Vec::new(), Vec::new()).is_empty());

        t3_db
            .execute(
                "UPDATE orchestration_v2_projection_threads SET title = '已重命名的 T3 会话' WHERE thread_id = 't-1'",
                [],
            )
            .expect("rename");
        assert_eq!(
            titles_of(&titles.changed(&[app.join("brain")], Vec::new(), Vec::new())),
            [("antigravity:conv-agy-1", "host", "已重命名的 T3 会话")]
        );
    }
}
