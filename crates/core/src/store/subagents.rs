//! The children a session spawned, and how far each got.
//!
//! Children are ordinary sessions marked by one `session_kv` row, so this file is
//! the only place that knows the marker; reading a roster through anything else
//! would show a subagent in the sidebar.

use super::*;

impl Store {
    /// Every session this one spawned, oldest first, with its agent type and
    /// the id of the `task` call that made it. The sidebar never lists these,
    /// so this is the only way back to a child from the parent — the chat's
    /// tool block needs it to offer "open the child" for a session read off
    /// disk, where no live roster exists.
    pub fn subagent_children(&self, parent: Uuid) -> Result<Vec<(Uuid, String, String)>> {
        let ids: Vec<Uuid> = {
            let conn = self.conn.lock().unwrap();
            let mut stmt = conn.prepare(
                "SELECT kv.session_id FROM session_kv kv
                    JOIN sessions s ON s.id = kv.session_id
                  WHERE kv.key = ?1 AND kv.value = ?2
                  ORDER BY s.created_at, kv.session_id",
            )?;
            let rows: Vec<String> = stmt
                .query_map(params![Self::KV_SUBAGENT_OF, parent.to_string()], |r| {
                    r.get(0)
                })?
                .collect::<rusqlite::Result<_>>()?;
            rows.into_iter()
                .filter_map(|s| Uuid::parse_str(&s).ok())
                .collect()
        };
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            let agent = self
                .kv_get(id, crate::subagent::KV_AGENT)?
                .unwrap_or_else(|| crate::subagent::DEFAULT_AGENT.to_string());
            let call = self.kv_get(id, Self::KV_SUBAGENT_CALL)?.unwrap_or_default();
            out.push((id, agent, call));
        }
        Ok(out)
    }
    /// How far one session has got, read off disk: the answers it has written
    /// and the tokens they cost. `subagent::child_job` asks for this when a
    /// child stops without returning — its deadline dropped the future, so no
    /// `RunOutcome` ever arrived — which is how a child killed mid-work gets
    /// reported with the numbers it really reached instead of the zeros of a
    /// run that never got to report anything.
    pub fn session_progress(&self, id: Uuid) -> Result<(usize, Usage)> {
        let conn = self.conn.lock().unwrap();
        let row = conn
            .query_row(
                "SELECT (SELECT count(*) FROM messages
                          WHERE session_id = ?1 AND role = 'assistant'),
                        usage_in, usage_out, usage_cached
                   FROM sessions WHERE id = ?1",
                params![id.to_string()],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, i64>(3)?,
                    ))
                },
            )
            .optional()?;
        Ok(row
            .map(|(turns, input, output, cached)| {
                (
                    turns as usize,
                    Usage {
                        input_tokens: input as u64,
                        output_tokens: output as u64,
                        cached_tokens: cached as u64,
                    },
                )
            })
            .unwrap_or_default())
    }
    /// Every child this session ever spawned, in creation order, with what a
    /// list of them needs: type, title, when it was made, how far it got, and
    /// how its spawner saw it end. One statement rather than a query per child
    /// — `subagent_children` above does that for two KV strings and is fine only
    /// while a batch is small; a session that delegated all day has dozens of
    /// rows, and the panel that shows them re-reads on every turn boundary.
    pub fn subagent_roster(&self, parent: Uuid) -> Result<Vec<SubagentInfo>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT s.id, s.title, s.cwd, s.provider_id, s.model, s.created_at, s.updated_at,
                    s.baseline_commit, s.archived, s.usage_in, s.usage_out, s.usage_cached,
                    COALESCE(s.last_activity_at, s.updated_at),
                    (SELECT count(*) FROM messages m
                      WHERE m.session_id = s.id AND m.role = 'assistant'),
                    ag.value, en.value
               FROM sessions s
               JOIN session_kv mark ON mark.session_id = s.id
                                    AND mark.key = ?1 AND mark.value = ?2
               LEFT JOIN session_kv ag ON ag.session_id = s.id AND ag.key = ?3
               LEFT JOIN session_kv en ON en.session_id = s.id AND en.key = ?4
              ORDER BY s.created_at, s.id",
        )?;
        let rows = stmt.query_map(
            params![
                Self::KV_SUBAGENT_OF,
                parent.to_string(),
                crate::subagent::KV_AGENT,
                crate::subagent::KV_END
            ],
            |r| {
                let s = row_to_session(r)?;
                Ok(SubagentInfo {
                    id: s.id,
                    title: s.title,
                    created_at: s.created_at,
                    usage: s.total_usage,
                    turns: r.get::<_, i64>(13)? as usize,
                    agent: r
                        .get::<_, Option<String>>(14)?
                        .unwrap_or_else(|| crate::subagent::DEFAULT_AGENT.to_string()),
                    ended: r.get::<_, Option<String>>(15)?,
                })
            },
        )?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }
}
