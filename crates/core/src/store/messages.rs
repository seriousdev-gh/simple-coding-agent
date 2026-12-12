//! The transcript: append, read a window of it, repair a broken tail.
//!
//! A window read (model-facing or GUI-facing) floors at the LAST compact break,
//! so "what was sent" and "what is in the file" cannot disagree. Rows come back in
//! ASCENDING rowid order — the id is an INTEGER PRIMARY KEY, and a window whose
//! order came from a timestamp would put two same-second inserts in the wrong
//! order.

use super::*;

impl Store {
    /// Delete every message at or after `seq` — the storage half of "rewind":
    /// the edited user message is re-appended fresh, the whole branch after it
    /// (and any later compaction marker) is gone.
    pub fn truncate_messages_from(&self, session_id: Uuid, seq: i64) -> Result<usize> {
        let conn = self.conn.lock().unwrap();
        let n = conn.execute(
            "DELETE FROM messages WHERE session_id = ?1 AND seq >= ?2",
            params![session_id.to_string(), seq],
        )?;
        Ok(n)
    }
    pub fn message_by_id(&self, id: Uuid) -> Result<Option<Message>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT session_id, seq, role, blocks, tool_call_id, created_at,
                    usage_in, usage_out, is_compaction, steering, truncated, first_kept_seq,
                    usage_cached, break_kind
             FROM messages WHERE id = ?1",
        )?;
        let mut rows = stmt.query_map([id.to_string()], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, Option<i64>>(6)?,
                r.get::<_, Option<i64>>(7)?,
                r.get::<_, i64>(8)?,
                r.get::<_, i64>(9)?,
                r.get::<_, i64>(10)?,
                r.get::<_, Option<i64>>(11)?,
                r.get::<_, Option<i64>>(12)?,
                r.get::<_, i64>(13)?,
            ))
        })?;
        match rows.next() {
            None => Ok(None),
            Some(row) => {
                let (
                    sid,
                    seq,
                    role,
                    blocks,
                    tool_call_id,
                    created_at,
                    ui,
                    uo,
                    comp,
                    steer,
                    trunc,
                    first_kept,
                    cached,
                    brk,
                ) = row?;
                Ok(Some(Message {
                    id,
                    session_id: Uuid::parse_str(&sid)?,
                    role: deser_role(&role)?,
                    blocks: serde_json::from_str(&blocks)?,
                    tool_call_id,
                    created_at: parse_dt(&created_at)?,
                    usage: match (ui, uo) {
                        (Some(i), Some(o)) => Some(Usage {
                            input_tokens: i as u64,
                            output_tokens: o as u64,
                            cached_tokens: cached.unwrap_or(0) as u64,
                        }),
                        _ => None,
                    },
                    is_compaction: comp != 0,
                    steering: steer != 0,
                    truncated: trunc != 0,
                    seq,
                    first_kept_seq: first_kept,
                    break_kind: BreakKind::from_i64(brk),
                }))
            }
        }
    }
    pub fn append_message(&self, m: &Message) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        let seq: i64 = conn.query_row(
            "SELECT COALESCE(MAX(seq), 0) + 1 FROM messages WHERE session_id = ?1",
            params![m.session_id.to_string()],
            |r| r.get(0),
        )?;
        conn.execute(
            "INSERT INTO messages (id, session_id, seq, role, blocks, tool_call_id, created_at,
                                   usage_in, usage_out, is_compaction, steering, truncated,
                                   first_kept_seq, usage_cached, break_kind)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15)",
            params![
                m.id.to_string(),
                m.session_id.to_string(),
                seq,
                serde_role(m.role),
                serde_json::to_string(&m.blocks)?,
                m.tool_call_id,
                m.created_at.to_rfc3339(),
                m.usage.as_ref().map(|u| u.input_tokens as i64),
                m.usage.as_ref().map(|u| u.output_tokens as i64),
                m.is_compaction as i64,
                m.steering as i64,
                m.truncated as i64,
                m.first_kept_seq,
                m.usage.as_ref().map(|u| u.cached_tokens as i64),
                m.break_kind.as_i64(),
            ],
        )?;
        Ok(())
    }
    pub fn list_messages(&self, session_id: Uuid) -> Result<Vec<Message>> {
        self.list_messages_bound(session_id, None)
    }
    /// Every row of the CURRENT fold window, with the choice made by SQL.
    /// `compact::fold_window` drops what an older fold replaced, and for a
    /// session that has folded a few times that is most of the table: opening
    /// a 7966-row / 19 MB conversation on a click read all of it — three times,
    /// 144 ms of the 176 ms the click took — to paint 52 rows. Rows below the
    /// floor are left in the table, so `fold_window` still runs over what it
    /// returns and the rule stays in one place.
    pub fn list_window_messages(&self, session_id: Uuid) -> Result<Vec<Message>> {
        let floor = self.window_floor(session_id)?;
        self.list_messages_bound(session_id, floor)
    }
    /// The same rows a model request is built from (break notes dropped),
    /// windowed by SQL instead of loaded whole and trimmed.
    pub fn list_window_model_messages(&self, session_id: Uuid) -> Result<Vec<Message>> {
        Ok(self
            .list_window_messages(session_id)?
            .into_iter()
            .filter(|m| m.break_kind != BreakKind::Note)
            .collect())
    }
    /// The smallest `seq` the window still holds: the newest fold marker's
    /// `first_kept_seq`, or the marker's own seq when it kept nothing verbatim.
    /// `None` while nothing has been folded away. An OLDER marker inside that
    /// range is still returned, and `fold_window` drops it as it always did —
    /// which is what makes this a faster read rather than a different one.
    fn window_floor(&self, session_id: Uuid) -> Result<Option<i64>> {
        Ok(self
            .conn
            .lock()
            .unwrap()
            .query_row(
                "SELECT seq, first_kept_seq FROM messages
                 WHERE session_id = ?1 AND is_compaction = 1 ORDER BY seq DESC LIMIT 1",
                params![session_id.to_string()],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Option<i64>>(1)?)),
            )
            .optional()?
            .map(|(seq, kept)| kept.unwrap_or(seq).min(seq)))
    }
    /// `list_messages` with everything below `floor` left on disk.
    fn list_messages_bound(&self, session_id: Uuid, floor: Option<i64>) -> Result<Vec<Message>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, session_id, role, blocks, tool_call_id, created_at, usage_in, usage_out,
                    is_compaction, steering, truncated, seq, first_kept_seq, usage_cached,
                    break_kind
             FROM messages WHERE session_id = ?1
               AND (?2 IS NULL OR seq >= ?2) ORDER BY seq",
        )?;
        let rows = stmt.query_map(params![session_id.to_string(), floor], |r| {
            let id: String = r.get(0)?;
            let sid: String = r.get(1)?;
            let role: String = r.get(2)?;
            let blocks: String = r.get(3)?;
            Ok((
                id,
                sid,
                role,
                blocks,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, Option<i64>>(6)?,
                r.get::<_, Option<i64>>(7)?,
                r.get::<_, i64>(8)?,
                r.get::<_, i64>(9)?,
                r.get::<_, i64>(10)?,
                r.get::<_, i64>(11)?,
                r.get::<_, Option<i64>>(12)?,
                r.get::<_, Option<i64>>(13)?,
                r.get::<_, i64>(14)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (
                id,
                sid,
                role,
                blocks,
                tool_call_id,
                created_at,
                ui,
                uo,
                comp,
                steer,
                trunc,
                seq,
                first_kept,
                cached,
                brk,
            ) = row?;
            out.push(Message {
                id: Uuid::parse_str(&id)?,
                session_id: Uuid::parse_str(&sid)?,
                role: deser_role(&role)?,
                blocks: serde_json::from_str(&blocks)?,
                tool_call_id,
                created_at: parse_dt(&created_at)?,
                usage: match (ui, uo) {
                    (Some(i), Some(o)) => Some(Usage {
                        input_tokens: i as u64,
                        output_tokens: o as u64,
                        cached_tokens: cached.unwrap_or(0) as u64,
                    }),
                    _ => None,
                },
                is_compaction: comp != 0,
                steering: steer != 0,
                truncated: trunc != 0,
                seq,
                first_kept_seq: first_kept,
                break_kind: BreakKind::from_i64(brk),
            });
        }
        Ok(out)
    }
    /// The rows a model request is built from: the whole history minus the
    /// break notes. Those rows are written for the person reading this window
    /// and for whoever restarts it; the model has no use for "the turn stopped
    /// here", and replaying one on every turn of a long session taxes an
    /// accident forever. Interrupted ANSWERS stay: they are what the model
    /// already said, and the next request continues from them.
    pub fn list_model_messages(&self, session_id: Uuid) -> Result<Vec<Message>> {
        Ok(self
            .list_messages(session_id)?
            .into_iter()
            .filter(|m| m.break_kind != BreakKind::Note)
            .collect())
    }
    /// What the end of this session says about the turn that ended there: true
    /// when the last thing recorded is NOT a finished answer — a break note, an
    /// interrupted answer, or a tool result the model never got to answer
    /// (the shape a turn that died between a tool and the next call leaves, and
    /// which a restart then shows with no live event to explain it).
    ///
    /// One indexed query instead of a history walk: the composer asks on every
    /// turn boundary, and `list_messages` deserializes megabytes of image blobs.
    /// Compaction markers are skipped — folding the history after a break must
    /// not hide the fact that there is something to retry.
    pub fn tail_broken(&self, session_id: Uuid) -> Result<bool> {
        let row: Option<(String, i64)> = self
            .conn
            .lock()
            .unwrap()
            .query_row(
                "SELECT role, break_kind FROM messages
                 WHERE session_id = ?1 AND is_compaction = 0
                 ORDER BY seq DESC LIMIT 1",
                params![session_id.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        Ok(match row {
            Some((role, brk)) => {
                BreakKind::from_i64(brk) != BreakKind::None || role == serde_role(Role::Tool)
            }
            None => false,
        })
    }
    /// Mark a row that is already in the store. Break notes are built by
    /// `Message::note`, which knows nothing about breaks, and the interrupted
    /// answer is written before the loop learns the turn was cancelled: one
    /// UPDATE each, at the moment the fact is known.
    pub fn set_break_kind(&self, id: Uuid, kind: BreakKind) -> Result<()> {
        self.conn.lock().unwrap().execute(
            "UPDATE messages SET break_kind = ?2 WHERE id = ?1",
            params![id.to_string(), kind.as_i64()],
        )?;
        Ok(())
    }
    /// The structured state a DETERMINISTIC fold left behind, stored on the
    /// marker row it belongs to and nowhere else.
    ///
    /// A fold appends its summary and keeps the rows it summarized in the
    /// database, so "what the digest knows" has exactly one lifetime: as long
    /// as the marker that carries it. Keying it to the row instead of a
    /// `session_kv` key makes a rewind delete it together with the marker —
    /// the alternative is a digest that resurrects facts from a fold the
    /// person threw away. It stays OUT of `Message` on purpose: only the
    /// digest reads it, and every construction site of a message would
    /// otherwise have to carry a field it never looks at.
    pub fn set_compact_state(&self, id: Uuid, json: &str) -> Result<()> {
        self.conn.lock().unwrap().execute(
            "UPDATE messages SET compact_state = ?2 WHERE id = ?1",
            params![id.to_string(), json],
        )?;
        Ok(())
    }
    /// The state a marker carries, `None` when the LLM fold wrote it or a
    /// build predating this column did.
    pub fn compact_state(&self, id: Uuid) -> Result<Option<String>> {
        Ok(self
            .conn
            .lock()
            .unwrap()
            .query_row(
                "SELECT compact_state FROM messages WHERE id = ?1",
                params![id.to_string()],
                |r| r.get::<_, Option<String>>(0),
            )
            .ok()
            .flatten())
    }
}
