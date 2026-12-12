//! The shape of the database and the migrations that carry it forward.
//!
//! A migration here is idempotent by construction: the same `setup` runs on a
//! fresh file and on one that predates the change, because a user's database is
//! the only copy there is and the app cannot ask for it back.

use super::*;

impl Store {
    /// Test-only: wrap a pre-built connection (runs the same migrations).
    /// Migrations + the UDFs queries rely on.
    pub(super) fn setup(conn: &Connection) -> Result<()> {
        Self::migrate(conn)?;
        // SQLite's built-in lower() is ASCII-only; message search must fold
        // Cyrillic too, so the query goes through this full-Unicode variant.
        conn.create_scalar_function(
            "loweru",
            1,
            rusqlite::functions::FunctionFlags::default(),
            |ctx| {
                let Some(s): Option<String> = ctx.get(0)? else {
                    return Ok(None);
                };
                Ok(Some(s.to_lowercase()))
            },
        )?;
        Ok(())
    }
    fn migrate(conn: &Connection) -> Result<()> {
        conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS providers (
                id         TEXT PRIMARY KEY,
                name       TEXT NOT NULL,
                base_url   TEXT NOT NULL,
                api_key    TEXT,
                model      TEXT NOT NULL DEFAULT '',
                is_default INTEGER NOT NULL DEFAULT 0,
                context_window INTEGER NOT NULL DEFAULT 128000,
                created_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS sessions (
                id              TEXT PRIMARY KEY,
                title           TEXT NOT NULL,
                cwd             TEXT NOT NULL,
                provider_id     TEXT NOT NULL REFERENCES providers(id),
                model           TEXT NOT NULL,
                created_at      TEXT NOT NULL,
                updated_at      TEXT NOT NULL,
                last_activity_at TEXT,
                baseline_commit TEXT,
                archived        INTEGER NOT NULL DEFAULT 0,
                usage_in        INTEGER NOT NULL DEFAULT 0,
                usage_out       INTEGER NOT NULL DEFAULT 0,
                usage_cached    INTEGER NOT NULL DEFAULT 0
            );
            CREATE TABLE IF NOT EXISTS messages (
                id           TEXT PRIMARY KEY,
                session_id   TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
                seq          INTEGER NOT NULL,
                role         TEXT NOT NULL,
                blocks       TEXT NOT NULL,
                tool_call_id TEXT,
                created_at   TEXT NOT NULL,
                usage_in     INTEGER,
                usage_out    INTEGER,
                usage_cached INTEGER,
                is_compaction INTEGER NOT NULL DEFAULT 0,
                steering     INTEGER NOT NULL DEFAULT 0,
                truncated    INTEGER NOT NULL DEFAULT 0,
                first_kept_seq INTEGER
            );
            CREATE INDEX IF NOT EXISTS idx_messages_session ON messages(session_id, seq);
             -- The sidebar orders sessions by the last message the user wrote,
             -- and that aggregate runs on every turn boundary, so the rows it
             -- reads are indexed rather than scanned: role and is_compaction are
             -- the filter, (session_id, created_at) is the group-and-max order.
             CREATE INDEX IF NOT EXISTS idx_messages_user_turn
                 ON messages(session_id, created_at)
                 WHERE role = 'user' AND is_compaction = 0;
            CREATE TABLE IF NOT EXISTS settings (
                key   TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS session_kv (
                session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
                key        TEXT NOT NULL,
                value      TEXT NOT NULL,
                PRIMARY KEY (session_id, key)
            );
            "#,
        )?;
        // Column additions for pre-existing databases; ignore "already exists".
        for stmt in [
            "ALTER TABLE messages ADD COLUMN first_kept_seq INTEGER",
            "ALTER TABLE providers ADD COLUMN model TEXT NOT NULL DEFAULT ''",
            "ALTER TABLE providers ADD COLUMN is_default INTEGER NOT NULL DEFAULT 0",
            "ALTER TABLE messages ADD COLUMN steering INTEGER NOT NULL DEFAULT 0",
            "ALTER TABLE sessions ADD COLUMN usage_cached INTEGER NOT NULL DEFAULT 0",
            "ALTER TABLE messages ADD COLUMN usage_cached INTEGER",
            "ALTER TABLE messages ADD COLUMN break_kind INTEGER NOT NULL DEFAULT 0",
            "ALTER TABLE messages ADD COLUMN compact_state TEXT",
            "ALTER TABLE sessions ADD COLUMN last_activity_at TEXT",
        ] {
            let _ = conn.execute_batch(stmt);
        }
        // Rows written before the column existed carry no activity stamp:
        // their last write is the honest first guess (the queries' COALESCE
        // reads it that way already) — the backfill makes the column the
        // single truth for the order.
        let _ = conn.execute_batch(
            "UPDATE sessions SET last_activity_at = updated_at WHERE last_activity_at IS NULL",
        );
        // The context window moved from the session row to the model entry it
        // runs on (see `Provider::context_window`): one number per model, edited
        // by the person, never re-read behind their back. Adding the column is
        // the guard for the seeding below - a later start must not overwrite a
        // window somebody set in settings.
        let seeded = conn
            .execute(
                "ALTER TABLE providers ADD COLUMN context_window INTEGER NOT NULL DEFAULT 128000",
                [],
            )
            .is_ok();
        // Pair model: one row = one (endpoint, model) entry. Older databases
        // stored a bare provider + per-session model; split them into pairs
        // once (guarded by the legacy `kind` column) and drop `kind`. This runs
        // BEFORE the seed, because the split re-points sessions at the entry they
        // really run on, and a window belongs to that one.
        Self::migrate_provider_pairs(conn)?;
        // Seeded from what the sessions on each entry already believed: the
        // LARGEST believable number among them, because a session created while
        // the server was booting - or on a probe that answered nothing - holds
        // NULL, and losing the 262144 a working model had would cut its sessions
        // to the default threshold on the day of the upgrade. A maximum under the
        // believable floor seeds nothing: that is a placeholder, not a window.
        if seeded {
            // Only a database that still carries the session's own column has
            // anything to seed from - and here a failure is allowed to speak:
            // leaving every entry at the default behind a successful-looking
            // upgrade would quietly shrink the window of a working model.
            let had_col: bool = conn
                .prepare("SELECT 1 FROM pragma_table_info('sessions') WHERE name='context_window'")?
                .exists([])?;
            if had_col {
                let floor = crate::agent::MIN_USABLE_WINDOW as i64;
                conn.execute(
                    "UPDATE providers SET context_window = (
                         SELECT MAX(context_window) FROM sessions
                         WHERE sessions.provider_id = providers.id
                           AND sessions.model = providers.model
                     )
                     WHERE (SELECT MAX(context_window) FROM sessions
                            WHERE sessions.provider_id = providers.id
                              AND sessions.model = providers.model) >= ?1",
                    rusqlite::params![floor],
                )
                .map_err(|e| anyhow!("seed model windows: {e}"))?;
            }
        }
        // The session's copy goes away once nothing reads it. Its failure is
        // ignored: a fresh database never had the column, and an old SQLite that
        // cannot drop one leaves a value nothing reads any more.
        let _ = conn.execute("ALTER TABLE sessions DROP COLUMN context_window", []);
        Ok(())
    }
    fn migrate_provider_pairs(conn: &Connection) -> Result<()> {
        let has_kind: bool = conn
            .prepare("SELECT 1 FROM pragma_table_info('providers') WHERE name='kind'")?
            .exists([])?;
        if has_kind {
            let legacy: Vec<(String, String, String, Option<String>, String)> = conn
                .prepare("SELECT id, name, base_url, api_key, created_at FROM providers")?
                .query_map([], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
                })?
                .collect::<rusqlite::Result<_>>()?;
            for (id, name, base_url, api_key, created_at) in legacy {
                let models: Vec<String> = conn
                    .prepare(
                        "SELECT DISTINCT model FROM sessions WHERE provider_id=?1 ORDER BY model",
                    )?
                    .query_map(params![id], |r| r.get::<_, String>(0))?
                    .collect::<rusqlite::Result<_>>()?;
                match models.as_slice() {
                    [] => {}
                    [one] => {
                        conn.execute(
                            "UPDATE providers SET model=?1 WHERE id=?2",
                            params![one, id],
                        )?;
                    }
                    [first, rest @ ..] => {
                        conn.execute(
                            "UPDATE providers SET model=?1 WHERE id=?2",
                            params![first, id],
                        )?;
                        for m in rest {
                            let new_id = Uuid::new_v4().to_string();
                            // Legacy table still has `kind NOT NULL` here; it
                            // is dropped at the end of this function.
                            conn.execute(
                                "INSERT INTO providers (id, name, kind, base_url, api_key, model, created_at)
                                 VALUES (?1, ?2, 'openai_compatible', ?3, ?4, ?5, ?6)",
                                params![new_id, name, base_url, api_key, m, created_at],
                            )?;
                            conn.execute(
                                "UPDATE sessions SET provider_id=?1 WHERE provider_id=?2 AND model=?3",
                                params![new_id, id, m],
                            )?;
                        }
                    }
                }
            }
            conn.execute("ALTER TABLE providers DROP COLUMN kind", [])
                .map_err(|e| anyhow!("provider pair migration: {e}"))?;
        }
        // Exactly one default row while any rows exist.
        let any_default: bool = conn
            .prepare("SELECT 1 FROM providers WHERE is_default=1")?
            .exists([])?;
        if !any_default {
            let picked: Option<String> = conn
                .prepare("SELECT provider_id FROM sessions ORDER BY updated_at DESC LIMIT 1")?
                .query_row([], |r| r.get(0))
                .ok();
            let picked = picked.or_else(|| {
                conn.prepare("SELECT id FROM providers ORDER BY created_at LIMIT 1")
                    .ok()
                    .and_then(|mut s| s.query_row([], |r| r.get(0)).ok())
            });
            if let Some(id) = picked {
                conn.execute("UPDATE providers SET is_default=1 WHERE id=?1", params![id])?;
            }
        }
        Ok(())
    }
}
