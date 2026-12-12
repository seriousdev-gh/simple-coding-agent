//! Subagents: a session delegating a piece of work to a fresh session.
//!
//! Provenance is oh-my-pi's `task` tool (`packages/coding-agent/src/task/`,
//! ~18k lines). What carried over: one tool taking `{context, tasks[]}` that
//! runs the batch concurrently; agent definitions as markdown with
//! frontmatter; a child that starts blank (it never sees the parent's history)
//! and answers with its final message; a depth cap, a concurrency bound and a
//! per-child budget; the child's own transcript as the readable artifact.
//! What did not: background jobs, peer messaging between agents, idle parking
//! and revival, worktree isolation, per-call models, worker threads,
//! speculative launch, structured `yield` output.
//!
//! Two mechanics made the whole thing cheap here:
//!
//! - A child IS a session row, marked in `session_kv` (`subagent_of`).
//!   Persistence, compaction, usage accounting and the chat view all come for
//!   free: the UI opens a child by id and shows its live transcript, because
//!   its events stream on its own session id. `Store::list_sessions` hides
//!   them from the sidebar, and deleting a parent cascades its children away.
//! - `task` is intercepted by the agent loop, exactly like `ask`. A subagent
//!   run is an async agent loop, which the synchronous [`Tool::execute`]
//!   (dispatched in `spawn_blocking`) cannot drive; handled in the loop it
//!   inherits the turn's provider client, event sink and cancellation — so
//!   Stop on the parent stops every child it spawned.
//!
//! The pieces are in `subagent/`: `defs.rs` (the types a `task` item can name),
//! `tool.rs` (the schema and one call's arguments), `child.rs` (running one child)
//! and `report.rs` (the text the spawner reads back). What stays here is the shared
//! vocabulary — the caps, the `session_kv` keys, the refusal a child gets when it
//! reaches for `task` — and the module map, re-exported so the loop keeps saying
//! `subagent::run_task_call`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::Semaphore;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::agent::{self, AgentConfig, AgentDeps, PauseGate, RunOutcome, TurnEnv};
use crate::agents_md;
use crate::provider::ProviderClient;
use crate::store::Store;
use crate::tools::{self, Registry, Tool, ToolCtx, ToolResult};
use crate::types::*;

/// The agent types a `task` item can name.
mod defs;
pub use defs::*;

/// The tool schema and one call's arguments.
mod tool;
pub use tool::*;

/// Running one child.
mod child;
pub use child::*;

/// The text the spawner reads back.
mod report;
use report::render_report;

/// What a session is told when it calls `task` but may not spawn. Depth 1 is
/// the whole feature: a person delegates to a child, a child does not
/// delegate further. Nesting would multiply the token bill of one turn without
/// anyone watching two levels of it.
pub const SPAWN_DENIED: &str = "subagents cannot spawn subagents: this session is already a \
                                subagent, and the depth limit is 1. Do the work yourself.";

/// How many generations of children are allowed below a session the person
/// talks to. 1 = parent spawns children, children spawn nothing.
pub const MAX_DEPTH: u32 = 1;

/// Items in one `tasks[]` batch. Cost bound first, model-trust second: a call
/// that wants more than this is really two calls.
pub const MAX_BATCH: usize = 8;

/// `session_kv` keys. `subagent_of` (in `Store`) is the marker `list_sessions`
/// filters on; the others are this module's own bookkeeping.
pub const KV_AGENT: &str = "subagent_type";
pub const KV_DEPTH: &str = "subagent_depth";

/// The agent type used when an item does not name one.
pub const DEFAULT_AGENT: &str = "worker";

/// Tools of a `worker` child: everything the parent has except the two
/// loop-handled pseudo-tools (`ask` needs a user, `task` needs depth).
pub const WORKER_TOOLS: &[&str] = &[
    "read",
    "write",
    "edit",
    "bash",
    "grep",
    "glob",
    "todo",
    "web_search",
];

/// Settings (global, `settings` table) with their defaults. A local inference
/// server answers one request at a time in practice, so the concurrency
/// default is small on purpose: the ceiling exists to slow a runaway down, not
/// to match oh-my-pi's 32.
///
/// The turn and deadline defaults are what a measured failure asked for
/// (since closed: both child sessions of `task` had expired). A
/// `crates/gui` — the job `task` exists for — had written 74 messages and spent
/// ~1M input tokens and was still working when the 900 s deadline dropped its
/// future. A child doing the work it was given must not be killed for taking a
/// quarter of an hour, so the clock is now a backstop rather than the budget.
/// The turn cap is what stops a runaway, and it stays explicit (500) precisely
/// because a looping child spends turns faster than a wall clock can notice.
const S_CONCURRENCY: &str = "subagent.max_concurrency";
const S_MAX_TURNS: &str = "subagent.max_turns";
const S_TIMEOUT: &str = "subagent.timeout_secs";
const DEFAULT_CONCURRENCY: usize = 4;
pub const DEFAULT_MAX_TURNS: usize = 500;
/// One hour: long enough that a child is normally stopped by finishing.
const DEFAULT_TIMEOUT_SECS: u64 = 3600;

/// What the spawner writes on the CHILD when it stops watching it, with the
/// status string it reported (`ok`, `timeout`, `error`, `capped`, `cancelled`).
/// The parent's roster only ever holds the children of one `task` call and
/// lives as long as that call's tool block; the panel that lists every child a
/// session ever made reads this, and without it a child that finished last
/// week has no state to show but its transcript.
pub const KV_END: &str = "subagent_end";

#[cfg(test)]
mod tests;
