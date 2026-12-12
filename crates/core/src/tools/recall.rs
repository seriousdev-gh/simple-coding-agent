//! Getting back into the history a fold took out of the context.
//!
//! The digest drops tool results and everything older than its tail; the rows
//! stay in the database, and this is the tool that reads them back. Its numbers
//! are the session's own `seq`, which is what a summary's `(#N)` refs point at.

use super::{Tool, ToolCtx, ToolResult};
use crate::recall::Index;

pub struct RecallTool;

impl Tool for RecallTool {
    fn name(&self) -> &'static str {
        "recall"
    }

    fn description(&self) -> String {
        "Read back what a compaction took out of the context: this session's own \
         history, addressed by the #N numbers a summary's lines carry. Use it \
         before redoing work you are not sure was not already done, and to see \
         what a tool returned earlier.\n\
         - query: words (each one matched literally, or as a pattern when it is \
         one) ranked across the session; page:N for the next page\n\
         - entries: [#N, …] — those entries in full, with the tool results they \
         produced\n\
         - range: [from, to] — that stretch of the transcript in order\n\
         - touched: true — the files this session edited or wrote, with #N"
            .to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        json_schema_for_parameters()
    }

    fn execute(&self, args: &serde_json::Value, ctx: &ToolCtx) -> ToolResult {
        let Some(store) = ctx.store.as_ref() else {
            return ToolResult::err("recall needs a session; this run has none");
        };
        let Some(session) = store.get_session(ctx.session_id).ok().flatten() else {
            return ToolResult::err(format!("no such session: {}", ctx.session_id));
        };
        // One read of the session, then the index every mode below answers from:
        // the rows a fold hid are still here, and this is the only place they are
        // turned back into text a model can read.
        let rows = match store.list_messages(session.id) {
            Ok(rows) => rows,
            Err(e) => {
                return ToolResult::err(format!("the session history could not be read: {e}"));
            }
        };
        let index = Index::build(&rows);
        if index.is_empty() {
            return ToolResult::err("this session has no history yet");
        }

        if args.get("touched").and_then(|v| v.as_bool()) == Some(true) {
            return ToolResult::ok(index.touched());
        }
        if let Some(range) = args
            .get("range")
            .and_then(|v| v.as_array())
            .filter(|a| a.len() == 2)
        {
            let nums: Option<(i64, i64)> = (|| Some((range[0].as_i64()?, range[1].as_i64()?)))();
            return match nums {
                Some((from, to)) => ToolResult::ok(index.stretch(from, to)),
                None => ToolResult::err("range takes two numbers: [from, to]"),
            };
        }
        if let Some(entries) = args.get("entries").and_then(|v| v.as_array()) {
            let mut seqs = Vec::new();
            for v in entries {
                match v.as_i64() {
                    Some(n) => seqs.push(n),
                    None => {
                        return ToolResult::err(
                            "entries takes numbers: [#N, …] — the #N of a summary line",
                        );
                    }
                }
            }
            if seqs.is_empty() {
                return ToolResult::err("entries is empty");
            }
            return ToolResult::ok(index.expand(&seqs));
        }
        let Some(query) = args.get("query").and_then(|v| v.as_str()) else {
            return ToolResult::err(
                "recall wants one of: query, entries, range, touched — see the tool's description",
            );
        };
        let page = args
            .get("page")
            .and_then(|v| v.as_i64())
            .unwrap_or(1)
            .max(1) as usize;
        let found = index.search(query, page);
        if found.total == 0 {
            return ToolResult::ok(format!(
                "nothing in this session matches {query:?} ({} entries searched)",
                index.len()
            ));
        }
        ToolResult::ok(found.render(query))
    }
}

/// The schema lives in its own function so the description above and the
/// parameters below cannot drift into promising two different tools.
fn json_schema_for_parameters() -> serde_json::Value {
    serde_json::json!({
        "type": "object",
        "properties": {
            "query": {
                "type": "string",
                "description": "Words to look for, ranked across the session. A word with pattern characters in it is read as a pattern."
            },
            "page": {
                "type": "integer",
                "description": "Which page of the results (1-based, 5 per page)."
            },
            "entries": {
                "type": "array",
                "items": { "type": "integer" },
                "description": "#N numbers to expand in full, with the tool results they produced."
            },
            "range": {
                "type": "array",
                "items": { "type": "integer" },
                "description": "[from, to]: that stretch of the transcript, in order."
            },
            "touched": {
                "type": "boolean",
                "description": "List the files this session edited or wrote, with the #N that touched them."
            }
        },
        "additionalProperties": false
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;
    use crate::types::*;
    use uuid::Uuid;

    /// A session with the rows already in it: what the tool reads is the store,
    /// not an argument, so every test goes through it.
    fn seeded(rows: &[Message]) -> (std::sync::Arc<Store>, ToolCtx) {
        let store = std::sync::Arc::new(Store::open_in_memory().unwrap());
        let sid = Uuid::new_v4();
        let pid = Uuid::new_v4();
        let now = chrono::Utc::now();
        // A session points at a model entry, and the row is not optional.
        store
            .add_provider(&Provider {
                context_window: 128_000,
                id: pid,
                name: "p".into(),
                base_url: "http://x/v1".into(),
                api_key: None,
                model: "m".into(),
                is_default: true,
                created_at: now,
            })
            .unwrap();
        store
            .create_session(&Session {
                id: sid,
                title: "t".into(),
                cwd: ".".into(),
                provider_id: pid,
                model: "m".into(),
                created_at: now,
                updated_at: now,
                last_activity_at: now,
                baseline_commit: None,
                archived: false,
                total_usage: Usage::default(),
            })
            .unwrap();
        for r in rows {
            // The row keeps the session it belongs to: a message carries its own
            // session id, and the store checks it against the sessions table.
            let mut m = r.clone();
            m.session_id = sid;
            store.append_message(&m).unwrap();
        }
        let ctx = ToolCtx::for_session(".", sid, store.clone(), None);
        (store, ctx)
    }

    fn say(role: Role, text: &str) -> Message {
        Message::note(Uuid::new_v4(), role, text)
    }

    /// The tool answers out of the session's own history — the rows a fold hid.
    #[test]
    fn a_query_finds_a_row_the_context_no_longer_carries() {
        let (_, ctx) = seeded(&[
            say(Role::User, "давай починим refresh token"),
            say(Role::Assistant, "готово, refresh token обновляется"),
        ]);
        let out = RecallTool.execute(&serde_json::json!({ "query": "refresh token" }), &ctx);
        assert!(out.ok, "{}", out.output);
        assert!(out.output.contains("#1 user"), "{}", out.output);
    }

    /// A call with no argument at all says which ones there are, rather than
    /// answering something else.
    #[test]
    fn an_empty_call_says_what_it_accepts() {
        let (_, ctx) = seeded(&[say(Role::User, "привет")]);
        let out = RecallTool.execute(&serde_json::json!({}), &ctx);
        assert!(!out.ok);
        assert!(out.output.contains("query"), "{}", out.output);
    }

    /// Numbers a session does not have are answered as such, not as an error and
    /// not as somebody else's row.
    #[test]
    fn a_number_that_is_not_here_says_so() {
        let (_, ctx) = seeded(&[say(Role::User, "одна реплика")]);
        let out = RecallTool.execute(&serde_json::json!({ "entries": [42] }), &ctx);
        assert!(out.ok);
        assert!(out.output.contains("no such entry"), "{}", out.output);
    }

    /// A session with no history yet is a fact about the session, not a crash.
    #[test]
    fn an_empty_session_says_it_has_nothing_to_read_back() {
        let (_, ctx) = seeded(&[]);
        let out = RecallTool.execute(&serde_json::json!({ "query": "что угодно" }), &ctx);
        assert!(!out.ok);
        assert!(out.output.contains("no history"), "{}", out.output);
    }
}
