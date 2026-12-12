//! Daemon orchestration: the engine the native GUI drives in-process. Owns the
//! store, tool registry, event bus and in-flight turns. The second client this
//! once had — the axum HTTP/WebSocket server that served the web UI — was
//! removed with `crates/server` on 2026-11-23 ("native-only").
//!
//! Three subjects moved into `daemon/`, each opening its own `impl Daemon`. Methods
//! are inherent, so no call site changed and no name needed re-exporting:
//!   turns.rs       starting a turn, steering it, stopping it, answering its ask
//!   compaction.rs  what the next request costs, and the fold that lowers it
//!   models.rs      what a provider offers, and the window a session budgets against
//!
//! What stays is the state all three read — store, registry, event bus, the map of
//! in-flight turns — together with the guard that removes a turn from that map when
//! its task ends. "One session, one turn" is the daemon's central promise, and it
//! cannot be kept by two files that each hold half the map.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use anyhow::Result;
use thiserror::Error;
use tokio::sync::broadcast;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::agent::{self, AgentConfig, AgentDeps};
use crate::git;
use crate::prompt;
use crate::store::Store;
use crate::tools::Registry;
use crate::types::*;

#[derive(Debug, Error)]
pub enum DaemonError {
    #[error("a turn is already running for this session")]
    AlreadyRunning,
    #[error("no turn is running for this session")]
    NotRunning,
    #[error("session not found")]
    SessionNotFound,
    #[error("provider not found")]
    ProviderNotFound,
    #[error("session is archived")]
    Archived,
    #[error("{0:#}")]
    Other(#[from] anyhow::Error),
}

struct RunningTurn {
    cancel: CancellationToken,
    /// Steering + follow-up inputs queued while the turn runs.
    queue: agent::SharedQueue,
    /// `ask` calls parked on the user; dropped with the turn (a dropped
    /// sender releases the parked tool call with "(no answer)").
    asks: agent::SharedAsks,
    /// The hold the turn parks on: cloned into every child's turn, so one
    /// gesture freezes the whole tree at its next boundary.
    gate: agent::PauseGate,
}

/// Display snapshot of the pending queues (QueueUpdate payload).
fn queue_snapshot(queue: &agent::SharedQueue) -> (Vec<QueueChip>, Vec<QueueChip>) {
    let q = queue.lock().unwrap_or_else(|e| e.into_inner());
    let mut steering = Vec::new();
    let mut follow_ups = Vec::new();
    for it in &q.items {
        let chip = QueueChip {
            id: it.id,
            text: it.text(),
        };
        if it.follow_up {
            follow_ups.push(chip);
        } else {
            steering.push(chip);
        }
    }
    (steering, follow_ups)
}

/// Removes the session from `Inner.running` on scope exit — including when
/// the turn task panics — so the session can never wedge in AlreadyRunning.
///
/// Idle is emitted by this Drop, i.e. strictly AFTER the slot is gone: a
/// client that re-reads `is_running` when it sees Idle cannot observe a stale
/// "still running" (the GUI's session list kept spinning after the turn
/// ended), and a prompt issued on that event can no longer hit
/// AlreadyRunning. Emitting here rather than in `run_turn` also covers a
/// panicking turn, where no other emission runs, so Idle arrives exactly once
/// per turn.
struct RunningGuard {
    inner: Arc<Mutex<Inner>>,
    session_id: Uuid,
    events: mpsc::UnboundedSender<BusEvent>,
}

impl Drop for RunningGuard {
    fn drop(&mut self) {
        {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            g.running.remove(&self.session_id);
        }
        agent::emit(&self.events, self.session_id, AgentEvent::Idle);
    }
}

/// Which subagent children are working in this process right now.
///
/// A child's turn is not a `Daemon::run_turn`: it is spawned from inside the turn
/// of whoever delegated to it, so it holds no slot in `running` and no
/// `RunningGuard`. `is_running` therefore answered `false` about a child three
/// minutes into real work, and every window that opened a child through that
/// answer — the tab beside the chat, the panel that lists the children — painted
/// a finished-looking transcript for a child that was still writing. This is the
/// child's own slot: `subagent::child_job` claims it for exactly the span of its
/// turn, and the handle reaches the loop through `AgentDeps`, which is the only
/// way a turn can get it (`child_job` has no `Daemon`).
#[derive(Clone, Default)]
pub struct ChildRuns(Arc<Mutex<HashSet<Uuid>>>);

impl ChildRuns {
    /// Claim the child's slot until the returned guard is dropped, then say
    /// `Idle` on the CHILD's id. The ordering is `RunningGuard`'s, and for its
    /// reason: the slot is gone strictly before the event, so a window that
    /// re-reads `is_running` on seeing `Idle` cannot catch the child it was just
    /// told about still marked as working.
    pub fn begin(&self, child: Uuid, events: &mpsc::UnboundedSender<BusEvent>) -> ChildRun {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(child);
        ChildRun {
            runs: self.clone(),
            child,
            events: events.clone(),
        }
    }

    pub fn contains(&self, child: Uuid) -> bool {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&child)
    }
}

/// One running child's slot, released by its `Drop` (see [`ChildRuns::begin`]).
pub struct ChildRun {
    runs: ChildRuns,
    child: Uuid,
    events: mpsc::UnboundedSender<BusEvent>,
}

impl Drop for ChildRun {
    fn drop(&mut self) {
        self.runs
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.child);
        agent::emit(&self.events, self.child, AgentEvent::Idle);
    }
}

struct Inner {
    store: Arc<Store>,
    registry: Arc<Registry>,
    bus: broadcast::Sender<BusEvent>,
    running: HashMap<Uuid, RunningTurn>,
    /// Per-session event sinks kept for the process lifetime so in-flight
    /// turns never hit a closed channel.
    sinks: HashMap<Uuid, tokio::sync::mpsc::UnboundedSender<BusEvent>>,
    /// Children with a turn in flight, which hold no entry in `running` (see
    /// [`ChildRuns`]).
    child_runs: ChildRuns,
    /// Work the sessions of this process detached and did not wait for. ONE per
    /// process (see [`crate::jobs`]): a background job has to outlive the turn
    /// that started it, so it cannot hang off per-turn state, and the daemon is
    /// the only thing here that lives as long as the window.
    jobs: crate::jobs::JobRegistry,
    /// The runtime a job-completion wake escapes to: the hook is called on the
    /// monitor thread that settled the job, which owns no runtime. Set once at
    /// startup (`set_runtime_handle`); a `Handle::try_current()` at the hook
    /// wins wherever one exists (the tests, the worker thread).
    wake_handle: std::sync::OnceLock<tokio::runtime::Handle>,
    /// Sessions a person stopped with Interrupt: a job ending later still
    /// writes its notice row, but does not wake them — the next turn start
    /// lifts the mark (see `wake_for_job`).
    wake_suppressed: HashSet<Uuid>,
}

#[derive(Clone)]
pub struct Daemon {
    inner: Arc<Mutex<Inner>>,
}

impl Daemon {
    pub fn new(store: Store) -> Self {
        let (bus_tx, _) = broadcast::channel(4096);
        let edits = std::sync::Arc::new(crate::tools::hashline::EditState::new());
        edits
            .set_hashline(store.setting("edit_mode").ok().flatten().as_deref() == Some("hashline"));
        let store = Arc::new(store);
        // A finished job writes its notice row itself, so the registry needs the
        // store and the bus the daemon already owns — and nothing that could
        // keep a Daemon alive: the wake hook below holds a WEAK claim on `inner`
        // (inner -> registry -> hook -> inner would be a cycle the process only
        // frees by exiting), and a dropped daemon simply stops being woken.
        let jobs = crate::jobs::JobRegistry::with_sink(store.clone(), bus_tx.clone());
        let inner = Arc::new(Mutex::new(Inner {
            store,
            registry: Arc::new(Registry::with_edit_state(edits)),
            bus: bus_tx,
            running: HashMap::new(),
            sinks: HashMap::new(),
            child_runs: ChildRuns::default(),
            jobs: jobs.clone(),
            wake_handle: std::sync::OnceLock::new(),
            wake_suppressed: HashSet::new(),
        }));
        let weak = Arc::downgrade(&inner);
        jobs.set_wake(Arc::new(move |sid: Uuid| {
            let Some(inner) = weak.upgrade() else { return };
            // This runs on the thread that settled the job — the monitor thread
            // in production, the test's own thread here. Either way the turn is
            // spawned on a runtime, never here: try_current first (a test, the
            // worker), the startup-published handle otherwise. With neither, the
            // wake is skipped; the notice row is already in the history and the
            // next turn of any origin reads it.
            let handle = match tokio::runtime::Handle::try_current() {
                Ok(h) => Some(h),
                Err(_) => inner
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .wake_handle
                    .get()
                    .cloned(),
            };
            let Some(handle) = handle else { return };
            let waker_inner = inner.clone();
            handle.spawn(async move {
                // A Daemon is one Arc and nothing else; rebuilding it here is how
                // the hook reaches `wake_for_job` without outliving the window.
                Daemon { inner: waker_inner }.wake_for_job(sid);
            });
        }));
        Self { inner }
    }

    /// Publish the runtime the wake hook escapes to when a job finishes on a
    /// thread that owns none. The window calls this once at startup, right
    /// after building its runtime; a daemon used only from inside a runtime
    /// (the tests) never needs it.
    pub fn set_runtime_handle(&self, handle: tokio::runtime::Handle) {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let _ = inner.wake_handle.set(handle);
    }

    pub fn store(&self) -> Arc<Store> {
        self.inner.lock().unwrap().store.clone()
    }

    /// The process's background jobs, for a window that shows them. The registry
    /// is the ONLY answer to "what is running": a panel re-reads it instead of
    /// keeping a copy, because a copy is what a missed bus event turns into a lie.
    pub fn jobs(&self) -> crate::jobs::JobRegistry {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .jobs
            .clone()
    }

    /// Shared edit-tool state: the hashline/replace mode switch lives here
    /// (persisted via `settings.edit_mode` at set time).
    pub fn set_edit_mode(&self, hashline: bool) {
        let inner = self.inner.lock().unwrap();
        inner.registry.edit_state().set_hashline(hashline);
        let _ = inner
            .store
            .set_setting("edit_mode", if hashline { "hashline" } else { "replace" });
    }

    pub fn edit_mode_hashline(&self) -> bool {
        self.inner
            .lock()
            .unwrap()
            .registry
            .edit_state()
            .hashline_on()
    }

    /// Which producer writes a fold's summary — `settings.fold_algo`, read by
    /// [`compact::compact`] itself so the automatic and the manual pass agree.
    /// Unlike the edit mode this needs no shared state: nothing holds the
    /// algorithm in memory, every fold asks the store.
    pub fn fold_algo(&self) -> crate::compact::FoldAlgo {
        crate::compact::FoldAlgo::from_store(&self.inner.lock().unwrap().store)
    }

    pub fn set_fold_algo(&self, algo: crate::compact::FoldAlgo) {
        let _ = self
            .inner
            .lock()
            .unwrap()
            .store
            .set_setting(crate::compact::FoldAlgo::SETTING, algo.as_str());
    }

    /// The global proxy for provider traffic — `settings.proxy_*`, read at
    /// every client build (`models.rs::build_client`). Like the fold algorithm
    /// this needs no in-memory state: nothing holds the proxy, every client
    /// asks the store, so a settings change reaches the next turn by itself.
    pub fn proxy_config(&self) -> ProxyConfig {
        self.store().proxy_config()
    }
    pub fn set_proxy_config(&self, cfg: &ProxyConfig) {
        let _ = self.store().set_proxy_config(cfg);
    }

    /// Debug dump: exactly what the next request would send — system prompt,
    /// compaction-aware context in OpenAI wire form, tool specs. The API key
    /// is deliberately not included.
    pub fn dump_session(&self, session_id: Uuid) -> Result<String> {
        let inner = self.inner.lock().unwrap();
        let session = inner
            .store
            .get_session(session_id)?
            .ok_or_else(|| anyhow::anyhow!("session not found"))?;
        let system_prompt = prompt::build_system_prompt(&session.cwd, session.id);
        let context = agent::build_context(&inner.store, &session, &system_prompt)?;
        let wire = crate::provider::to_wire(&context);
        let tools: Vec<_> = inner
            .registry
            .specs()
            .into_iter()
            .map(|t| {
                serde_json::json!({
                    "name": t.name,
                    "description": t.description,
                    "parameters": t.parameters,
                })
            })
            .collect();
        let provider = inner.store.get_provider(session.provider_id)?.map(|p| {
            serde_json::json!({
                "name": p.name, "base_url": p.base_url, "model": p.model,
                "has_api_key": p.api_key.is_some(),
                // The window every budget of a session on this entry is
                // measured against: printed here because it is the number the
                // bar and the fold threshold actually used.
                "context_window": p.context_window,
            })
        });
        Ok(serde_json::to_string_pretty(&serde_json::json!({
            "generated_at": chrono::Utc::now().to_rfc3339(),
            "session": session,
            "provider": provider,
            // The fallback, not the rule: `effective_window` reaches for this only
            // when the entry above states nothing believable.
            "config": {
                "fallback_context_window": AgentConfig::default().context_window,
                "max_turns": AgentConfig::default().max_turns,
            },
            "messages_stored": context.len(),
            "wire_messages": wire,
            "tools": tools,
        }))?)
    }

    /// Subscribe to all agent events (all sessions; filter client-side).
    pub fn subscribe(&self) -> broadcast::Receiver<BusEvent> {
        self.inner.lock().unwrap().bus.subscribe()
    }

    fn deps(&self) -> Arc<AgentDeps> {
        let inner = self.inner.lock().unwrap();
        Arc::new(AgentDeps {
            store: inner.store.clone(),
            registry: inner.registry.clone(),
            config: AgentConfig::default(),
            child_runs: inner.child_runs.clone(),
            jobs: inner.jobs.clone(),
        })
    }

    /// Create a session on the default (provider, model) pair. With no cwd
    /// the session gets a scratch dir under the user's data dir
    /// (`<data_dir>/tmp/<session id>`), named after the session: the system
    /// temp dir can be cleaned while the session lives, and then its working
    /// directory silently disappears under it.
    /// `title` pre-names the session (empty → auto-titled from the first
    /// message); `pair_id` overrides the default (provider, model) pair.
    pub async fn create_session(
        &self,
        cwd: Option<String>,
        title: Option<String>,
        pair_id: Option<Uuid>,
    ) -> Result<Session, DaemonError> {
        let pairs = self.store().list_providers()?;
        let pair = match pair_id {
            Some(pid) => pairs
                .iter()
                .find(|p| p.id == pid)
                .ok_or_else(|| DaemonError::Other(anyhow::anyhow!("model entry not found")))?,
            None => pairs
                .iter()
                .find(|p| p.is_default)
                .or_else(|| pairs.first())
                .ok_or_else(|| {
                    DaemonError::Other(anyhow::anyhow!(
                        "no model configured — add one in settings first"
                    ))
                })?,
        };
        let session_id = Uuid::new_v4();
        let cwd = match cwd.filter(|c| !c.trim().is_empty()) {
            Some(c) => {
                if !std::path::Path::new(&c).is_dir() {
                    return Err(DaemonError::Other(anyhow::anyhow!(
                        "cwd is not a directory: {c}"
                    )));
                }
                c
            }
            None => {
                let dir = crate::paths::data_dir()
                    .join("tmp")
                    .join(session_id.to_string());
                std::fs::create_dir_all(&dir).map_err(|e| {
                    DaemonError::Other(anyhow::anyhow!("cannot create scratch dir: {e}"))
                })?;
                dir.to_string_lossy().to_string()
            }
        };
        let s = Session {
            id: session_id,
            title: title
                .map(|t| t.trim().to_string())
                .filter(|t| !t.is_empty())
                .unwrap_or_else(|| "New session".to_string()),
            cwd: cwd.clone(),
            provider_id: pair.id,
            model: pair.model.clone(),
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
            last_activity_at: chrono::Utc::now(),
            baseline_commit: git::head_commit(&cwd).await,
            archived: false,
            total_usage: Usage::default(),
        };
        self.store().create_session(&s)?;
        Ok(s)
    }
}

/// What the next request costs, and the fold that lowers it.
mod compaction;
/// What a provider offers, and the window a session budgets against.
mod models;
/// A turn in flight: start it, steer it, stop it, answer it.
mod turns;

#[cfg(test)]
mod tests;
