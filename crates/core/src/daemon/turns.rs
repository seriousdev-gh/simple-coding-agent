//! Starting a turn, steering it, stopping it, and answering the question it
//! parked.
//!
//! A turn is a task this module owns and never blocks the caller on: `spawn_turn`
//! returns once the slot is taken, and everything the window learns about the turn
//! arrives as a `DaemonEvent`. One session, one turn — the guard that keeps that
//! promise (`RunningGuard`, dropped when the task ends) lives next to the map it
//! cleans up, in the file that fills both.

use super::*;

impl Daemon {
    pub fn is_running(&self, session_id: Uuid) -> bool {
        let inner = self.inner.lock().unwrap();
        // Two questions, because a delegated child holds no `running` slot: is a
        // turn of this session in flight here, or is this session a child whose
        // turn its spawner is waiting on. To a window about to paint a spinner
        // both answers mean the same thing.
        inner.running.contains_key(&session_id) || inner.child_runs.contains(session_id)
    }
    /// Every session with a turn in flight right now. The list is what the app
    /// publishes for the restart helper: a restart closes the whole window, so a
    /// turn running in ANOTHER session dies with it, and only this process knows
    /// which ones those are (`gui::main::publish_running`).
    pub fn running_sessions(&self) -> Vec<Uuid> {
        let mut ids: Vec<Uuid> = self.inner.lock().unwrap().running.keys().copied().collect();
        ids.sort();
        ids
    }
    pub fn interrupt(&self, session_id: Uuid) -> bool {
        let mut inner = self.inner.lock().unwrap();
        if let Some(t) = inner.running.get(&session_id) {
            t.cancel.cancel();
            // A person who stopped the turn stopped IT: a job finishing later
            // writes its notice row but does not wake the session — the mark is
            // lifted by the next turn start (see `wake_for_job`). oh-my-pi's
            // rule for the same case: fold the delivery into the context, and
            // let the next deliberate prompt decide.
            inner.wake_suppressed.insert(session_id);
            return true;
        }
        false
    }
    /// What the wake turn asks, in the person's chat as a user row the way the
    /// relaunch continuation does. The result itself is NOT here: the registry
    /// wrote it as a notice row just before this one, so the row above in the
    /// history IS what the model reads first.
    const WAKE_JOB_CONTINUE: &'static str = "[harness] A background job you started has ended — its result is in the \
         harness notice right above this line. Continue the task you were doing.";
    /// Start the turn that reads a job result which landed while the session
    /// sat idle. Called from the wake hook on whatever thread settled the job —
    /// the hook has already moved the call onto a runtime by now.
    ///
    /// Every refusal is silent, and none of them loses information: the notice
    /// row is in the history before this runs, so the next turn of ANY origin
    /// reads it. `AlreadyRunning` means a user message won the race; a
    /// suppressed session is one a person Interrupted; a missing or archived
    /// session is gone.
    pub(super) fn wake_for_job(&self, session_id: Uuid) {
        {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if inner.wake_suppressed.contains(&session_id) {
                return;
            }
        }
        let _ = self.spawn_turn(
            session_id,
            vec![ContentBlock::Text {
                text: Self::WAKE_JOB_CONTINUE.to_string(),
            }],
            Uuid::new_v4(),
        );
    }
    /// Interrupt every running turn and record where each one stopped, right
    /// here, synchronously. This is the shutdown path.
    ///
    /// The daemon lives inside the GUI process, so closing the window during a
    /// turn used to mean: the worker never picks up another command, the
    /// process is simply gone, and the next launch opens a history whose last
    /// line is the agent's own unfinished sentence - which it then reads as
    /// "finished". A command through the worker channel cannot be trusted here
    /// (the runtime is on its way out at exactly that moment), so the main
    /// thread calls this after the event loop returns: cancel first so nothing
    /// further is written, then append the note.
    pub fn abort_running_turns(&self, reason: &str) -> Vec<Uuid> {
        let turns: Vec<(Uuid, CancellationToken)> = {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner
                .running
                .iter()
                .map(|(id, t)| (*id, t.cancel.clone()))
                .collect()
        };
        // The note goes FIRST so it stays the last word: cancelling lets the
        // loop still append the "(interrupted)" results of its parked calls,
        // and a note claiming "nothing after this line was written" must not be
        // followed by rows the cancelled turn itself produced.
        let store = self.store();
        for (id, _) in &turns {
            agent::append_break_note(&store, *id, reason);
        }
        for (_, cancel) in &turns {
            cancel.cancel();
        }
        // Then the work no turn was waiting on. A build or a subagent started
        // five minutes ago has no reason to outlive the window that asked for it,
        // and off Windows a child process is NOT killed with its parent — so this
        // is orphan prevention, not hygiene (see `JobRegistry::cancel_all`).
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .jobs
            .cancel_all(reason);
        turns.into_iter().map(|(id, _)| id).collect()
    }
    /// Deliver the user's answer to a parked `ask` call. False means the
    /// turn (or that question) is already gone — the UI then just clears
    /// its pending card.
    pub fn answer_ask(&self, session_id: Uuid, call_id: &str, answer: String) -> bool {
        let asks = {
            let inner = self.inner.lock().unwrap();
            match inner.running.get(&session_id) {
                Some(t) => t.asks.clone(),
                None => return false,
            }
        };
        let tx = asks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(call_id);
        match tx {
            Some(tx) => tx.send(answer).is_ok(),
            None => false,
        }
    }
    pub(super) fn sink_for(
        &self,
        session_id: Uuid,
    ) -> tokio::sync::mpsc::UnboundedSender<BusEvent> {
        let mut inner = self.inner.lock().unwrap();
        if let Some(tx) = inner.sinks.get(&session_id) {
            return tx.clone();
        }
        let bus = inner.bus.clone();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<BusEvent>();
        tokio::spawn(async move {
            while let Some(ev) = rx.recv().await {
                let _ = bus.send(ev);
            }
        });
        inner.sinks.insert(session_id, tx.clone());
        tx
    }
    /// Start one user turn to completion in the background; events flow on
    /// the bus. Errors surface before spawning (validation, already-running).
    /// (Synchronous by design: the stranded-queue continuation re-enters
    /// this fn from inside its own spawned task; an async fn would be a
    /// self-referential, non-Send future type.)
    pub fn spawn_turn(
        &self,
        session_id: Uuid,
        mut user_blocks: Vec<ContentBlock>,
        user_message_id: Uuid,
    ) -> Result<(), DaemonError> {
        // A screenshot arrives at native resolution. The fit happens here, at
        // the one place a user turn enters the core, so the byte budget is the
        // same for every client and the row that later turns replay is already
        // the small one.
        crate::image_fit::fit_blocks(&mut user_blocks);
        let has_content = user_blocks.iter().any(|b| match b {
            ContentBlock::Text { text } => !text.trim().is_empty(),
            ContentBlock::Thinking { .. } => false,
            ContentBlock::Image { .. } => true,
            ContentBlock::ToolCall { .. } => false,
        });
        if !has_content {
            return Err(DaemonError::Other(anyhow::anyhow!("empty prompt")));
        }
        // The person's own message entering the core: the list's order and
        // preview sort on this stamp, so the moment it lands is the moment.
        self.store().touch_activity(session_id).ok();
        self.launch_turn(session_id, user_blocks, user_message_id)
    }
    /// Run the model again over what the history ALREADY holds: no new user
    /// message, no new row. This is the composer's Retry — after a provider
    /// stream died, after Interrupt, or after a restart onto a session whose
    /// last row is a tool result that was never answered.
    ///
    /// Not a replay of a stored request: the prompt is rebuilt from the
    /// database, so the attempt sees the history the failed one saw (break
    /// notes excluded, `Store::list_model_messages`) plus whatever part of the
    /// answer landed — which is what makes the repeat CONTINUE from where the
    /// answer stopped instead of writing a second version of it.
    pub fn spawn_retry_turn(&self, session_id: Uuid) -> Result<(), DaemonError> {
        self.launch_turn(session_id, Vec::new(), Uuid::new_v4())
    }
    /// The half both entries share: claim the session's running slot, build the
    /// prompt, spawn the loop. An empty `user_blocks` means a retry, and the
    /// loop persists nothing for it (`agent::run_turn_inner`).
    fn launch_turn(
        &self,
        session_id: Uuid,
        user_blocks: Vec<ContentBlock>,
        user_message_id: Uuid,
    ) -> Result<(), DaemonError> {
        let store = self.store();
        let session = store
            .get_session(session_id)?
            .ok_or(DaemonError::SessionNotFound)?;
        if session.archived {
            return Err(DaemonError::Archived);
        }
        let client = Arc::new(self.client_for(session.provider_id)?);

        let cancel = CancellationToken::new();
        let queue: agent::SharedQueue = Default::default();
        let asks: agent::SharedAsks = Default::default();
        let gate = agent::PauseGate::new();
        {
            let mut inner = self.inner.lock().unwrap();
            if inner.running.contains_key(&session_id) {
                return Err(DaemonError::AlreadyRunning);
            }
            inner.running.insert(
                session_id,
                RunningTurn {
                    cancel: cancel.clone(),
                    queue: queue.clone(),
                    asks: asks.clone(),
                    gate: gate.clone(),
                },
            );
            // A turn is starting: whatever an Interrupt decided about waking
            // this session is decided no more — the person is back at the wheel,
            // and a job finishing after THIS turn may wake it again.
            inner.wake_suppressed.remove(&session_id);
        }

        let deps = self.deps();
        let events = self.sink_for(session_id);
        // The standing prompt carries nothing per-turn any more — the work list
        // rides at the END of the history (`todo::PLAN_NOTICE`) precisely so the
        // engine's prefix cache survives a turn boundary. Building it per turn is
        // still right: it re-reads `AGENTS.md`/memory/skills, whose edits then
        // reach the model at the next turn.
        let system_prompt = prompt::build_system_prompt(&session.cwd, session.id);
        // the sink lives for the process lifetime, so the guard can still
        // reach the bus when this turn task ends and releases the slot
        let guard = RunningGuard {
            inner: self.inner.clone(),
            session_id,
            events: events.clone(),
        };
        let daemon = self.clone();
        // The session as it was BEFORE the turn: its `provider_id` - whose entry
        // carries the context window - and its `cwd` are needed to re-measure
        // afterwards, and `run_turn` eats the original.
        let measured = session.clone();
        tokio::spawn(async move {
            // The scope is the release point: leaving it drops the guard, which
            // frees the running slot and emits `Idle` (in that order, see
            // `RunningGuard`). Anything below must happen after that.
            {
                let _guard = guard;
                agent::run_turn(
                    agent::TurnEnv {
                        deps,
                        client,
                        events: events.clone(),
                        cancel,
                        queue: queue.clone(),
                        asks,
                        gate,
                    },
                    session,
                    system_prompt,
                    user_blocks,
                    user_message_id,
                )
                .await;
                // stranded queue (turn errored / max-turns while input waited):
                // oh-my-pi drains stranded queued messages on settle — continue
                // the session with them instead of silently dropping user input.
                // (Same reason a manual compaction has to drain it: nothing in
                // that pass reads the queue either.)
                daemon.continue_with_queued(session_id, &queue);
            }
            // The context this turn actually left behind. The loop publishes a
            // measure on every iteration, but its last one predates the
            // assistant messages appended at the end, so without this the header
            // bar keeps showing where the turn STARTED until the next turn or a
            // manual fold — and that fill is what the user reads as "how much
            // room is left".
            if let Ok(b) = daemon.context_budget(&measured) {
                agent::emit(
                    &events,
                    session_id,
                    AgentEvent::ContextBudget {
                        est_tokens: b.est_tokens,
                        window: b.window,
                        threshold: b.threshold,
                    },
                );
            }
        });
        Ok(())
    }
    /// Drain whatever the user queued while this session's slot was held and
    /// continue the session with it. Neither a turn that ended early (error,
    /// max-turns) nor a manual compaction reads that queue itself, and
    /// silently dropping typed input is not an option.
    ///
    /// Call it while the guard still holds the slot: the continuation waits
    /// for the slot to free, because `spawn_turn` refuses a running session.
    pub(super) fn continue_with_queued(&self, session_id: Uuid, queue: &agent::SharedQueue) {
        let leftover: Vec<QueuedInput> = queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .items
            .drain(..)
            .collect();
        if leftover.is_empty() {
            return;
        }
        self.emit_queue_update(session_id, queue);
        let mut blocks = Vec::new();
        for it in leftover {
            blocks.extend(it.blocks);
        }
        // spawn_turn inside our own guard window hits AlreadyRunning by
        // design, so the continuation runs as its own task after the guard
        // drops (which is also where `Idle` is emitted, so it always precedes
        // the continuation's `TurnStart`).
        let daemon = self.clone();
        tokio::spawn(async move {
            for _ in 0..100 {
                if !daemon.is_running(session_id) {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            // spawn_turn is sync, so re-entering it from this task body does
            // not recurse into spawn_turn's own future
            if let Err(e) = daemon.spawn_turn(session_id, blocks, Uuid::new_v4()) {
                let sink = daemon.sink_for(session_id);
                crate::agent::emit(
                    &sink,
                    session_id,
                    AgentEvent::Error {
                        message: format!("could not continue with queued input: {e}"),
                    },
                );
            }
        });
    }
    /// Queue input for the running turn: steering delivers before the next
    /// model call, `follow_up` only when the model stops calling tools.
    /// Err(NotRunning) means the caller should start a turn instead.
    pub fn steer(&self, session_id: Uuid, input: QueuedInput) -> Result<(), DaemonError> {
        let (queue, gate) = {
            let mut inner = self.inner.lock().unwrap();
            let t = inner
                .running
                .get_mut(&session_id)
                .ok_or(DaemonError::NotRunning)?;
            t.queue
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .items
                .push_back(input);
            (t.queue.clone(), t.gate.clone())
        };
        // Steering is the person saying "keep going": as much a decision as
        // the message that started the turn.
        self.store().touch_activity(session_id).ok();
        self.emit_queue_update(session_id, &queue);
        // A queued message is the person saying "keep going": a held turn
        // resumes so the steer it just queued can be delivered. The hold is
        // released here, not left to the next gesture — the whole point of
        // steering through a pause is to continue. (The lock is already
        // dropped above; `emit_pause` takes it again for the sink, so the
        // gate must not be touched while it is held.)
        if gate.is_paused() {
            gate.resume();
            self.emit_pause(session_id, false);
        }
        Ok(())
    }
    /// Hold the session's running turn at its next boundary. Returns false
    /// when nothing is running — there is no turn to pause, and the caller
    /// should not pretend there is.
    pub fn pause_session(&self, session_id: Uuid) -> bool {
        let Some(gate) = self.running_gate(session_id) else {
            return false;
        };
        if !gate.is_paused() {
            gate.pause();
            self.emit_pause(session_id, true);
            // A hold is a decision the list should show: a paused session is
            // one the person left on purpose, not one that merely ran.
            self.store().touch_activity(session_id).ok();
        }
        true
    }
    /// Release the hold. False when nothing is running.
    pub fn resume_session(&self, session_id: Uuid) -> bool {
        let Some(gate) = self.running_gate(session_id) else {
            return false;
        };
        if gate.is_paused() {
            gate.resume();
            self.emit_pause(session_id, false);
        }
        true
    }
    /// Whether the session's running turn is held right now. False when
    /// nothing is running: an idle session is not paused, it is finished.
    pub fn is_paused(&self, session_id: Uuid) -> bool {
        let inner = self.inner.lock().unwrap();
        inner
            .running
            .get(&session_id)
            .is_some_and(|t| t.gate.is_paused())
    }
    /// The running turn's gate, cloned and the lock dropped — callers flip
    /// it and reach the bus (which takes the same lock) outside of it.
    fn running_gate(&self, session_id: Uuid) -> Option<agent::PauseGate> {
        let inner = self.inner.lock().unwrap();
        inner.running.get(&session_id).map(|t| t.gate.clone())
    }
    /// Tell the bus the hold changed, so the window's spinner becomes the
    /// pause mark (or back) without a re-open.
    fn emit_pause(&self, session_id: Uuid, paused: bool) {
        let sink = self.sink_for(session_id);
        crate::agent::emit(&sink, session_id, AgentEvent::PauseChanged { paused });
    }
    /// Pull one queued input back out (chip ✕ / editor restore).
    pub fn unqueue(&self, session_id: Uuid, id: Uuid) -> bool {
        let queue = {
            let inner = self.inner.lock().unwrap();
            let Some(t) = inner.running.get(&session_id) else {
                return false;
            };
            let mut q = t.queue.lock().unwrap_or_else(|e| e.into_inner());
            let before = q.items.len();
            q.items.retain(|it| it.id != id);
            let removed = q.items.len() != before;
            (removed, t.queue.clone())
        };
        let (removed, queue) = queue;
        if removed {
            self.emit_queue_update(session_id, &queue);
        }
        removed
    }
    fn emit_queue_update(&self, session_id: Uuid, queue: &agent::SharedQueue) {
        let (steering, follow_ups) = queue_snapshot(queue);
        let sink = self.sink_for(session_id);
        crate::agent::emit(
            &sink,
            session_id,
            AgentEvent::QueueUpdate {
                steering,
                follow_ups,
            },
        );
    }
}
