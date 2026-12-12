//! Folding a transcript: what the next request would cost, and the compact turn
//! that lowers it.
//!
//! The measurement and the fold are in one file on purpose: the bar in the header
//! and the threshold the loop compares against must be the SAME number, so the
//! estimator the GUI reads and the estimator that decides to fold cannot drift
//! apart into two opinions about one context.

use super::*;
use crate::compact;

impl Daemon {
    /// What the next request for this session would carry, measured with the
    /// turn loop's own builder and estimator, so the header bar is not a second
    /// opinion about the context (and shows the truth before any turn runs).
    pub fn context_budget(&self, session: &Session) -> Result<agent::ContextBudget, DaemonError> {
        let store = self.store();
        let system_prompt = prompt::build_system_prompt(&session.cwd, session.id);
        let context = agent::build_context(&store, session, &system_prompt)?;
        // The window is the model entry's, read now: editing it in settings moves
        // the bar and the fold threshold of every session on that model, at the
        // next measurement, without waiting for a turn.
        Ok(agent::AgentConfig::default().budget(
            store.model_context_window(session),
            self.context_tokens(&context).tokens,
        ))
    }
    /// The loop's own measurement of the next request: the engine's reported
    /// number where one exists, a byte estimate plus the tool schemas where
    /// nothing has answered yet. The bar and the compaction trigger read this
    /// same function, which is the only reason they cannot disagree.
    fn context_tokens(&self, context: &[crate::types::Message]) -> agent::ContextEstimate {
        agent::context_tokens(context, self.schema_tokens())
    }
    /// What the tool schemas cost: they ride on every request and the engine
    /// charges them, but they are not messages (`agent::schema_tokens`).
    fn schema_tokens(&self) -> u64 {
        let specs = self.inner.lock().unwrap().registry.specs();
        agent::schema_tokens(&specs)
    }
    /// Fold the history into one summary marker NOW instead of waiting for
    /// the token threshold — the manual counterpart of the automatic pass in
    /// `run_turn` (same `compact::compact`, so the same recent-tail budget).
    ///
    /// Fire-and-forget like a turn: results arrive as
    /// `CompactionStart`/`CompactionEnd` (or `Error`) on the bus and the
    /// `RunningGuard`'s `Idle` releases the session. The pass takes the
    /// session's running slot on purpose — a turn must not write messages
    /// under the summarizer's feet (it would fold a history that already
    /// moved), and that is also what makes `Interrupt` reach it.
    pub fn spawn_compaction(&self, session_id: Uuid) -> Result<(), DaemonError> {
        let store = self.store();
        let session = store
            .get_session(session_id)?
            .ok_or(DaemonError::SessionNotFound)?;
        if session.archived {
            return Err(DaemonError::Archived);
        }
        let client = Arc::new(self.client_for(session.provider_id)?);
        let system_prompt = prompt::build_system_prompt(&session.cwd, session.id);
        // The automatic pass names the threshold it crossed; name the size
        // this one is about to fold, so the chat row says something true.
        let est = self
            .context_tokens(&agent::build_context(&store, &session, &system_prompt)?)
            .tokens;

        let cancel = CancellationToken::new();
        let queue: agent::SharedQueue = Default::default();
        let asks: agent::SharedAsks = Default::default();
        // The fold is one request and parks nowhere: the gate exists so the
        // slot looks like every other, and a pause asked for mid-fold simply
        // lands on the next turn (in-flight work runs to completion).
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
        }

        let events = self.sink_for(session_id);
        let guard = RunningGuard {
            inner: self.inner.clone(),
            session_id,
            events: events.clone(),
        };
        let daemon = self.clone();
        tokio::spawn(async move {
            let _guard = guard;
            agent::emit(
                &events,
                session_id,
                AgentEvent::CompactionStart {
                    reason: format!("manual request · context ~{est} tokens"),
                },
            );
            let mut sess = session;
            match compact::compact(
                &store,
                &client,
                &mut sess,
                &AgentConfig::default(),
                &system_prompt,
                &events,
                &cancel,
            )
            .await
            {
                Ok(replaced) => {
                    // The marker the client may want to reveal: the newest
                    // one is what `build_context` replays.
                    let summary_message_id = store
                        .list_messages(session_id)
                        .ok()
                        .and_then(|ms| ms.into_iter().rfind(|m| m.is_compaction).map(|m| m.id))
                        .unwrap_or(Uuid::nil());
                    agent::emit(
                        &events,
                        session_id,
                        AgentEvent::CompactionEnd {
                            summary_message_id,
                            replaced_messages: replaced,
                        },
                    );
                    // The bar has to drop the moment the fold lands, not only
                    // after the next turn: re-measure the folded context.
                    if let Ok(b) = daemon.context_budget(&sess) {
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
                }
                // An empty fold is not a failure — `fold_boundary` found a
                // window too small to help (the GUI says so in its own words).
                Err(e) => agent::emit(
                    &events,
                    session_id,
                    AgentEvent::Error {
                        message: if cancel.is_cancelled() {
                            "compaction interrupted — history kept as is".to_string()
                        } else {
                            format!("compaction failed: {e:#}")
                        },
                    },
                ),
            }
            daemon.continue_with_queued(session_id, &queue);
        });
        Ok(())
    }
}
