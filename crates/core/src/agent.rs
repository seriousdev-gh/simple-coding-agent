use std::collections::HashMap;
use std::sync::Arc;

use anyhow::Result;
use chrono::Utc;
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::compact;
use crate::daemon::ChildRuns;
use crate::provider::{ChatRequest, ProviderClient, StreamDelta, is_context_overflow};
use crate::store::Store;
use crate::tools::Registry;
use crate::types::*;

/// Tools whose result is a pure function of (arguments, disk state): an
/// identical call that just failed will fail the same way again unless the
/// disk changed under it. `bash` is NOT here — a test-first workflow re-runs
/// the same failing command by design — nor `todo`/`ask`/`task`, whose
/// failures carry state or wait for a person.
fn repeat_guarded(name: &str) -> bool {
    matches!(name, "read" | "edit" | "write" | "grep" | "glob")
}

/// Consecutive failures of one exact call before the harness stops executing
/// it. oh-my-pi's ToolCallLoopGuard redirects on a repeated whole-turn batch
/// (threshold 5); the failure measured here was one call re-issued seven
/// times in one turn, interleaved with successful calls that a batch hash
/// resets — so the counter is per (tool, arguments) signature and only a
/// SUCCESS of that same signature clears it.
const REPEAT_FAIL_LIMIT: u32 = 3;

/// What the request is made of and what it costs (see `agent/context.rs`). The
/// names are re-exported: callers keep saying `crate::agent::build_context`.
mod context;
pub use context::*;
use context::{MAX_FIT_FOLDS, shorten};

/// Steering, follow-ups and parked questions (see `agent/queue.rs`).
mod queue;
pub use queue::*;
use queue::{ask_args, drain_queue, persist_queued, repaired_notice};

/// Tunables for one agent run.
pub struct AgentConfig {
    /// The window to budget against when the model entry states nothing
    /// believable: a deleted provider, or a row a hand edit left with 0.
    /// `Provider::context_window` is the rule; this is the exception.
    pub context_window: u64,
    /// Tokens reserved for the reply; the trigger is window - max(reserve floor,
    /// 15% of window), per oh-my-pi's reserve policy.
    pub reserve_floor_tokens: u64,
    /// Optional cap on tool-loop iterations within one user message. `None` —
    /// the default — means NO cap: a turn ends when the model answers without
    /// tool calls, when the user interrupts, or when the repetition watchdog
    /// cuts a runaway. The reference (oh-my-pi `agent-loop.ts`) has no such cap
    /// either: its main loop is `while (true)`, and its only in-loop limits are
    /// per-phenomenon spin guards that reset as soon as a turn carries a tool
    /// call. A blanket counter here stopped real work mid-refactor at iteration
    /// 200 — a long productive turn is not a loop.
    pub max_turns: Option<usize>,
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            context_window: 128_000,
            reserve_floor_tokens: 16_384,
            max_turns: None,
        }
    }
}

impl AgentConfig {
    /// Compaction trigger in tokens for a given window.
    pub fn compact_threshold(&self, window: u64) -> u64 {
        let want = std::cmp::max(window * 15 / 100, self.reserve_floor_tokens);
        // Never reserve more than half the window: a small (or bogus) window
        // would otherwise reserve everything, the threshold would land on 0,
        // and compaction would fire on an empty chat, "exhaust" on the first
        // iteration and then send the full history to be refused anyway.
        let reserve = want.min(window / 2);
        window.saturating_sub(reserve)
    }

    /// Window to budget against: what the model entry the session runs on
    /// stores (`Store::model_context_window`), or this default when no believable
    /// number is there.
    ///
    /// A number below [`MIN_USABLE_WINDOW`] is not a small window but no
    /// information: 0 is what a half-started inference server answers and what a
    /// schema older than the column reads as, and budgeting against 0 compacts an
    /// empty chat.
    pub fn effective_window(&self, model_window: Option<u64>) -> u64 {
        match model_window {
            Some(w) if w >= MIN_USABLE_WINDOW => w,
            _ => self.context_window,
        }
    }

    /// The budget for a session whose model entry reports `model_window` and
    /// whose context measures `est_tokens`. Public so the UI (session open, manual
    /// fold) measures with the same formula the turn loop uses.
    pub fn budget(&self, model_window: Option<u64>, est_tokens: u64) -> ContextBudget {
        let window = self.effective_window(model_window);
        ContextBudget {
            est_tokens,
            window,
            threshold: self.compact_threshold(window),
        }
    }
}

pub struct AgentDeps {
    pub store: Arc<Store>,
    pub registry: Arc<Registry>,
    pub config: AgentConfig,
    /// Which children this process is running right now. A turn needs it because
    /// the turn is what spawns them: `subagent::child_job` claims a slot so that
    /// `Daemon::is_running` can answer truly about a child (see `ChildRuns`).
    pub child_runs: ChildRuns,
    /// The process's background jobs. A turn needs it for three things and no
    /// more: hand it to the tools (`ToolCtx::jobs`, which is what lets `bash`
    /// and `task` detach at all), mark this session's turn live so completions
    /// QUEUE instead of being written under the loop, and take the queued
    /// notices at the boundaries where steering is taken.
    pub jobs: crate::jobs::JobRegistry,
}

/// Register a pending ask and announce it; returns the receiver to park on.
/// Returns None when a duplicate call_id sneaks in (defensive: the loop
/// would otherwise park forever on a sender nobody can reach).
fn open_ask(
    asks: &SharedAsks,
    events: &mpsc::UnboundedSender<BusEvent>,
    sid: Uuid,
    call_id: &str,
    question: &str,
    options: Vec<String>,
) -> Option<tokio::sync::oneshot::Receiver<String>> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    {
        let mut m = asks.lock().unwrap_or_else(|e| e.into_inner());
        if m.contains_key(call_id) {
            return None;
        }
        m.insert(call_id.to_string(), tx);
    }
    emit(
        events,
        sid,
        AgentEvent::AskRequested {
            call_id: call_id.to_string(),
            question: question.to_string(),
            options,
        },
    );
    Some(rx)
}

/// Everything a turn needs that is not the conversation itself. This existed as
/// ten loose arguments, where swapping two of the same type (`queue` and `asks`
/// are both `Arc<Mutex<..>>`, and three of them are senders) compiled happily
/// and would have misrouted a turn's input; named fields make it a type error.
/// All fields are cheap handles, so the env is moved into the turn task.
pub struct TurnEnv {
    pub deps: Arc<AgentDeps>,
    pub client: Arc<ProviderClient>,
    pub events: mpsc::UnboundedSender<BusEvent>,
    pub cancel: CancellationToken,
    pub queue: SharedQueue,
    pub asks: SharedAsks,
    pub gate: PauseGate,
}

/// The hold a session's turn parks on (see `AgentEvent::PauseChanged`).
/// One per running turn, shared by the turn and every child it spawns, so a
/// single gesture freezes the whole tree at the next boundary without aborting
/// anything in flight. `pause`/`resume` flip the value; `park` waits it out,
/// releasing on `cancel` too so an interrupt still unwinds a held turn.
#[derive(Debug, Clone)]
pub struct PauseGate {
    tx: watch::Sender<bool>,
}

impl Default for PauseGate {
    fn default() -> Self {
        Self::new()
    }
}

impl PauseGate {
    pub fn new() -> Self {
        // A turn starts unheld; the host decides whether to hold it.
        let (tx, _) = watch::channel(false);
        Self { tx }
    }
    pub fn is_paused(&self) -> bool {
        *self.tx.borrow()
    }
    pub fn pause(&self) {
        // `send_replace` sets the value even with no receiver subscribed —
        // the gate outlives any single park, and a plain `send` would refuse
        // (and NOT store) once the last `park` had gone. A repeat is a no-op
        // the waiters simply re-observe.
        self.tx.send_replace(true);
    }
    pub fn resume(&self) {
        self.tx.send_replace(false);
    }
    /// Wait until the hold is released or `cancel` fires. Returns `true` if the
    /// gate is open (safe to act), `false` if cancelled — the caller then takes
    /// its own unwind path rather than sending another request.
    pub async fn park(&self, cancel: &CancellationToken) -> bool {
        let mut rx = self.tx.subscribe();
        loop {
            if cancel.is_cancelled() {
                return false;
            }
            if !*rx.borrow_and_update() {
                return true;
            }
            // Held: wait for the next change, or the interrupt.
            tokio::select! {
                r = rx.changed() => {
                    if r.is_err() {
                        // Sender gone: nothing will ever hold it again.
                        return true;
                    }
                }
                _ = cancel.cancelled() => return false,
            }
        }
    }
}

/// Run one user turn to completion. Failures are reported on the bus as
/// `AgentEvent::Error`. `Idle` is NOT emitted here: it means "the session's
/// running slot is free", and the slot belongs to the caller — the daemon
/// emits it when its `RunningGuard` drops (see `daemon::RunningGuard`), so a
/// client can never observe Idle while `is_running` is still true.
pub async fn run_turn(
    env: TurnEnv,
    session: Session,
    system_prompt: String,
    user_blocks: Vec<ContentBlock>,
    user_message_id: Uuid,
) {
    if let Err(e) = run_turn_inner(
        &env,
        &session,
        &system_prompt,
        &user_blocks,
        user_message_id,
    )
    .await
    {
        emit(
            &env.events,
            session.id,
            AgentEvent::Error {
                message: format!("{e:#}"),
            },
        );
    }

    // The turn ended — however it ended: an answer, an error, an interrupt, a
    // held turn, an exhausted iteration cap. This is the moment the list owes
    // the person, and the only one the turn itself owns: the loop persists a
    // row per model response, and stamping those moved every parallel run's
    // project to the top of the list on every tool call.
    env.deps.store.touch_activity(session.id).ok();
    // (no Idle here — see the fn doc: the caller releases the slot)
}

/// Write a background-job notice as a harness-voice row (`Role::System`) and
/// hand it to the caller to put in the context. Deliberately NOT
/// `persist_queued`: a notice has no queue item behind it, nothing to unqueue
/// and no optimistic echo in the window that "sent" it.
///
/// The role IS the marker. The harness is speaking, the model must not read the
/// notice as something the person typed, and the chat draws the same amber line
/// live and after a reload — no tag to render, strip or escape. (oh-my-pi wraps
/// its own rows in a harness tag instead, `session/async-job-delivery.ts`; a
/// role carries the same meaning with nothing for a reader to wade through.)
fn persist_notice(
    deps: &AgentDeps,
    sid: Uuid,
    body: &str,
    events: &mpsc::UnboundedSender<BusEvent>,
) -> Message {
    let msg = Message::note(sid, Role::System, body.to_string());
    if deps.store.append_message(&msg).is_ok() {
        deps.store.touch_session(sid).ok();
    }
    emit(
        events,
        sid,
        AgentEvent::BgNotice {
            message_id: msg.id,
            text: body.to_string(),
        },
    );
    msg
}

pub(crate) fn emit(
    events: &mpsc::UnboundedSender<BusEvent>,
    session_id: Uuid,
    payload: AgentEvent,
) {
    let _ = events.send(BusEvent {
        session_id,
        at: Utc::now(),
        payload,
    });
}

/// One subagent's turn, entered through a signature that already says `Send`.
///
/// The boxed `dyn Future` is load-bearing, not decoration. The turn loop calls
/// [`crate::subagent::run_task_call`], which runs a child turn, which is that
/// same loop: asked whether a future that contains itself is `Send`, rustc
/// gives up ("future cannot be sent between threads safely") and nothing in the
/// crate compiles. A trait object *states* the bound instead of deriving it, so
/// the recursion stops here. Everything the child needs is owned for the same
/// reason: a borrowed `&TurnEnv` across the boundary would tie the child's
/// detached task to the spawner's stack.
pub(crate) fn child_turn(
    env: TurnEnv,
    session: Session,
    system_prompt: String,
    user_blocks: Vec<ContentBlock>,
    user_message_id: Uuid,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<RunOutcome>> + Send>> {
    Box::pin(async move {
        run_turn_inner(
            &env,
            &session,
            &system_prompt,
            &user_blocks,
            user_message_id,
        )
        .await
    })
}

/// What one completed turn left behind. The daemon-driven caller ignores it;
/// a spawner reads `text` as its subagent's deliverable — oh-my-pi's rule that
/// a child without an output schema answers with its final message.
pub struct RunOutcome {
    /// Text of the last assistant message. Empty when the turn was interrupted
    /// at a boundary before any answer; `capped` says the iteration budget cut
    /// a turn that had not finished.
    pub text: String,
    /// Tokens this turn added (all its iterations).
    pub usage: Usage,
    /// True when `AgentConfig::max_turns` ended the loop — for a subagent that
    /// is a budget stop, not a finished report.
    pub capped: bool,
    /// Tool-loop iterations this turn ran — the number a spawner reports, since
    /// a child that answered in 2 iterations and one that ground through 30 are
    /// different answers even when the text is the same length.
    pub iterations: usize,
}

async fn run_turn_inner(
    env: &TurnEnv,
    session: &Session,
    system_prompt: &str,
    user_blocks: &[ContentBlock],
    user_message_id: Uuid,
) -> Result<RunOutcome> {
    // The body below talks to these by name; only the signature changed.
    let TurnEnv {
        deps,
        client,
        events,
        cancel,
        queue,
        asks,
        gate,
    } = env;
    let sid = session.id;

    // 1. Persist the user message — unless this turn carries none. A retry
    // asks the model again over what the history already holds; inventing an
    // empty user row for it would put a blank turn in front of the chat and in
    // every prompt after that, and the "turn" would be a lie about what the
    // person sent.
    let retry = user_blocks.is_empty();
    if !retry {
        let user_msg = Message {
            id: user_message_id,
            session_id: sid,
            role: Role::User,
            blocks: user_blocks.to_vec(),
            tool_call_id: None,
            created_at: Utc::now(),
            usage: None,
            is_compaction: false,
            steering: false,
            truncated: false,
            seq: 0,
            first_kept_seq: None,
            break_kind: BreakKind::None,
        };
        deps.store.append_message(&user_msg)?;
        deps.store.touch_session(sid)?;
    }

    let mut session = session.clone();

    // Auto-title fresh sessions from the first user message. A retry carries
    // none, so there is nothing to title from.
    if !retry && session.title == "New session" {
        let text: String = user_blocks.iter().filter_map(|b| b.text()).collect();
        session.title = derive_title(&text);
        let _ = deps.store.update_session(&session);
    }

    // 2. Tool loop.
    let ctx = crate::tools::ToolCtx::for_session(
        &session.cwd,
        sid,
        deps.store.clone(),
        Some(deps.jobs.clone()),
    );
    // From here until this function returns, a job of this session that ends
    // QUEUES its notice instead of writing itself into the history under the
    // loop; the boundaries in here take it, and the guard's `Drop` delivers
    // whatever this turn never reached (see `JobRegistry::begin_turn`).
    let _jobs_live = deps.jobs.begin_turn(sid);
    let tool_specs = deps.registry.specs();
    // Charged on every request; see `schema_tokens`.
    let tools_tokens = schema_tokens(&tool_specs);
    // The window belongs to the model entry, not the session. Read once for this
    // turn (an edit made in settings while this turn runs reaches it on the next
    // one); the bar and a manual fold measure live.
    let context_window = deps
        .config
        .effective_window(deps.store.model_context_window(&session));
    // once a compaction pass replaces nothing, the window is too small to ever
    // satisfy the threshold — stop re-attempting every iteration
    let mut compaction_exhausted = false;
    // Build the model-facing context once and keep it in memory as the loop
    // persists messages. Rebuilding from SQLite every iteration would
    // re-deserialize the whole history (multi-MB image blobs included) under
    // the store mutex.
    let mut context = build_context(&deps.store, &session, system_prompt)?;

    // 1'. A plan the history no longer shows — a fold took the `todo` result, a
    // rewind cut the tail — is restated at the END of the context. Not in the
    // system prompt: that is the first message, so a byte changing there throws
    // away the engine's prefix cache for the whole request (see
    // `todo::PLAN_NOTICE`; the ticking stamp that used to live there costed the
    // entire conversation's prefill on every user message).
    if let Some(text) = crate::tools::todo::plan_restatement(&deps.store, sid, &context) {
        // Harness voice, stored as `Role::System`: the model reads it as an
        // instruction from the harness rather than as something the person
        // typed, and the chat draws the same line live and after a reload.
        let msg = Message::note(sid, Role::System, text);
        deps.store.append_message(&msg)?;
        deps.store.touch_session(sid)?;
        context.push(msg);
    }

    // What this turn produced, for the caller (see `RunOutcome`). Only the
    // newest answer counts: an earlier iteration's text was superseded by its
    // own tool calls, and a spawner must not read a mid-task note as the report.
    let mut last_text = String::new();
    let mut turn_usage = Usage::default();
    let mut capped = false;

    // No iteration budget by default (see `AgentConfig::max_turns`): what bounds
    // the loop is the model choosing to answer, the `cancel` check below, and the
    // repetition watchdog inside the provider stream.
    let mut turns_run = 0usize;
    // Both count folds done to make a prompt fit — one because the estimate
    // crossed the threshold, one because the provider itself refused the prompt
    // as larger than its window. Bounded: see `MAX_FIT_FOLDS`.
    let mut fit_folds = 0u32;
    // The next iteration must fold even if the (possibly optimistic) estimate
    // says there is room: the provider's refusal is the better measurement.
    let mut force_fold = false;
    // Consecutive-failure counter per exact (tool, arguments) signature;
    // see REPEAT_FAIL_LIMIT. Lives per turn: a fresh turn gets a fresh count.
    let mut repeat_fail: HashMap<String, u32> = HashMap::new();
    loop {
        if deps.config.max_turns.is_some_and(|cap| turns_run >= cap) {
            capped = true;
            break;
        }
        turns_run += 1;
        if cancel.is_cancelled() {
            return Ok(RunOutcome {
                text: last_text,
                usage: turn_usage,
                capped,
                iterations: turns_run,
            });
        }

        // The hold: park before the next request leaves. Everything in flight
        // has finished by here; the queue is NOT drained while held, so a
        // steer that arrives mid-hold stays queued for the request that will
        // be sent (oh-my-pi polls its gate at exactly these boundaries). An
        // interrupt releases the park, and the return below is the same one
        // the cancel check above makes.
        if gate.is_paused() && !gate.park(cancel).await {
            return Ok(RunOutcome {
                text: last_text,
                usage: turn_usage,
                capped,
                iterations: turns_run,
            });
        }

        // 2a. Deliver steering queued since the last boundary: after the tool
        // results, before the next model call (oh-my-pi boundary B). It comes
        // before any measuring because a queued message is part of the prompt
        // about to be sent: measuring and folding a history the steering then
        // grew would do both to the wrong one.
        for q in drain_queue(queue, true) {
            context.push(persist_queued(deps, sid, &q, events));
        }
        // Background completions land at the same boundary as steering: before
        // the request that will carry them. One row holds every job that ended
        // since the last pass, because three notices about three builds are three
        // rows the model reads as three interruptions.
        if let Some(body) = deps.jobs.take_notice(sid) {
            context.push(persist_notice(deps, sid, &body, events));
        }

        // 2b. Compact first if over threshold — on the engine's own number
        // wherever one exists, so a prompt that counts as 170k locally while the
        // provider charges it at 261k of a 262k window cannot slip through to a
        // refusal (see `context_tokens`).
        let est = context_tokens(&context, tools_tokens).tokens;
        let threshold = deps.config.compact_threshold(context_window);
        emit(
            events,
            sid,
            AgentEvent::ContextBudget {
                est_tokens: est,
                window: context_window,
                threshold,
            },
        );
        maybe_compact(
            deps,
            client,
            &mut session,
            &mut context,
            system_prompt,
            events,
            cancel,
            sid,
            est,
            threshold,
            context_window,
            force_fold,
            &mut compaction_exhausted,
        )
        .await?;
        force_fold = false;

        // 2b'. The hard ceiling, measured again because a fold above may have
        // replaced rows. A prompt with no room left for an answer is not a slow
        // request but a refused one, and the 400 comes back with the turn's work
        // unpersisted — so the harness does not send it. The remedy is the fold,
        // so: round again and let 2b fold. Only when folding is exhausted (or
        // has been tried `MAX_FIT_FOLDS` times without helping) does the turn
        // stop, and it stops with the numbers and the way out, not with a
        // provider's sentence.
        let est = context_tokens(&context, tools_tokens).tokens;
        if context_window > MIN_ANSWER_TOKENS && est + MIN_ANSWER_TOKENS > context_window {
            if compaction_exhausted || fit_folds >= MAX_FIT_FOLDS {
                let text = persist_break_note(
                    deps,
                    sid,
                    &format!(
                        "the prompt is too large to send: ~{est} tokens of a {context_window}-token \
                         window leaves {} for an answer and {} is needed, and there is nothing left \
                         to fold ({} folds tried). Compact or rewind the history, or start a new \
                         session.",
                        context_window.saturating_sub(est),
                        MIN_ANSWER_TOKENS,
                        fit_folds
                    ),
                );
                anyhow::bail!("{text}");
            }
            fit_folds += 1;
            emit(
                events,
                sid,
                AgentEvent::Notice {
                    text: format!(
                        "~{est} tokens of a {context_window} window leaves no room to answer; \
                         folding the history before sending (fold {fit_folds} of {MAX_FIT_FOLDS})"
                    ),
                },
            );
            continue;
        }
        // 2b. Ask the model.
        let message_id = Uuid::new_v4();
        emit(events, sid, AgentEvent::TurnStart { message_id });
        let (delta_tx, mut delta_rx) = mpsc::unbounded_channel::<StreamDelta>();
        let fwd_events = events.clone();
        let fwd_sid = sid;
        let fwd = tokio::spawn(async move {
            while let Some(d) = delta_rx.recv().await {
                match d {
                    StreamDelta::Text(t) => {
                        emit(&fwd_events, fwd_sid, AgentEvent::TextDelta { text: t })
                    }
                    StreamDelta::Reasoning(t) => {
                        emit(&fwd_events, fwd_sid, AgentEvent::ReasoningDelta { text: t })
                    }
                    StreamDelta::Notice(t) => {
                        emit(&fwd_events, fwd_sid, AgentEvent::Notice { text: t })
                    }
                }
            }
        });
        let req = ChatRequest {
            model: session.model.clone(),
            messages: context.clone(),
            tools: tool_specs.clone(),
            temperature: None,
            max_tokens: None,
            extra: None,
        };
        let outcome = client.stream_chat(&req, &delta_tx, cancel).await;
        drop(delta_tx);
        let _ = fwd.await;
        let outcome = match outcome {
            Ok(o) => o,
            Err(e) => {
                let why = format!("{e:#}");
                // The one refusal the harness can act on: "this prompt is larger
                // than the window" is exactly what a fold fixes, and oh-my-pi
                // treats a recognised overflow as compaction-owned rather than
                // as a dead turn (`isContextOverflow` → automatic maintenance).
                // Bounded, because a window the harness mis-measures can be
                // refused again after the fold.
                if is_context_overflow(&why) && fit_folds < MAX_FIT_FOLDS {
                    fit_folds += 1;
                    // The provider's answer outranks the local estimate: a fold
                    // is justified even where the estimate still sees room, and a
                    // previous "nothing left to fold" was measured against a
                    // number this refusal just contradicted.
                    force_fold = true;
                    compaction_exhausted = false;
                    emit(
                        events,
                        sid,
                        AgentEvent::Notice {
                            text: format!(
                                "the provider refused this prompt as larger than its window ({}); \
                                 folding the history and sending it again (fold {fit_folds} of \
                                 {MAX_FIT_FOLDS})",
                                shorten(&why, 180)
                            ),
                        },
                    );
                    continue;
                }
                // Nothing was persisted for this attempt: without a note the
                // history ends on the user's own message, and the next turn
                // cannot tell "answered" from "never answered".
                let text = persist_break_note(
                    deps,
                    sid,
                    &format!("the provider request failed before any answer arrived: {why}"),
                );
                anyhow::bail!("{text}");
            }
        };

        // 2c. Persist assistant message.
        let assistant = assistant_row(message_id, sid, &outcome, cancel);
        deps.store.append_message(&assistant)?;
        deps.store.touch_session(sid)?;
        context.push(assistant.clone());
        session.total_usage.add(&outcome.usage);
        turn_usage.add(&outcome.usage);
        last_text = assistant.text();
        // Only the total travels back. The row this turn holds was read before
        // it started, and writing the whole thing let the turn decide a model
        // entry or a title it had never seen.
        deps.store.add_usage(session.id, &session.total_usage)?;
        emit(
            events,
            sid,
            AgentEvent::TurnEnd {
                stop_reason: outcome.stop_reason,
                usage: outcome.usage.clone(),
            },
        );
        // No activity stamp here: this fires on every model response, a
        // tool-loop iteration included. The list's order owes the person the
        // TURN ending — `run_turn` stamps that at its exit.

        // A mid-stream provider failure leaves the partial answer persisted
        // (without tool calls); stop the turn instead of chaining onto a
        // truncated message. The note carries WHY, because by 2026-11-29 this
        // one sentence had to cover a 600 s deadline the client set itself, a
        // provider that closed the stream at 149 s and one that closed it at
        // 6.7 s - and the history could not tell "the server died" from "we
        // killed a live turn", which is what reading a break costs time to fix.
        if outcome.stop_reason == StopReason::Error {
            let why = match &outcome.fail {
                Some(f) => format!("{:.1} s in: {}", f.elapsed, f.reason),
                None => "no reason reported by the client".to_string(),
            };
            let text = persist_break_note(
                deps,
                sid,
                &format!(
                    "the provider stream died mid-answer ({why}); what arrived is persisted above"
                ),
            );
            anyhow::bail!("{text}");
        }

        // 2d. Execute tool calls if any.
        let calls: Vec<ToolCall> = assistant.tool_calls().cloned().collect();
        if calls.is_empty() {
            // yield boundary: follow-ups (and any late steering) keep the
            // run alive — a queued message always forces another turn
            let rest = drain_queue(queue, false);
            // The stop boundary. A job that finished while the model was writing
            // its answer is the one case where this turn must NOT end: the notice
            // goes in and the loop runs again, so the agent reads the result in
            // the same turn it delegated the work (oh-my-pi drains its yield
            // queue at exactly this point, for exactly this reason).
            if rest.is_empty() {
                if let Some(body) = deps.jobs.take_notice(sid) {
                    context.push(persist_notice(deps, sid, &body, events));
                    continue;
                }
                turn_end_notes(deps, sid, &context);
                return Ok(RunOutcome {
                    text: last_text,
                    usage: turn_usage,
                    capped,
                    iterations: turns_run,
                });
            }
            for q in rest {
                context.push(persist_queued(deps, sid, &q, events));
            }
            continue;
        }
        handle_tool_calls(
            deps,
            &session,
            client,
            events,
            cancel,
            asks,
            gate,
            &ctx,
            sid,
            &calls,
            &mut context,
            &mut repeat_fail,
        )
        .await;
        // Loop continues: model sees tool results.
    }
    // Only an explicitly requested cap can end the loop this way: without one
    // every other exit is a `return` inside the loop, so the note below is
    // unreachable unless somebody sets `max_turns`. It stays for that case — a
    // capped turn is the same species of break as a dropped stream: the work is
    // unfinished and only the history can say so.
    if let Some(cap) = deps.config.max_turns {
        let text = persist_break_note(
            deps,
            sid,
            &format!("the tool-loop limit of {cap} iterations in one message was reached"),
        );
        emit(
            events,
            sid,
            AgentEvent::Error {
                message: format!("{text} The session is fine; send any message to continue."),
            },
        );
    }
    Ok(RunOutcome {
        text: last_text,
        usage: turn_usage,
        capped,
        iterations: turns_run,
    })
}

/// The 2b fold: the estimate crossed the threshold, or the provider
/// refused the prompt as larger than its window (see `context_tokens`).
/// Folding is a remedy, never a requirement: a failure to fold is an
/// error on the bus and the turn continues with the full context.
#[allow(clippy::too_many_arguments)]
async fn maybe_compact(
    deps: &Arc<AgentDeps>,
    client: &Arc<ProviderClient>,
    session: &mut Session,
    context: &mut Vec<Message>,
    system_prompt: &str,
    events: &mpsc::UnboundedSender<BusEvent>,
    cancel: &CancellationToken,
    sid: Uuid,
    est: u64,
    threshold: u64,
    context_window: u64,
    force_fold: bool,
    compaction_exhausted: &mut bool,
) -> Result<()> {
    // `force_fold` is the provider's own verdict outranking this estimate: it
    // refused the prompt as larger than its window, which is a measurement
    // and not an opinion, so the fold runs even where the number below still
    // sees room.
    if (est > threshold || force_fold) && !*compaction_exhausted {
        emit(
            events,
            sid,
            AgentEvent::CompactionStart {
                // Name the window too: a threshold of 0 reads like a broken
                // constant, while the real story is a window of 0 (see
                // `effective_window`).
                reason: if force_fold {
                    // Say which measurement asked for this fold: the numbers
                    // below the threshold would otherwise read as a lie.
                    format!(
                        "the provider refused this prompt as larger than its window \
                             (~{est} tokens, window {context_window}); folding the history"
                    )
                } else {
                    format!(
                        "context ~{est} tokens > threshold {threshold} (window {context_window})"
                    )
                },
            },
        );
        match compact::compact(
            &deps.store,
            client,
            &mut *session,
            &deps.config,
            system_prompt,
            events,
            cancel,
        )
        .await
        {
            Ok(replaced) => {
                if replaced == 0 {
                    *compaction_exhausted = true;
                }
                *context = build_context(&deps.store, session, system_prompt)?;
                let summary_id = context
                    .get(1)
                    .filter(|m| m.is_compaction)
                    .map(|m| m.id)
                    .unwrap_or(Uuid::nil());
                emit(
                    events,
                    sid,
                    AgentEvent::CompactionEnd {
                        summary_message_id: summary_id,
                        replaced_messages: replaced,
                    },
                );
            }
            Err(e) => {
                emit(
                    events,
                    sid,
                    AgentEvent::Error {
                        message: format!("compaction failed, continuing with full context: {e:#}"),
                    },
                );
            }
        }
    }
    Ok(())
}

/// The assistant row for one model answer, built once per iteration.
fn assistant_row(
    message_id: Uuid,
    sid: Uuid,
    outcome: &crate::provider::ChatOutcome,
    cancel: &CancellationToken,
) -> Message {
    Message {
        id: message_id,
        session_id: sid,
        role: Role::Assistant,
        blocks: outcome.blocks.clone(),
        tool_call_id: None,
        created_at: Utc::now(),
        usage: Some(outcome.usage.clone()),
        is_compaction: false,
        steering: false,
        truncated: false,
        seq: 0,
        first_kept_seq: None,
        // An answer the user stopped is not an answer. The row keeps its
        // text - that IS what the model said, and the next request
        // continues from it - but it says so, which is the only way a
        // session reopened after a restart can still tell a finished turn
        // from one that ended on Interrupt.
        break_kind: if cancel.is_cancelled() {
            BreakKind::Interrupted
        } else {
            BreakKind::None
        },
    }
}

/// What must not silently survive the turn: a `todo` item left switched
/// on, and work this turn detached and did not wait for. Both are named
/// in the history before the turn closes — appended, never inserted, so
/// the cached prefix of every earlier turn stays valid.
fn turn_end_notes(deps: &Arc<AgentDeps>, sid: Uuid, context: &[Message]) {
    // The turn is over; what must not silently survive it is an item
    // left switched on. Appended, never inserted, so the cached
    // prefix of every earlier turn stays valid.
    if let Some(text) = crate::tools::todo::open_items_note(&deps.store, sid, context) {
        // `Role::System`: harness voice, not the person's — see the
        // plan restatement above for why the role carries it.
        let msg = Message::note(sid, Role::System, text);
        if deps.store.append_message(&msg).is_ok() {
            deps.store.touch_session(sid).ok();
        }
    }
    // Work this turn detached and did not wait for is named before
    // the turn closes, so neither the agent nor the person reading
    // the chat has to guess whether the delegation is still happening.
    // Appended, never inserted: the cached prefix stays valid.
    let still = deps.jobs.running(sid);
    if !still.is_empty() {
        let listed: Vec<String> = still
            .iter()
            .map(|j| format!("{} `{}` ({})", j.id, j.label, j.kind.label()))
            .collect();
        let msg = Message::note(
            sid,
            // Harness voice: `Role::System`, not the person's.
            Role::System,
            format!(
                "[harness notice: still running in the background: {}. You do not need to wait for {} - the result of each arrives here on its own, and `jobs` lists them].",
                listed.join(", "),
                if still.len() == 1 { "it" } else { "them" },
            ),
        );
        if deps.store.append_message(&msg).is_ok() {
            deps.store.touch_session(sid).ok();
        }
    }
}

/// 2d, the tool calls of one assistant message: the gate at the tool
/// boundary, the pseudo-tools the loop owns (`ask` and `task`), the
/// repaired and repeat refusals, and the registry execution raced with
/// the cancel token. Every call ends with a persisted result — the
/// history never holds a tool call without one.
#[allow(clippy::too_many_arguments)]
async fn handle_tool_calls(
    deps: &Arc<AgentDeps>,
    session: &Session,
    client: &Arc<ProviderClient>,
    events: &mpsc::UnboundedSender<BusEvent>,
    cancel: &CancellationToken,
    asks: &SharedAsks,
    gate: &PauseGate,
    ctx: &crate::tools::ToolCtx,
    sid: Uuid,
    calls: &[ToolCall],
    context: &mut Vec<Message>,
    repeat_fail: &mut HashMap<String, u32>,
) {
    for call in calls {
        // The hold at the tool boundary: a call that has NOT started
        // waits here; one already running is none of the gate's business.
        // An interrupt releases the park into the cancel check below,
        // which answers the call so the history stays valid.
        if gate.is_paused() {
            gate.park(cancel).await;
        }
        if cancel.is_cancelled() {
            // Still answer the tool call so history stays valid.
            context.push(persist_tool_result(
                deps,
                sid,
                &call.id,
                ("interrupted by user".to_string(), false, false, Vec::new()),
                events,
            ));
            continue;
        }
        if call.repaired && !executes_repaired_call(&call.name) {
            // The repetition repair reconstructed these arguments. For a
            // read-only tool guessing the intended value is the kind
            // gesture (the model sees real content and moves on); for a
            // mutating one a guessed edit silently corrupts, so the call
            // is refused with the preview — the model re-issues it, the
            // same error-feedback loop oh-my-pi uses for schema failures.
            emit(
                events,
                sid,
                AgentEvent::ToolCallBegin {
                    call_id: call.id.clone(),
                    name: call.name.clone(),
                    arguments: call.arguments.clone(),
                },
            );
            context.push(persist_tool_result(
                deps,
                sid,
                &call.id,
                (
                    {
                        let mut preview = call.arguments.to_string();
                        preview.truncate(
                            preview
                                .char_indices()
                                .nth(2000)
                                .map(|(i, _)| i)
                                .unwrap_or(preview.len()),
                        );
                        let why = call
                            .args_cut
                            .as_deref()
                            .unwrap_or("the cause was not recorded");
                        format!(
                            "REFUSED: this call's arguments were rebuilt by the harness, not used \
                             as streamed ({why}); repaired to {preview:?}; the harness will not \
                             guess a mutation. Rewrite that one place and re-issue the full call."
                        )
                    },
                    false,
                    false,
                    Vec::new(),
                ),
                events,
            ));
            continue;
        }
        emit(
            events,
            sid,
            AgentEvent::ToolCallBegin {
                call_id: call.id.clone(),
                name: call.name.clone(),
                arguments: call.arguments.clone(),
            },
        );
        // `ask` is a turn-parking pseudo-tool: no registry execution — the
        // loop itself waits for the user's answer (delivered by the daemon)
        // and feeds it back as the tool result. A child must not have it:
        // there is nobody to answer, and parking would hang the spawner
        // that waits on this child. The registry is the authority on which
        // tools exist, and a child's registry does not carry `ask`.
        if call.name == "ask" && !deps.registry.has("ask") {
            context.push(persist_tool_result(
                deps,
                sid,
                &call.id,
                (
                    "no user can answer a subagent: state the assumption you made \
                         in your final report instead"
                        .to_string(),
                    false,
                    false,
                    Vec::new(),
                ),
                events,
            ));
            continue;
        }
        if call.name == "ask" {
            let (question, options) = ask_args(&call.arguments);
            let result = match open_ask(asks, events, sid, &call.id, &question, options) {
                Some(rx) => {
                    // A parked question waits on the person: the session
                    // becomes one the list must show near the top.
                    deps.store.touch_activity(sid).ok();
                    // ok only when a real answer arrived; "(no answer)"
                    // (senders dropped with the turn) and "(interrupted)"
                    // surface as failed calls so the UI highlights them.
                    let (answer, answered) = tokio::select! {
                        r = rx => match r {
                            Ok(a) => (a, true),
                            Err(_) => ("(no answer)".to_string(), false),
                        },
                        _ = cancel.cancelled() => ("(interrupted)".to_string(), false),
                    };
                    // Drop any leftover sender (no-op when answer_ask
                    // already took it) so the map never grows stale.
                    asks.lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(&call.id);
                    (answer, answered, false, Vec::new())
                }
                None => (
                    "duplicate ask call id".to_string(),
                    false,
                    false,
                    Vec::new(),
                ),
            };
            context.push(persist_tool_result(deps, sid, &call.id, result, events));
            continue;
        }
        // `task` is the other pseudo-tool the loop owns: a subagent run is
        // an async agent loop, which a synchronous `Tool::execute` (run in
        // `spawn_blocking`) cannot drive. Handled here, it gets the turn's
        // own provider client, event sink and cancellation for free.
        if call.name == "task" {
            if !deps.registry.has("task") {
                context.push(persist_tool_result(
                    deps,
                    sid,
                    &call.id,
                    (
                        crate::subagent::SPAWN_DENIED.to_string(),
                        false,
                        false,
                        Vec::new(),
                    ),
                    events,
                ));
                continue;
            }
            let report = crate::subagent::run_task_call(crate::subagent::TaskCallEnv {
                deps,
                client,
                events,
                cancel,
                // The hold the children park on too: one gesture freezes
                // the whole tree, not just the session that asked.
                gate,
                parent: session,
                args: &call.arguments,
                call_id: &call.id,
            })
            .await;
            context.push(persist_tool_result(deps, sid, &call.id, report, events));
            continue;
        }
        // The exact call already failed REPEAT_FAIL_LIMIT times this turn
        // and nothing cleared it: running it again spends context and time
        // to reach the same error, so the refusal says what to do instead.
        let repeat_key = format!("{}\u{1}{}", call.name, call.arguments);
        if repeat_guarded(&call.name)
            && repeat_fail.get(&repeat_key).copied().unwrap_or(0) >= REPEAT_FAIL_LIMIT
        {
            context.push(persist_tool_result(
                    deps,
                    sid,
                    &call.id,
                    (
                        format!(
                            "REFUSED: this exact call has already failed {REPEAT_FAIL_LIMIT} times \
                             this turn and nothing has cleared it — the inputs have not changed, so \
                             it would fail the same way again. Do not re-issue it verbatim: fix the \
                             path (the file tool's error names the closest existing matches), re-read \
                             what you need, or take a different approach."
                        ),
                        false,
                        false,
                        Vec::new(),
                    ),
                    events,
                ));
            continue;
        }
        let registry = deps.registry.clone();
        let ctx = ctx.clone();
        let name = call.name.clone();
        let args = call.arguments.clone();
        let mut exec = tokio::task::spawn_blocking(move || registry.execute(&name, &args, &ctx));
        // Interrupt has to stop the turn where it stands. Awaiting `execute`
        // until it returned made a tool with minutes left unstoppable: the
        // author pressed the button, the spinner kept spinning, and nothing
        // said why. So the wait is raced with the cancel token, and the
        // abandoned call is answered the way every other call the turn
        // declines to make is - "(interrupted) by user" - so history never
        // holds a tool call without a result.
        //
        // What the harness still cannot do is kill the process the tool
        // spawned: `Tool::execute` is synchronous and holds no token, so the
        // child runs to its own end while its answer is dropped. That is the
        // narrower promise the button now makes, and its hover text says so.
        let (output, ok, truncated, images) = tokio::select! {
            r = &mut exec => r.unwrap_or_else(|_| {
                ("tool task crashed".to_string(), false, false, Vec::new())
            }),
            _ = cancel.cancelled() => (
                "interrupted by user".to_string(),
                false,
                false,
                Vec::new(),
            ),
        };
        if repeat_guarded(&call.name) {
            if ok {
                repeat_fail.remove(&repeat_key);
            } else {
                *repeat_fail.entry(repeat_key.clone()).or_insert(0) += 1;
            }
        }
        let output = match repaired_notice(call.repaired, call.args_cut.as_deref()) {
            Some(note) => format!("{note}\n{output}"),
            None => output,
        };
        context.push(persist_tool_result(
            deps,
            sid,
            &call.id,
            (output, ok, truncated, images),
            events,
        ));
    }
}

/// The text of a break note. A half answer left on disk reads as a finished
/// one: both live cases restarted with the agent believing the work was done,
/// because the only trace of the break had been a red line in a UI that was
/// already closed. The wording says what the model must NOT infer.
pub fn break_note_text(reason: &str) -> String {
    format!(
        "[harness note] The turn stopped here: {reason}. Nothing after this line \
         was ever written, and tool work that had started may be half-applied. \
         Re-read the state on disk (`git status`, the files) before continuing; \
         do not assume this step completed."
    )
}

/// Store a break note for a turn that has no live loop to push it into - the
/// process is on its way out (`Daemon::abort_running_turns`), so nobody is
/// coming back to write this later. Best effort: a store that refuses the note
/// must not turn a broken turn into a second, louder failure.
///
/// The row is marked `BreakKind::Note`: the chat and the Retry button read it
/// from there, the model never sees it (`Store::list_model_messages`).
pub fn append_break_note(store: &Store, sid: Uuid, reason: &str) {
    let mut msg = Message::note(sid, Role::User, break_note_text(reason));
    msg.break_kind = BreakKind::Note;
    if store.append_message(&msg).is_ok() {
        store.touch_session(sid).ok();
    }
}

/// Persist WHERE the turn broke, for the reader and for whoever restarts it.
/// The note travels as a user-role row, the channel the compaction summary
/// already uses, so the chat template never meets a stray mid-conversation
/// system turn - but it is marked and dropped before any later request
/// (`Store::list_model_messages`), and it is NOT pushed onto the loop's own
/// context either: every caller bails on the spot, so the only thing that could
/// ever send it would be a future path that continues the turn, and that path
/// would be sending the model a message about the harness. Returns the text:
/// the caller bails with it, so the UI line and the history row cannot say
/// different things.
fn persist_break_note(deps: &Arc<AgentDeps>, sid: Uuid, reason: &str) -> String {
    let text = break_note_text(reason);
    let mut msg = Message::note(sid, Role::User, text.clone());
    msg.break_kind = BreakKind::Note;
    if deps.store.append_message(&msg).is_ok() {
        deps.store.touch_session(sid).ok();
    }
    text
}

fn persist_tool_result(
    deps: &Arc<AgentDeps>,
    sid: Uuid,
    call_id: &str,
    outcome: (String, bool, bool, Vec<(String, String)>),
    events: &mpsc::UnboundedSender<BusEvent>,
) -> Message {
    let (output, ok, truncated, images) = outcome;
    let mut blocks = vec![ContentBlock::Text {
        text: output.clone(),
    }];
    for (media_type, data_base64) in images.iter().cloned() {
        blocks.push(ContentBlock::Image {
            media_type,
            data_base64,
            note: None,
        });
    }
    let msg = Message {
        id: Uuid::new_v4(),
        session_id: sid,
        role: Role::Tool,
        blocks,
        tool_call_id: Some(call_id.to_string()),
        created_at: Utc::now(),
        usage: None,
        is_compaction: false,
        steering: false,
        truncated,
        seq: 0,
        first_kept_seq: None,
        break_kind: BreakKind::None,
    };
    if let Err(e) = deps.store.append_message(&msg) {
        // The result reached this request and the UI, but not the history: the
        // next turn will see a tool call with no answer and no way to know what
        // it returned. This app installs no `tracing` listener, so a log line
        // here would be a fact thrown away - the bus is the only witness.
        emit(
            events,
            sid,
            AgentEvent::Error {
                message: format!(
                    "tool result for {call_id} was not saved ({e:#}); the next turn will not see it"
                ),
            },
        );
    }
    let _ = deps.store.touch_session(sid);
    let uris = images
        .iter()
        .map(|(mt, b64)| format!("data:{mt};base64,{b64}"))
        .collect();
    emit(
        events,
        sid,
        AgentEvent::ToolCallEnd {
            call_id: call_id.to_string(),
            ok,
            output,
            truncated,
            images: uris,
        },
    );
    msg
}

fn derive_title(text: &str) -> String {
    let t = text.trim().lines().next().unwrap_or("").trim();
    // graphemes, not chars: the 60-unit cap must not slice an emoji family or
    // leave a combining mark without its base (`crate::text`)
    let (cut, longer) = crate::text::take_graphemes(t, 60);
    if longer {
        format!("{cut}…")
    } else if cut.is_empty() {
        "New session".to_string()
    } else {
        cut
    }
}

#[cfg(test)]
mod tests;
