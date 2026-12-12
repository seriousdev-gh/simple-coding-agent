use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Tool, ToolCtx, ToolResult, arg_str};
use crate::store::Store;
use crate::types::Message;

const KV_KEY: &str = "todo";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TodoStatus {
    Pending,
    InProgress,
    /// Parked, not finished: the item waits on something else and stays on the
    /// list, because "waiting on X" is a fact the next turn needs and `rm`
    /// would erase it.
    Blocked,
    Done,
    /// Decided against. Kept as the decision it is; `rm` is for an item that
    /// should not have been on the list at all.
    Abandoned,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TodoItem {
    /// The handle `start`/`done`/`block`/`abandon`/`rm` address an item by,
    /// printed in front of every line. Handed out by the harness and NEVER
    /// reused: an id that came back after an `rm` would let a stale `done: 3`
    /// complete a different item than the one the model meant. `serde(default)`
    /// keeps a list written before ids existed loadable — `assign_ids` numbers
    /// those rows on the way in, so an old session needs no migration.
    #[serde(default)]
    pub id: u32,
    pub content: String,
    pub status: TodoStatus,
    pub updated_at: String,
}

/// Reading the list back can fail two ways, and both used to look exactly like
/// "the agent never planned anything": the stored JSON is unreadable, or the
/// store refused the read. An empty list is then a fact about the storage, not
/// about the plan - so the reason travels with it. A `tracing::warn` used to be
/// written here, and nothing in this app listens to `tracing`: the message went
/// nowhere and the agent restarted its plan in silence.
fn load(store: &Store, session_id: uuid::Uuid) -> (Vec<TodoItem>, Option<String>) {
    match store.kv_get(session_id, KV_KEY) {
        Ok(Some(s)) => match serde_json::from_str::<Vec<TodoItem>>(&s) {
            Ok(mut items) => {
                assign_ids(&mut items);
                (items, None)
            }
            Err(e) => (
                Vec::new(),
                Some(format!(
                    "the stored todo list was unreadable ({e}) and started empty"
                )),
            ),
        },
        Ok(None) => (Vec::new(), None),
        Err(e) => (
            Vec::new(),
            Some(format!(
                "the todo list could not be read from the store ({e})"
            )),
        ),
    }
}

/// Persist the list; the caller must tell the model when saving failed,
/// otherwise it believes the update landed while the next load reverts it.
fn save(store: &Store, session_id: uuid::Uuid, items: &[TodoItem]) -> Result<(), String> {
    let text = serde_json::to_string(items).map_err(|e| e.to_string())?;
    store
        .kv_set(session_id, KV_KEY, &text)
        .map_err(|e| e.to_string())
}

fn now() -> String {
    Utc::now().to_rfc3339()
}

/// Number the rows that carry no number. Ids are handed out above the highest
/// one already in the list, so a list written before ids existed keeps its
/// order, and a number the model may still remember never comes back.
fn assign_ids(items: &mut [TodoItem]) {
    let mut next = items
        .iter()
        .map(|i| i.id)
        .max()
        .unwrap_or(0)
        .saturating_add(1);
    for it in items.iter_mut() {
        if it.id == 0 {
            it.id = next;
            next = next.saturating_add(1);
        }
    }
}

/// Which item an address names: the number printed in front of its line, or its
/// text. Text is trimmed on both sides — a space or a `]` the model cannot see
/// in the printed list must not decide whether the address lands (
/// 2026-12-04: a stored `…память] ` could never be retyped from `view`).
fn find(items: &[TodoItem], key: &str) -> Option<usize> {
    let key = key.trim();
    let by_id = key.strip_prefix('#').unwrap_or(key).parse::<u32>().ok();
    items.iter().position(|i| match by_id {
        Some(id) => i.id == id,
        None => i.content.trim() == key,
    })
}
/// Auto-start the earliest pending item when nothing is in progress.
fn normalize(items: &mut [TodoItem]) {
    if items
        .iter()
        .any(|i| matches!(i.status, TodoStatus::InProgress))
    {
        return;
    }
    if let Some(first) = items
        .iter_mut()
        .find(|i| matches!(i.status, TodoStatus::Pending))
    {
        first.status = TodoStatus::InProgress;
        first.updated_at = now();
    }
}

pub struct TodoTool;

impl Tool for TodoTool {
    fn name(&self) -> &'static str {
        "todo"
    }
    fn description(&self) -> String {
        "Track work items for multi-step tasks. Every line is printed as its \
         id and text (`[~] 3: do the thing`); `start`/`done`/`block`/`abandon`/`rm` \
         address an item by that number or by its exact text. Ops: `init` \
         (replace the list with `items`), `append` (add `items`), `start` (one \
         item in progress), `done` (finished), `block` (parked — waiting on \
         something else, and still on the list), `abandon` (decided against, \
         kept as the decision), `rm` (off the list entirely), `view` (print \
         the list). Emit alongside real work, never as the only call. Mark an \
         item `done` as soon as it really is: one left `in progress` across \
         turns reads as work nobody finished, and the harness says so at the \
         end of every turn."
            .to_string()
    }
    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "op": { "type": "string", "enum": ["init", "append", "start", "done", "block", "abandon", "rm", "view"] },
                "items": { "type": "array", "items": { "type": "string" }, "description": "Item texts for init/append" },
                "task": { "type": "string", "description": "Item id (the number in front of its line) or its exact text, for start/done/block/abandon/rm" }
            },
            "required": ["op"]
        })
    }
    fn execute(&self, args: &Value, ctx: &ToolCtx) -> ToolResult {
        let Some(store) = &ctx.store else {
            return ToolResult::err("todo unavailable: no session store");
        };
        if ctx.session_id.is_nil() {
            return ToolResult::err("todo unavailable: no session id");
        }
        let op = match arg_str(args, "op") {
            Ok(s) => s,
            Err(e) => return ToolResult::err(e),
        };

        let (mut items, warn) = load(store, ctx.session_id);
        let outcome = match op {
            "init" | "append" => {
                let Some(list) = args.get("items").and_then(Value::as_array) else {
                    return ToolResult::err("items array required");
                };
                // Trimmed on the way in: a trailing space is invisible in the
                // printed list, so an item stored with one could never be
                // addressed again by the text the model reads back.
                let texts: Vec<String> = list
                    .iter()
                    .filter_map(Value::as_str)
                    .map(|s| s.trim().to_string())
                    .collect();
                if texts.is_empty() {
                    return ToolResult::err("items must contain at least one string");
                }
                if op == "init" {
                    items.clear();
                }
                // A text already on the list is not added twice — and the skip
                // is said, because a silently dropped item reads as a saved one.
                let mut skipped = 0;
                for t in texts {
                    if t.is_empty() || items.iter().any(|i| i.content == t) {
                        skipped += 1;
                        continue;
                    }
                    items.push(TodoItem {
                        id: 0,
                        content: t,
                        status: TodoStatus::Pending,
                        updated_at: now(),
                    });
                }
                assign_ids(&mut items);
                normalize(&mut items);
                if let Err(e) = save(store, ctx.session_id, &items) {
                    return ToolResult::err(format!("todo not saved (state unchanged): {e}"));
                }
                let mut out = render(&items);
                if skipped > 0 {
                    out.push_str(&format!(
                        "\n\n({skipped} item(s) were already on the list or empty, and were not added)"
                    ));
                }
                ToolResult::ok(out)
            }
            "start" | "done" | "block" | "abandon" | "rm" => {
                let task = match arg_str(args, "task") {
                    Ok(s) => s,
                    Err(e) => return ToolResult::err(e),
                };
                let Some(pos) = find(&items, task) else {
                    return ToolResult::err(format!(
                        "no item with id or text: {task} — every line is printed \
                         as `[x] <id>: <text>`, so address an item by that number \
                         or by its exact text"
                    ));
                };
                match op {
                    "start" => {
                        items[pos].status = TodoStatus::InProgress;
                        items[pos].updated_at = now();
                        // Only one in progress: demote others.
                        for (i, it) in items.iter_mut().enumerate() {
                            if i != pos && matches!(it.status, TodoStatus::InProgress) {
                                it.status = TodoStatus::Pending;
                            }
                        }
                    }
                    "done" => {
                        items[pos].status = TodoStatus::Done;
                        items[pos].updated_at = now();
                        normalize(&mut items);
                    }
                    "block" => {
                        items[pos].status = TodoStatus::Blocked;
                        items[pos].updated_at = now();
                        // A parked item is not the active one, so whatever is
                        // pending next takes the turn.
                        normalize(&mut items);
                    }
                    "abandon" => {
                        items[pos].status = TodoStatus::Abandoned;
                        items[pos].updated_at = now();
                        normalize(&mut items);
                    }
                    _ => {
                        items.remove(pos);
                        normalize(&mut items);
                    }
                }
                if let Err(e) = save(store, ctx.session_id, &items) {
                    return ToolResult::err(format!("todo not saved (state unchanged): {e}"));
                }
                ToolResult::ok(render(&items))
            }
            "view" => ToolResult::ok(render(&items)),
            other => ToolResult::err(format!("unknown op: {other}")),
        };
        report(outcome, warn.as_deref())
    }
}

pub(crate) fn render(items: &[TodoItem]) -> String {
    if items.is_empty() {
        return "(todo list is empty)".to_string();
    }
    let mut out = String::new();
    let mut counts = (0usize, 0usize, 0usize, 0usize, 0usize);
    for i in items {
        let mark = match i.status {
            TodoStatus::Pending => {
                counts.0 += 1;
                "[ ]"
            }
            TodoStatus::InProgress => {
                counts.1 += 1;
                "[~]"
            }
            TodoStatus::Blocked => {
                counts.2 += 1;
                "[!]"
            }
            TodoStatus::Done => {
                counts.3 += 1;
                "[x]"
            }
            TodoStatus::Abandoned => {
                counts.4 += 1;
                "[-]"
            }
        };
        out.push_str(&format!("{mark} {}: {}\n", i.id, i.content));
    }
    // The tail counts what is LEFT to do. A parked or dropped item is said only
    // when there is one, so an ordinary list does not grow two zeroes.
    let mut tail = format!(
        "\npending {} · in progress {} · done {}",
        counts.0, counts.1, counts.3
    );
    if counts.2 > 0 {
        tail.push_str(&format!(" · blocked {}", counts.2));
    }
    if counts.4 > 0 {
        tail.push_str(&format!(" · abandoned {}", counts.4));
    }
    out.push_str(&tail);
    out
}

/// A list nobody touched in six hours describes a different piece of work, and
/// it looks exactly like a fresh one: `updated_at` was stored and never shown
/// to anybody. Staleness has to be said out loud, in the model's own text.
const STALE_MINUTES: i64 = 6 * 60;

/// Minutes since a stored timestamp; None for a value that cannot be parsed
/// (an old row, or a hand-edited one) - which reads as "no age to report".
fn age_minutes(ts: &str) -> Option<i64> {
    let t = chrono::DateTime::parse_from_rfc3339(ts)
        .ok()?
        .with_timezone(&Utc);
    Some(Utc::now().signed_duration_since(t).num_minutes().max(0))
}

fn human_age(min: i64) -> String {
    if min < 60 {
        format!("{min} min ago")
    } else if min < 24 * 60 {
        format!("{} h ago", min / 60)
    } else {
        format!("{} d ago", min / (24 * 60))
    }
}

/// The list as the model must see it: items, the age of the newest change, and
/// past [`STALE_MINUTES`] what to do about a plan that no longer fits. Pure, so
/// the wording is testable without a store.
pub(crate) fn prompt_block_for(items: &[TodoItem]) -> Option<String> {
    if items.is_empty() {
        return None;
    }
    let mut out = render(items);
    // the freshest item is when the list was last touched
    if let Some(min) = items
        .iter()
        .filter_map(|i| age_minutes(&i.updated_at))
        .min()
    {
        out.push_str(&format!("\n\n(last updated {})", human_age(min)));
        if min >= STALE_MINUTES {
            out.push_str(
                "\nThis list is old. If the work has moved on, `init` a fresh one \
                 instead of finishing a plan that no longer describes the task.",
            );
        }
    }
    Some(out)
}

/// Why the list no longer rides in the system prompt, and what replaces it.
///
/// The system prompt is the FIRST message of every request, so one byte that
/// changes there costs the engine's whole prefix cache. The list used to live
/// there carrying a `(last updated 51 min ago)` stamp that re-derived itself
/// every minute, and every user message therefore re-prefilled the entire
/// conversation — measured locally: `reused 6219` of `prompt_tokens 33489`,
/// 8.3 s of prefill. The plan now reaches the model the only way a cached prefix
/// survives — appended at the END — and only when the history actually being
/// the same reason (oh-my-pi `session/date-cwd-reminder.ts`, #7404).
///
/// No `<system-reminder>` wrapper any more: the row is written with
/// `Role::System` (see `agent.rs`), and the role IS the marker — the model
/// reads a system message as harness voice, the chat draws it as the amber
/// system line, and nothing has to be escaped or stripped for the reader.
pub const PLAN_NOTICE: &str = "The todo list below is this session's current one. \
    The history you can see no longer contains the `todo` call that wrote it \
    (a fold or a rewind removed it), so it is restated here. Keep it honest with \
    the `todo` tool: `done` what really is done, `rm` what is gone, `init` a new \
    list when the task changes.";

/// Whether the context about to be sent still carries the plan: the assistant's
/// own `todo` call, or a restatement row from an earlier turn. The scan runs on
/// CALLS rather than tool results because a tool row records only
/// `tool_call_id`, while the call carries the name.
fn context_carries_plan(messages: &[Message]) -> bool {
    messages
        .iter()
        .any(|m| m.tool_calls().any(|c| c.name == "todo") || m.text().starts_with(PLAN_NOTICE))
}

/// The plan to append to the end of the history before this request, or `None`
/// when the model can already read it there — or has no list at all. A list
/// that cannot be READ still says so (see [`merge_warning`]): a plan that
/// silently disappears from what is sent is the exact failure this path exists
/// to prevent.
pub(crate) fn plan_restatement(
    store: &Store,
    session_id: uuid::Uuid,
    context: &[Message],
) -> Option<String> {
    if context_carries_plan(context) {
        return None;
    }
    let (items, warn) = load(store, session_id);
    merge_warning(prompt_block_for(&items), warn).map(|list| format!("{PLAN_NOTICE}\n{list}"))
}

/// The turn stopped with work still open. Announce it once per SET of open
/// items — the row from an earlier turn is itself in the context, so a task
/// that stays open across turns does not accumulate a nag per turn — and never
/// when nothing is open. A parked (`blocked`) item counts as open: waiting on
/// something else is work nobody finished, and it is the state most likely to
/// be forgotten. A dropped one does not count: that is a decision, and it is
/// already written down on the list.
pub(crate) fn open_items_note(
    store: &Store,
    session_id: uuid::Uuid,
    context: &[Message],
) -> Option<String> {
    let (items, _) = load(store, session_id);
    // The id rides along: this is the note that ends a turn with work open, and
    // the model's next move is to close exactly those items.
    let open: Vec<String> = items
        .iter()
        .filter(|i| matches!(i.status, TodoStatus::InProgress | TodoStatus::Blocked))
        .map(|i| format!("{}: {}", i.id, i.content))
        .collect();
    if open.is_empty() {
        return None;
    }
    let text = format!(
        "[harness note] This turn ended with {} todo item(s) still open \
         (in progress or blocked):\n{}\n\
         Mark them `done` when they really are, `block` what waits on something \
         else, `abandon` what you will not do, or `init` a list that fits what \
         is left — an item carried open across turns reads as work nobody \
         finished.",
        open.len(),
        open.iter()
            .map(|t| format!("- {t}"))
            .collect::<Vec<_>>()
            .join("\n")
    );
    if context.iter().any(|m| m.text() == text) {
        return None;
    }
    Some(text)
}

/// Whatever the op decided, the read warning rides along: the result is the one
/// place the model is guaranteed to look.
fn report(mut result: ToolResult, warn: Option<&str>) -> ToolResult {
    if let Some(w) = warn {
        result.output.push_str(&format!("\n\n(harness note) {w}"));
    }
    result
}

/// Merge the list block with a read warning. A list that could not be read has
/// to say so even when it renders as nothing - otherwise the prompt simply stops
/// mentioning a plan the agent believes it still has.
fn merge_warning(block: Option<String>, warn: Option<String>) -> Option<String> {
    match (block, warn) {
        (Some(block), None) => Some(block),
        (Some(block), Some(w)) => Some(format!("{block}\n\n(harness note) {w}")),
        (None, Some(w)) => Some(format!(
            "(no todo list)\n\n(harness note) {w} - if you had a plan, `init` a new \
             one; do not assume the old list is merely hidden."
        )),
        (None, None) => None,
    }
}
#[cfg(test)]
mod tests;
