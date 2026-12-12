//! Background jobs: work a session starts and does NOT wait for.
//!
//! Why this exists is an observed failure, not a wishlist. The agent writes in
//! its thinking block "let me run a subagent while I look at this file myself",
//! issues both calls in one batch — and then waits. `bash` and `task` were both
//! blocking by construction, so the parallelism it described was a sentence and
//! the batch ran in serial. Provenance is oh-my-pi's
//! `packages/coding-agent/src/async/` (`AsyncJobManager` plus the
//! `<system-notice>` delivery), reduced to what this harness needs:
//!
//! - a job starts with `bash {background:true}` or `task {background:true}`;
//! - the tool call returns at once with the job's id (`bg_1`);
//! - when the job ends, its result is written into the owner session's history
//!   as a notice row and pushed into the running turn's context at the next
//!   boundary. The agent is never supposed to ASK — see [`NEVER_POLL`], which is
//!   the mechanism rather than a stylistic rule: a model that polls spends a
//!   turn per job and loses the whole point of not waiting;
//! - [`JobsTool`] is the agent's own view of the same list: list, block, kill,
//!   read a finished job's full output.
//!
//! What did NOT carry over, deliberately: per-job timers (retention here is a
//! row count, not a clock), auto-backgrounding a slow foreground call (a command
//! the model did not choose to background going invisible is a worse surprise
//! than a slow tool call), peer messaging between agents, `proc://` URLs, and
//! waking an idle session into a new autonomous turn. That last one is the honest
//! limit of this design: a job that ends while no turn is running gets its row
//! written and its event emitted, and the session stays idle until the person
//! speaks again.
//!
//! Jobs live in this process only — there is no table for them. A restart drops
//! the list; the notice rows a finished job already wrote stay in the history,
//! and a backgrounded child session keeps the `subagent_end` marker the
//! Subagents panel reads. [`JobRegistry::cancel_all`] is what closing the app
//! calls, so a build started five minutes ago does not outlive the window.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime};

use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::store::Store;
use crate::types::{AgentEvent, BusEvent, Message, Role};

/// The tool that lists, waits for and kills these jobs.
mod tool;
pub use tool::JobsTool;

#[cfg(test)]
mod tests;

/// Running jobs one session may hold. Generous because a single `task` call may
/// background [`crate::subagent::MAX_BATCH`] children at once; a session refused
/// the job it asked for has to be doing something loud about it.
pub const MAX_RUNNING_PER_SESSION: usize = 16;
/// Running jobs this process may hold across every session — the memory bound,
/// since a job's kept output lives here (see [`OUTPUT_CAP`]).
pub const MAX_RUNNING_TOTAL: usize = 64;
/// Ended jobs still listed by `jobs`, oldest dropped first. Once a row is gone
/// its output is gone: like oh-my-pi's eviction, the notice that carried the
/// answer is already in the history, and that is where a week-old result lives.
pub const KEEP_ENDED: usize = 32;
/// Bytes of a job's output kept in memory. The OLDEST part is dropped when the
/// cap is crossed, because what a long build or test run says last is what its
/// author waited to read (oh-my-pi keeps a tail ring for the same reason).
pub const OUTPUT_CAP: usize = 512 * 1024;
/// How much of a finished job's output rides inside its notice. Above this the
/// notice carries head+tail and names the call that gives the rest; below it —
/// the usual case — one delivery is enough and no second call is needed.
pub const NOTICE_OUTPUT_MAX: usize = 6_000;
/// What `jobs {op:"wait"}` blocks for when the call does not say: long enough to
/// cover a build or a test suite, short enough that a forgotten wait is a stalled
/// turn the author can still interrupt.
pub const DEFAULT_WAIT_SECS: u64 = 300;
/// The ceiling on one wait: a call that could block for a day is
/// indistinguishable from a hang.
pub const MAX_WAIT_SECS: u64 = 3600;

/// The instruction every start receipt and every notice carries. Written once,
/// here, because the wording IS the mechanism: oh-my-pi spends a sentence of its
/// receipts naming `sleep`, `ps`, `pgrep` and log tailing for exactly this
/// failure mode.
pub const NEVER_POLL: &str = "Do NOT poll it — no `sleep`, no `ps`, no repeated `jobs` \
                              call: every poll is a wasted turn. Its result is pushed to \
                              you the moment it ends.";

/// What kind of work a job wraps. Two, because those are the two calls that can
/// be detached; a third kind would need a third tool to grow one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobKind {
    /// A shell command, detached from the `bash` call that started it.
    Bash,
    /// A subagent child session, detached from the `task` call that spawned it.
    Subagent,
}

impl JobKind {
    pub fn label(self) -> &'static str {
        match self {
            JobKind::Bash => "bash",
            JobKind::Subagent => "subagent",
        }
    }
}

/// How a job gets stopped. Both arms act OUTSIDE the registry lock: killing a
/// process tree waits on the OS, and holding the lock across that stalls every
/// other session's job bookkeeping.
enum JobKill {
    /// A shell command: kill its whole process tree by pid — the same tree
    /// [`crate::tools::bash`] kills on timeout, because killing the shell alone
    /// leaves `make -j` running.
    Process(u32),
    /// A child session's own cancellation token: cancelling it stops the child's
    /// provider request and its tool calls, which is what Stop means for a turn.
    Token(CancellationToken),
}

/// A job's output so far: bytes, oldest first, oldest part dropped once
/// [`OUTPUT_CAP`] is crossed.
#[derive(Default)]
pub struct Ring {
    bytes: Vec<u8>,
    dropped: usize,
}

impl Ring {
    /// Append a chunk. Public inside the crate because a detached command's pipe
    /// readers write straight into the job's ring ([`JobRegistry::buffer`]).
    pub(crate) fn push(&mut self, chunk: &[u8]) {
        self.bytes.extend_from_slice(chunk);
        // Overshoot by a quarter before cutting, so the cut is not on the hot
        // path of every 8 KiB read — and snap it to a UTF-8 boundary, so the head
        // of what is kept is never half a grapheme. A continuation byte is the
        // one that starts with `10`, and that test works on bytes without the
        // whole buffer having to be valid UTF-8 (it is decoded lossily below).
        if self.bytes.len() > OUTPUT_CAP + OUTPUT_CAP / 4 {
            let mut cut = self.bytes.len() - OUTPUT_CAP;
            while cut < self.bytes.len() && (self.bytes[cut] & 0xC0) == 0x80 {
                cut += 1;
            }
            self.dropped += cut;
            self.bytes.drain(..cut);
        }
    }

    /// The kept bytes as text, with a line naming what was dropped.
    pub fn text(&self) -> String {
        let body = String::from_utf8_lossy(&self.bytes).to_string();
        if self.dropped == 0 {
            return body;
        }
        format!(
            "[... the first {} bytes were dropped ...]\n{body}",
            self.dropped
        )
    }

    pub fn kept(&self) -> usize {
        self.bytes.len()
    }

    pub fn dropped(&self) -> usize {
        self.dropped
    }
}

/// One job, as a caller sees it. The registry's rows stay private: no caller can
/// change a state without taking the lock and ringing the `Condvar` waiters.
#[derive(Debug, Clone)]
pub struct JobView {
    pub id: String,
    /// The session that started it — the only routing question the registry ever
    /// asks a row, and the reason a child of a session cannot wait on its
    /// parent's jobs.
    pub owner: Uuid,
    pub kind: JobKind,
    /// The command, or `agent: task brief`: one line, already shortened.
    pub label: String,
    pub running: bool,
    /// Cancelled on request. Separate from `ok` because the three states a model
    /// reads (done / failed / cancelled) are this flag plus [`JobView::detail`].
    pub cancelled: bool,
    pub ok: bool,
    /// One line: `exit code 0`, `killed after 300s`, `ok`,
    /// `cancelled on request`.
    pub detail: String,
    /// For [`JobKind::Subagent`]: the child session that holds its transcript.
    pub child: Option<Uuid>,
    pub started: SystemTime,
    pub ended: Option<SystemTime>,
    /// Bytes of output kept, and dropped out of the buffer.
    pub kept: usize,
    pub dropped: usize,
}

impl JobView {
    /// How long it has run, or ran.
    pub fn elapsed(&self) -> Duration {
        let end = self.ended.unwrap_or_else(SystemTime::now);
        end.duration_since(self.started)
            .unwrap_or_else(|_| Duration::from_secs(0))
    }

    /// `running, 1m12s` / `done in 42s` / `failed in 3m04s` / `cancelled after 9s`.
    pub fn state(&self) -> String {
        // Cancelled first, for the same reason as `status_of`.
        if self.cancelled {
            format!("cancelled after {}", elapsed_text(self.elapsed()))
        } else if self.running {
            format!("running, {}", elapsed_text(self.elapsed()))
        } else if self.ok {
            format!("done in {}", elapsed_text(self.elapsed()))
        } else {
            format!("failed in {}", elapsed_text(self.elapsed()))
        }
    }
}

/// The whole answer of one `jobs {op:"wait"}` call.
#[derive(Debug, Default)]
pub struct WaitReport {
    /// Jobs that ended while we waited (or had ended before it). Their notices
    /// are consumed by the call: the caller holds the result, so no notice
    /// follows for them.
    pub settled: Vec<JobView>,
    /// Still running when this returned — non-empty only when `timed_out`.
    pub pending: Vec<JobView>,
    /// Ids the call named that this session does not have.
    pub unknown: Vec<String>,
    pub timed_out: bool,
    /// Nothing to wait for: this session has no running job.
    pub nothing: bool,
}

struct Job {
    view: JobView,
    out: Arc<Mutex<Ring>>,
    kill: Option<JobKill>,
    /// Its completion notice has been handed to somebody — the `wait` that took
    /// it, or the delivery that wrote it — so nothing else will.
    noticed: bool,
}

struct State {
    jobs: VecDeque<Job>,
    next_id: u64,
    /// Notice bodies waiting for their owner's turn to reach a boundary, each
    /// with the job id it describes: a `jobs {op:"wait"}` that took a job's
    /// result must ALSO take back the notice already queued for it, or the agent
    /// reads the same conclusion twice — once as its own tool result, once as a
    /// system notice.
    pending: HashMap<Uuid, Vec<(String, String)>>,
    /// Sessions with a turn in flight (see [`JobRegistry::begin_turn`]).
    live: HashSet<Uuid>,
    /// Replaced by every [`JobRegistry::cancel_all`], so a job started after a
    /// shutdown attempt is not born cancelled.
    root: CancellationToken,
}

impl Default for State {
    fn default() -> Self {
        Self {
            jobs: VecDeque::new(),
            next_id: 1,
            pending: HashMap::new(),
            live: HashSet::new(),
            root: CancellationToken::new(),
        }
    }
}

/// How a finished job's notice reaches the transcript when no turn of that
/// session is live to take it. The daemon supplies all three; a detached
/// registry (a test, a tool run outside a session) has none, and then notices
/// simply queue until some turn drains them — the same behaviour minus the
/// immediacy.
struct Deliverer {
    store: Arc<Store>,
    bus: broadcast::Sender<BusEvent>,
    /// Set once by the daemon (`JobRegistry::set_wake`): called with the
    /// session id when one of its jobs ends while the session is idle, so the
    /// daemon can start the turn that reads the notice. The call happens on
    /// the job's monitor thread, which owns no runtime — the daemon side of
    /// the hook escapes to one before spawning anything.
    wake: std::sync::OnceLock<Arc<dyn Fn(Uuid) + Send + Sync>>,
}

/// The process's background jobs. Cheap to clone (one shared state), because it
/// has to reach the tool layer (through [`crate::tools::ToolCtx`]) and the turn
/// loop (through [`crate::agent::AgentDeps`]) without either owning it.
#[derive(Clone)]
pub struct JobRegistry {
    inner: Arc<(Mutex<State>, Condvar)>,
    deliver: Option<Arc<Deliverer>>,
}

impl Default for JobRegistry {
    fn default() -> Self {
        Self {
            inner: Arc::new((Mutex::new(State::default()), Condvar::new())),
            deliver: None,
        }
    }
}

impl JobRegistry {
    /// A registry whose finished jobs write their notice at once, even while the
    /// session is idle, and announce it on the bus so a window re-reads what it
    /// shows (a panel nobody re-fetches keeps saying what it last knew).
    pub fn with_sink(store: Arc<Store>, bus: broadcast::Sender<BusEvent>) -> Self {
        Self {
            inner: Arc::new((Mutex::new(State::default()), Condvar::new())),
            deliver: Some(Arc::new(Deliverer {
                store,
                bus,
                wake: std::sync::OnceLock::new(),
            })),
        }
    }

    /// The wake hook: called with a session id when one of its jobs ends while
    /// that session is idle and its notice has just been written. Set once by
    /// the daemon at construction; a detached registry never sets it, and an
    /// idle session then keeps its notice without a turn being started for it.
    pub fn set_wake(&self, wake: Arc<dyn Fn(Uuid) + Send + Sync>) {
        if let Some(d) = &self.deliver {
            let _ = d.wake.set(wake);
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.inner.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Register a job and hand back its id. `label` is what the model and the
    /// notices will call it by — [`label_for`] makes one from a command.
    fn start(
        &self,
        owner: Uuid,
        kind: JobKind,
        label: String,
        kill: Option<JobKill>,
    ) -> Result<String, String> {
        let mut st = self.state();
        let mine = st
            .jobs
            .iter()
            .filter(|j| j.view.running && j.view.owner == owner)
            .count();
        let total = st.jobs.iter().filter(|j| j.view.running).count();
        if mine + 1 > MAX_RUNNING_PER_SESSION {
            return Err(format!(
                "this session already has {mine} background jobs running, the cap is \
                 {MAX_RUNNING_PER_SESSION}. End your turn and let them be delivered, or stop \
                 one with `jobs {{\"op\":\"kill\"}}`."
            ));
        }
        if total + 1 > MAX_RUNNING_TOTAL {
            return Err(format!(
                "this process already has {total} background jobs running across all sessions, \
                 the cap is {MAX_RUNNING_TOTAL}; other sessions' jobs are using them"
            ));
        }
        let id = format!("bg_{}", st.next_id);
        st.next_id += 1;
        st.jobs.push_back(Job {
            view: JobView {
                id: id.clone(),
                owner,
                kind,
                label,
                running: true,
                cancelled: false,
                ok: false,
                detail: String::new(),
                child: None,
                started: SystemTime::now(),
                ended: None,
                kept: 0,
                dropped: 0,
            },
            out: Arc::new(Mutex::new(Ring::default())),
            kill,
            noticed: false,
        });
        // The buffer is bounded by row count only, so ended rows have to go:
        // their kept output IS the memory, and the notice that carried it has been
        // written by now. ENDED ones, and the `position` is the whole point: the
        // deque is in START order, so the oldest row can be one still working, and
        // dropping it would take its output with it, hide a live job from `kill`,
        // and leave its `settle` with no row to announce — a result that never
        // arrives, which is the one failure this feature exists to prevent.
        while st.jobs.iter().filter(|j| !j.view.running).count() > KEEP_ENDED {
            let Some(oldest_ended) = st.jobs.iter().position(|j| !j.view.running) else {
                // Nothing ended left to drop: working rows are not eviction
                // material, so the list goes over the cap for a moment rather than
                // lose a job mid-flight. The running caps bound that already.
                break;
            };
            st.jobs.remove(oldest_ended);
        }
        Ok(id)
    }

    /// Register a detached shell command. The command is ALREADY running by the
    /// time this is called — the spawner had to spawn it to have a pid — which is
    /// why a refusal must say the command is running unmanaged rather than
    /// pretend nothing happened.
    pub fn start_process(&self, owner: Uuid, command: &str, pid: u32) -> Result<String, String> {
        let id = self.start(
            owner,
            JobKind::Bash,
            label_for(JobKind::Bash, command),
            Some(JobKill::Process(pid)),
        )?;
        self.emit_change(&id);
        Ok(id)
    }

    /// Register a detached child session and hand back the token that stops it.
    /// Deliberately NOT the spawner's own token (see [`JobRegistry::child_token`]:
    /// a token is cancelled when dropped, and the spawning turn ends first).
    pub fn start_session(
        &self,
        owner: Uuid,
        brief: &str,
    ) -> Result<(String, CancellationToken), String> {
        let token = self.child_token();
        let id = self.start(
            owner,
            JobKind::Subagent,
            label_for(JobKind::Subagent, brief),
            Some(JobKill::Token(token.clone())),
        )?;
        self.emit_change(&id);
        Ok((id, token))
    }

    /// A running job's output buffer, so the spawner can hand it to the threads
    /// that fill it before the job has anything else to say.
    pub fn buffer(&self, id: &str) -> Option<Arc<Mutex<Ring>>> {
        let st = self.state();
        st.jobs
            .iter()
            .find(|j| j.view.id == id)
            .map(|j| j.out.clone())
    }

    /// Attach the child session a [`JobKind::Subagent`] job turned out to run,
    /// so the list and the notice can name the transcript to open.
    pub fn set_child(&self, id: &str, child: Uuid) {
        let mut st = self.state();
        if let Some(j) = st.jobs.iter_mut().find(|j| j.view.id == id) {
            j.view.child = Some(child);
        }
    }

    /// Take back a row whose work was never started. The caller reserved rows for
    /// a whole batch, found it could not run the batch, and needs the reservation
    /// gone: neither `kill` nor `settle` fits, because the first claims a process
    /// was stopped and the second announces a result, and this job has neither —
    /// it simply never happened, and no notice about it should ever be written.
    pub fn abandon(&self, id: &str) {
        {
            let mut st = self.state();
            if let Some(at) = st.jobs.iter().position(|j| j.view.id == id) {
                st.jobs.remove(at);
            }
        }
        self.inner.1.notify_all();
    }

    /// Mark a job ended and hand its result to whoever is owed it. `output` is
    /// for a job whose answer is a text the caller holds (a child's report); a
    /// shell command's output is already in the job's buffer, so it passes `None`.
    ///
    /// False means nothing was announced, which is correct in two cases: the job
    /// had already settled (a killed process reports twice), or a
    /// `jobs {op:"wait"}` had taken its result first.
    pub fn settle(&self, id: &str, ok: bool, detail: String, output: Option<&str>) -> bool {
        // What to announce comes out of the row's scope as data; WHO gets it is
        // decided after that scope closes. The row lives in the same struct as the
        // live/queue sets, and one borrow of it cannot hold while another names
        // them — so the choice is made in two lock steps, not one.
        let mut announce = None;
        {
            let mut st = self.state();
            let Some(j) = st.jobs.iter_mut().find(|j| j.view.id == id) else {
                return false;
            };
            if !j.view.running {
                return false;
            }
            if let Some(text) = output {
                j.out
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(text.as_bytes());
            }
            let (kept, dropped, text) = {
                let g = j.out.lock().unwrap_or_else(|e| e.into_inner());
                (g.kept(), g.dropped(), g.text())
            };
            j.view.running = false;
            j.view.ended = Some(SystemTime::now());
            j.view.kept = kept;
            j.view.dropped = dropped;
            // The detail of a cancelled row was written by `kill`; a settled row
            // takes what the caller reported.
            if !j.view.cancelled {
                j.view.ok = ok;
                j.view.detail = detail;
            }
            // A cancelled job is not announced: whoever cancelled wants the work
            // stopped, not its ashes delivered. Same rule in oh-my-pi's
            // `register`, and the reason `kill` answers directly instead.
            if !j.view.cancelled && !j.noticed {
                announce = Some((j.view.owner, notice_text(&j.view, &text)));
                j.noticed = true;
            }
        }
        self.inner.1.notify_all();
        self.emit_change(id);
        let Some((sid, body)) = announce else {
            return false;
        };
        // Under a live turn the notice waits for the loop to reach its next
        // boundary; an idle session gets the row now — and, when the daemon set
        // the hook, the wake that starts the turn reading it. The hook runs on
        // THIS thread (a job's monitor, no runtime of its own): it must escape
        // to one and return, never block.
        let queued = {
            let mut st = self.state();
            if st.live.contains(&sid) {
                st.pending
                    .entry(sid)
                    .or_default()
                    .push((id.to_string(), body.clone()));
                true
            } else {
                false
            }
        };
        if !queued {
            self.deliver_now(sid, &body);
            if let Some(wake) = self.deliver.as_ref().and_then(|d| d.wake.get()) {
                wake(sid);
            }
        }
        true
    }

    /// Write one notice row and say so on the bus. The single writer, used by
    /// both routes: a queued notice taken by the loop, and one delivered on the
    /// spot because nobody was running.
    fn deliver_now(&self, sid: Uuid, body: &str) {
        let Some(deliver) = &self.deliver else {
            return;
        };
        // Harness voice, stored as `Role::System`: the notice is written by the
        // harness about work the harness owns, and the model must not read it as
        // something the person typed (the chat draws it as the same line live
        // and after a reload).
        let msg = Message::note(sid, Role::System, body.to_string());
        if deliver.store.append_message(&msg).is_ok() {
            deliver.store.touch_session(sid).ok();
        }
        let _ = deliver.bus.send(BusEvent {
            session_id: sid,
            at: chrono::Utc::now(),
            payload: AgentEvent::BgNotice {
                message_id: msg.id,
                text: body.to_string(),
            },
        });
    }

    /// One row of the Background tab changed. The event carries only enough to
    /// notice, not a snapshot: the panel re-reads the registry, so a window that
    /// missed the event still shows the truth the next time it looks (and the
    /// registry is the single answer to "what is running", never a cached copy of
    /// one).
    fn emit_change(&self, id: &str) {
        let Some(deliver) = &self.deliver else {
            return;
        };
        let view = {
            let st = self.state();
            let Some(j) = st.jobs.iter().find(|j| j.view.id == id) else {
                return;
            };
            j.view.clone()
        };
        // Read before the fields are moved out of `view` into the event below.
        let status = status_of(&view).to_string();
        let _ = deliver.bus.send(BusEvent {
            session_id: view.owner,
            at: chrono::Utc::now(),
            payload: AgentEvent::BgJob {
                id: view.id,
                kind: view.kind.label().to_string(),
                label: view.label,
                status,
                detail: view.detail,
                child: view.child,
            },
        });
    }

    /// Take this session's queued notices as ONE message body, or None. The turn
    /// loop calls this at its boundaries and persists what comes back, so the
    /// row's place in the history is where the model actually saw it.
    pub fn take_notice(&self, owner: Uuid) -> Option<String> {
        let bodies: Vec<String> = {
            let mut st = self.state();
            st.pending
                .remove(&owner)
                .unwrap_or_default()
                .into_iter()
                .map(|(_, body)| body)
                .collect()
        };
        if bodies.is_empty() {
            return None;
        }
        Some(notice_batch(&bodies))
    }

    /// Claim that this session's turn is live for as long as the guard is held:
    /// while it is, completions QUEUE for the loop instead of being written under
    /// it. The guard's `Drop` delivers whatever the turn never reached, so a
    /// notice cannot be stranded in the registry by a turn that ended early.
    pub fn begin_turn(&self, owner: Uuid) -> TurnGuard {
        self.state().live.insert(owner);
        TurnGuard {
            jobs: self.clone(),
            owner,
        }
    }

    /// A cancellation token for a background child session — deliberately NOT
    /// the turn's own token. A `CancellationToken` is cancelled when it is
    /// DROPPED, and the turn that spawned the job ends long before the job does:
    /// tying them together would mean "the parent finished its sentence", which
    /// is exactly the event that must not stop a background child.
    pub fn child_token(&self) -> CancellationToken {
        self.state().root.child_token()
    }

    /// This session's jobs that are still running (the turn-end note).
    pub fn running(&self, owner: Uuid) -> Vec<JobView> {
        let st = self.state();
        st.jobs
            .iter()
            .filter(|j| j.view.running && j.view.owner == owner)
            .map(|j| j.view.clone())
            .collect()
    }

    /// Every job of this session still remembered, running or not.
    pub fn list(&self, owner: Uuid) -> Vec<JobView> {
        let st = self.state();
        st.jobs
            .iter()
            .filter(|j| j.view.owner == owner)
            .map(|j| j.view.clone())
            .collect()
    }

    /// The whole kept output of one of this session's jobs.
    pub fn output(&self, owner: Uuid, id: &str) -> Option<String> {
        let st = self.state();
        let j = st
            .jobs
            .iter()
            .find(|j| j.view.id == id && j.view.owner == owner)?;
        Some(j.out.lock().unwrap_or_else(|e| e.into_inner()).text())
    }

    /// Stop one of this session's jobs. The row is marked cancelled UNDER the
    /// lock before the kill runs, so no reader can see it as still working while
    /// its process is on its way out.
    pub fn kill(&self, owner: Uuid, id: &str) -> Result<String, String> {
        let kill = {
            let mut st = self.state();
            let j = st
                .jobs
                .iter_mut()
                .find(|j| j.view.id == id && j.view.owner == owner)
                .ok_or_else(|| no_such_job(id))?;
            if !j.view.running {
                return Err(format!(
                    "{id} already ended ({}): nothing to kill",
                    j.view.detail
                ));
            }
            j.view.cancelled = true;
            j.view.detail = "cancelled on request".to_string();
            match &j.kill {
                Some(JobKill::Token(t)) => Some(JobKill::Token(t.clone())),
                Some(JobKill::Process(pid)) => Some(JobKill::Process(*pid)),
                // Nothing to act on. The row is marked and whatever drives the
                // job will settle it; saying so beats claiming a kill that never
                // ran.
                None => None,
            }
        };
        match kill {
            Some(JobKill::Token(t)) => t.cancel(),
            Some(JobKill::Process(pid)) => crate::tools::bash::kill_pid(pid),
            None => {}
        }
        self.inner.1.notify_all();
        self.emit_change(id);
        Ok(format!(
            "{id} cancelled. It stops at its next boundary and reports no result."
        ))
    }

    /// Block until at least one of this session's jobs ends — the only blocking
    /// door to the same list, and the one an agent should rarely need, since
    /// results arrive by themselves.
    ///
    /// Empty `ids` means "any job of this session that is still running". The
    /// jobs returned are marked noticed, so their notices are suppressed: the
    /// caller holds the result. That has one honest cost — if the caller is
    /// interrupted while blocked here, the loop drops this tool's result and no
    /// notice is coming for those jobs either; `jobs {op:"output"}` still has
    /// what they wrote, which is what this call's own text tells the model.
    pub fn wait(&self, owner: Uuid, ids: &[String], timeout: Duration) -> WaitReport {
        let (lock, cvar) = &*self.inner;
        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
        let deadline = Instant::now() + timeout;
        // Which jobs this wait is about: the ones named, or — with none named —
        // every job of this session that was STILL RUNNING when the call began.
        // The running set is taken once, up front: with the whole list as the
        // candidate set, a finished row from an hour ago would answer for a job
        // the caller never named and `wait` would return at once calling it the
        // one that finished first.
        let wanted: Vec<String> = if ids.is_empty() {
            st.jobs
                .iter()
                .filter(|j| j.view.owner == owner && j.view.running)
                .map(|j| j.view.id.clone())
                .collect()
        } else {
            ids.to_vec()
        };
        let mut report = WaitReport::default();
        loop {
            let unknown: Vec<String> = ids
                .iter()
                .filter(|id| {
                    !st.jobs
                        .iter()
                        .any(|j| &j.view.id == *id && j.view.owner == owner)
                })
                .cloned()
                .collect();
            let mut settled: Vec<JobView> = Vec::new();
            let mut pending: Vec<JobView> = Vec::new();
            for j in st.jobs.iter() {
                if j.view.owner != owner || !wanted.contains(&j.view.id) {
                    continue;
                }
                if j.view.running {
                    pending.push(j.view.clone());
                } else {
                    settled.push(j.view.clone());
                }
            }
            if !settled.is_empty() {
                // Claimed here, in the same lock step that decided they are
                // finished: a settle landing between this return and the caller
                // formatting its answer must not also write a notice.
                for v in &settled {
                    if let Some(j) = st.jobs.iter_mut().find(|j| j.view.id == v.id) {
                        j.noticed = true;
                    }
                    // And back out of the queue whatever was already waiting for
                    // this job: held by the caller now, so it will not be queued.
                    if let Some(list) = st.pending.get_mut(&owner) {
                        list.retain(|(jid, _)| jid != &v.id);
                        if list.is_empty() {
                            st.pending.remove(&owner);
                        }
                    }
                }
                report.settled = settled;
                report.unknown = unknown;
                // This iteration found the answer; `pending` and `timed_out`
                // were last written by an iteration in which the job was still
                // running. Left as they are, a wait that SUCCEEDED reports a
                // timeout and lists jobs that have finished as still running.
                report.pending = Vec::new();
                report.timed_out = false;
                return report;
            }
            report.pending = pending;
            report.unknown = unknown;
            report.nothing = report.pending.is_empty();
            report.timed_out = !report.nothing;
            if report.nothing || Instant::now() >= deadline {
                return report;
            }
            // A bounded wait even though `settle` notifies: the cap is what
            // bounds a lost notify to a quarter of a second instead of forever.
            let left = (deadline - Instant::now()).min(Duration::from_millis(250));
            let (guard, _) = cvar
                .wait_timeout(st, left)
                .unwrap_or_else(|e| e.into_inner());
            st = guard;
        }
    }

    /// Stop every running job of every session: the app is going away, and a
    /// build started five minutes ago has no reason to outlive the window that
    /// asked for it (off Windows a child process is not killed with its parent,
    /// so this is not hygiene but orphan prevention).
    pub fn cancel_all(&self, reason: &str) -> usize {
        // Marked under the lock, ACTED ON after it is released: `kill_pid` waits
        // on `taskkill`, and no lock of this process belongs across a wait on the
        // OS — a session starting its first job at this moment would otherwise
        // park behind somebody else's shutdown.
        let mut stop: Vec<(String, Option<JobKill>)> = Vec::new();
        {
            let mut st = self.state();
            for j in st.jobs.iter_mut() {
                if !j.view.running {
                    continue;
                }
                j.view.cancelled = true;
                j.view.detail = reason.to_string();
                // Ended, not merely asked to stop: this is the shutdown path, and
                // a row still claiming `running` in a process on its way out would
                // be counted against the caps and shown as working by any panel
                // that got one more frame. Whatever is still alive out there has no
                // driver left to settle it, so the row is closed here.
                j.view.running = false;
                j.view.ended = Some(SystemTime::now());
                let kill = j.kill.as_ref().map(|k| match k {
                    JobKill::Token(t) => JobKill::Token(t.clone()),
                    JobKill::Process(p) => JobKill::Process(*p),
                });
                stop.push((j.view.id.clone(), kill));
            }
            // A fresh root, so a job started after this (a relaunch that reused
            // the process) is not born cancelled.
            st.root = CancellationToken::new();
        }
        let stopped = stop.len();
        for (id, kill) in stop {
            match kill {
                Some(JobKill::Token(t)) => t.cancel(),
                Some(JobKill::Process(p)) => crate::tools::bash::kill_pid(p),
                None => {}
            }
            self.emit_change(&id);
        }
        self.inner.1.notify_all();
        stopped
    }
}

/// One turn's claim on the registry (see [`JobRegistry::begin_turn`]).
pub struct TurnGuard {
    jobs: JobRegistry,
    owner: Uuid,
}

impl Drop for TurnGuard {
    fn drop(&mut self) {
        // Leftovers are delivered HERE rather than kept: the loop had its chance
        // at every boundary, and a body still in the map now has no reader until
        // some later turn — while every window shows nothing at all about it.
        let leftover = self.jobs.take_notice(self.owner);
        self.jobs.state().live.remove(&self.owner);
        if let Some(body) = leftover {
            self.jobs.deliver_now(self.owner, &body);
        }
    }
}

// ---------------------------------------------------------------------------
// The text the model reads
// ---------------------------------------------------------------------------

/// The four words the Background tab and the `BgJob` event use for a row. Kept to
/// one place so a panel and the model's own `jobs` list cannot drift into naming
/// the same state two ways.
pub fn status_of(view: &JobView) -> &'static str {
    // `cancelled` BEFORE `running`, and that order is the whole point: `kill`
    // marks the row and the driver settles it some moments later, and a panel
    // still reading "running" over a stop the agent just asked for looks like a
    // command that was ignored.
    if view.cancelled {
        "cancelled"
    } else if view.running {
        "running"
    } else if view.ok {
        "done"
    } else {
        "failed"
    }
}

/// One notice: what ended, what it cost, and the result inline.
fn notice_text(view: &JobView, output: &str) -> String {
    // The SAME word the Background tab and `jobs {op:"list"}` use. A private
    // vocabulary here — it said `finished` where both of them say `done` — meant
    // the model read one state two ways within a screen of each other, which is
    // exactly what `status_of` keeps its four words in one place to prevent.
    let verdict = status_of(view);
    let mut s = format!(
        "[harness notice: background job {} {}] `{}` ({}) — {}.",
        view.id,
        verdict,
        view.label,
        view.kind.label(),
        view.state()
    );
    // `state()` already carries the time; the detail adds the number that
    // explains a failure (`exit code 2`) and repeats nothing else, so an
    // `exit code` line is the one worth appending.
    if !view.detail.is_empty() && !view.ok {
        s.push_str(&format!(" {}", view.detail));
    }
    if let Some(child) = view.child {
        s.push_str(&format!(" Its transcript is session {child}."));
    }
    let trimmed = output.trim();
    if trimmed.is_empty() {
        s.push_str(" It wrote no output.");
        return s;
    }
    let (shown, elided) = middle_cut(trimmed, NOTICE_OUTPUT_MAX);
    if elided {
        s.push_str(&format!(
            "\n--- output, {} of {} bytes (jobs {{\"op\":\"output\",\"id\":\"{}\"}} for the \
             rest) ---\n{shown}\n--- end output ---",
            shown.len(),
            trimmed.len(),
            view.id
        ));
    } else {
        s.push_str(&format!("\n--- output ---\n{shown}\n--- end output ---"));
    }
    s
}

/// Several notices as one row, with the guidance once instead of N times.
fn notice_batch(bodies: &[String]) -> String {
    let mut s = bodies.join("\n\n");
    s.push_str(&format!(
        "\n\n{NEVER_POLL} If you have nothing to do until the rest of them land, call `jobs` \
         with {{\"op\":\"wait\"}} instead of ending the turn."
    ));
    s
}

/// Keep the head and the tail of a long text, naming what came out. A failed
/// build's error is at the end and the command that caused it at the start, so
/// the middle is what goes.
pub(crate) fn middle_cut(s: &str, budget: usize) -> (String, bool) {
    if s.len() <= budget {
        return (s.to_string(), false);
    }
    let head = budget / 3;
    let tail = budget - head - 64;
    let head_end = floor_char(s, head);
    let tail_start = floor_char(s, s.len() - tail);
    let omitted = tail_start - head_end;
    (
        format!(
            "{}\n\n[... {omitted} bytes omitted ...]\n\n{}",
            &s[..head_end],
            &s[tail_start..]
        ),
        true,
    )
}

fn floor_char(s: &str, mut i: usize) -> usize {
    if i >= s.len() {
        return s.len();
    }
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// `9s`, `2m13s`, `1h04m` — the one shape every list line and notice uses, so two
/// of them side by side compare at a glance.
pub fn elapsed_text(d: Duration) -> String {
    let s = d.as_secs();
    if s < 60 {
        format!("{s}s")
    } else if s < 3600 {
        format!("{}m{:02}s", s / 60, s % 60)
    } else {
        format!("{}h{:02}m", s / 3600, (s % 3600) / 60)
    }
}

/// The answer to a `jobs` call naming an id this session does not have. Worded as
/// a fact plus the way out, because the usual cause is a restart: the list is
/// process-local, and an agent that reads "not found" as a broken tool starts
/// re-running work it had already waited for.
pub fn no_such_job(id: &str) -> String {
    format!(
        "no background job {id} in this session. Job ids live in this process only: a restart \
         empties the list (`jobs` shows what is here now), while the notices a finished job \
         already delivered to you stay in your context."
    )
}

/// One line to call a job by: a command on one line, a `task` brief shorter.
pub fn label_for(kind: JobKind, text: &str) -> String {
    let one_line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let cap = match kind {
        JobKind::Bash => 120,
        JobKind::Subagent => 90,
    };
    let (cut, longer) = crate::text::take_graphemes(&one_line, cap);
    if longer { format!("{cut}…") } else { cut }
}
