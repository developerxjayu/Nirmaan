//! SQLite persistence for sessions, their timelines and project notes.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use nirmaan_core::{Block, Event, Message, Role};
use rusqlite::{params, Connection, OptionalExtension};

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS sessions (
    id TEXT PRIMARY KEY, title TEXT NOT NULL DEFAULT '', workspace TEXT,
    updated_at INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS messages (
    seq INTEGER PRIMARY KEY, session TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    json TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS events (
    seq INTEGER PRIMARY KEY, session TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    json TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS notes (
    id INTEGER PRIMARY KEY, workspace TEXT NOT NULL, note TEXT NOT NULL,
    UNIQUE (workspace, note));
CREATE TABLE IF NOT EXISTS contexts (
    session TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
    through INTEGER NOT NULL, json TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS messages_session ON messages(session);
CREATE INDEX IF NOT EXISTS events_session ON events(session);
";

#[derive(Debug, Clone)]
pub struct SessionInfo {
    pub id: String,
    pub title: String,
    pub workspace: Option<String>,
    pub updated_at: i64,
}

pub struct Store {
    connection: Mutex<Connection>,
    /// Where long tool outputs are kept, beside the database.
    outputs: PathBuf,
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or_default()
}

impl Store {
    /// Open the database. A damaged file is set aside and reported, never deleted.
    pub fn open(path: &Path) -> Result<(Self, Option<String>)> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        match Self::open_checked(path) {
            Ok(store) => Ok((store, None)),
            Err(error) if is_corrupt(&error) => {
                let aside = path.with_extension(format!("db.corrupt-{}", now()));
                std::fs::rename(path, &aside)
                    .with_context(|| format!("cannot move damaged {}", path.display()))?;
                let note = format!(
                    "The session database was damaged. It was moved to {} and a new one started.",
                    aside.display()
                );
                Ok((Self::open_checked(path)?, Some(note)))
            }
            Err(error) => Err(error.into()),
        }
    }

    fn open_checked(path: &Path) -> rusqlite::Result<Self> {
        let connection = Connection::open(path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
        }
        connection.busy_timeout(std::time::Duration::from_secs(5))?;
        let check: String = connection.query_row("PRAGMA quick_check(1)", [], |r| r.get(0))?;
        if check != "ok" {
            return Err(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CORRUPT),
                Some(check),
            ));
        }
        connection.execute_batch("PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON;")?;
        connection.execute_batch(SCHEMA)?;
        Ok(Self {
            connection: Mutex::new(connection),
            outputs: path.with_file_name("outputs"),
        })
    }

    fn db(&self) -> MutexGuard<'_, Connection> {
        self.connection.lock().expect("database lock")
    }

    pub fn create_session(&self, workspace: Option<&Path>) -> Result<String> {
        let id = uuid::Uuid::new_v4().to_string();
        self.db().execute(
            "INSERT INTO sessions (id, workspace, updated_at) VALUES (?1, ?2, ?3)",
            params![id, workspace.map(|w| w.to_string_lossy()), now()],
        )?;
        Ok(id)
    }

    /// Newest first, filtered by title or workspace.
    pub fn sessions(&self, search: &str) -> Result<Vec<SessionInfo>> {
        let db = self.db();
        let mut statement = db.prepare(
            "SELECT id, title, workspace, updated_at FROM sessions
             WHERE title != '' AND (instr(lower(title), lower(?1)) > 0
                OR instr(lower(ifnull(workspace, '')), lower(?1)) > 0)
             ORDER BY updated_at DESC, rowid DESC",
        )?;
        let rows = statement.query_map([search], session_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn session(&self, id: &str) -> Result<Option<SessionInfo>> {
        Ok(self
            .db()
            .query_row(
                "SELECT id, title, workspace, updated_at FROM sessions WHERE id = ?1",
                [id],
                session_row,
            )
            .optional()?)
    }

    pub fn rename(&self, id: &str, title: &str) -> Result<()> {
        self.db().execute(
            "UPDATE sessions SET title = ?2 WHERE id = ?1",
            params![id, title],
        )?;
        Ok(())
    }

    pub fn delete(&self, id: &str) -> Result<()> {
        self.db()
            .execute("DELETE FROM sessions WHERE id = ?1", [id])?;
        self.remove_outputs(id);
        Ok(())
    }

    /// The directory for one session's full tool outputs.
    pub fn outputs_dir(&self, id: &str) -> PathBuf {
        self.outputs.join(file_safe(id))
    }

    fn remove_outputs(&self, id: &str) {
        // Only ever a directory this program created for this session.
        if !file_safe(id).is_empty() {
            let _ = std::fs::remove_dir_all(self.outputs_dir(id));
        }
    }

    /// Forget the conversation. Project notes are separate and stay.
    pub fn clear(&self, id: &str) -> Result<()> {
        let db = self.db();
        db.execute("DELETE FROM messages WHERE session = ?1", [id])?;
        db.execute("DELETE FROM events WHERE session = ?1", [id])?;
        db.execute("DELETE FROM contexts WHERE session = ?1", [id])?;
        drop(db);
        self.remove_outputs(id);
        Ok(())
    }

    /// Returns the message's position, which only ever increases.
    pub fn append_message(&self, id: &str, message: &Message) -> Result<i64> {
        let db = self.db();
        db.execute(
            "INSERT INTO messages (session, json) VALUES (?1, ?2)",
            params![id, serde_json::to_string(message)?],
        )?;
        let seq = db.last_insert_rowid();
        // The first thing the user says names the session.
        let title: String = if message.role == Role::User {
            let line = message.text();
            line.lines().next().unwrap_or("").chars().take(60).collect()
        } else {
            String::new()
        };
        db.execute(
            "UPDATE sessions SET updated_at = ?2,
             title = CASE WHEN title = '' THEN ?3 ELSE title END WHERE id = ?1",
            params![id, now(), title],
        )?;
        Ok(seq)
    }

    /// Messages stored after position `through`, with their positions.
    pub fn messages_after(&self, id: &str, through: i64) -> Result<Vec<(i64, Message)>> {
        let db = self.db();
        let mut statement = db.prepare(
            "SELECT seq, json FROM messages WHERE session = ?1 AND seq > ?2 ORDER BY seq",
        )?;
        let rows = statement.query_map(params![id, through], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (seq, json) = row?;
            if let Ok(message) = serde_json::from_str(&json) {
                out.push((seq, message));
            }
        }
        Ok(out)
    }

    /// Keep the compacted form of the conversation up to position `through`.
    /// The full history stays in `messages`.
    pub fn save_context(&self, id: &str, through: i64, json: &str) -> Result<()> {
        self.db().execute(
            "INSERT INTO contexts (session, through, json) VALUES (?1, ?2, ?3)
             ON CONFLICT(session) DO UPDATE SET through = ?2, json = ?3",
            params![id, through, json],
        )?;
        Ok(())
    }

    pub fn load_context(&self, id: &str) -> Result<Option<(i64, String)>> {
        Ok(self
            .db()
            .query_row(
                "SELECT through, json FROM contexts WHERE session = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }

    pub fn messages(&self, id: &str) -> Result<Vec<Message>> {
        self.rows(
            "SELECT json FROM messages WHERE session = ?1 ORDER BY seq",
            id,
        )
    }

    pub fn append_event(&self, id: &str, event: &Event) -> Result<()> {
        self.db().execute(
            "INSERT INTO events (session, json) VALUES (?1, ?2)",
            params![id, serde_json::to_string(event)?],
        )?;
        Ok(())
    }

    pub fn events(&self, id: &str) -> Result<Vec<Event>> {
        self.rows(
            "SELECT json FROM events WHERE session = ?1 ORDER BY seq",
            id,
        )
    }

    /// Rows that no longer parse are skipped rather than losing the session.
    fn rows<T: serde::de::DeserializeOwned>(&self, sql: &str, id: &str) -> Result<Vec<T>> {
        let db = self.db();
        let mut statement = db.prepare(sql)?;
        let rows = statement.query_map([id], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for row in rows {
            if let Ok(value) = serde_json::from_str(&row?) {
                out.push(value);
            }
        }
        Ok(out)
    }

    /// Returns false if the note is already known.
    pub fn add_note(&self, workspace: &Path, note: &str) -> Result<bool> {
        let note = note.split_whitespace().collect::<Vec<_>>().join(" ");
        let added = self.db().execute(
            "INSERT OR IGNORE INTO notes (workspace, note) VALUES (?1, ?2)",
            params![workspace.to_string_lossy(), note],
        )?;
        Ok(added > 0)
    }

    /// Oldest first.
    pub fn notes(&self, workspace: &Path) -> Result<Vec<(i64, String)>> {
        let db = self.db();
        let mut statement =
            db.prepare("SELECT id, note FROM notes WHERE workspace = ?1 ORDER BY id")?;
        let rows = statement.query_map([workspace.to_string_lossy()], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn delete_note(&self, id: i64) -> Result<()> {
        self.db().execute("DELETE FROM notes WHERE id = ?1", [id])?;
        Ok(())
    }

    pub fn export_markdown(&self, id: &str) -> Result<String> {
        let info = self.session(id)?.context("no such session")?;
        let mut out = format!("# {}\n", info.title);
        for message in self.messages(id)? {
            for block in &message.blocks {
                match block {
                    Block::Text { text } => {
                        // Notes the harness added are not the user's words.
                        let who = match message.role {
                            Role::User if text.starts_with("[Nirmaan]") => "Nirmaan (note)",
                            Role::User => "User",
                            _ => "Nirmaan",
                        };
                        out.push_str(&format!("\n## {who}\n\n{text}\n"));
                    }
                    Block::ToolUse { name, input, .. } => {
                        out.push_str(&format!("\n**Tool** `{name}`\n\n````json\n{input}\n````\n"));
                    }
                    Block::ToolResult {
                        content, is_error, ..
                    } => {
                        let status = if *is_error { "failed" } else { "ok" };
                        out.push_str(&format!(
                            "\n**Result** ({status})\n\n````\n{content}\n````\n"
                        ));
                    }
                    Block::Opaque { .. } => {}
                }
            }
        }
        Ok(out)
    }
}

/// Ids are UUIDs; anything else is reduced so it cannot leave its directory.
fn file_safe(id: &str) -> String {
    id.chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .collect()
}

fn session_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<SessionInfo> {
    Ok(SessionInfo {
        id: r.get(0)?,
        title: r.get(1)?,
        workspace: r.get(2)?,
        updated_at: r.get(3)?,
    })
}

fn is_corrupt(error: &rusqlite::Error) -> bool {
    use rusqlite::ErrorCode::{DatabaseCorrupt, NotADatabase};
    matches!(
        error,
        rusqlite::Error::SqliteFailure(e, _) if matches!(e.code, DatabaseCorrupt | NotADatabase)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sessions_survive_reopen_and_clear_keeps_notes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("n.db");
        let id = {
            let (store, _) = Store::open(&path).unwrap();
            let id = store.create_session(Some(dir.path())).unwrap();
            store
                .append_message(&id, &Message::user("build a site"))
                .unwrap();
            assert!(store.add_note(dir.path(), "uses  plain HTML").unwrap());
            assert!(!store.add_note(dir.path(), "uses plain HTML").unwrap());
            id
        };
        let (store, note) = Store::open(&path).unwrap();
        assert!(note.is_none());
        assert_eq!(store.sessions("SITE").unwrap()[0].id, id);
        assert_eq!(store.messages(&id).unwrap().len(), 1);
        store.clear(&id).unwrap();
        assert!(store.messages(&id).unwrap().is_empty());
        assert_eq!(store.notes(dir.path()).unwrap().len(), 1);
    }

    #[test]
    fn a_damaged_database_is_set_aside() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("n.db");
        std::fs::write(&path, "not a database at all, just text ".repeat(100)).unwrap();
        let (store, note) = Store::open(&path).unwrap();
        assert!(note.unwrap().contains("corrupt"));
        assert!(store.sessions("").unwrap().is_empty());
        assert_eq!(
            std::fs::read_dir(dir.path())
                .unwrap()
                .flatten()
                .filter(|e| e.file_name().to_string_lossy().contains("corrupt"))
                .count(),
            1
        );
    }
}
