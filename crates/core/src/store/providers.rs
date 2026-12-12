//! Named endpoints: the row that answers to `ProviderConfig`.
//!
//! The api keys live in their own table with one row per provider, so renaming or
//! deleting a provider cannot orphan a secret, and `model_context_window` is the
//! ONLY reader of that table's second column — two ways to decide a window would
//! mean two different budgets for one model.

use super::*;

impl Store {
    pub fn add_provider(&self, p: &Provider) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        if p.is_default {
            conn.execute("UPDATE providers SET is_default=0", [])?;
        }
        conn.execute(
            "INSERT INTO providers (id, name, base_url, api_key, model, is_default, context_window, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                p.id.to_string(),
                p.name,
                p.base_url,
                p.api_key,
                p.model,
                p.is_default,
                p.context_window as i64,
                p.created_at.to_rfc3339()
            ],
        )?;
        Ok(())
    }
    pub fn update_provider(&self, p: &Provider) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        if p.is_default {
            conn.execute("UPDATE providers SET is_default=0", [])?;
        }
        let n = conn.execute(
            "UPDATE providers SET name=?2, base_url=?3, api_key=?4, model=?5, is_default=?6, context_window=?7 WHERE id=?1",
            params![
                p.id.to_string(),
                p.name,
                p.base_url,
                p.api_key,
                p.model,
                p.is_default,
                p.context_window as i64,
            ],
        )?;
        if n == 0 {
            return Err(anyhow!("provider {} not found", p.id));
        }
        Ok(())
    }
    /// Make one pair the default model for new sessions.
    pub fn set_default_provider(&self, id: Uuid) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute("UPDATE providers SET is_default=0", [])?;
        let n = conn.execute(
            "UPDATE providers SET is_default=1 WHERE id=?1",
            params![id.to_string()],
        )?;
        if n == 0 {
            return Err(anyhow!("provider {id} not found"));
        }
        Ok(())
    }
    pub fn delete_provider(&self, id: Uuid) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        // foreign_keys=ON would surface a raw "constraint failed" here;
        // sessions must be deleted or reassigned by the user first.
        let used: i64 = conn.query_row(
            "SELECT COUNT(*) FROM sessions WHERE provider_id = ?1",
            params![id.to_string()],
            |r| r.get(0),
        )?;
        if used > 0 {
            return Err(anyhow!(
                "model is used by {used} session(s); delete or move those sessions first"
            ));
        }
        conn.execute(
            "DELETE FROM providers WHERE id = ?1",
            params![id.to_string()],
        )?;
        Ok(())
    }
    pub fn list_providers(&self) -> Result<Vec<Provider>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(&format!(
            "SELECT {PROVIDER_COLS} FROM providers ORDER BY is_default DESC, created_at"
        ))?;
        let rows = stmt.query_map([], row_to_provider)?;
        rows.collect::<rusqlite::Result<_>>().map_err(Into::into)
    }
    pub fn get_provider(&self, id: Uuid) -> Result<Option<Provider>> {
        let conn = self.conn.lock().unwrap();
        Ok(conn
            .query_row(
                &format!("SELECT {PROVIDER_COLS} FROM providers WHERE id = ?1"),
                params![id.to_string()],
                row_to_provider,
            )
            .optional()?)
    }
    /// The context window a session budgets against: the number on the model
    /// entry it runs on, never one stored with the session. `None` means the
    /// entry is gone (a deleted provider); every caller treats that as unknown
    /// and falls back to the configured default.
    ///
    /// Read at each measurement rather than copied onto the session, so that
    /// editing the window in settings reaches the sessions already living on that
    /// model and nothing can hold a number the person has since changed.
    pub fn model_context_window(&self, session: &Session) -> Option<u64> {
        self.get_provider(session.provider_id)
            .ok()
            .flatten()
            .map(|p| p.context_window)
    }
}
