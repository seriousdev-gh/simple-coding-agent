//! The command pump: the task between the window and the engine.
//!
//! One loop reads `UiCmd`, drives the daemon and forwards the daemon's bus. What
//! it may not do is wait for anything slow: a blocked arm stops every other
//! session's events from being forwarded, so the heavy operations leave for their
//! own task and come back over the `Done` channel (`queue`). Most arms below are
//! therefore a claim, a spawn and an answer — the work itself lives in `replies`.

use std::sync::Arc;

use harness_core::daemon::Daemon;
use harness_core::git;
use harness_core::types::*;
use uuid::Uuid;

use crate::app::{self, FileRow, UiCmd, UiMsg};
use crate::highlight;
use crate::lifecycle;
use crate::queue::{Done, ToUi, claim, free_ticket, run_off_pump};
use crate::relaunch::publish_running;
use crate::replies::{
    believable_window, measure_changes, refresh_providers, refresh_sessions, todo_items,
    unlock_if_idle, worktree_toast,
};

/// One syntect load per THEME, shared by the tasks that fill tabs. Behind a mutex
/// because that work runs off the pump now: the command loop can neither own it nor
/// wait for it.
///
/// TWO slots, because one for the whole process was the bug: the first theme seen
/// won, and the first theme seen is whichever the very first frame resolved —
/// `theme: "system"` on a light desktop answers `light`, and the settings page then
/// paints the window dark while the tabs kept the light palette. That palette's
/// default foreground is `#333` on this app's `#1b1b1b` page: 1.4:1, and every
/// identifier, argument list and plain line of code in a file tab or a diff was
/// there to be squinted at (measured in a screenshot of the live window,
/// 2026-12-04). A slot each means a request gets the palette of the theme it asked
/// for, whatever opened first.
type Highlighters = Arc<std::sync::Mutex<[Option<Arc<highlight::Highlighter>>; 2]>>;

fn highlighter(hl: &Highlighters, dark: bool) -> Arc<highlight::Highlighter> {
    let slot = usize::from(dark);
    if let Some(h) = hl.lock().unwrap()[slot].clone() {
        return h;
    }
    // Loaded outside the lock, as before: a cold syntect load is a few hundred ms
    // and the pump's tasks must not queue behind it. Two tasks asking for the same
    // theme at once can both load; the second one loses the slot and its copy is
    // dropped, which is a slower first frame, not a wrong colour.
    let h = Arc::new(highlight::Highlighter::load(dark));
    hl.lock().unwrap()[slot] = Some(h.clone());
    h
}

/// The Background panel's rows: what is running first, then the newest that
/// ended. A helper because two commands answer with it — reading the tab, and
/// stopping a job, whose row changed because of it.
fn background_rows(daemon: &Daemon, sid: Uuid) -> Vec<harness_core::jobs::JobView> {
    let mut rows = daemon.jobs().list(sid);
    // Key order, one key: running above ended, newest above oldest.
    rows.sort_by_key(|job| {
        (
            std::cmp::Reverse(job.running),
            std::cmp::Reverse(job.started),
        )
    });
    rows
}

/// Async command pump + event forwarder.
/// Open a session for the UI and report its context budget with it: the header
/// bar must tell the truth before the first turn runs.
/// The budget is measured while the session is still here - `ActiveInit::build`
/// consumes it.
async fn open_session(daemon: &Daemon, session: Session, out: &ToUi) {
    let budget = daemon.context_budget(&session).ok();
    let sid = session.id;
    out.send(UiMsg::SessionOpened(Box::new(
        app::ActiveInit::build(daemon, session).await,
    )));
    // The hold, if the turn this session shows was paused before the switch:
    // the bus event fires on the gesture, so an open carries the state that
    // already stands — the window must not paint a spinner over a paused turn.
    if daemon.is_paused(sid) {
        out.send(UiMsg::Event(BusEvent {
            session_id: sid,
            at: chrono::Utc::now(),
            payload: AgentEvent::PauseChanged { paused: true },
        }));
    }
    // How the session was left on screen, from the same store the transcript came
    // from. Unparsable means an older build wrote something else under the key:
    // the session simply opens as new, and the next change overwrites it.
    if let Ok(Some(raw)) = daemon.store().kv_get(sid, app::VIEW_KEY)
        && let Ok(view) = serde_json::from_str::<app::ViewState>(&raw)
    {
        out.send(UiMsg::ViewRestore { sid, view });
    }
    // The children of this session, back onto the `task` blocks that made them.
    // Their statuses streamed over the bus and are gone, so the roster carries
    // who they are and nothing more — an opened session that showed its children
    // as unopenable would be a dead end for the only copy of their work.
    if let Ok(kids) = daemon.store().subagent_children(sid)
        && !kids.is_empty()
    {
        out.send(UiMsg::SubagentRoster { sid, kids });
    }
    if let Some(b) = budget {
        out.send(UiMsg::ContextBudget { sid, budget: b });
    }
}

/// Everything the command loop carries between iterations: the daemon and the
/// reply channel, the state the arms read and write, and the caches that keep a
/// busy multi-session window from re-doing work it just did.
struct Worker {
    daemon: Daemon,
    out: ToUi,
    /// One syntect load per theme for the process, shared with the tasks that
    /// fill tabs: the loop can neither own it nor wait for it any more (see
    /// `highlighter`).
    hl: Highlighters,
    /// One ticket per heavy operation that must not run twice at once: creating
    /// one worktree path, archiving one session, probing one endpoint. The button
    /// stays on screen while the first run works, so the second click is a thing
    /// people do.
    busy: std::collections::HashMap<String, std::time::Instant>,
    /// When a session's Changes list was last asked for, and for WHICH choice. The
    /// panel re-asks at every turn boundary, so this keeps a busy multi-session
    /// window from measuring the same repository ten times a second — while a
    /// DIFFERENT choice always runs: the reader who picks another base wants an
    /// answer now, not one in four hundred milliseconds. See `UiCmd::Changes`.
    measured:
        std::collections::HashMap<Uuid, (harness_core::git::ChangesTarget, std::time::Instant)>,
    /// `todo` calls whose result still has to land: the panel refreshes when the
    /// agent edits the list, not only when its tab is clicked.
    todo_calls: Vec<String>,
    /// Child sessions open in a tab of their own: a lagged bus has to re-prime
    /// them too, or the tab keeps showing a transcript that stopped mid-sentence
    /// and the person reads a child as finished when it is still working.
    open_subagents: Vec<Uuid>,
    /// The session the window shows; published to the restart helper on change.
    active_sid: Option<Uuid>,
    /// What a task that ran off the pump hands back to this loop.
    done_tx: tokio::sync::mpsc::UnboundedSender<Done>,
}

pub(crate) async fn worker(
    daemon: Daemon,
    cmd_rx: tokio::sync::mpsc::UnboundedReceiver<UiCmd>,
    out: ToUi,
) {
    let (done_tx, done_rx) = tokio::sync::mpsc::unbounded_channel();
    Worker {
        daemon,
        out,
        hl: Arc::new(std::sync::Mutex::new([None, None])),
        busy: Default::default(),
        measured: Default::default(),
        todo_calls: Vec::new(),
        open_subagents: Vec::new(),
        active_sid: None,
        done_tx,
    }
    .run(cmd_rx, done_rx)
    .await;
}

impl Worker {
    /// The loop itself: three sources, one at a time. Everything an arm does is
    /// a method below; what stays here is the shape — take a message, serve it,
    /// measure what it held the loop for.
    async fn run(
        mut self,
        mut cmd_rx: tokio::sync::mpsc::UnboundedReceiver<UiCmd>,
        mut done_rx: tokio::sync::mpsc::UnboundedReceiver<Done>,
    ) {
        let mut bus = self.daemon.subscribe();
        // Publish an empty busy list before anything can ask: the file survives the
        // process that wrote it, and a restart must not be refused because of a turn
        // that ended when the previous instance died.
        // Declared before the first publish: the file now also says what the window
        // has open, and a helper double-clicked later reads that back.
        publish_running(&self.daemon, self.active_sid);
        // Prime the UI.
        refresh_sessions(&self.daemon, &self.out);
        refresh_providers(&self.daemon, &self.out);
        self.out
            .send(UiMsg::EditMode(self.daemon.edit_mode_hashline()));
        self.out.send(UiMsg::FoldAlgo(self.daemon.fold_algo()));
        self.out.send(UiMsg::Proxy(self.daemon.proxy_config()));

        loop {
            tokio::select! {
                // Follow-ups from the tasks that ran off the pump. The pump holds the
                // sender, so this arm never sees `None` and never spins.
                done = done_rx.recv() => {
                    match done {
                        Some(Done::Active(sid)) => {
                            self.active_sid = Some(sid);
                            // A session that became active off the pump is still the
                            // session the window shows.
                            publish_running(&self.daemon, self.active_sid);
                        }
                        Some(Done::Release(key)) => {
                            self.busy.remove(&key);
                        }
                        None => {}
                    }
                }
                cmd = cmd_rx.recv() => {
                    let Some(cmd) = cmd else { break };
                    // What this loop is about to do, by name and from when: a command
                    // that holds the loop is a click every other session waits
                    // behind, so a long one has to leave its name behind too.
                    let t_cmd = std::time::Instant::now();
                    let name: String = format!("{cmd:?}").chars().take(48).collect();
                    self.handle_cmd(cmd).await;
                    let held = t_cmd.elapsed();
                    if held > std::time::Duration::from_millis(100) {
                        lifecycle::perf(&format!(
                            "cmd {name} held the loop {} ms",
                            held.as_millis()
                        ));
                    }
                }
                ev = bus.recv() => {
                    match ev {
                        Ok(ev) => self.on_event(ev).await,
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                            self.reprime_after_lag().await;
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    }
                }
            }
        }
    }

    /// One command from the window. Small arms run here; an arm whose body is a
    /// whole operation — a git walk, a ticket, a task — is a method of its own, so
    /// this stays a table of WHAT runs, not HOW.
    async fn handle_cmd(&mut self, cmd: UiCmd) {
        match cmd {
            UiCmd::RefreshSessions => refresh_sessions(&self.daemon, &self.out),
            UiCmd::SetEditMode(on) => {
                self.daemon.set_edit_mode(on);
                self.out
                    .send(UiMsg::EditMode(self.daemon.edit_mode_hashline()));
            }
            UiCmd::SetFoldAlgo(algo) => {
                self.daemon.set_fold_algo(algo);
                self.out.send(UiMsg::FoldAlgo(self.daemon.fold_algo()));
            }
            UiCmd::SetProxy {
                enabled,
                host,
                port,
            } => {
                let cfg = harness_core::types::ProxyConfig {
                    enabled,
                    host,
                    port,
                };
                self.daemon.set_proxy_config(&cfg);
                self.out.send(UiMsg::Proxy(self.daemon.proxy_config()));
            }
            UiCmd::SearchSessions(q) => {
                let ids = self
                    .daemon
                    .store()
                    .search_session_ids(&q, 50)
                    .unwrap_or_default();
                self.out.send(UiMsg::SessionHits { query: q, ids });
            }
            UiCmd::RefreshProviders => refresh_providers(&self.daemon, &self.out),
            UiCmd::ProbeModels { base_url, api_key } => self.probe_models(base_url, api_key),
            UiCmd::CheckProvider(pid) => self.check_provider(pid),
            UiCmd::AddProvider {
                name,
                base_url,
                api_key,
                model,
                context_window,
                is_default,
            } => self.add_provider(name, base_url, api_key, model, context_window, is_default),
            UiCmd::UpdateProvider {
                id,
                name,
                base_url,
                api_key,
                model,
                context_window,
            } => {
                self.update_provider(id, name, base_url, api_key, model, context_window)
                    .await
            }
            UiCmd::SetDefaultProvider(id) => match self.daemon.store().set_default_provider(id) {
                Ok(()) => refresh_providers(&self.daemon, &self.out),
                Err(e) => self.out.send(UiMsg::Error(format!("default: {e}"))),
            },
            UiCmd::DeleteProvider(id) => {
                let _ = self.daemon.store().delete_provider(id);
                refresh_providers(&self.daemon, &self.out);
            }
            UiCmd::CreateSession {
                cwd,
                title,
                pair_id,
                branch,
                carry,
            } => self.create_session(cwd, title, pair_id, branch, carry),
            UiCmd::OpenSession { sid, clicked } => {
                // Where a slow open went: `queue` is how long the command
                // sat here while the loop was elsewhere, `read` is the
                // reading of the session itself. Always written for a
                // click, so a fast open is evidence too and silence is not
                // "fast". What the person waited after this line is the
                // window's own share, in `open sid=…`.
                let t0 = std::time::Instant::now();
                let queue = clicked.map(|at| t0.duration_since(at)).unwrap_or_default();
                match self.daemon.store().get_session(sid) {
                    Ok(Some(s)) => {
                        self.active_sid = Some(s.id);
                        // Published at once: a double-click on the helper
                        // between two turns must reopen THIS conversation,
                        // not the one that last happened to stream.
                        publish_running(&self.daemon, self.active_sid);
                        open_session(&self.daemon, s, &self.out).await;
                        if clicked.is_some() {
                            lifecycle::perf(&format!(
                                "read sid={sid} queue {} ms, read {} ms",
                                queue.as_millis(),
                                t0.elapsed().as_millis()
                            ));
                        }
                    }
                    Ok(None) => self.out.send(UiMsg::Error("session not found".into())),
                    Err(e) => self.out.send(UiMsg::Error(format!("{e:#}"))),
                }
            }
            UiCmd::SaveView { sid, view } => self.save_view(sid, view),
            UiCmd::OpenSubagent(child) => self.open_subagent(child).await,
            UiCmd::OpenSubagents { children, focus } => {
                self.open_subagent_tabs(children, focus).await
            }
            UiCmd::SetArchived { sid, archived } => self.set_archived(sid, archived),
            UiCmd::ArchiveWorktree { sid } => self.archive_worktree(sid),
            UiCmd::MoveSession { sid, cwd } => self.move_session(sid, cwd).await,
            UiCmd::RenameSession { sid, title } => match self.daemon.store().get_session(sid) {
                Ok(Some(mut s)) => {
                    s.title = title;
                    match self.daemon.store().update_session(&s) {
                        Ok(()) => refresh_sessions(&self.daemon, &self.out),
                        Err(e) => self.out.send(UiMsg::Error(format!("rename: {e}"))),
                    }
                }
                Ok(None) => self.out.send(UiMsg::Error("session not found".into())),
                Err(e) => self.out.send(UiMsg::Error(format!("rename: {e:#}"))),
            },
            UiCmd::SetModel { sid, pair_id } => match self.daemon.set_model(sid, pair_id) {
                Ok(s) => {
                    refresh_sessions(&self.daemon, &self.out);
                    open_session(&self.daemon, s, &self.out).await;
                }
                Err(e) => self.out.send(UiMsg::Error(format!("set model: {e}"))),
            },
            UiCmd::Prompt {
                sid,
                blocks,
                message_id,
            } => {
                if let Err(e) = self.daemon.spawn_turn(sid, blocks, message_id) {
                    self.out.send(UiMsg::Error(format!("{e}")));
                    // The composer locked the session on Send; a turn
                    // that never started produces no `Idle` to unlock it.
                    unlock_if_idle(&self.daemon, &self.out, sid);
                }
            }
            UiCmd::Rewind {
                sid,
                message_id,
                text,
            } => self.rewind(sid, message_id, text),
            UiCmd::Interrupt(sid) => {
                // The press has to land somewhere even when there is
                // nothing to cancel: no `Idle` is ever coming for a
                // session the daemon does not hold, and that is exactly
                // what the author saw - Interrupt pressed, the spinner
                // still spinning.
                self.daemon.interrupt(sid);
                unlock_if_idle(&self.daemon, &self.out, sid);
                // The row's spinner reads the same list the running slot
                // just changed, and so does the restart helper.
                refresh_sessions(&self.daemon, &self.out);
                publish_running(&self.daemon, self.active_sid);
            }
            UiCmd::CompactNow(sid) => {
                // Validation only: the pass runs in its own task and
                // reports on the bus, so the worker keeps forwarding
                // other sessions' events while the model summarizes.
                if let Err(e) = self.daemon.spawn_compaction(sid) {
                    // The UI locked the session optimistically on
                    // click — Idle is what unlocks it again.
                    self.out.send(UiMsg::Error(format!("compact: {e}")));
                    self.out.send(UiMsg::Event(BusEvent {
                        session_id: sid,
                        at: chrono::Utc::now(),
                        payload: AgentEvent::Idle,
                    }));
                }
            }
            UiCmd::RetryTurn(sid) => {
                // Repeat the request that died. NO new user message is
                // invented: the turn re-runs over what the history already
                // holds, which is exactly what a break left behind (an
                // answer that stopped mid-sentence, a tool result nobody
                // answered, a turn that never got past the first call).
                if let Err(e) = self.daemon.spawn_retry_turn(sid) {
                    // The UI locked the session optimistically on click —
                    // Idle is what unlocks it again.
                    self.out.send(UiMsg::Error(format!("retry: {e}")));
                    unlock_if_idle(&self.daemon, &self.out, sid);
                }
            }
            UiCmd::TailState(sid) => {
                // One indexed query, asked only at the boundaries where the
                // transcript stopped moving — never per frame. Its answer is
                // what decides whether the composer offers `retry`, so a
                // session reopened after a restart knows its own tail.
                let broken = self.daemon.store().tail_broken(sid).unwrap_or(false);
                self.out.send(UiMsg::TailState { sid, broken });
            }
            UiCmd::AnswerAsk {
                sid,
                call_id,
                answer,
            } => {
                // False = the turn/question already ended; the GUI
                // clears its card on the Idle/ToolCallEnd event anyway.
                let _ = self.daemon.answer_ask(sid, &call_id, answer);
            }
            UiCmd::Steer {
                sid,
                id,
                blocks,
                follow_up,
            } => {
                let input = harness_core::types::QueuedInput {
                    id,
                    follow_up,
                    blocks: blocks.clone(),
                };
                match self.daemon.steer(sid, input) {
                    Ok(()) => {}
                    // Enter (not Alt) while the session just went idle:
                    // the message was meant to run — start a turn.
                    Err(harness_core::daemon::DaemonError::NotRunning) if !follow_up => {
                        if let Err(e) = self.daemon.spawn_turn(sid, blocks, id) {
                            self.out.send(UiMsg::Error(format!("{e}")));
                            // the same optimistic lock as a plain prompt
                            unlock_if_idle(&self.daemon, &self.out, sid);
                        }
                    }
                    Err(e) => self.out.send(UiMsg::Error(format!("{e}"))),
                }
            }
            UiCmd::Unqueue { sid, id } => {
                self.daemon.unqueue(sid, id);
            }
            UiCmd::SetPaused { sid, paused } => {
                // A turn that ended between the click and the pump
                // makes this a no-op: the hold belongs to a running
                // turn, and there is none. The window learns the state
                // from the bus event either way.
                if paused {
                    self.daemon.pause_session(sid);
                } else {
                    self.daemon.resume_session(sid);
                }
            }
            UiCmd::Files { sid, path } => self.list_files(sid, path),
            UiCmd::FileContent { sid, path, dark } => self.file_content(sid, path, dark),
            // Three panel commands, three `git` calls — and until now
            // the pump paid for them. This window wrote about itself at
            // 20:01:31: `cmd GitHead(…) held the loop 363 ms`, in the
            // middle of an open; while it ran, no other session's click
            // and no bus event was served. A process spawn costs what it
            // costs (22 ms in a shell, an order of magnitude more from a
            // window with no console), so it now runs as its own task and
            // answers on the channel, as Changes and the file tabs do.
            UiCmd::GitLog(sid) => {
                let (d, out) = (self.daemon.clone(), self.out.clone());
                tokio::spawn(async move {
                    if let Ok(Some(s)) = d.store().get_session(sid) {
                        match git::log(&s.cwd, 60, 0).await {
                            Ok(c) => out.send(UiMsg::GitLog { sid, commits: c }),
                            // The reason belongs to the panel that shows the
                            // list: an empty commit dropdown must say whether
                            // git refused it, and a five-second toast is not
                            // that sentence — it is gone before it is read.
                            Err(e) => out.send(UiMsg::GitLogFailed {
                                sid,
                                why: format!("git log: {e:#}"),
                            }),
                        }
                    }
                });
            }
            UiCmd::GitHead(sid) => {
                let (d, out) = (self.daemon.clone(), self.out.clone());
                tokio::spawn(async move {
                    if let Ok(Some(s)) = d.store().get_session(sid) {
                        // "not a repository" is a normal answer here, not
                        // an error: the chip disappears, no nagging.
                        out.send(UiMsg::GitHead {
                            sid,
                            head: git::head_ref(&s.cwd).await,
                        });
                    }
                });
            }
            UiCmd::Branches(sid) => {
                let (d, out) = (self.daemon.clone(), self.out.clone());
                tokio::spawn(async move {
                    if let Ok(Some(s)) = d.store().get_session(sid) {
                        let branches = git::branches(&s.cwd).await;
                        out.send(UiMsg::Branches { sid, branches });
                    }
                });
            }
            UiCmd::Changes { sid, target } => self.changes_request(sid, target),
            UiCmd::CreateWorktree {
                sid,
                branch,
                carry,
                relocate,
            } => self.create_worktree(sid, branch, carry, relocate),
            UiCmd::ChangesFile {
                sid,
                cmp,
                path,
                dark,
            } => self.changes_file(sid, cmp, path, dark),
            UiCmd::DumpSession(sid) => self.dump_session(sid),
            UiCmd::Subagents(sid) => {
                // Disk for everything a child IS (it was created, it
                // wrote this much, its spawner recorded how it ended),
                // then the one fact disk cannot hold: whether THIS
                // process has a turn in flight for it right now.
                match self.daemon.store().subagent_roster(sid) {
                    Ok(rows) => {
                        let rows: Vec<app::SubagentEntry> = rows
                            .into_iter()
                            .map(|info| {
                                let running = self.daemon.is_running(info.id);
                                app::SubagentEntry { info, running }
                            })
                            .collect();
                        self.out.send(UiMsg::Subagents { sid, rows });
                    }
                    Err(e) => self.out.send(UiMsg::SubagentsFailed {
                        sid,
                        note: format!("subagents: {e:#}"),
                    }),
                }
            }
            UiCmd::Background(sid) => {
                // No store read, and no cache either: the registry holds
                // every row this process has, and what it says now is the
                // truth now. A job from a previous launch is not brought
                // back — only the notice it wrote stays, where it was
                // written.
                self.out.send(UiMsg::Background {
                    sid,
                    rows: background_rows(&self.daemon, sid),
                });
            }
            UiCmd::KillJob { sid, id } => {
                // The registry's own sentence is the toast, and the rows
                // are re-read with it: the panel must show what stopping
                // produced, not what it hoped to see.
                let note = match self.daemon.jobs().kill(sid, &id) {
                    Ok(s) => s,
                    Err(e) => e,
                };
                self.out.send(UiMsg::Toast(note));
                self.out.send(UiMsg::Background {
                    sid,
                    rows: background_rows(&self.daemon, sid),
                });
            }
            UiCmd::RefreshChat(sid) => {
                // The same windowed read and the same mapping an open
                // performs, so a row a background job wrote by itself is
                // rendered exactly like the rows around it.
                let msgs = self
                    .daemon
                    .store()
                    .list_window_messages(sid)
                    .map(|all| app::map_history(harness_core::compact::fold_window(all)))
                    .unwrap_or_default();
                self.out.send(UiMsg::ChatRows { sid, msgs });
            }
            UiCmd::Todo(sid) => {
                self.out.send(UiMsg::Todo {
                    sid,
                    items: todo_items(&self.daemon, sid),
                });
            }
        }
    }

    /// A bus event reached the pump: the window gets it first, and then the
    /// work its shape implies.
    ///
    /// turn boundaries change the list two ways: recency
    /// order (the user's message is stored before `TurnStart`,
    /// so the session it was written into moves to the top)
    /// and the per-row running spinner — refetch the rows.
    /// `Idle` is what actually stops a spinner: the daemon emits it when
    /// the running slot is released, while `TurnEnd` still lands inside
    /// the turn window — a refresh there reads running=true and the
    /// row keeps spinning until the next turn or a manual reload.
    async fn on_event(&mut self, ev: BusEvent) {
        let boundary = matches!(
            ev.payload,
            AgentEvent::TurnStart { .. } | AgentEvent::TurnEnd { .. } | AgentEvent::Idle
        );
        let ev_sid = ev.session_id;
        let turn_over = matches!(ev.payload, AgentEvent::Idle);
        // The work list changes mid-turn, and the panel used to
        // be read only when its tab was clicked: a person
        // watching the plan saw a stale one and trusted it.
        // Refresh when a `todo` result lands and once at Idle.
        let todo_landed = match &ev.payload {
            AgentEvent::ToolCallBegin { call_id, name, .. } => {
                if name == "todo" {
                    self.todo_calls.push(call_id.clone());
                }
                false
            }
            AgentEvent::ToolCallEnd { call_id, .. } => {
                match self.todo_calls.iter().position(|c| c == call_id) {
                    Some(p) => {
                        self.todo_calls.remove(p);
                        true
                    }
                    None => false,
                }
            }
            AgentEvent::Idle => true,
            _ => false,
        };
        let todo_sid = ev_sid;
        self.out.send(UiMsg::Event(ev));
        if boundary {
            refresh_sessions(&self.daemon, &self.out);
            // The same moment the list learns who is running is the
            // moment the restart helper has to learn it too.
            publish_running(&self.daemon, self.active_sid);
        }
        if todo_landed {
            self.out.send(UiMsg::Todo {
                sid: todo_sid,
                items: todo_items(&self.daemon, todo_sid),
            });
        }
        if turn_over {
            // The loop's last measurement predates the final
            // assistant message, so the bar would end a turn a
            // little optimistic. Re-measure once, from the store.
            if let Ok(Some(s)) = self.daemon.store().get_session(ev_sid)
                && let Ok(b) = self.daemon.context_budget(&s)
            {
                self.out.send(UiMsg::ContextBudget {
                    sid: ev_sid,
                    budget: b,
                });
            }
        }
    }

    /// Events were dropped: silently missing deltas would
    /// leave the chat wrong mid-sentence. Re-prime the
    /// active session from the store (SessionOpened
    /// refreshes history in place, keeping the draft).
    /// The rows need the same treatment: a dropped `Idle`
    /// is exactly a spinner that never stops, and the
    /// re-primed session does not touch the list.
    async fn reprime_after_lag(&mut self) {
        refresh_sessions(&self.daemon, &self.out);
        // A dropped `Idle` would leave the published busy list wrong,
        // and a wrong "busy" is a restart refused for nothing.
        publish_running(&self.daemon, self.active_sid);
        if let Some(sid) = self.active_sid
            && let Ok(Some(s)) = self.daemon.store().get_session(sid)
        {
            open_session(&self.daemon, s, &self.out).await;
        }
        for child in self.open_subagents.clone() {
            let Ok(Some(s)) = self.daemon.store().get_session(child) else {
                continue;
            };
            let agent = self
                .daemon
                .store()
                .kv_get(child, harness_core::subagent::KV_AGENT)
                .ok()
                .flatten()
                .unwrap_or_else(|| "worker".to_string());
            let init = app::ActiveInit::build(&self.daemon, s).await;
            self.out.send(UiMsg::SubagentOpened(Box::new(init), agent));
        }
    }

    // providers

    /// An endpoint that does not answer costs its whole timeout
    /// here: 2 379 ms measured, in which no click and no event of
    /// any session was served. One probe per endpoint at a time;
    /// the answer names the endpoint it came from, because the
    /// form may hold a different URL by the time this finishes and
    /// a model list for a question nobody is asking must not fill
    /// the form. The answer now carries the refusal as well:
    /// `probing` is only ever cleared by this message, so sending
    /// the error to the toast queue left the button showing "…"
    /// for the rest of the process.
    fn probe_models(&mut self, base_url: String, api_key: Option<String>) {
        let key = format!("probe:{base_url}");
        let Some(ticket) = claim(&mut self.busy, key.clone(), &self.done_tx) else {
            return;
        };
        let (d, out) = (self.daemon.clone(), self.out.clone());
        run_off_pump(ticket, async move {
            let (models, why) = match d.list_models_at(&base_url, api_key).await {
                Ok(ms) => (ms, None),
                Err(e) => (Vec::new(), Some(format!("{e}"))),
            };
            out.send(UiMsg::Probed {
                base_url,
                models,
                why,
            });
        });
    }

    /// The same endpoint and the same timeout, and this button's
    /// entire answer is a toast — so it has no business holding
    /// the loop for 2 468 ms. A second click while one runs is
    /// refused instead of queued: it would only produce another
    /// toast about the same provider.
    fn check_provider(&mut self, pid: Uuid) {
        let key = format!("check:{pid}");
        let Some(ticket) = claim(&mut self.busy, key, &self.done_tx) else {
            self.out
                .send(UiMsg::Toast("provider check already running".into()));
            return;
        };
        let (d, out) = (self.daemon.clone(), self.out.clone());
        run_off_pump(ticket, async move {
            let t0 = std::time::Instant::now();
            match d.list_models(pid).await {
                Ok(ms) => out.send(UiMsg::Toast(format!(
                    "{} models · {:.0} ms",
                    ms.len(),
                    t0.elapsed().as_secs_f64() * 1000.0
                ))),
                Err(e) => out.send(UiMsg::Error(format!("provider unreachable: {e}"))),
            }
        });
    }

    /// The number goes into the row exactly as the field
    /// showed it, or the save is refused with a reason. It
    /// is not clamped: every session this entry serves is
    /// measured against it from now on, so a typo in the
    /// field has to stay a visible mistake rather than
    /// become a small window nobody chose.
    fn add_provider(
        &mut self,
        name: String,
        base_url: String,
        api_key: Option<String>,
        model: String,
        context_window: u64,
        is_default: bool,
    ) {
        match believable_window(context_window) {
            Err(e) => self.out.send(UiMsg::Error(e)),
            Ok(context_window) => {
                let p = Provider {
                    id: Uuid::new_v4(),
                    name,
                    base_url: base_url.trim_end_matches('/').to_string(),
                    api_key: api_key.filter(|k| !k.trim().is_empty()),
                    model,
                    context_window,
                    is_default,
                    created_at: chrono::Utc::now(),
                };
                match self.daemon.store().add_provider(&p) {
                    Ok(()) => refresh_providers(&self.daemon, &self.out),
                    Err(e) => self.out.send(UiMsg::Error(format!("add model entry: {e}"))),
                }
            }
        }
    }

    /// Saving the entry is the ONLY way this number
    /// changes: no turn, restart or fetch rewrites it
    /// behind the form.
    async fn update_provider(
        &mut self,
        id: Uuid,
        name: String,
        base_url: String,
        api_key: Option<String>,
        model: String,
        context_window: u64,
    ) {
        match (
            believable_window(context_window),
            self.daemon.store().get_provider(id),
        ) {
            (Ok(context_window), Ok(Some(mut p))) => {
                p.name = name;
                p.base_url = base_url.trim_end_matches('/').to_string();
                p.api_key = api_key.filter(|k| !k.trim().is_empty());
                p.model = model;
                p.context_window = context_window;
                match self.daemon.store().update_provider(&p) {
                    Ok(()) => {
                        // A session's `model` is a COPY of this
                        // entry's, and the copy is what `agent`
                        // sends — so an entry that moves without
                        // this leaves every session on it running
                        // the model the entry used to name, while
                        // the footer prints the copy and the
                        // dropdown beside it prints the entry.
                        let _ = self.daemon.store().sync_sessions_model(id, &p.model);
                        refresh_providers(&self.daemon, &self.out);
                        // and the open window prints the copy too
                        if let Some(sid) = self.active_sid
                            && let Ok(Some(s)) = self.daemon.store().get_session(sid)
                            && s.provider_id == id
                        {
                            open_session(&self.daemon, s, &self.out).await;
                        }
                    }
                    Err(e) => self.out.send(UiMsg::Error(format!("save: {e}"))),
                }
            }
            (Err(e), _) => self.out.send(UiMsg::Error(e)),
            (_, Ok(None)) => self.out.send(UiMsg::Error("entry not found".into())),
            (_, Err(e)) => self.out.send(UiMsg::Error(format!("{e:#}"))),
        }
    }

    // sessions

    /// Making a worktree is git laying out a checkout: 256…869 ms
    /// measured here, and every session in the window waited
    /// behind it. One ticket per (directory, branch): the dialog
    /// stays on screen while the first run works, so clicking
    /// again is a thing people do, and the second click must not
    /// start a second `git worktree add` for the path the first is
    /// already making.
    fn create_session(
        &mut self,
        cwd: String,
        title: String,
        pair_id: Option<Uuid>,
        branch: String,
        carry: bool,
    ) {
        let key = (!branch.trim().is_empty()).then(|| format!("worktree:{cwd}:{}", branch.trim()));
        let ticket = key.map(|k| claim(&mut self.busy, k, &self.done_tx));
        if let Some(None) = ticket {
            self.out.send(UiMsg::Error(format!(
                "worktree {} is already being created",
                branch.trim()
            )));
            return;
        }
        // Only a branch costs anything here, so this ticket may
        // legitimately not exist — the road still wants one.
        let ticket = ticket
            .flatten()
            .unwrap_or_else(|| free_ticket(&self.done_tx));
        let (d, out, done) = (self.daemon.clone(), self.out.clone(), self.done_tx.clone());
        run_off_pump(ticket, async move {
            // A requested branch becomes a worktree BEFORE the
            // session exists: the session is then born inside the
            // directory instead of being moved under it afterwards.
            let branch = branch.trim().to_string();
            let mut cwd = (!cwd.trim().is_empty()).then_some(cwd);
            let mut ok = true;
            if !branch.is_empty() {
                match cwd.clone() {
                    None => {
                        out.send(UiMsg::Error(
                            "a worktree needs a project directory — pick one first".into(),
                        ));
                        ok = false;
                    }
                    Some(dir) => match git::create_worktree(&dir, &branch, carry).await {
                        Ok(w) => {
                            out.send(UiMsg::Toast(worktree_toast(&w, false)));
                            cwd = Some(w.path.to_string_lossy().into_owned());
                        }
                        Err(e) => {
                            out.send(UiMsg::Error(format!("worktree: {e:#}")));
                            ok = false;
                        }
                    },
                }
            }
            if ok {
                let title = (!title.trim().is_empty()).then_some(title);
                match d.create_session(cwd, title, pair_id).await {
                    Ok(s) => {
                        let _ = done.send(Done::Active(s.id));
                        refresh_sessions(&d, &out);
                        open_session(&d, s, &out).await;
                    }
                    Err(e) => out.send(UiMsg::Error(format!("create session: {e}"))),
                }
            }
        });
    }

    /// One upsert of a few paths, inline like the other small
    /// writes: this is not a git question, and the pump is not
    /// to be held for a value the UI already computed. A
    /// failure is a line in the lifecycle log, not a red line
    /// in the window: the view is a convenience, and the next
    /// change tries again by itself.
    fn save_view(&mut self, sid: Uuid, view: app::ViewState) {
        match serde_json::to_string(&view) {
            Ok(json) => {
                if let Err(e) = self.daemon.store().kv_set(sid, app::VIEW_KEY, &json) {
                    lifecycle::perf(&format!("save view sid={sid}: {e:#}"));
                }
            }
            Err(e) => lifecycle::perf(&format!("save view sid={sid}: {e}")),
        }
        // Which children's tabs the window is showing comes out of
        // the same value: those transcripts are the ones to re-prime
        // when the event bus drops an event (a lost `Idle` is a
        // spinner that never stops). Derived here rather than
        // tracked by open/close commands, because this write happens
        // whenever the tabs change — including the tab the person has
        // just closed, which no command announced and which would
        // otherwise come back on its own.
        self.open_subagents = view
            .tabs
            .iter()
            .filter_map(|t| match t {
                app::TabSpec::Subagent { child } => Some(*child),
                _ => None,
            })
            .collect();
    }

    /// The child is read in a TAB beside the parent, so the
    /// active session, its panels and its draft stay where they
    /// are — which is the whole reason this is not OpenSession.
    async fn open_subagent(&mut self, child: Uuid) {
        match self.daemon.store().get_session(child) {
            Ok(Some(s)) => {
                if !self.open_subagents.contains(&child) {
                    self.open_subagents.push(child);
                }
                let agent = self
                    .daemon
                    .store()
                    .kv_get(child, harness_core::subagent::KV_AGENT)
                    .ok()
                    .flatten()
                    .unwrap_or_else(|| "worker".to_string());
                let init = app::ActiveInit::build(&self.daemon, s).await;
                self.out.send(UiMsg::SubagentOpened(Box::new(init), agent));
            }
            Ok(None) => self
                .out
                .send(UiMsg::Error("subagent session not found".into())),
            Err(e) => self.out.send(UiMsg::Error(format!("subagent: {e:#}"))),
        }
    }

    /// The remembered children of a session being reopened, in
    /// one batch: order and focus survive because the reply is
    /// one message, not one per tab. The list also replaces the
    /// worker's record of open children — this is the window
    /// saying what its tabs are, and an empty list means the
    /// session came back with no child tabs at all.
    async fn open_subagent_tabs(&mut self, children: Vec<Uuid>, focus: Option<Uuid>) {
        self.open_subagents = children.clone();
        let mut rows: Vec<(app::ActiveInit, String)> = Vec::with_capacity(children.len());
        for child in children {
            let Ok(Some(s)) = self.daemon.store().get_session(child) else {
                // Deleted or archived since it was remembered: the
                // tab is skipped rather than invented, and the tab
                // index the window remembers is clamped over it.
                continue;
            };
            let agent = self
                .daemon
                .store()
                .kv_get(child, harness_core::subagent::KV_AGENT)
                .ok()
                .flatten()
                .unwrap_or_else(|| "worker".to_string());
            rows.push((app::ActiveInit::build(&self.daemon, s).await, agent));
        }
        self.out.send(UiMsg::SubagentsOpened { rows, focus });
    }

    /// Deleting a session is archiving it, so a delete that lands
    /// on a RUNNING session stops that turn first: the row is
    /// leaving the active list, and a turn still appending to it
    /// after that would write into a history the person believes
    /// closed. Restoring needs no such stop.
    fn set_archived(&mut self, sid: Uuid, archived: bool) {
        if archived {
            self.daemon.interrupt(sid);
        }
        match self.daemon.store().get_session(sid).ok().flatten() {
            Some(mut s) if s.archived != archived => {
                s.archived = archived;
                match self.daemon.store().update_session(&s) {
                    Ok(()) => self.out.send(UiMsg::Toast(
                        if archived {
                            "session deleted — restore it from the deleted list"
                        } else {
                            "session restored"
                        }
                        .into(),
                    )),
                    Err(e) => self.out.send(UiMsg::Error(format!("failed: {e}"))),
                }
            }
            // Already in the state asked for, or gone: nothing to
            // write, and no error over a request already satisfied.
            _ => {}
        }
        refresh_sessions(&self.daemon, &self.out);
    }

    /// Deleting a checkout is git walking it: 119…125 ms measured
    /// here, and worse on a dirty tree. One ticket per session: a
    /// second click on the confirmation would run a second
    /// `git worktree remove` over a directory the first is already
    /// erasing.
    fn archive_worktree(&mut self, sid: Uuid) {
        let key = format!("archive:{sid}");
        let Some(ticket) = claim(&mut self.busy, key, &self.done_tx) else {
            self.out.send(UiMsg::Error(
                "that worktree is already being deleted".into(),
            ));
            return;
        };
        let (d, out) = (self.daemon.clone(), self.out.clone());
        run_off_pump(ticket, async move {
            // The one command here that deletes a directory, so it
            // re-reads the session instead of trusting what the row
            // showed a moment ago: a session that is not sitting in a
            // linked worktree has nothing of its own to remove, and
            // gets an honest refusal rather than a deleted checkout.
            let Some(s) = d.store().get_session(sid).ok().flatten() else {
                out.send(UiMsg::Error("session not found".into()));
                return;
            };
            let Some(w) = git::linked_worktree(&s.cwd) else {
                out.send(UiMsg::Error(format!(
                    "{} is not a git worktree — nothing was removed",
                    s.cwd
                )));
                return;
            };
            // Stopping the turn comes first: an agent mid-edit would be
            // writing into a directory that is going away under it.
            d.interrupt(sid);
            if let Err(e) = git::remove_worktree(&w.main, &w.path).await {
                // The session is left active on purpose: history and
                // directory stay in the state the reader can still see,
                // rather than half-finished in two places.
                out.send(UiMsg::Error(format!("remove worktree: {e:#}")));
                return;
            }
            let mut done = s.clone();
            done.archived = true;
            if let Err(e) = d.store().update_session(&done) {
                out.send(UiMsg::Error(format!(
                    "worktree removed, but the session was NOT deleted: {e}"
                )));
                refresh_sessions(&d, &out);
                return;
            }
            let kept = w
                .branch
                .map(|b| format!(", branch {b} kept"))
                .unwrap_or_default();
            let name = w
                .path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| w.path.display().to_string());
            out.send(UiMsg::Toast(format!(
                "worktree {name} removed{kept}; session deleted"
            )));
            refresh_sessions(&d, &out);
        });
    }

    /// Absolute or nothing: a relative path would resolve
    /// against the directory this process was started in, which
    /// is not the one the person is pointing at in the dialog.
    async fn move_session(&mut self, sid: Uuid, cwd: String) {
        let Some(s) = self.daemon.store().get_session(sid).ok().flatten() else {
            self.out.send(UiMsg::Error("session not found".into()));
            return;
        };
        let raw = cwd.trim();
        let target = std::path::PathBuf::from(raw);
        if !target.is_absolute() {
            self.out
                .send(UiMsg::Error(format!("not a directory: {raw}")));
            return;
        }
        match std::fs::metadata(&target) {
            Ok(m) if m.is_dir() => {}
            Ok(_) => {
                self.out
                    .send(UiMsg::Error(format!("that path is a file: {raw}")));
                return;
            }
            Err(e) => {
                self.out
                    .send(UiMsg::Error(format!("cannot open {raw}: {e}")));
                return;
            }
        }
        let to = git::normalize_separators(&target)
            .to_string_lossy()
            .into_owned();
        if std::path::Path::new(&s.cwd) == target.as_path() {
            self.out
                .send(UiMsg::Toast("this session already works here".into()));
            return;
        }
        let mut moved = s.clone();
        moved.cwd = to.clone();
        // The row first, then the reopen: `set_session_cwd` is the
        // only write that carries a directory, and writing it is
        // the difference between a move and a look (see store.rs).
        if let Err(e) = self.daemon.store().set_session_cwd(sid, &to) {
            self.out.send(UiMsg::Error(format!("move session: {e}")));
            return;
        }
        // The branch chip follows HEAD of wherever the session now
        // works, so the toast says what the move did to it —
        // including when there is no branch to name.
        let head = match git::checkout_head(&to) {
            git::CheckoutHead::Branch(b) => format!(" · branch {b}"),
            git::CheckoutHead::Detached => " · detached HEAD".into(),
            git::CheckoutHead::NotGit => " · not a git checkout".into(),
        };
        self.out
            .send(UiMsg::Toast(format!("session moved to {to}{head}")));
        refresh_sessions(&self.daemon, &self.out);
        open_session(&self.daemon, moved, &self.out).await;
    }

    /// stop the running turn first, then wait for it to
    /// settle: a turn still writing between truncate
    /// and spawn would re-branch the deleted tail.
    fn rewind(&mut self, sid: Uuid, message_id: Uuid, text: String) {
        let store = self.daemon.store();
        let target = match store.message_by_id(message_id) {
            Ok(Some(m)) if m.session_id == sid && matches!(m.role, Role::User) => Some(m),
            Ok(Some(_)) => {
                self.out.send(UiMsg::Error(
                    "rewind: not a user message of this session".into(),
                ));
                None
            }
            Ok(None) => {
                self.out
                    .send(UiMsg::Error("rewind: message no longer exists".into()));
                None
            }
            Err(e) => {
                self.out.send(UiMsg::Error(format!("rewind: {e}")));
                None
            }
        };
        if let Some(m) = target {
            if self.daemon.is_running(sid) {
                self.daemon.interrupt(sid);
                for _ in 0..60 {
                    if !self.daemon.is_running(sid) {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
            }
            // on failure the GUI's optimistic "running" must be
            // cleared — Idle is what unfreezes the chat rows
            let fail = |e: String| {
                self.out.send(UiMsg::Error(e));
                self.out.send(UiMsg::Event(BusEvent {
                    session_id: sid,
                    at: chrono::Utc::now(),
                    payload: AgentEvent::Idle,
                }));
            };
            // Rewind first, then re-run: the truncated rows are
            // gone whether or not the turn can start. Each call's
            // error is a String by the time it lands here, so
            // edition 2024's earlier drop of the scrutinee has
            // nothing to reorder — the chain stays a chain.
            if let Err(e) = store.truncate_messages_from(sid, m.seq) {
                fail(format!("rewind: {e}"));
            } else if let Err(e) =
                self.daemon
                    .spawn_turn(sid, vec![ContentBlock::Text { text }], uuid::Uuid::new_v4())
            {
                fail(format!("rewind: {e}"));
            }
        }
    }

    // files and panels

    /// The ROOT listing IS the tree's re-read — every refresh
    /// clears the cache and asks for it again — so the git
    /// status that paints the rows gray rides along with it:
    /// one `git status` per re-read, spawned off the pump and
    /// answering on the channel, never a walk of the ignored
    /// build trees (git reports them at directory granularity,
    /// `--ignored=matching`). A directory that is no repository
    /// answers empty: every row keeps its normal colour.
    fn list_files(&mut self, sid: Uuid, path: String) {
        if path.is_empty() {
            let (d, out) = (self.daemon.clone(), self.out.clone());
            tokio::spawn(async move {
                let outside = match d.store().get_session(sid) {
                    Ok(Some(s)) => git::outside_git(&s.cwd).await.unwrap_or_default(),
                    _ => Default::default(),
                };
                out.send(UiMsg::GitOutside {
                    sid,
                    untracked: outside.untracked,
                    ignored: outside.ignored,
                });
            });
        }
        // A directory listing held the click loop: this window
        // wrote `cmd Files { sid: 608ad5f2-… } held the loop
        // 202 ms` at 20:35:49, on an open whose reading cost
        // 10 ms. `read_dir` plus a stat per entry is blocking
        // work, so it belongs on the blocking pool — the tree
        // fills in a moment later and nothing waits behind it.
        let (d, out) = (self.daemon.clone(), self.out.clone());
        let _handle = tokio::task::spawn_blocking(move || {
            let r = (|| -> anyhow::Result<Vec<FileRow>> {
                let s = d
                    .store()
                    .get_session(sid)?
                    .ok_or_else(|| anyhow::anyhow!("no session"))?;
                let ctx = harness_core::tools::ToolCtx::new(&s.cwd);
                let target = ctx.resolve(&path)?;
                let mut rows = Vec::new();
                for e in std::fs::read_dir(&target)? {
                    let e = e?;
                    rows.push(FileRow {
                        name: e.file_name().to_string_lossy().to_string(),
                        // The directory entry already knows its
                        // type; `e.path().is_dir()` would ask the
                        // disk again, once per entry, which is
                        // what made this listing 202 ms here.
                        is_dir: e.file_type().map(|t| t.is_dir()).unwrap_or(false),
                    });
                }
                rows.sort_by(|a, b| {
                    b.is_dir
                        .cmp(&a.is_dir)
                        .then(a.name.to_lowercase().cmp(&b.name.to_lowercase()))
                });
                Ok(rows)
            })();
            match r {
                Ok(rows) => out.send(UiMsg::Files { sid, path, rows }),
                // FilesFailed keeps the tree from re-requesting
                // a dead path every frame (12.5 attempts/second).
                Err(_) => {
                    out.send(UiMsg::FilesFailed(path));
                }
            }
        });
    }

    /// Read AND highlighted off the pump. This arm awaited its
    /// blocking task inline, so one file tab held the single
    /// command loop: syntect measured 664 ms on a 10 601-line
    /// file of this repository, and for that time no click, no
    /// bus event and no panel refresh of any other session was
    /// served — which is what "some sessions take a while to
    /// open after the click" was.
    fn file_content(&mut self, sid: Uuid, path: String, dark: bool) {
        let (d, out, hl) = (self.daemon.clone(), self.out.clone(), self.hl.clone());
        // The handle is dropped at the end of the arm: the task
        // answers on the channel, nobody waits for it here.
        let _handle = tokio::task::spawn_blocking(move || {
            let text = (|| -> anyhow::Result<Option<String>> {
                let s = d
                    .store()
                    .get_session(sid)?
                    .ok_or_else(|| anyhow::anyhow!("no session"))?;
                let ctx = harness_core::tools::ToolCtx::new(&s.cwd);
                let target = ctx.resolve(&path)?;
                // The SAME ceiling a diff copy gets: a file a tab
                // can show has to show in the review view too, or
                // the two views of one file disagree about whether
                // it exists at all.
                if target
                    .metadata()
                    .map(|m| m.len() > git::CHANGES_MAX_BYTES)
                    .unwrap_or(true)
                {
                    return Ok(None);
                }
                Ok(String::from_utf8(std::fs::read(&target)?).ok())
            })();
            let lines = match text {
                Ok(Some(text)) => Some(highlighter(&hl, dark).highlight(&path, &text)),
                Ok(None) => None,
                Err(e) => {
                    out.send(UiMsg::Error(format!("read: {e:#}")));
                    None
                }
            };
            out.send(UiMsg::FileContent { sid, path, lines });
        });
    }

    /// Resolved and measured OFF the pump. Turning a choice into
    /// revisions is git's business (a merge base, a commit's
    /// parent), and the list opens every untracked file it names;
    /// the panel asks at every turn boundary, so run inline here
    /// it would hold up the events of every OTHER session for as
    /// long as git takes. Throttled per choice rather than
    /// guarded, because a guard a panicking task forgets to
    /// release leaves a panel that never measures again, and a
    /// moment that passes by itself cannot. A different choice
    /// never waits: only a repeat of the one just answered.
    fn changes_request(&mut self, sid: Uuid, target: harness_core::git::ChangesTarget) {
        const CHANGES_MIN_INTERVAL: std::time::Duration = std::time::Duration::from_millis(400);
        let now = std::time::Instant::now();
        if self
            .measured
            .get(&sid)
            .is_some_and(|(t, at)| *t == target && at.elapsed() < CHANGES_MIN_INTERVAL)
        {
            return;
        }
        self.measured.insert(sid, (target.clone(), now));
        let (d, out) = (self.daemon.clone(), self.out.clone());
        tokio::spawn(async move {
            measure_changes(&d, &out, sid, target).await;
        });
    }

    /// The same git work as `CreateSession { branch }` and the
    /// same price: up to 869 ms of this loop on a real repository,
    /// sampled today on a build that had already moved the panels
    /// out. Relocating rewrites the row and reopens the session;
    /// keeping both inside one task is what preserves their order,
    /// which the split would otherwise break.
    fn create_worktree(&mut self, sid: Uuid, branch: String, carry: bool, relocate: bool) {
        let key = format!("worktree:{sid}:{}", branch.trim());
        let Some(ticket) = claim(&mut self.busy, key, &self.done_tx) else {
            self.out.send(UiMsg::Error(format!(
                "worktree {} is already being created",
                branch.trim()
            )));
            return;
        };
        let (d, out, done) = (self.daemon.clone(), self.out.clone(), self.done_tx.clone());
        run_off_pump(ticket, async move {
            let session = d.store().get_session(sid).ok().flatten();
            let Some(s) = session else {
                out.send(UiMsg::Error("session not found".into()));
                return;
            };
            match git::create_worktree(&s.cwd, branch.trim(), carry).await {
                Ok(w) => {
                    let path = w.path.to_string_lossy().into_owned();
                    out.send(UiMsg::Toast(worktree_toast(&w, relocate)));
                    if relocate {
                        // The conversation keeps going, the directory
                        // under it changes: the same session row, new
                        // cwd, reopened so the tree and the branch chip
                        // describe the checkout it now works in.
                        let mut moved = s.clone();
                        moved.cwd = path.clone();
                        // Its own write, and written before anything
                        // is told: the toast and the reopened session
                        // both spoke from the in-memory copy, so the
                        // move looked saved while the row still named
                        // the old checkout — `update_session` does not
                        // carry `cwd`, and after a restart the session
                        // was back where it started, with the worktree
                        // and its branch already made.
                        match d.store().set_session_cwd(sid, &path) {
                            Ok(()) => {
                                refresh_sessions(&d, &out);
                                open_session(&d, moved, &out).await;
                            }
                            Err(e) => out.send(UiMsg::Error(format!("move session: {e}"))),
                        }
                    } else {
                        // Same model as the session it came from: two
                        // checkouts of one piece of work on different
                        // models would make the comparison meaningless.
                        let title = Some(branch.clone());
                        match d
                            .create_session(Some(path), title, Some(s.provider_id))
                            .await
                        {
                            Ok(ns) => {
                                let _ = done.send(Done::Active(ns.id));
                                refresh_sessions(&d, &out);
                                open_session(&d, ns, &out).await;
                            }
                            Err(e) => out.send(UiMsg::Error(format!("new session: {e}"))),
                        }
                    }
                }
                Err(e) => out.send(UiMsg::Error(format!("worktree: {e:#}"))),
            }
        });
    }

    /// A diff tab costs the pump the same way a file tab did:
    /// git answers as slowly as it likes and both copies then
    /// go through syntect (one pass, one load). Whole arm off
    /// the pump, so the click on another session is served
    /// while the diff is still being built.
    fn changes_file(
        &mut self,
        sid: Uuid,
        cmp: harness_core::git::Comparison,
        path: String,
        dark: bool,
    ) {
        let (d, out, hl) = (self.daemon.clone(), self.out.clone(), self.hl.clone());
        tokio::spawn(async move {
            let session = d.store().get_session(sid).ok().flatten();
            let sides = match &session {
                Some(s) => git::changes_file(&s.cwd, &cmp, &path).await,
                None => Err(anyhow::anyhow!("session not found")),
            };
            let (old, new, diff, oversize) = match sides {
                Ok(s) => (s.old, s.new, s.diff, s.oversize),
                Err(e) => {
                    // The tab asked the question, so the tab gets
                    // the answer: a toast alone fades, and the
                    // spinner keeps turning over a question that
                    // will never be answered.
                    let why = format!("cannot compare: {e:#}");
                    out.send(UiMsg::Error(why.clone()));
                    out.send(UiMsg::FileSides {
                        sid,
                        path,
                        cmp,
                        left: None,
                        right: None,
                        rows: Vec::new(),
                        note: Some(why),
                    });
                    return;
                }
            };
            let lines_of =
                |t: &Option<String>| t.as_deref().map(|s| s.lines().count()).unwrap_or(0);
            // Git pairs the two copies where it can. For a file git
            // does not track — untracked, or one side absent — there
            // is no diff to read, and every line belongs to one side
            // only.
            let rows = if !diff.is_empty() {
                harness_core::diff::rows_from_unified(&diff)
            } else if old.is_none() {
                harness_core::diff::rows_of_one_sided(lines_of(&new), true)
            } else if new.is_none() {
                harness_core::diff::rows_of_one_sided(lines_of(&old), false)
            } else {
                Vec::new()
            };
            // Why a side is missing is a fact, not a guess: an
            // enormous copy and an absent one both arrive as
            // `None`, and the tab used to call the first one
            // "new file — the left copy does not exist".
            let note = app::sides_note(rows.is_empty(), oversize, old.is_none(), new.is_none());
            // Both panes paint ONE sequence: every line of both
            // copies, with a void where only one of them has a line.
            // `aligned` needs the real line counts, which a diff does
            // not carry because it omits unchanged text.
            let rows = harness_core::diff::aligned(&rows, lines_of(&old), lines_of(&new));
            // Highlighting off the frame as well: both copies in one
            // blocking pass, sharing one syntect load.
            let (left, right) = {
                let (p, hl2) = (path.clone(), hl.clone());
                tokio::task::spawn_blocking(move || {
                    let h = highlighter(&hl2, dark);
                    let one = |t: &Option<String>| t.as_deref().map(|t| h.highlight(&p, t));
                    (one(&old), one(&new))
                })
                .await
                .unwrap_or((None, None))
            };
            out.send(UiMsg::FileSides {
                sid,
                path,
                // The comparison this answer belongs to: two
                // tabs of one path differ by nothing else, and
                // a reply that names only the path lands on the
                // wrong tab.
                cmp,
                left,
                right,
                rows,
                note,
            });
        });
    }

    /// Serializing the whole stored context to a file: 165…200 ms
    /// spent in this loop for a debug button. It needs no ticket —
    /// nothing follows it, and two dumps write two timestamped
    /// files. Off-loop it cannot touch `active_sid` or the session
    /// list, so it hands back only its toast.
    fn dump_session(&mut self, sid: Uuid) {
        let (d, out) = (self.daemon.clone(), self.out.clone());
        tokio::task::spawn_blocking(move || match d.dump_session(sid) {
            Ok(json) => {
                let name = format!(
                    "simple-coding-agent-dump-{sid}-{}.json",
                    chrono::Local::now().format("%Y%m%d-%H%M%S")
                );
                let path = std::env::temp_dir().join(name);
                match std::fs::write(&path, json) {
                    Ok(()) => out.send(UiMsg::Toast(format!("session dump: {}", path.display()))),
                    Err(e) => out.send(UiMsg::Error(format!("dump write failed: {e}"))),
                }
            }
            Err(e) => out.send(UiMsg::Error(format!("dump: {e}"))),
        });
    }
}

#[cfg(test)]
mod tests;
