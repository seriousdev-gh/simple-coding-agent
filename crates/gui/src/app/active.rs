// One open session: its tabs, its draft, its scroll, and the rules that keep them
// consistent.
//
// `Active` is per session and is thrown away when a DIFFERENT session opens, so
// everything that must survive lives here or is stashed on `App`.

use super::*;

/// Everything loaded when a session becomes active.
#[derive(Debug)]
pub struct ActiveInit {
    pub session: Session,
    pub msgs: Vec<RenderMsg>,
    pub running: bool,
    /// Does the transcript end on something other than a finished answer, so a
    /// retry has something to repeat? Asked of the store while the session is
    /// being opened, for the same reason the chat rows are.
    pub retry: bool,
}

impl ActiveInit {
    pub async fn build(daemon: &Daemon, session: Session) -> Self {
        // The chat is the conversation as it still stands: the newest summary,
        // the turns the fold kept verbatim, and everything after them — the same
        // window the model works from (`compact::fold_window`). What the fold
        // folded away stays in the database — `dump` and a rewind still address
        // it, and the summary is the chat's head, not a tombstone.
        //
        // Read windowed, because this runs on a CLICK: the session this window
        // came from held 7966 rows and 19 MB of blocks, of which 52 rows are
        // what a fold left standing — loading the rest cost 144 ms of the 176 ms
        // one open measured (`app_perf` profile below).
        let msgs = daemon
            .store()
            .list_window_messages(session.id)
            .map(|all| map_history(compact::fold_window(all)))
            .unwrap_or_default();
        let running = daemon.is_running(session.id);
        let retry = daemon.store().tail_broken(session.id).unwrap_or(false);
        Self {
            session,
            msgs,
            running,
            retry,
        }
    }
}

pub struct Active {
    pub session: Session,
    pub msgs: Vec<RenderMsg>,
    pub running: bool,
    /// The turn is held at its next boundary — the pause button. The daemon
    /// is the source: the hold arrives as a `PauseChanged` bus event (and an
    /// open re-sends it), a fresh turn starts unheld.
    pub paused: bool,
    /// Interrupt pressed, turn not yet unwound. The button says so, because the
    /// press cannot be undone and a tool that already spawned a process is not
    /// killed by this harness: the turn can still take a moment to end.
    pub interrupting: bool,
    /// Context budget behind the header bar: what the next request would carry,
    /// which window, where the automatic fold triggers. None until measured.
    pub budget: Option<ContextBudget>,
    /// Index of the in-flight assistant row that stream deltas fold into.
    /// Deltas must never append to a completed row from history (opening a
    /// running session after its `TurnStart` was consumed elsewhere).
    pub turn_row: Option<usize>,
    pub input: String,
    pub tab: SideTab,
    /// Center tabs; index 0 is always Chat.
    pub tabs: Vec<CenterTab>,
    pub tab_ix: usize,
    /// The clickable-file-mention scan for this session's chat: rewritten
    /// markdown by text, so a repaint does not re-scan. Keyed to the session
    /// because the scan resolves relative paths against ITS cwd.
    pub file_links: FileLinks,
    /// Lazy file tree: children keyed by dir path relative to session cwd ("" = root).
    pub tree_children: HashMap<String, Vec<FileRow>>,
    /// Paths whose listing failed — requested once, never retried per frame.
    pub tree_failed: HashSet<String>,
    /// Paths the tree paints gray: the last `git status`'s untracked files
    /// and ignored entries. An ignored DIRECTORY is one path here (git
    /// collapses it, `--ignored=matching`), never the files inside; an
    /// untracked directory appears only through its files (`-uall`), so its
    /// row is matched by prefix. Replaced wholesale by every answer, so a
    /// re-read never keeps a stale colour.
    pub tree_untracked: HashSet<String>,
    pub tree_ignored: HashSet<String>,
    pub expanded: HashSet<String>,
    /// The view last written to the store, so a frame that changed nothing does
    /// not write. `None` only before the first comparison.
    pub last_saved_view: Option<ViewState>,
    pub commits: Vec<Commit>,
    /// Why the commit list came back empty, said by the panel that shows the list.
    /// A `git log` that refused used to be only a five-second toast, so the
    /// dropdown sat looking like a load still running, forever.
    pub commits_note: Option<String>,
    /// Where HEAD is in this session's directory, for the chip in the composer
    /// tray. `None` until the worker answers, and stays `None` off a git repo.
    pub head: Option<HeadRef>,
    /// What the Changes panel compares. The panel asks for the list on its own,
    /// so this is both the choice and the reason it re-asks.
    pub changes_pick: harness_core::git::ChangesTarget,
    /// Every branch to offer as a base.
    pub changes_branches: Vec<String>,
    /// The list; None until the worker answers the first ask.
    pub changes: Option<ChangesList>,
    /// Why the last measurement failed, kept next to the panel that retries it.
    pub changes_note: Option<String>,
    pub todo: Vec<Value>,
    /// The Subagents panel: every child of this session, newest first. Empty
    /// is only meaningful together with `subagents_loading` and
    /// `subagents_note` — the panel tells "no children yet" apart from "the
    /// worker has not answered" apart from "the read failed".
    pub subagents: Vec<SubagentEntry>,
    pub subagents_loading: bool,
    pub subagents_note: Option<String>,
    /// The Background tab's rows, and whether the answer to "what is running" has
    /// arrived yet. Only these two: the registry read cannot fail, so a note field
    /// beside them would be a state nothing can ever set.
    pub bg: Vec<harness_core::jobs::JobView>,
    pub bg_loading: bool,
    /// Pasted-but-not-sent images (data URIs), shown above the composer.
    pub pending_images: Vec<String>,
    /// The `ask` question this session's parked turn awaits (one at a time:
    /// tool calls run sequentially).
    pub ask: Option<PendingAsk>,
    /// Live mirror of the daemon's steering/follow-up queues
    /// (id, display text, is_follow_up); authoritative via QueueUpdate.
    pub queue: Vec<(Uuid, String, bool)>,
    /// Test seam: rects the rewind affordances took this frame.
    #[cfg(test)]
    pub rewind_rects: Vec<(Uuid, egui::Rect)>,
    /// Test seam: rects of the per-message copy buttons this frame.
    #[cfg(test)]
    pub copy_rects: Vec<(usize, egui::Rect)>,
    /// Test seam: the edit-mode send button rect while a row is being edited.
    #[cfg(test)]
    pub rewind_send_rect: Option<egui::Rect>,
    /// Test seam: the composer send/steer button rect.
    #[cfg(test)]
    pub composer_send_rect: Option<egui::Rect>,
    /// Test seam: the composer Queue button rect (present only while a turn runs).
    #[cfg(test)]
    pub composer_queue_rect: Option<egui::Rect>,
    /// Test seam: the composer Pause/Resume button rect (present only while a
    /// turn runs).
    #[cfg(test)]
    pub composer_pause_rect: Option<egui::Rect>,
    /// Test seam: the composer text-edit rect.
    #[cfg(test)]
    pub composer_rect: Option<egui::Rect>,
    /// Test seam: the rect of each child button on a `task` tool block.
    #[cfg(test)]
    pub subagent_rects: Vec<(Uuid, egui::Rect)>,
    /// Test seam: the rects of the rows in the Subagents panel.
    #[cfg(test)]
    pub subagent_panel_rects: Vec<(Uuid, egui::Rect)>,
    /// Test seam: the rects of the `stop` buttons in the Background panel — the
    /// only widget there that changes what the registry is doing.
    #[cfg(test)]
    pub bg_stop_rects: Vec<(String, egui::Rect)>,
}

impl Active {
    pub(super) fn new(init: ActiveInit) -> Self {
        let mut me = Self {
            session: init.session,
            msgs: init.msgs,
            running: init.running,
            paused: false,
            interrupting: false,
            budget: None,
            turn_row: None,
            queue: Vec::new(),
            input: String::new(),
            tab: SideTab::Files,
            tabs: vec![CenterTab::Chat],
            tab_ix: 0,
            tree_children: HashMap::new(),
            file_links: FileLinks::default(),
            tree_failed: HashSet::new(),
            expanded: HashSet::new(),
            last_saved_view: None,
            tree_untracked: HashSet::new(),
            tree_ignored: HashSet::new(),
            commits: Vec::new(),
            commits_note: None,
            head: None,
            changes_pick: harness_core::git::ChangesTarget::Uncommitted,
            changes_branches: Vec::new(),
            changes: None,
            changes_note: None,
            todo: Vec::new(),
            subagents: Vec::new(),
            subagents_loading: false,
            subagents_note: None,
            bg: Vec::new(),
            bg_loading: false,
            pending_images: Vec::new(),
            ask: None,
            #[cfg(test)]
            rewind_rects: Vec::new(),
            #[cfg(test)]
            copy_rects: Vec::new(),
            #[cfg(test)]
            rewind_send_rect: None,
            #[cfg(test)]
            composer_send_rect: None,
            #[cfg(test)]
            composer_queue_rect: None,
            #[cfg(test)]
            composer_pause_rect: None,
            #[cfg(test)]
            composer_rect: None,
            #[cfg(test)]
            subagent_rects: Vec::new(),
            #[cfg(test)]
            subagent_panel_rects: Vec::new(),
            #[cfg(test)]
            bg_stop_rects: Vec::new(),
        };
        // A session opened while its turn streams mid-flight: live deltas
        // need a row to land on — the persisted history ends before the
        // in-flight assistant message, so start a fresh one.
        if me.running {
            me.msgs.push(RenderMsg::new(Who::Assistant, ""));
            me.turn_row = Some(me.msgs.len() - 1);
        }
        me.last_saved_view = Some(ViewState::of(&me));
        me
    }

    /// Route stream content to the in-flight assistant row, opening one if
    /// the turn started before this session became active.
    pub(super) fn ensure_turn(&mut self) -> &mut RenderMsg {
        if let Some(i) = self.turn_row
            && i < self.msgs.len()
            && self.msgs[i].who == Who::Assistant
        {
            return &mut self.msgs[i];
        }
        self.msgs.push(RenderMsg::new(Who::Assistant, ""));
        self.turn_row = Some(self.msgs.len() - 1);
        &mut self.msgs[self.turn_row.unwrap()]
    }

    /// Still the view a fresh open gives: nothing clicked, expanded or picked
    /// since. This is what decides whether a remembered view may be applied — a
    /// person who already clicked outranks what a past frame remembered.
    pub(super) fn is_pristine(&self) -> bool {
        self.tabs.len() == 1
            && self.tab_ix == 0
            && self.expanded.is_empty()
            && self.tab == SideTab::Files
            && self.changes_pick == harness_core::git::ChangesTarget::Uncommitted
    }

    /// What a side panel needs the moment it becomes visible: the Changes tab
    /// measures itself and needs the branch and commit lists to offer a choice,
    /// the Git tab lists commits, Todo wants its list.
    ///
    /// Both the click and a restored view come through here, because a panel that
    /// shows a question it never asked has nothing to stop its spinner: `changes_
    /// waiting` says "git still owes this panel an answer", and a restored panel
    /// was never clicked, so it held the question without ever sending it.
    pub(super) fn panel_asks(&mut self, cmd: &mut dyn FnMut(UiCmd)) {
        let sid = self.session.id;
        match self.tab {
            SideTab::Files => {}
            SideTab::Git => cmd(UiCmd::GitLog(sid)),
            SideTab::Changes => {
                // Asked about AND remembered as git will resolve it: an empty
                // choice filled in only for the request leaves the panel holding a
                // question no answer can name.
                let target = self.changes_target();
                self.changes_pick = target.clone();
                cmd(UiCmd::Changes { sid, target });
                if self.changes_branches.is_empty() {
                    cmd(UiCmd::Branches(sid));
                }
                if self.commits.is_empty() && self.commits_note.is_none() {
                    cmd(UiCmd::GitLog(sid));
                }
            }
            SideTab::Todo => cmd(UiCmd::Todo(sid)),
            SideTab::Background => {
                // Marked as asked-for before it is asked, like the roster beside
                // it: an empty list must be able to say whether it means "nothing
                // detached" or "no answer yet".
                self.bg_loading = true;
                cmd(UiCmd::Background(sid));
            }
            SideTab::Subagents => {
                // The flag is set here, not only cleared on the answer: a panel
                // that asks a question without marking it cannot tell "no
                // children" from "no answer yet".
                self.subagents_loading = true;
                cmd(UiCmd::Subagents(sid));
            }
        }
    }

    /// Put a remembered view onto a freshly opened session. Nothing is filled in
    /// here: every restored tab is `loading` and asks the worker for its content
    /// with the same command a click would send.
    pub(super) fn restore_view(&mut self, v: &ViewState, dark: bool, cmd: &mut dyn FnMut(UiCmd)) {
        self.tabs.clear();
        self.tabs.push(CenterTab::Chat);
        // A child's transcript cannot be built here — the store is the worker's —
        // so the ids are gathered and asked for in one batch after the loop.
        let mut subs: Vec<Uuid> = Vec::new();
        for spec in &v.tabs {
            match spec {
                // The chat is already there, and always at index 0.
                TabSpec::Chat => {}
                TabSpec::File { path } => {
                    cmd(UiCmd::FileContent {
                        sid: self.session.id,
                        path: path.clone(),
                        dark,
                    });
                    self.tabs.push(CenterTab::File(FileTab {
                        path: path.clone(),
                        loading: true,
                        lines: Vec::new(),
                        status: None,
                        dark,
                        goto: None,
                        flash: None,
                    }));
                }
                TabSpec::Changes { path, cmp } => {
                    cmd(UiCmd::ChangesFile {
                        sid: self.session.id,
                        cmp: cmp.clone(),
                        path: path.clone(),
                        dark,
                    });
                    self.tabs.push(CenterTab::Changes(ChangesView {
                        path: path.clone(),
                        cmp: cmp.clone(),
                        loading: true,
                        note: None,
                        left: Vec::new(),
                        right: Vec::new(),
                        rows: Vec::new(),
                        open: Vec::new(),
                        dark,
                    }));
                }
                TabSpec::Subagent { child } => subs.push(*child),
            }
        }
        // Asked even when the list is empty: this is how the worker learns which
        // children THIS session's tabs hold — it re-primes exactly those transcripts
        // whenever the event bus drops an event. Left as the previous session left
        // it, a child tab of the session just switched away from would be re-primed
        // into this one.
        let focus = match v.tabs.get(v.active) {
            Some(TabSpec::Subagent { child }) => Some(*child),
            _ => None,
        };
        cmd(UiCmd::OpenSubagents {
            children: subs,
            focus,
        });
        self.tab_ix = v.active.min(self.tabs.len() - 1);
        self.tab = v.side;
        self.changes_pick = v.pick.clone();
        self.expanded = v.expanded.iter().cloned().collect();
        // The tree's children are not restored: `tree_rows` asks for any expanded
        // directory it paints and does not have, so expansion fills itself in.
        // The restored panel shows a choice, so it asks the question that choice
        // is: without this a Changes tab reopened on a remembered branch or commit
        // spun forever over a list nobody had asked for.
        self.panel_asks(cmd);
        self.last_saved_view = Some(v.clone());
    }

    /// Open (or focus) a file tab; fetches content the first time. `line` is
    /// the one-based line a file-mention click asked to land on: stored on the
    /// tab (`goto`) and honoured by the viewer once the content arrives, so a
    /// tab that is already open focuses AND jumps to the line.
    pub(super) fn open_file(
        &mut self,
        path: String,
        line: Option<usize>,
        dark: bool,
        cmd: &mut dyn FnMut(UiCmd),
    ) {
        if let Some(ix) = self
            .tabs
            .iter()
            .position(|t| matches!(t, CenterTab::File(f) if f.path == path))
        {
            self.tab_ix = ix;
            if line.is_some()
                && let CenterTab::File(f) = &mut self.tabs[ix]
            {
                f.goto = line;
            }
            return;
        }
        self.tabs.push(CenterTab::File(FileTab {
            path: path.clone(),
            loading: true,
            lines: Vec::new(),
            status: None,
            dark,
            goto: line,
            flash: None,
        }));
        self.tab_ix = self.tabs.len() - 1;
        cmd(UiCmd::FileContent {
            sid: self.session.id,
            path,
            dark,
        });
    }

    /// Open (or focus) the comparison view of one file. The comparison comes from
    /// the list rather than from wherever HEAD is now: a file opened under one
    /// base keeps showing that base, and a second click on the same row focuses
    /// the view it already opened instead of asking git twice.
    pub(super) fn open_changes(
        &mut self,
        path: String,
        cmp: harness_core::git::Comparison,
        dark: bool,
        cmd: &mut dyn FnMut(UiCmd),
    ) {
        if let Some(ix) = self
            .tabs
            .iter()
            .position(|t| matches!(t, CenterTab::Changes(r) if r.path == path && r.cmp == cmp))
        {
            self.tab_ix = ix;
            return;
        }
        self.tabs.push(CenterTab::Changes(ChangesView {
            path: path.clone(),
            cmp: cmp.clone(),
            loading: true,
            note: None,
            left: Vec::new(),
            right: Vec::new(),
            // Filled by UiMsg::FileSides: the view paints nothing until the
            // worker hands over both copies and the rows they sit on.
            rows: Vec::new(),
            // Nothing revealed: the hunks and the context they bring are the whole
            // view until somebody asks to see more of the file.
            open: Vec::new(),
            dark,
        }));
        self.tab_ix = self.tabs.len() - 1;
        cmd(UiCmd::ChangesFile {
            sid: self.session.id,
            cmp,
            path,
            dark,
        });
    }

    /// What the Changes panel is asked to compare, with the branch or the commit
    /// the panel itself would have named filled in. A choice that has nothing to
    /// name yet compares the working tree with HEAD — the one question that always
    /// has an answer, so opening the panel never waits on a dropdown.
    ///
    /// Whatever this returns is what the panel ASKS ABOUT *and* STORES in
    /// `changes_pick`. Filling the name in for the request only, and leaving the
    /// empty choice in the panel, made the two never agree: an answer counts as
    /// current when it names the question the panel holds, so the unnamed default
    /// — a session opened while the pick is a commit with no hash — spun over a
    /// reply that had already arrived and was painted on the screen above it.
    pub(super) fn changes_target(&self) -> harness_core::git::ChangesTarget {
        use harness_core::git::ChangesTarget as T;
        match &self.changes_pick {
            T::Base { base } if base.is_empty() => T::Base {
                base: self
                    .head
                    .as_ref()
                    .and_then(|h| h.base.clone())
                    .unwrap_or_default(),
            },
            T::Commit { hash } if hash.is_empty() => T::Commit {
                // The full hash, so the dropdown finds this very commit in its own
                // list and ticks it: `HeadRef::short` matched no row there.
                hash: self
                    .head
                    .as_ref()
                    .map(|h| h.hash.clone())
                    .unwrap_or_else(|| "HEAD".into()),
            },
            other => other.clone(),
        }
    }

    /// Put children back on the `task` block that made them, from the stored
    /// roster (`(child, agent, call_id)`). Statuses are NOT part of it — they were
    /// streamed, not stored — so a restored child shows without one. A child whose
    /// call is unknown (recorded before the call was stored) lands on the last
    /// `task` block: in a session with one spawn that is exactly right, and with
    /// several it is a child the person can still open, which beats dropping it.
    pub(super) fn attach_subagents(&mut self, kids: &[(Uuid, String, String)]) {
        for (child, agent, call) in kids {
            let rows: Vec<&mut ToolRow> = self
                .msgs
                .iter_mut()
                .flat_map(|m| m.tools.iter_mut())
                .filter(|t| t.name == "task" || &t.call_id == call)
                .collect();
            let hit = rows.iter().position(|t| &t.call_id == call);
            let t = match hit {
                Some(i) => rows.into_iter().nth(i),
                None => rows.into_iter().next_back(),
            };
            let Some(t) = t else { continue };
            if !t.kids.iter().any(|k| k.sid == *child) {
                t.kids.push(SubagentRow {
                    sid: *child,
                    agent: agent.clone(),
                    status: String::new(),
                    detail: String::new(),
                });
            }
        }
    }

    pub(super) fn close_tab(&mut self, ix: usize) {
        if ix == 0 || ix >= self.tabs.len() {
            return;
        }
        self.tabs.remove(ix);
        self.tab_ix = if self.tab_ix >= self.tabs.len() {
            self.tabs.len() - 1
        } else if self.tab_ix > ix {
            self.tab_ix - 1
        } else {
            self.tab_ix
        };
    }
    /// Close every document tab and keep the conversation. A session worked on for
    /// an hour accumulates a dozen file and diff tabs, and closing them one click
    /// at a time is the work this stands in for. The chat is index 0 and is never a
    /// candidate: this closes tabs, it does not close the session.
    pub(super) fn close_all_tabs(&mut self) {
        self.tabs.truncate(1);
        self.tab_ix = 0;
    }

    /// Close everything except the chat and the one tab the menu was opened on —
    /// the usual reason for "close all" is a file the reader still wants on screen.
    /// The kept tab becomes the active one, wherever in the row it had been.
    pub(super) fn close_other_tabs(&mut self, keep: usize) {
        if keep == 0 || keep >= self.tabs.len() {
            return;
        }
        let kept = self.tabs.remove(keep);
        self.tabs.truncate(1);
        self.tabs.push(kept);
        self.tab_ix = self.tabs.len() - 1;
    }

    /// Expand/collapse a tree directory, fetching children on first expand.
    pub(super) fn toggle_dir(&mut self, path: String, cmd: &mut dyn FnMut(UiCmd)) {
        if self.expanded.remove(&path) {
            return;
        }
        self.expanded.insert(path.clone());
        if !self.tree_children.contains_key(&path) && !self.tree_failed.contains(&path) {
            cmd(UiCmd::Files {
                sid: self.session.id,
                path,
            });
        }
    }

    /// Drop the cached tree and re-read every open file tab. The agent edits
    /// files while the user watches them: a tab that keeps the text from the
    /// moment it was opened is a stale document presented as the present. The
    /// old lines stay painted until the fresh ones arrive, so this never
    /// flashes empty.
    pub(super) fn refresh_files(&mut self, cmd: &mut dyn FnMut(UiCmd)) {
        self.tree_children.clear();
        self.tree_failed.clear();
        // The Changes list and its open views re-ask too: a file the agent has
        // just written has to appear in the list the reader is looking at, and a
        // view that keeps the text from before the turn is a stale document.
        if self.changes.is_some() || self.tab == SideTab::Changes {
            // The old list STAYS while the new one is measured. Blanking it here
            // takes away the file the reader was about to click at the exact
            // moment the agent finished a turn — when they are most likely to
            // click it. The reply replaces the whole list a moment later; a failed
            // one leaves the reason through `ChangesFailed`.
            let target = self.changes_target();
            cmd(UiCmd::Changes {
                sid: self.session.id,
                target,
            });
        }
        for t in &self.tabs {
            match t {
                CenterTab::File(f) => cmd(UiCmd::FileContent {
                    sid: self.session.id,
                    path: f.path.clone(),
                    dark: f.dark,
                }),
                CenterTab::Changes(r) => cmd(UiCmd::ChangesFile {
                    sid: self.session.id,
                    cmp: r.cmp.clone(),
                    path: r.path.clone(),
                    dark: r.dark,
                }),
                CenterTab::Chat | CenterTab::Subagent(_) => {
                    // Nothing to re-fetch: a chat and a child's transcript are
                    // kept current by the events that stream into them, and a
                    // re-read from the store would replace rows the turn has only
                    // streamed, not written yet.
                }
            }
        }
    }

    /// Re-ask every open file and diff tab under the theme the window now shows.
    ///
    /// A tab's lines were highlighted for ONE palette, and the two palettes are not
    /// interchangeable: the light one's default foreground is `#333`, which on this
    /// app's dark page is 1.4:1 — the invisible-identifiers report of 2026-12-04.
    /// The pump loads a palette per theme now (`pump::highlighter`), so the only
    /// thing left to get right is ASKING again: the old lines keep painting until
    /// the fresh ones arrive, the same rule as `refresh_files`, so a flip never
    /// flashes empty.
    ///
    /// `dark` is written on the tab before the command goes out, not when the reply
    /// lands: the field is what a later refresh asks with, and after a flip every
    /// re-ask must carry the new theme — including a turn-end refresh that
    /// overtakes this request.
    ///
    /// A child's tab is left holding what it has. Its content is asked for under
    /// the CHILD's id, and a reply is applied only to the session the window is
    /// showing (`drain`'s `UiMsg::FileContent` skips a foreign `sid`), so re-asking
    /// from here would leave that tab spinning at "reading…" forever, which is a
    /// worse lie than colours from the previous theme.
    pub(super) fn retheme(&mut self, dark: bool, cmd: &mut dyn FnMut(UiCmd)) {
        let sid = self.session.id;
        for tab in &mut self.tabs {
            match tab {
                CenterTab::File(f) if f.dark != dark => {
                    f.dark = dark;
                    cmd(UiCmd::FileContent {
                        sid,
                        path: f.path.clone(),
                        dark,
                    });
                }
                CenterTab::Changes(r) if r.dark != dark => {
                    r.dark = dark;
                    cmd(UiCmd::ChangesFile {
                        sid,
                        cmp: r.cmp.clone(),
                        path: r.path.clone(),
                        dark,
                    });
                }
                // The chat has no palette, a child's tab is left as it is (see the
                // note above), and a tab already asking for this theme needs
                // nothing: guards do not count as coverage, hence this arm.
                _ => {}
            }
        }
    }

    pub(super) fn apply(&mut self, ev: &BusEvent, cmd: &mut dyn FnMut(UiCmd)) {
        if ev.session_id != self.session.id {
            return;
        }
        match &ev.payload {
            AgentEvent::TurnStart { .. } => {
                self.running = true;
                // A new turn owns a new gate: whatever hold the last one had
                // died with it.
                self.paused = false;
                self.interrupting = false;
                self.msgs.push(RenderMsg::new(Who::Assistant, ""));
                self.turn_row = Some(self.msgs.len() - 1);
            }
            AgentEvent::TextDelta { text } => {
                self.ensure_turn().text.push_str(text);
            }
            AgentEvent::ReasoningDelta { text } => {
                self.ensure_turn().thinking.push_str(text);
            }
            AgentEvent::AskRequested {
                call_id,
                question,
                options,
            } => {
                self.ask = Some(PendingAsk {
                    call_id: call_id.clone(),
                    question: question.clone(),
                    options: options.clone(),
                    draft: String::new(),
                });
            }
            AgentEvent::ToolCallBegin {
                call_id,
                name,
                arguments,
            } => {
                self.ensure_turn().tools.push(ToolRow {
                    call_id: call_id.clone(),
                    name: name.clone(),
                    args: arguments.to_string(),
                    out: None,
                    ok: true,
                    open: false,
                    images: Vec::new(),
                    kids: Vec::new(),
                });
            }
            AgentEvent::ToolCallEnd {
                call_id,
                ok,
                output,
                images,
                ..
            } => {
                let mut found = false;
                'back: for m in self.msgs.iter_mut().rev() {
                    for t in m.tools.iter_mut() {
                        if t.call_id == *call_id {
                            t.out = Some(output.clone());
                            t.ok = *ok;
                            t.open = !*ok || !images.is_empty();
                            t.images = images.clone();
                            found = true;
                            break 'back;
                        }
                    }
                }
                if !found {
                    // The matching ToolCallBegin streamed while this session
                    // was in the background: show the finished call rather
                    // than dropping it (a row stuck at "…" forever).
                    self.ensure_turn().tools.push(ToolRow {
                        call_id: call_id.clone(),
                        name: String::new(),
                        args: String::new(),
                        out: Some(output.clone()),
                        ok: *ok,
                        open: !*ok || !images.is_empty(),
                        images: images.clone(),
                        kids: Vec::new(),
                    });
                }
                if self.ask.as_ref().map(|q| q.call_id.as_str()) == Some(call_id.as_str()) {
                    // The answer (or "(no answer)"/"(interrupted)") landed:
                    // the card below the chat is no longer needed.
                    self.ask = None;
                }
                if self.tab == SideTab::Todo {
                    if self.tab == SideTab::Subagents {
                        // A `task` call just answered, which is exactly when the
                        // list of children changed. Same reasoning as Todo above:
                        // the panel re-reads, it does not infer.
                        cmd(UiCmd::Subagents(self.session.id));
                    }
                    cmd(UiCmd::Todo(self.session.id));
                }
            }
            AgentEvent::SubagentProgress {
                call_id,
                child,
                agent,
                status,
                detail,
            } => {
                // The roster of the children one `task` call spawned, streamed
                // while the parent waits: the answer to "what is it doing right
                // now", and the only place a child can be opened from (a child is
                // not in the sidebar). The row stays open while children live; the
                // report that lands later folds it back.
                for m in self.msgs.iter_mut().rev() {
                    let Some(t) = m.tools.iter_mut().find(|t| t.call_id == *call_id) else {
                        continue;
                    };
                    t.open = true;
                    match t.kids.iter_mut().find(|k| k.sid == *child) {
                        Some(k) => {
                            k.status = status.clone();
                            k.detail = detail.clone();
                        }
                        None => t.kids.push(SubagentRow {
                            sid: *child,
                            agent: agent.clone(),
                            status: status.clone(),
                            detail: detail.clone(),
                        }),
                    }
                    break;
                }
            }
            AgentEvent::TurnEnd { .. } => {
                self.turn_row = None;
            }
            AgentEvent::Notice { text } => {
                // A provider attempt died and another is being sent. Without this
                // line the only thing the reader sees is a spinner that has gone
                // quiet for another minute, which reads as a hang; and after the
                // attempts are spent, the same channel carries the turn's harness
                // note, so the real reason lands in the transcript rather than
                // only in a toast that vanishes.
                self.msgs.push(RenderMsg::new(Who::System, text.clone()));
            }
            AgentEvent::CompactionStart { reason } => {
                self.msgs.push(RenderMsg::new(
                    Who::System,
                    format!("compacting context — {reason}"),
                ));
            }
            AgentEvent::CompactionEnd {
                replaced_messages, ..
            } => {
                // 0 folded is not a failure: `fold_boundary` found a window
                // too small to shrink. Say so out loud, or a manual press
                // looks like a button that does nothing.
                let text = if *replaced_messages == 0 {
                    "nothing to fold — the history already fits the recent-context budget"
                        .to_string()
                } else {
                    format!("context compacted ({replaced_messages} messages folded)")
                };
                self.msgs.push(RenderMsg::new(Who::System, text));
                if *replaced_messages > 0 {
                    // The fold took rows out of the visible window, so the chat
                    // has to be re-read rather than annotated: re-opening the
                    // session refreshes in place (the draft and the open file
                    // tabs survive) and the summary marker becomes the head of
                    // the list — the same window the model now works from.
                    cmd(UiCmd::OpenSession {
                        sid: self.session.id,
                        clicked: None,
                    });
                }
            }
            AgentEvent::ContextBudget {
                est_tokens,
                window,
                threshold,
            } => {
                // The loop measures on every iteration and after every fold, so
                // this is the authoritative number for the bar.
                self.budget = Some(ContextBudget {
                    est_tokens: *est_tokens,
                    window: *window,
                    threshold: *threshold,
                });
            }
            AgentEvent::PauseChanged { paused } => {
                // The hold is the daemon's fact: the button follows it, and
                // the spinner becomes the pause mark wherever it is painted.
                self.paused = *paused;
            }
            AgentEvent::Idle => {
                self.running = false;
                self.interrupting = false;
                self.turn_row = None;
                // safety net: an ask whose sender was dropped with the turn
                // may never have streamed its ToolCallEnd here
                self.ask = None;
                // The agent commits and switches branches as it works, so the
                // branch chip refreshes with the turn, not only at open.
                cmd(UiCmd::GitHead(self.session.id));
                // Whatever the turn wrote to the working tree is now what the
                // Files tree and the open tabs show.
                self.refresh_files(cmd);
                // The same rule as the file tabs: whatever the panel shows is
                // re-fetched where the turn stopped moving, or it keeps telling
                // the reader that a child which finished an hour ago still
                // works. `SubagentProgress` covers the live case; this one
                // covers a panel reopened onto a session whose children moved
                // while no window was looking at them.
                if self.tab == SideTab::Subagents {
                    cmd(UiCmd::Subagents(self.session.id));
                }
                // Whether there is now something to repeat is a fact about the
                // transcript's tail, and this is the boundary where that tail
                // stopped moving. Ask; do not guess from what streamed past.
                cmd(UiCmd::TailState(self.session.id));
                // The turn is over and the tail is at rest: re-read the chat
                // from the store. Whatever the bus dropped mid-turn — a delta,
                // a boundary, a lagged pump — would otherwise leave rows
                // missing until the person switched away and back; the switch
                // IS a re-read, and this is the boundary that does it by
                // itself. The answer lands via `UiMsg::ChatRows`, which is
                // idle-only by design: by now the turn has ended.
                cmd(UiCmd::RefreshChat(self.session.id));
            }
            AgentEvent::QueueUpdate {
                steering,
                follow_ups,
            } => {
                // authoritative snapshot; optimistic local chips converge
                self.queue.clear();
                for c in steering {
                    self.queue.push((c.id, c.text.clone(), false));
                }
                for c in follow_ups {
                    self.queue.push((c.id, c.text.clone(), true));
                }
            }
            AgentEvent::SteerDelivered {
                message_id,
                follow_up,
            } => {
                let text = self
                    .queue
                    .iter()
                    .find(|(id, _, _)| id == message_id)
                    .map(|(_, t, _)| t.clone())
                    .unwrap_or_default();
                self.queue.retain(|(id, _, _)| id != message_id);
                let mut row = RenderMsg::new(Who::User, text);
                row.msg_id = Some(*message_id);
                row.tag = Some(if *follow_up {
                    "later".into()
                } else {
                    "steered".into()
                });
                self.msgs.push(row);
            }
            // Neither is anything this session streams: the notice is a row in
            // the history the pump re-reads (`UiCmd::RefreshChat`), and a job
            // changing state is answered by the tab that shows it re-reading the
            // registry. Said out loud because the silence here is the design, not
            // an omission: a row this window invented would be a second copy of
            // what the store already holds, and the re-read would duplicate it.
            AgentEvent::BgNotice { .. } | AgentEvent::BgJob { .. } => {}
            AgentEvent::Error { message } => {
                self.msgs
                    .push(RenderMsg::new(Who::System, format!("! {message}")));
            }
        }
    }
}
