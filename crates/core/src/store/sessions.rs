//! Sessions: create, find, rename, retarget, delete.
//!
//! Deletion is a transaction (message blobs and kv rows go first, the session last)
//! and the row order on the list is decided HERE — the GUI re-sorts by the same
//! pinned flag, and the two must agree or a row jumps between clicks.

use super::*;

impl Store {
    pub fn create_session(&self, s: &Session) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO sessions (id, title, cwd, provider_id, model, created_at, updated_at,
                                   baseline_commit, archived, usage_in, usage_out, usage_cached,
                                   last_activity_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)",
            params![
                s.id.to_string(),
                s.title,
                s.cwd,
                s.provider_id.to_string(),
                s.model,
                s.created_at.to_rfc3339(),
                s.updated_at.to_rfc3339(),
                s.baseline_commit,
                s.archived as i64,
                s.total_usage.input_tokens as i64,
                s.total_usage.output_tokens as i64,
                s.total_usage.cached_tokens as i64,
                s.last_activity_at.to_rfc3339(),
            ],
        )?;
        Ok(())
    }
    pub fn get_session(&self, id: Uuid) -> Result<Option<Session>> {
        let conn = self.conn.lock().unwrap();
        Ok(conn
            .query_row(
                "SELECT id,title,cwd,provider_id,model,created_at,updated_at,baseline_commit,archived,usage_in,usage_out,usage_cached,
                        COALESCE(last_activity_at, updated_at)
                 FROM sessions WHERE id = ?1",
                params![id.to_string()],
                row_to_session,
            )
            .optional()?)
    }
    /// Session ids whose messages contain `query` (case-insensitive across
    /// the serialized blocks JSON — good enough for prose search, incl.
    /// Cyrillic, which SQLite's ASCII-only LIKE can't case-fold).
    pub fn search_session_ids(&self, query: &str, limit: usize) -> Result<Vec<Uuid>> {
        let q = query.trim().to_lowercase();
        if q.is_empty() {
            return Ok(Vec::new());
        }
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT session_id FROM messages
             WHERE instr(loweru(blocks), ?1) > 0
             GROUP BY session_id ORDER BY MAX(rowid) DESC LIMIT ?2",
        )?;
        let rows = stmt.query_map(rusqlite::params![q, limit as i64], |r| {
            let raw: String = r.get(0)?;
            Ok(Uuid::parse_str(&raw).ok())
        })?;
        Ok(rows
            .collect::<rusqlite::Result<Vec<_>>>()?
            .into_iter()
            .flatten()
            .collect())
    }
    /// True when this session was spawned by another session (a subagent).
    pub fn is_subagent(&self, id: Uuid) -> Result<bool> {
        Ok(self.kv_get(id, Self::KV_SUBAGENT_OF)?.is_some())
    }
    /// Sessions in the order the sidebar should read them: the most recent
    /// meaningful event first (`last_activity_at` — a message the person
    /// sent, a turn ending, a hold taken, a question parked). `updated_at`
    /// is not that order: it moves on every persisted message, agent-side
    /// chatter included, so a turn in progress would shuffle the list under
    /// the person's hand. A session with no recorded event yet falls back to
    /// its last write, and a freshly created one to its creation instant, so
    /// a new row is where the eye expects it, not at the bottom.
    /// Subagent sessions are NOT listed: they are reachable from the parent's
    /// `task` tool block (which opens them by id), and a fan-out of four would
    /// otherwise push the sessions the person actually writes into off the top
    /// of the list on every delegated task.
    pub fn list_sessions(&self) -> Result<Vec<Session>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT s.id,s.title,s.cwd,s.provider_id,s.model,s.created_at,s.updated_at,
                     s.baseline_commit,s.archived,s.usage_in,s.usage_out,s.usage_cached,
                     COALESCE(s.last_activity_at, s.updated_at)
             FROM sessions s
             WHERE s.id NOT IN (
                 SELECT session_id FROM session_kv WHERE key = ?1
             )
             ORDER BY 13 DESC, s.id",
        )?;
        let rows = stmt.query_map(params![Self::KV_SUBAGENT_OF], row_to_session)?;
        rows.collect::<rusqlite::Result<_>>().map_err(Into::into)
    }
    /// Stamp the session's `last_activity_at`: the list's order and preview
    /// sort on it. Called at the moments that mean something to the person —
    /// a message sent, a turn ended, a hold taken, a question parked — and
    /// nowhere else: the agent's own chatter must not shuffle the list.
    pub fn touch_activity(&self, id: Uuid) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE sessions SET last_activity_at = ?1 WHERE id = ?2",
            params![Utc::now().to_rfc3339(), id.to_string()],
        )?;
        Ok(())
    }
    pub fn update_session(&self, s: &Session) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            // updated_at is owned by touch_session alone: callers hold a
            // session cloned before the turn, and writing its stale stamp on
            // every save dragged recency sorting backwards.
            "UPDATE sessions SET title=?2, provider_id=?3, model=?4, baseline_commit=?5,
                                    archived=?6, usage_in=?7, usage_out=?8,
                                    usage_cached=?9 WHERE id=?1",
            params![
                s.id.to_string(),
                s.title,
                s.provider_id.to_string(),
                s.model,
                s.baseline_commit,
                s.archived as i64,
                s.total_usage.input_tokens as i64,
                s.total_usage.output_tokens as i64,
                s.total_usage.cached_tokens as i64,
            ],
        )?;
        Ok(())
    }
    /// Point a session at a different working directory: the write behind
    /// "move this session into a worktree". Deliberately its own narrow UPDATE
    /// rather than one more column on `update_session` — same reason `updated_at`
    /// was left out of it and usage went to `add_usage`. Callers of
    /// `update_session` hold a session they read earlier (a turn holds its own
    /// for its whole length), and the directory is the one field that changes
    /// *underneath* them: saving it from a stale clone would put the session back
    /// at the old checkout on the next restart — quietly, after the move had
    /// already been reported as done.
    pub fn set_session_cwd(&self, id: Uuid, cwd: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE sessions SET cwd=?2 WHERE id=?1",
            params![id.to_string(), cwd],
        )?;
        Ok(())
    }

    /// Re-point every session on one entry at the model that entry now carries.
    ///
    /// A session's `model` is a COPY of its entry's: the pair migration keeps
    /// the two equal and `agent` sends the copy, so saving an entry without
    /// this leaves every session on it running the model the entry USED to
    /// name — while the composer's footer prints the copy and the dropdown
    /// beside it prints the entry. Two truths in one window, and the copy is
    /// the one that gets sent.
    pub fn sync_sessions_model(&self, provider_id: Uuid, model: &str) -> Result<usize> {
        let conn = self.conn.lock().unwrap();
        let n = conn.execute(
            "UPDATE sessions SET model = ?1 WHERE provider_id = ?2",
            params![model, provider_id.to_string()],
        )?;
        Ok(n)
    }
    pub fn touch_session(&self, id: Uuid) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE sessions SET updated_at = ?2 WHERE id = ?1",
            params![id.to_string(), Utc::now().to_rfc3339()],
        )?;
        Ok(())
    }
    /// Delete a session and everything below it. A subagent's row is tied to
    /// its spawner by the `subagent_of` KV marker, not by a foreign key, so
    /// SQLite cannot cascade it — and the marker (the row that HIDES the child)
    /// does die with the parent. Deleting a spawner without this would leave
    /// its children's transcripts behind AND bring them back into the sidebar.
    pub fn delete_session(&self, id: Uuid) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        let mut ids = vec![id.to_string()];
        let mut frontier = ids.clone();
        while !frontier.is_empty() {
            let mut below = Vec::new();
            for parent in &frontier {
                let mut stmt = conn
                    .prepare("SELECT session_id FROM session_kv WHERE key = ?1 AND value = ?2")?;
                let rows: Vec<String> = stmt
                    .query_map(params![Self::KV_SUBAGENT_OF, parent], |r| r.get(0))?
                    .collect::<rusqlite::Result<_>>()?;
                below.extend(rows.into_iter().filter(|r| !ids.contains(r)));
            }
            ids.extend(below.iter().cloned());
            frontier = below;
        }
        for sid in &ids {
            conn.execute("DELETE FROM sessions WHERE id = ?1", params![sid])?;
        }
        Ok(())
    }
}
