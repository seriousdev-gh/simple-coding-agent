//! SQLite-backed persistence: providers, sessions, the transcript, and the
//! per-session kv a turn leaves its state in.
//!
//! The methods are spread over files by the row they touch, each opening its own
//! `impl Store` — Rust allows as many blocks as there are subjects:
//!   schema.rs      the shape of the database and the migrations that carry it
//!   providers.rs   named endpoints and their secrets
//!   sessions.rs    the session rows, in the order the sidebar lists them
//!   subagents.rs   the children a session spawned and how far each got
//!   messages.rs    the transcript and its windowed reads
//!   kv.rs          settings and per-session state
//!
//! What stays is the connection and the helpers every file shares: one timestamp
//! parser (a stored instant that fails to parse is a BUG, not a `None`), the role
//! codec (a row whose role fails to deserialize aborts the whole read, so an
//! unknown role fails loudly rather than being dropped), and the provider column
//! list — a SELECT list copied twice drifts.

use std::path::Path;
use std::sync::Mutex;

use anyhow::{Context, Result, anyhow};
use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use uuid::Uuid;

use crate::types::*;

/// SQLite-backed persistence for providers, sessions and messages.
pub struct Store {
    conn: Mutex<Connection>,
}

fn parse_dt(s: &str) -> Result<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s)
        .map(|d| d.with_timezone(&Utc))
        .with_context(|| format!("bad timestamp {s}"))
}

impl Store {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        Self::setup(&conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        Self::setup(&conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    #[cfg(test)]
    pub(crate) fn from_conn_for_test(conn: Connection) -> Self {
        Self::setup(&conn).expect("setup");
        Self {
            conn: Mutex::new(conn),
        }
    }

    // -- providers (endpoint + single model pairs) ---------------------------

    // -- sessions -----------------------------------------------------------

    /// Which `task` call spawned this child. The pair (call, child) exists
    /// live only on the event bus; stored, it survives the turn — otherwise a
    /// session reopened from disk could not say which tool block its children
    /// belong to.
    pub const KV_SUBAGENT_CALL: &'static str = "subagent_call";

    /// The `session_kv` key that makes a session somebody's subagent: its
    /// value is the spawner's session id. A column would need a migration and a
    /// field in `Session` (40 literal sites); the KV table already cascades on
    /// delete, which is exactly the wanted lifetime — a spawner removed takes
    /// its children's transcripts with it.
    pub const KV_SUBAGENT_OF: &'static str = "subagent_of";

    // -- messages -----------------------------------------------------------

    // -- session key/value (todo lists and other per-session state) ---------
}

fn serde_role(r: Role) -> &'static str {
    match r {
        Role::System => "system",
        Role::User => "user",
        Role::Assistant => "assistant",
        Role::Tool => "tool",
    }
}

fn deser_role(s: &str) -> Result<Role> {
    Ok(match s {
        "system" => Role::System,
        "user" => Role::User,
        "assistant" => Role::Assistant,
        "tool" => Role::Tool,
        other => return Err(anyhow!("unknown role {other}")),
    })
}

const PROVIDER_COLS: &str =
    "id, name, base_url, api_key, model, is_default, context_window, created_at";

fn row_to_provider(r: &rusqlite::Row) -> rusqlite::Result<Provider> {
    Ok(Provider {
        id: Uuid::parse_str(&r.get::<_, String>(0)?).unwrap_or_default(),
        name: r.get(1)?,
        base_url: r.get(2)?,
        api_key: r.get(3)?,
        model: r.get(4)?,
        is_default: r.get::<_, i64>(5)? != 0,
        // Never unknown: a row that never had a believable probe keeps the
        // default it was created with. A database edited by hand into a nonsense
        // number is filtered where the number is USED (`AgentConfig::effective_window`),
        // so reading 0 here is survivable — and it is what a row read from a
        // schema that predates the column yields.
        context_window: r.get::<_, i64>(6).unwrap_or_default().max(0) as u64,
        created_at: DateTime::parse_from_rfc3339(&r.get::<_, String>(7)?)
            .map(|d| d.with_timezone(&Utc))
            .unwrap_or_else(|_| Utc::now()),
    })
}

/// One row of a spawner's list of its children: the disk facts about a child.
/// Whether it is running RIGHT NOW is not here — only the daemon owns live
/// turns, so the caller holding one fills that in (`gui::SubagentRow`).
#[derive(Debug, Clone)]
pub struct SubagentInfo {
    pub id: Uuid,
    /// The assignment as the child was titled it: `{agent}: {first words}`.
    pub title: String,
    pub created_at: DateTime<Utc>,
    /// Answers it has written. The closest thing to the spawner's "iterations"
    /// that survives a restart, and the difference matters only for a child
    /// that was stopped mid-work — which is exactly where it is read.
    pub turns: usize,
    pub usage: Usage,
    pub agent: String,
    /// How its spawner last saw it: `ok`, `timeout`, `error`, `capped`,
    /// `cancelled`. `None` means nothing was written — a child still running,
    /// or one whose spawner died before it could say how it ended.
    pub ended: Option<String>,
}

fn row_to_session(r: &rusqlite::Row) -> rusqlite::Result<Session> {
    let ts = |s: String| {
        DateTime::parse_from_rfc3339(&s)
            .map(|d| d.with_timezone(&Utc))
            .unwrap_or_else(|_| Utc::now())
    };
    Ok(Session {
        id: Uuid::parse_str(&r.get::<_, String>(0)?).unwrap_or_default(),
        title: r.get(1)?,
        // One separator style per path. A row written before this rule can mix
        // the two (`C:/Users/dev\myharness-worktree-fix`): git prints forward
        // slashes even on Windows while `join` adds the platform one - and this
        // is the column every session row in the panel shows.
        cwd: crate::git::normalize_separators(std::path::Path::new(&r.get::<_, String>(2)?))
            .to_string_lossy()
            .into_owned(),
        provider_id: Uuid::parse_str(&r.get::<_, String>(3)?).unwrap_or_default(),
        model: r.get(4)?,
        created_at: ts(r.get(5)?),
        updated_at: ts(r.get(6)?),
        baseline_commit: r.get(7)?,
        archived: r.get::<_, i64>(8)? != 0,
        total_usage: Usage {
            input_tokens: r.get::<_, i64>(9)? as u64,
            output_tokens: r.get::<_, i64>(10)? as u64,
            cached_tokens: r.get::<_, i64>(11)? as u64,
        },
        last_activity_at: ts(r.get(12)?),
    })
}

/// Settings and the per-session key/value store.
mod kv;
/// The transcript.
mod messages;
/// Named endpoints and their secrets.
mod providers;
/// What the database looks like and how it gets there.
mod schema;
/// Sessions: create, find, retarget, delete.
mod sessions;
/// The children a session spawned.
mod subagents;

#[cfg(test)]
mod tests;
