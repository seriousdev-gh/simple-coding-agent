//! Settings and the per-session key/value store — the one place a turn can leave
//! state that the next turn (or the panel) reads back.
//!
//! The marker that hides a subagent from the session list is one of these rows:
//! hiding is written here, so it is documented here.

use super::*;

impl Store {
    /// Add one step's usage to the session's running total. Deliberately narrow:
    /// a turn holds a session it read before it started, and saving the whole row
    /// from that clone wrote stale values backwards - `updated_at` was the first
    /// symptom (note above), a model entry switched, or a session renamed, while
    /// the turn was running would have been the next two.
    pub fn add_usage(&self, id: Uuid, total: &Usage) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE sessions SET usage_in=?2, usage_out=?3, usage_cached=?4 WHERE id=?1",
            params![
                id.to_string(),
                total.input_tokens as i64,
                total.output_tokens as i64,
                total.cached_tokens as i64,
            ],
        )?;
        Ok(())
    }
    /// Global (daemon-wide) setting, e.g. `edit_mode` = "replace"|"hashline".
    pub fn setting(&self, key: &str) -> Result<Option<String>> {
        Ok(self.conn.lock().unwrap().query_row(
            "SELECT value FROM settings WHERE key = ?1",
            params![key],
            |r| r.get(0),
        )?)
    }
    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        self.conn.lock().unwrap().execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }
    pub fn kv_get(&self, session_id: Uuid, key: &str) -> Result<Option<String>> {
        let conn = self.conn.lock().unwrap();
        Ok(conn
            .query_row(
                "SELECT value FROM session_kv WHERE session_id = ?1 AND key = ?2",
                params![session_id.to_string(), key],
                |r| r.get::<_, String>(0),
            )
            .optional()?)
    }
    pub fn kv_set(&self, session_id: Uuid, key: &str, value: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO session_kv (session_id, key, value) VALUES (?1, ?2, ?3)
             ON CONFLICT(session_id, key) DO UPDATE SET value = excluded.value",
            params![session_id.to_string(), key, value],
        )?;
        Ok(())
    }
}
