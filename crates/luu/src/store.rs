//! Sessions on disk: a cache of the fold, never a second log.
//!
//! The design's rule for persistence is one sentence and it decides everything
//! here:
//!
//! > Whatever the store holds must be reproducible by folding the record.
//!
//! So a row holds [`SessionView`] — the structure `api.rs` already computes
//! from a recording and `luu export` already writes out — serialised whole,
//! and nothing else. The obvious alternative, a table per turn and task and
//! tool call, is **a second definition of the fold**: `api.rs` says what a turn
//! is, DDL would say it again, and the first time the two are changed apart the
//! store and the live server start disagreeing about a session. That is exactly
//! the drift the static mirror exists to avoid.
//!
//! **The stream is here too, and that is not the same claim.** A row per
//! [`RecordLine`], in order, appended at the checkpoints the fold is written at
//! and in the same transaction. It is not the normalised schema this module
//! rejects: those rows would be a second *definition* of a turn, competing with
//! `api.rs`, while a record line is the account itself and SQL never looks
//! inside it. What it buys is that the fold finally has, in the same file, the
//! thing it is a cache *of* — until this, that existed only when somebody had
//! passed `--record`, so the parity rule could only be checked against files
//! somebody remembered to write, and a stored session could not be replayed at
//! all. See `RECORD/2026-09-04.sessions-stay-home.completed.md`, which is also
//! why nothing here ships one anywhere.
//!
//! The listing columns beside it are duplicated *out of* the view at write
//! time, so `GET /api/sessions` does not parse every blob to list them, and
//! they come from [`SessionView::summary`] rather than from anywhere else.
//! [`SessionStore::load`] answers from the blob, which is what makes the parity
//! test in `tests/store_parity.rs` able to catch a column that started carrying
//! something the fold does not have.
//!
//! Argued in `RECORD/2026-09-02.sessions-in-sqlite.completed.md`.

use std::path::{Path, PathBuf};

use agent_core::api::{SessionSummary, SessionView};
use agent_core::record::RecordLine;
use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension};

/// The shape of the schema. Stored in `PRAGMA user_version`, because a database
/// that cannot say which shape it is is one that has to be deleted the first
/// time the shape moves.
///
/// **2 is the event stream.** Additive: the `sessions` table does not move, so
/// a store written by an older `luu` keeps its sessions and gains the table.
/// What those sessions cannot gain is a stream they never wrote, which is why
/// [`SessionStore::stream`] answers with nothing rather than with a stream
/// folded back out of a view — that would invent line orders and timings the
/// session never had.
///
/// **4 is when a session was last written to** (`written_at`): what the
/// history is ordered by, so opening a session does not move it — only a turn
/// does. Rows from before it take their `saved_at`, the nearest thing they have.
///
/// **5 is archiving** (`archived_at`): a session put away from the history
/// without being deleted, `NULL` for one that is not. Rows from before it are
/// not archived, which is what they were.
///
/// 6 added `owner`: the user a session belongs to on a public server, `NULL`
/// for one made where there are no users — every session before it. Set when
/// the row is first written and never by a save after.
const SCHEMA: i32 = 6;

/// Where the store lives when nobody says otherwise.
///
/// In [`crate::config::dir`] — the machine's state directory, which the first
/// run asks about — and deliberately not beside `luu.toml`. The two answer
/// different questions: the policy file describes *this project* and is meant
/// to be committed with it, while the store is *this machine's* history — and a
/// session store that travelled with a checkout would put one project's
/// conversation into every clone of it.
///
/// `None` means there is nowhere to put it (no `$HOME`, no `LUU_HOME`), which
/// the callers report rather than repair.
pub fn default_path() -> Option<PathBuf> {
    Some(crate::config::dir()?.join("sessions.db"))
}

/// The stream's table, created by every path that creates or migrates a store.
/// One `&str` because two spellings of a `CREATE TABLE` is how two builds end
/// up with two shapes under one `user_version`.
const EVENTS: &str = "CREATE TABLE IF NOT EXISTS events (
    session TEXT NOT NULL,
    seq     INTEGER NOT NULL,
    line    TEXT NOT NULL,
    PRIMARY KEY (session, seq)
);";

/// Added by migration rather than written into the `CREATE`, so a store made
/// by an older build gains it without its rows being touched.
const PROVIDER_COLUMN: &str = "ALTER TABLE sessions ADD COLUMN provider TEXT;";

/// The same, for when a session last gained a turn. A row from before it gets
/// its last save, which is when it was last written to unless it was only
/// opened since — the best a store that never kept the fact can say.
const WRITTEN_COLUMN: &str = "ALTER TABLE sessions ADD COLUMN written_at INTEGER;
                              UPDATE sessions SET written_at = saved_at;";

/// When a session was archived, or `NULL`. Never touched by a save: the
/// upsert names its columns, and this is not one of them.
const ARCHIVED_COLUMN: &str = "ALTER TABLE sessions ADD COLUMN archived_at INTEGER;";

/// Whose session it is, on a public server. See [`SCHEMA`].
const OWNER_COLUMN: &str = "ALTER TABLE sessions ADD COLUMN owner TEXT;";

pub struct SessionStore {
    connection: Connection,
}

impl SessionStore {
    /// Opens it, creating the file and the schema if they are not there.
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating {}", parent.display()))?;
        }
        let connection =
            Connection::open(path).with_context(|| format!("opening {}", path.display()))?;
        Self::prepare(connection)
    }

    /// The same, in memory. For tests, and for a run that wants the read side
    /// without leaving anything behind.
    pub fn in_memory() -> Result<Self> {
        Self::prepare(Connection::open_in_memory()?)
    }

    fn prepare(connection: Connection) -> Result<Self> {
        // A session worth resuming is usually one that ended badly, which is
        // the same argument the recorder makes for flushing per line.
        connection.pragma_update(None, "journal_mode", "WAL")?;
        connection.pragma_update(None, "foreign_keys", true)?;

        let version: i32 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
        match version {
            0 => {
                connection.execute_batch(
                    "CREATE TABLE IF NOT EXISTS sessions (
                        id          TEXT PRIMARY KEY,
                        title       TEXT NOT NULL,
                        backend     TEXT NOT NULL,
                        model       TEXT NOT NULL,
                        started_at  INTEGER NOT NULL,
                        turns       INTEGER NOT NULL,
                        record      TEXT,
                        view        TEXT NOT NULL,
                        saved_at    INTEGER NOT NULL,
                        provider    TEXT
                    );",
                )?;
                connection.execute_batch(EVENTS)?;
                connection.execute_batch(WRITTEN_COLUMN)?;
                connection.execute_batch(ARCHIVED_COLUMN)?;
                connection.execute_batch(OWNER_COLUMN)?;
                connection.pragma_update(None, "user_version", SCHEMA)?;
            }
            // A store from before the stream was kept. Its sessions stay
            // exactly as they are — the migration adds a table and touches no
            // row — and they carry no stream, which `stream` reports as the
            // absence it is.
            1 => {
                connection.execute_batch(EVENTS)?;
                connection.execute_batch(PROVIDER_COLUMN)?;
                connection.execute_batch(WRITTEN_COLUMN)?;
                connection.execute_batch(ARCHIVED_COLUMN)?;
                connection.execute_batch(OWNER_COLUMN)?;
                connection.pragma_update(None, "user_version", SCHEMA)?;
            }
            // A store from before a session could name the profile it ran on.
            // The column is added and every row keeps its `NULL`, which is the
            // true answer for a session recorded when nothing asked.
            2 => {
                connection.execute_batch(PROVIDER_COLUMN)?;
                connection.execute_batch(WRITTEN_COLUMN)?;
                connection.execute_batch(ARCHIVED_COLUMN)?;
                connection.execute_batch(OWNER_COLUMN)?;
                connection.pragma_update(None, "user_version", SCHEMA)?;
            }
            // A store from before the history was ordered by writing.
            3 => {
                connection.execute_batch(WRITTEN_COLUMN)?;
                connection.execute_batch(ARCHIVED_COLUMN)?;
                connection.execute_batch(OWNER_COLUMN)?;
                connection.pragma_update(None, "user_version", SCHEMA)?;
            }
            // A store from before a session could be archived.
            4 => {
                connection.execute_batch(ARCHIVED_COLUMN)?;
                connection.execute_batch(OWNER_COLUMN)?;
                connection.pragma_update(None, "user_version", SCHEMA)?;
            }
            // A store from before a session had an owner. Every row keeps its
            // `NULL`: it was made where there were no users.
            5 => {
                connection.execute_batch(OWNER_COLUMN)?;
                connection.pragma_update(None, "user_version", SCHEMA)?;
            }
            SCHEMA => {}
            // Refused rather than guessed at. A newer file read by an older
            // binary is the one case where carrying on writes a row nobody can
            // read back, and "the store is a cache" is not licence to corrupt
            // it.
            other => anyhow::bail!(
                "{other} is not a schema this build knows (it writes {SCHEMA}); \
                 the store was written by a newer luu"
            ),
        }
        Ok(Self { connection })
    }

    /// Appends record lines to a session's stream, in the order given.
    ///
    /// Sequence numbers are handed out here rather than by the caller: two
    /// callers counting their own positions is how a stream ends up with two
    /// line sevens, and the ordering is the only thing that makes it a stream
    /// rather than a bag.
    ///
    /// One transaction, so a crash between two lines of one checkpoint leaves
    /// the stream ending on a line boundary.
    pub fn append(&mut self, id: &str, lines: &[RecordLine]) -> Result<()> {
        if lines.is_empty() {
            return Ok(());
        }
        let transaction = self.connection.transaction()?;
        let mut next: i64 = transaction.query_row(
            "SELECT COALESCE(MAX(seq), -1) + 1 FROM events WHERE session = ?1",
            [id],
            |row| row.get(0),
        )?;
        {
            let mut statement = transaction
                .prepare("INSERT INTO events (session, seq, line) VALUES (?1, ?2, ?3)")?;
            for line in lines {
                statement.execute(rusqlite::params![id, next, serde_json::to_string(line)?])?;
                next += 1;
            }
        }
        transaction.commit()?;
        Ok(())
    }

    /// The session's stream, in order. Empty for a session stored before the
    /// stream was kept, which callers report rather than repair: a fold is not
    /// a stream.
    pub fn stream(&self, id: &str) -> Result<Vec<RecordLine>> {
        let mut statement = self
            .connection
            .prepare("SELECT seq, line FROM events WHERE session = ?1 ORDER BY seq")?;
        let rows = statement.query_map([id], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
        })?;
        let mut lines = Vec::new();
        for row in rows {
            let (seq, json) = row?;
            lines.push(
                serde_json::from_str(&json)
                    .with_context(|| format!("line {seq} of the stored stream for {id}"))?,
            );
        }
        Ok(lines)
    }

    /// Writes the fold, replacing whatever was there.
    ///
    /// A whole-row replace rather than a patch, because the thing being stored
    /// is a cache of a fold and a partially-updated cache of a fold is not a
    /// fold of anything.
    pub fn save(&self, view: &SessionView, provider: Option<&str>) -> Result<()> {
        self.save_owned(view, provider, None)
    }

    /// [`save`](Self::save), naming whose session it is. The owner is written
    /// with the row and never changed by a save after it: a session does not
    /// change hands by being opened.
    pub fn save_owned(
        &self,
        view: &SessionView,
        provider: Option<&str>,
        owner: Option<&str>,
    ) -> Result<()> {
        let summary = view.summary();
        self.connection.execute(
            // `written_at` moves when the turn count does and at no other
            // save: a resume, a rename or a settings change saves the row too,
            // and none of them is somebody writing in the session. A session
            // with no turns yet counts from when it started.
            "INSERT INTO sessions
                 (id, title, backend, model, started_at, turns, record, view, saved_at, provider,
                  written_at, owner)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10,
                     CASE WHEN ?6 > 0 THEN ?9 ELSE ?5 END, ?11)
             ON CONFLICT(id) DO UPDATE SET
                 title = excluded.title,
                 backend = excluded.backend,
                 model = excluded.model,
                 started_at = excluded.started_at,
                 turns = excluded.turns,
                 record = excluded.record,
                 view = excluded.view,
                 saved_at = excluded.saved_at,
                 provider = excluded.provider,
                 written_at = CASE WHEN excluded.turns <> sessions.turns
                                   THEN excluded.saved_at
                                   ELSE sessions.written_at END",
            rusqlite::params![
                summary.id,
                summary.title,
                summary.backend,
                summary.model,
                summary.started_at as i64,
                summary.turns as i64,
                summary.record,
                serde_json::to_string(view)?,
                crate::session::now_ms() as i64,
                provider,
                owner,
            ],
        )?;
        Ok(())
    }

    /// Names a stored session, and nothing else.
    ///
    /// **The one patch this store has, and it is a patch on purpose.** [`save`]
    /// replaces a whole row because the thing it writes is a cache of a fold,
    /// and a half-updated cache of a fold is not a fold of anything. A title is
    /// the one column that is *not* part of that fold's content — it is a label
    /// somebody put on a conversation, and nothing downstream reads it — so
    /// renaming through `save` would mean rebuilding a row out of a view that
    /// does not carry the columns beside it, and silently dropping the
    /// `provider` the session picker starts from.
    ///
    /// Both places the title lives move together: the column the listing reads
    /// and the blob [`load`] reads. A rename that moved one would be a session
    /// whose name depends on which query found it.
    ///
    /// [`save`]: Self::save
    /// [`load`]: Self::load
    pub fn retitle(&self, id: &str, title: &str) -> Result<bool> {
        let Some(mut view) = self.load(id)? else {
            return Ok(false);
        };
        view.title = title.to_string();
        let changed = self.connection.execute(
            "UPDATE sessions SET title = ?2, view = ?3 WHERE id = ?1",
            rusqlite::params![id, title, serde_json::to_string(&view)?],
        )?;
        Ok(changed > 0)
    }

    /// The model last used with a profile, for the picker to start on.
    ///
    /// Read out of the sessions that happened rather than kept as a preference
    /// beside them: what a person means by "the last one" is the last session
    /// they ran, and that row is already here. A store from before the column
    /// existed answers `None`, which is what a machine with no such session
    /// should say.
    pub fn last_model(&self, provider: &str) -> Result<Option<String>> {
        let mut statement = self.connection.prepare(
            "SELECT model FROM sessions WHERE provider = ?1
             ORDER BY started_at DESC, id DESC LIMIT 1",
        )?;
        let mut rows = statement.query([provider])?;
        Ok(match rows.next()? {
            Some(row) => Some(row.get(0)?),
            None => None,
        })
    }

    /// The fold back, out of the blob.
    ///
    /// Deliberately not assembled from the columns beside it: those are a
    /// listing convenience, and a `load` that read them would make a column
    /// that had drifted from the view invisible.
    pub fn load(&self, id: &str) -> Result<Option<SessionView>> {
        let mut statement = self
            .connection
            .prepare("SELECT view FROM sessions WHERE id = ?1")?;
        let mut rows = statement.query([id])?;
        let Some(row) = rows.next()? else {
            return Ok(None);
        };
        let json: String = row.get(0)?;
        Ok(Some(serde_json::from_str(&json).with_context(|| {
            format!("the stored fold for session {id}")
        })?))
    }

    /// Resumes a stored session into an active context — the inverse fold.
    ///
    /// `sandbox` is passed straight through and is how each turn's spans come
    /// back: the view holds them by reference, so they are read again through
    /// whatever the session is being resumed *under*. A caller with none gets
    /// turns without code, which is what every resume did before protocol 6.
    pub fn resume(
        &self,
        id: &str,
        system: impl Into<String>,
        tools: impl Into<String>,
        map: impl Into<String>,
        counter: &dyn agent_core::context::TokenCounter,
        sandbox: Option<&agent_core::sandbox::Sandbox>,
    ) -> Result<Option<agent_core::context::Restored>> {
        let Some(view) = self.load(id)? else {
            return Ok(None);
        };
        Ok(Some(agent_core::context::Context::from_view(
            &view, system, tools, map, counter, sandbox,
        )))
    }

    /// What `GET /api/sessions` lists: the one last written to first. Opening
    /// one does not move it; a turn in it does.
    pub fn list(&self) -> Result<Vec<SessionSummary>> {
        Ok(self
            .list_owned()?
            .into_iter()
            .map(|(summary, _)| summary)
            .collect())
    }

    /// [`list`](Self::list), each row with whose it is.
    pub fn list_owned(&self) -> Result<Vec<(SessionSummary, Option<String>)>> {
        let mut statement = self.connection.prepare(
            "SELECT id, title, backend, model, started_at, turns, record,
                    COALESCE(written_at, started_at) AS written, archived_at, owner
             FROM sessions
             ORDER BY written DESC, started_at DESC, id DESC",
        )?;
        let rows = statement.query_map([], |row| {
            let summary = SessionSummary {
                id: row.get(0)?,
                title: row.get(1)?,
                backend: row.get(2)?,
                model: row.get(3)?,
                started_at: row.get::<_, i64>(4)? as u64,
                turns: row.get::<_, i64>(5)? as usize,
                record: row.get(6)?,
                written_at: Some(row.get::<_, i64>(7)? as u64),
                archived_at: row.get::<_, Option<i64>>(8)?.map(|at| at as u64),
                live: None,
            };
            Ok((summary, row.get::<_, Option<String>>(9)?))
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    /// The folder each session worked in and the first thing asked in it, by
    /// its id, as its fold has them; one recorded before format 27 is not here.
    /// Its own query because it reads every fold, which the list of sessions
    /// does not.
    pub fn folders(&self) -> Result<std::collections::HashMap<String, (String, String)>> {
        let mut statement = self.connection.prepare(
            "SELECT id, json_extract(view, '$.posture.folder') AS folder,
                    COALESCE(json_extract(view, '$.turns[0].prompt'), '')
             FROM sessions WHERE folder IS NOT NULL",
        )?;
        let rows = statement.query_map([], |row| Ok((row.get(0)?, (row.get(1)?, row.get(2)?))))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// What was asked in the last sessions of `folder`, the oldest first, each with
    /// whose session it is.
    pub fn prompts(&self, folder: &str) -> Result<Vec<(Option<String>, String)>> {
        let mut statement = self.connection.prepare(
            "SELECT owner, json_extract(turn.value, '$.prompt') AS prompt
             FROM (SELECT id AS session, owner, view,
                          COALESCE(written_at, started_at) AS written
                   FROM sessions WHERE json_extract(view, '$.posture.folder') = ?1
                   ORDER BY written DESC LIMIT 50),
                  json_each(view, '$.turns') AS turn
             WHERE prompt IS NOT NULL
             ORDER BY written, session, turn.id",
        )?;
        let rows = statement.query_map([folder], |row| Ok((row.get(0)?, row.get(1)?)))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Whose a stored session is: `None` when there is no such session,
    /// `Some(None)` for one that belongs to nobody.
    pub fn owner_of(&self, id: &str) -> Result<Option<Option<String>>> {
        Ok(self
            .connection
            .query_row("SELECT owner FROM sessions WHERE id = ?1", [id], |row| {
                row.get::<_, Option<String>>(0)
            })
            .optional()?)
    }

    /// How many sessions belong to `owner`.
    pub fn count_owned(&self, owner: &str) -> Result<usize> {
        let count: i64 = self.connection.query_row(
            "SELECT COUNT(*) FROM sessions WHERE owner = ?1",
            [owner],
            |row| row.get(0),
        )?;
        Ok(count as usize)
    }

    /// Puts a session away from the history, or back: `at` is when, `None` to
    /// restore it. Nothing else of the row moves — it is still resumable,
    /// and its stream is untouched. Whether there was such a session.
    pub fn archive(&self, id: &str, at: Option<u64>) -> Result<bool> {
        let changed = self.connection.execute(
            "UPDATE sessions SET archived_at = ?2 WHERE id = ?1",
            rusqlite::params![id, at.map(|at| at as i64)],
        )?;
        Ok(changed > 0)
    }

    /// Removes the session and the stream it was folded from, together. Two
    /// statements and one meaning: a stream with no session is a row nothing
    /// can ever read back.
    pub fn delete(&mut self, id: &str) -> Result<bool> {
        let transaction = self.connection.transaction()?;
        let removed = transaction.execute("DELETE FROM sessions WHERE id = ?1", [id])?;
        transaction.execute("DELETE FROM events WHERE session = ?1", [id])?;
        transaction.commit()?;
        Ok(removed > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_core::api::SessionView;

    fn view(id: &str) -> SessionView {
        let mut view = SessionView::new(id, "mock", "mock");
        view.started_at = 1_700_000_000_000;
        view
    }

    #[test]
    fn a_session_saved_comes_back_as_the_same_fold() {
        let store = SessionStore::in_memory().expect("a store");
        let view = view("one");
        store.save(&view, None).expect("saving");

        let loaded = store.load("one").expect("loading").expect("the session");
        assert_eq!(
            serde_json::to_value(&loaded).unwrap(),
            serde_json::to_value(&view).unwrap(),
        );
    }

    /// The history is ordered by writing, not by opening. A save with the same
    /// turns — what a resume, a rename or a settings change does — leaves a
    /// session where it was; a turn moves it to the top.
    #[test]
    fn opening_a_session_does_not_move_it_and_writing_in_it_does() {
        let store = SessionStore::in_memory().expect("a store");
        let started = |id: &str, at: u64| {
            let mut view = SessionView::new(id, "mock", "mock");
            view.started_at = at;
            view
        };
        for (id, at) in [("a", 1), ("b", 2), ("c", 3)] {
            store.save(&started(id, at), None).expect("saving");
        }
        let order = || -> Vec<String> { store.list().unwrap().into_iter().map(|s| s.id).collect() };
        assert_eq!(order(), ["c", "b", "a"]);

        // Opened: saved again with nothing new in it.
        store.save(&started("a", 1), None).expect("saving");
        assert_eq!(order(), ["c", "b", "a"], "a resume is not a write");

        // Written in.
        let mut written = started("a", 1);
        written.turns.push(
            serde_json::from_value(serde_json::json!({ "turn": 1, "prompt": "hola", "text": "hola", "started_at_ms": 4 }))
                .expect("a turn"),
        );
        store.save(&written, None).expect("saving");
        assert_eq!(order(), ["a", "c", "b"]);
    }

    /// Archived is a column beside the fold: a save — the next checkpoint of
    /// a session resumed from the archive, say — does not undo it, and
    /// restoring clears it.
    #[test]
    fn a_session_archived_stays_archived_until_restored() {
        let store = SessionStore::in_memory().expect("a store");
        store.save(&view("one"), None).expect("saving");
        store.save(&view("two"), None).expect("saving");
        let archived = |id: &str| {
            store
                .list()
                .unwrap()
                .into_iter()
                .find(|s| s.id == id)
                .and_then(|s| s.archived_at)
        };
        assert_eq!(archived("one"), None);

        assert!(store.archive("one", Some(42)).expect("archiving"));
        assert_eq!(archived("one"), Some(42));
        assert_eq!(archived("two"), None, "only the one asked for");
        store.save(&view("one"), None).expect("saving again");
        assert_eq!(archived("one"), Some(42), "a save does not restore it");

        assert!(store.archive("one", None).expect("restoring"));
        assert_eq!(archived("one"), None);
        assert!(
            !store.archive("nowhere", Some(1)).expect("asking"),
            "no such session"
        );
    }

    #[test]
    fn saving_twice_replaces_rather_than_duplicates() {
        let store = SessionStore::in_memory().expect("a store");
        store.save(&view("one"), None).expect("saving");
        let mut later = view("one");
        later.title = "a name someone gave it".into();
        store.save(&later, None).expect("saving again");

        let listed = store.list().expect("listing");
        assert_eq!(listed.len(), 1, "one session, saved at two checkpoints");
        assert_eq!(listed[0].title, "a name someone gave it");
    }

    #[test]
    fn the_stream_comes_back_in_the_order_it_was_appended() {
        use agent_core::protocol::ServerMessage;

        let mut store = SessionStore::in_memory().expect("a store");
        let lines: Vec<RecordLine> = (1..=3)
            .map(|turn| RecordLine::Protocol {
                at_ms: turn,
                message: ServerMessage::Token {
                    turn,
                    text: format!("{turn}"),
                },
            })
            .collect();

        // Two appends, because that is how a session is written: one checkpoint
        // at a time, and the second must continue the first rather than restart
        // its numbering.
        store.append("one", &lines[..1]).expect("the first line");
        store.append("one", &lines[1..]).expect("the rest");
        store.append("two", &lines[..1]).expect("another session");

        let stream = store.stream("one").expect("reading it back");
        assert_eq!(stream.len(), 3);
        let texts: Vec<String> = stream
            .iter()
            .map(|line| match line {
                RecordLine::Protocol {
                    message: ServerMessage::Token { text, .. },
                    ..
                } => text.clone(),
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(texts, ["1", "2", "3"], "in order, and only this session's");

        assert!(
            store
                .stream("never-recorded")
                .expect("no stream")
                .is_empty(),
            "a session stored before the stream was kept has none, and says so",
        );
    }

    #[test]
    fn deleting_a_session_takes_the_stream_it_was_folded_from_with_it() {
        use agent_core::protocol::ServerMessage;

        let mut store = SessionStore::in_memory().expect("a store");
        store.save(&view("one"), None).expect("saving");
        store
            .append(
                "one",
                &[RecordLine::Protocol {
                    at_ms: 0,
                    message: ServerMessage::Token {
                        turn: 1,
                        text: "x".into(),
                    },
                }],
            )
            .expect("appending");

        assert!(store.delete("one").expect("deleting"));
        assert!(
            store.stream("one").expect("the stream").is_empty(),
            "a stream with no session is a row nothing can read back",
        );
    }

    #[test]
    fn a_session_that_was_never_saved_is_none_rather_than_an_error() {
        let mut store = SessionStore::in_memory().expect("a store");
        assert!(store.load("nothing").expect("loading").is_none());
        assert!(!store.delete("nothing").expect("deleting"));
    }

    /// A store written by the build before this one opens, keeps its rows, and
    /// answers `None` for a memory it never had.
    ///
    /// The migration is one `ALTER TABLE`, which is exactly why it is worth a
    /// test: a schema bump that dropped a row would be silent until somebody
    /// went looking for a session from last week.
    #[test]
    fn a_store_from_the_previous_schema_gains_the_column_and_keeps_its_rows() {
        // Its own path, and removed at the end: the same shape
        // `tests/store_parity.rs` uses, and for the same reason — a store is a
        // file, and the migration under test is about a file that already
        // exists.
        let path = std::env::temp_dir().join(format!(
            "luu-schema-2-{}-{}.sqlite",
            std::process::id(),
            crate::session::now_ms()
        ));
        let _ = std::fs::remove_file(&path);
        {
            // Schema 2, by hand: the shape this build inherited.
            let connection = rusqlite::Connection::open(&path).expect("opening");
            connection
                .execute_batch(
                    "CREATE TABLE sessions (
                         id TEXT PRIMARY KEY, title TEXT NOT NULL, backend TEXT NOT NULL,
                         model TEXT NOT NULL, started_at INTEGER NOT NULL,
                         turns INTEGER NOT NULL, record TEXT, view TEXT NOT NULL,
                         saved_at INTEGER NOT NULL
                     );",
                )
                .expect("the old table");
            connection.execute_batch(EVENTS).expect("the events table");
            connection
                .execute(
                    "INSERT INTO sessions VALUES ('old', 'old', 'ollama', 'qwen', 1, 0, NULL, ?1, 1)",
                    [serde_json::to_string(&view("old")).expect("a view")],
                )
                .expect("a row from before");
            connection
                .pragma_update(None, "user_version", 2)
                .expect("stamping the old version");
        }

        let store = SessionStore::open(&path).expect("opening the old store");
        assert!(
            store.load("old").expect("loading").is_some(),
            "the migration adds a column and touches no row",
        );
        assert_eq!(
            store.last_model("local").expect("asking"),
            None,
            "a session recorded before a profile could be named answers for none",
        );
        drop(store);
        let _ = std::fs::remove_file(&path);
    }

    /// What the model picker starts on. The memory is the sessions that
    /// happened rather than a preference beside them, so this is a query.
    #[test]
    fn the_last_model_is_the_last_one_a_session_on_that_profile_used() {
        let store = SessionStore::in_memory().expect("a store");

        let mut older = SessionView::new("older", "ollama", "qwen2.5-coder:7b");
        older.started_at = 1_700_000_000_000;
        store.save(&older, Some("local")).expect("saving");

        let mut newer = SessionView::new("newer", "ollama", "qwen2.5-coder:14b");
        newer.started_at = 1_700_000_900_000;
        store.save(&newer, Some("local")).expect("saving");

        // Another profile on the same backend is a different memory, which is
        // the whole reason the column is the *profile* and not the backend.
        let mut elsewhere = SessionView::new("elsewhere", "ollama", "llama3.1:8b");
        elsewhere.started_at = 1_700_000_950_000;
        store.save(&elsewhere, Some("lan-box")).expect("saving");

        assert_eq!(
            store.last_model("local").expect("asking"),
            Some("qwen2.5-coder:14b".to_string()),
        );
        assert_eq!(
            store.last_model("lan-box").expect("asking"),
            Some("llama3.1:8b".to_string()),
        );
        // A profile nothing has run on, and a session recorded before the
        // column existed, both answer the same way: nothing to suggest.
        assert_eq!(store.last_model("never-used").expect("asking"), None);
        store.save(&view("nameless"), None).expect("saving");
        assert_eq!(store.last_model("").expect("asking"), None);
    }

    #[test]
    fn the_listing_columns_are_the_folds_own_summary() {
        let store = SessionStore::in_memory().expect("a store");
        let mut view = view("one");
        view.record = Some("runs/one.jsonl".into());
        store.save(&view, None).expect("saving");

        let mut listed = store.list().expect("listing");
        // The one column that is the store's and not the fold's: when it was
        // written to, which a fold cannot know about itself.
        assert!(listed[0].written_at.is_some());
        listed[0].written_at = None;
        assert_eq!(
            serde_json::to_value(&listed[0]).unwrap(),
            serde_json::to_value(view.summary()).unwrap(),
            "a column that stopped matching the fold is a second truth",
        );
    }

    #[test]
    fn an_owner_is_written_once_and_kept() {
        let store = SessionStore::in_memory().expect("a store");
        store
            .save_owned(&view("hers"), None, Some("a1b2c3d4e5f6"))
            .expect("saving");
        store.save(&view("nobodys"), None).expect("saving");
        // A later save, by whatever path, does not move it.
        store.save(&view("hers"), None).expect("saving again");
        assert_eq!(
            store.owner_of("hers").unwrap(),
            Some(Some("a1b2c3d4e5f6".to_string()))
        );
        assert_eq!(store.owner_of("nobodys").unwrap(), Some(None));
        assert_eq!(store.owner_of("missing").unwrap(), None);
        assert_eq!(store.count_owned("a1b2c3d4e5f6").unwrap(), 1);
        let owners: Vec<Option<String>> = store
            .list_owned()
            .unwrap()
            .into_iter()
            .map(|(_, owner)| owner)
            .collect();
        assert!(owners.contains(&None) && owners.contains(&Some("a1b2c3d4e5f6".into())));
    }
}
