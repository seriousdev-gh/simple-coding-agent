// The reply pump: every message the worker sends is folded into the state of the
// session it belongs to, here, once per frame.
//
// A reply for a session that is not on screen still has to land, so this is where
// "the window shows session X" is decided and where a tab is opened on a subagent
// that finished while nobody was looking.

use super::*;

impl App {
    /// Focus a child's tab, opening it in the block right after the chat. Subagent
    /// tabs keep that place whatever else is open — a child is read next to the
    /// conversation that spawned it, not at the end of a row to hunt through.
    /// Never duplicated: a second reply for the same child replaces its transcript
    /// with a fresh read from the store, the way re-opening a session does. That is
    /// also how a lagged bus is healed — the tab is re-primed, not left frozen.
    pub(super) fn open_subagent_tab(&mut self, init: ActiveInit, agent: String) {
        let sid = init.session.id;
        let chat = Active::new(init);
        let Some(a) = self.active.as_mut() else {
            return;
        };
        if let Some(ix) = a
            .tabs
            .iter()
            .position(|t| matches!(t, CenterTab::Subagent(s) if s.chat.session.id == sid))
        {
            if let CenterTab::Subagent(sub) = &mut a.tabs[ix] {
                sub.chat = chat;
                sub.agent = agent;
            }
            a.tab_ix = ix;
            return;
        }
        a.tabs.insert(
            1,
            CenterTab::Subagent(Box::new(SubagentTab { chat, agent })),
        );
        a.tab_ix = 1;
    }
    /// Put remembered children back as tabs, in the order they were saved. Unlike
    /// a click this must not steal the focus: it hands the tab bar back to the one
    /// child the person was actually looking at (`focus`), and leaves the index
    /// alone if that child no longer exists. Children are inserted at the front of
    /// the row because `open_subagent_tab` keeps them right after the chat, so the
    /// saved order `[chat, children…, everything else]` is exactly what comes back.
    pub(super) fn open_subagent_tabs(
        &mut self,
        rows: Vec<(ActiveInit, String)>,
        focus: Option<Uuid>,
    ) {
        let Some(a) = self.active.as_mut() else {
            return;
        };
        for (init, agent) in rows {
            let sid = init.session.id;
            let tab = CenterTab::Subagent(Box::new(SubagentTab {
                chat: Active::new(init),
                agent,
            }));
            if let Some(ix) = a
                .tabs
                .iter()
                .position(|t| matches!(t, CenterTab::Subagent(s) if s.chat.session.id == sid))
            {
                // Opened while the batch was in flight: the newer read wins, in
                // place, the way re-opening a session replaces its transcript.
                a.tabs[ix] = tab;
            } else {
                let at = 1 + a
                    .tabs
                    .iter()
                    .skip(1)
                    .take_while(|t| matches!(t, CenterTab::Subagent(_)))
                    .count();
                a.tabs.insert(at, tab);
            }
        }
        if let Some(want) = focus
            && let Some(ix) = a
                .tabs
                .iter()
                .position(|t| matches!(t, CenterTab::Subagent(s) if s.chat.session.id == want))
        {
            a.tab_ix = ix;
        }
    }

    #[cfg(test)]
    pub(super) fn msg_rx_replace(&mut self, rx: &crossbeam_channel::Receiver<UiMsg>) {
        self.msg_rx = rx.clone();
    }

    /// Applies every queued message; returns how many arrived, so `render`
    /// can schedule an immediate repaint (otherwise a message that lands
    /// just after the drain waits a full 1.5 s idle tick).
    pub(super) fn drain(&mut self, ctx: &Context) -> usize {
        let mut arrived = 0usize;
        while let Ok(m) = self.msg_rx.try_recv() {
            arrived += 1;
            match m {
                UiMsg::Sessions(s) => {
                    // A new list means the directories may have moved: whatever
                    // was known about worktrees is dropped and re-read from disk
                    // when the rows are painted, and the same goes for the
                    // project grouping (a repository that appeared or moved).
                    self.worktrees.clear();
                    self.project_roots.clear();
                    self.branches.clear();
                    self.sessions = s;
                }
                UiMsg::SessionHits { query, ids } => {
                    if query == self.search {
                        self.search_hits = ids;
                    }
                }
                UiMsg::Providers(p) => {
                    self.providers = p;
                    // the modal may have opened before the first provider
                    // snapshot landed — fill the pre-selection once it does
                    if self.show_new && self.new_pair.is_none() {
                        self.new_pair = self
                            .providers
                            .iter()
                            .find(|x| x.is_default)
                            .or_else(|| self.providers.first())
                            .map(|x| x.id);
                    }
                }
                UiMsg::EditMode(on) => self.edit_hashline = on,
                UiMsg::FoldAlgo(algo) => self.fold_algo = algo,
                UiMsg::Proxy(cfg) => {
                    self.proxy_enabled = cfg.enabled;
                    self.proxy_host = cfg.host;
                    // 0 is "no port typed": the field stays empty rather than
                    // showing a zero the person never wrote.
                    self.proxy_port = if cfg.port > 0 {
                        cfg.port.to_string()
                    } else {
                        String::new()
                    };
                }
                UiMsg::Probed {
                    base_url,
                    models,
                    why,
                } => {
                    // Any answer ends the wait, a refusal included: only a
                    // successful list used to clear `probing`, so a probe against
                    // an endpoint that does not answer left this button showing
                    // "…" for the rest of the process.
                    self.probing = false;
                    // The list is taken only while the form still asks about that
                    // endpoint. The probe no longer waits inside the command pump,
                    // so it answers whenever it answers — and the URL entry is text
                    // the person can retype, or switch to another row, while the
                    // request is out. Models of some other provider must not land
                    // in this form.
                    if self.p_url.trim() == base_url.as_str() {
                        self.probed = models;
                    }
                    if let Some(why) = why {
                        let t = ctx.input(|i| i.time);
                        self.error = Some((format!("models: {why}"), t, false));
                    }
                }
                UiMsg::ContextBudget { sid, budget } => {
                    if let Some(a) = self.active.as_mut()
                        && a.session.id == sid
                    {
                        a.budget = Some(budget);
                    }
                }
                UiMsg::TailState { sid, broken } => {
                    if self.active.as_ref().is_some_and(|a| a.session.id == sid) {
                        self.retry_ready = broken;
                    }
                }
                UiMsg::SessionOpened(init) => self.on_session_opened(init),
                UiMsg::ViewRestore { sid, view } => self.on_view_restore(sid, view, ctx),
                UiMsg::SubagentOpened(init, agent) => self.open_subagent_tab(*init, agent),
                UiMsg::SubagentRoster { sid, kids } => {
                    // The children of the session being opened: remembered as
                    // subagents (so no per-child "turn finished" toast) and put back
                    // on the tool block that spawned them.
                    for k in kids.iter() {
                        self.subagent_sids.insert(k.0);
                    }
                    if let Some(a) = &mut self.active
                        && a.session.id == sid
                    {
                        a.attach_subagents(&kids);
                    }
                }
                UiMsg::Event(ev) => self.on_event(ev, ctx),
                UiMsg::Files { sid, path, rows } => {
                    if let Some(a) = &mut self.active
                        && a.session.id == sid
                    {
                        a.tree_children.insert(path, rows);
                    }
                }
                UiMsg::FilesFailed(path) => {
                    if let Some(a) = &mut self.active {
                        a.tree_failed.insert(path);
                    }
                }
                UiMsg::GitOutside {
                    sid,
                    untracked,
                    ignored,
                } => {
                    if let Some(a) = &mut self.active
                        && a.session.id == sid
                    {
                        // Replaced wholesale, not merged: a re-read must pick up
                        // a status change — a file git now knows about loses its
                        // gray — instead of keeping a cached colour.
                        a.tree_untracked = untracked.into_iter().collect();
                        a.tree_ignored = ignored.into_iter().collect();
                    }
                }
                UiMsg::FileContent { sid, path, lines } => {
                    if let Some(a) = &mut self.active {
                        if a.session.id != sid {
                            continue;
                        }
                        if let Some(tab) = a.tabs.iter_mut().find_map(|t| match t {
                            CenterTab::File(f) if f.path == path => Some(f),
                            _ => None,
                        }) {
                            match lines {
                                Some(lines) => {
                                    tab.lines = lines;
                                    tab.status = None;
                                }
                                None => {
                                    tab.status = Some("[binary or too large]".to_string());
                                }
                            }
                            tab.loading = false;
                        }
                    }
                }
                UiMsg::GitLog { sid, commits } => {
                    if let Some(a) = &mut self.active
                        && a.session.id == sid
                    {
                        a.commits = commits;
                        // An answer, empty or not, retires the reason for the
                        // last one: the list on screen is the current fact.
                        a.commits_note = None;
                    }
                }
                UiMsg::GitLogFailed { sid, why } => {
                    if let Some(a) = &mut self.active
                        && a.session.id == sid
                    {
                        a.commits_note = Some(why);
                    }
                }
                UiMsg::GitHead { sid, head } => {
                    if let Some(a) = &mut self.active
                        && a.session.id == sid
                    {
                        a.head = head;
                    }
                }
                UiMsg::Changes {
                    pick,
                    cmp,
                    files,
                    detail,
                    sid,
                } => {
                    if let Some(a) = &mut self.active
                        && a.session.id == sid
                    {
                        a.changes = Some(ChangesList {
                            pick,
                            cmp,
                            files,
                            detail,
                        });
                        a.changes_note = None;
                    }
                }
                UiMsg::Branches { sid, branches } => {
                    if let Some(a) = &mut self.active
                        && a.session.id == sid
                    {
                        a.changes_branches = branches;
                    }
                }
                UiMsg::FileSides {
                    sid,
                    path,
                    cmp,
                    left,
                    right,
                    rows,
                    note,
                } => {
                    if let Some(a) = &mut self.active {
                        if a.session.id != sid {
                            continue;
                        }
                        // Path AND comparison: one file opened under two commits is
                        // two tabs, and matching on the path alone answered the
                        // older tab and left the one that asked spinning.
                        if let Some(tab) = a.tabs.iter_mut().find_map(|t| match t {
                            CenterTab::Changes(r) if r.path == path && r.cmp == cmp => Some(r),
                            _ => None,
                        }) {
                            // Both copies and the row each of them sits on. The
                            // rows arrive already aligned from the worker, so a
                            // pane only paints — no walk over the diff per frame.
                            //
                            // What the reader had revealed is dropped: those ranges
                            // index the row grid of the copies that are being
                            // replaced, and painting line 1 900 of a file that no
                            // longer has one is worse than folding it again.
                            tab.left = left.unwrap_or_default();
                            tab.right = right.unwrap_or_default();
                            tab.rows = rows;
                            tab.open.clear();
                            tab.note = note;
                            tab.loading = false;
                        }
                    }
                }
                UiMsg::ChangesFailed(why) => {
                    if let Some(a) = &mut self.active {
                        // The list is dropped rather than kept looking current, and
                        // the reason stays on the panel: an empty list beside a
                        // sentence that says why beats a stale list that lies.
                        a.changes = None;
                        a.changes_note = Some(why);
                    }
                }
                UiMsg::Todo { sid, items } => {
                    if let Some(a) = &mut self.active
                        && a.session.id == sid
                    {
                        a.todo = items;
                    }
                }
                UiMsg::SubagentsOpened { rows, focus } => self.open_subagent_tabs(rows, focus),
                UiMsg::Subagents { sid, rows } => {
                    if let Some(a) = &mut self.active
                        && a.session.id == sid
                    {
                        // Newest first, decided here and not in the store: the
                        // store answers in creation order because that is the
                        // order that re-attaches children to their tool block,
                        // and a list of delegations is read from the top.
                        let mut rows = rows;
                        // A key order, said as one: `Reverse` instead of a
                        // hand-written comparator (which clippy correctly reads
                        // as a sort_by_key wearing a closure).
                        rows.sort_by_key(|row| std::cmp::Reverse(row.info.created_at));
                        a.subagents = rows;
                        a.subagents_loading = false;
                        a.subagents_note = None;
                    }
                }
                UiMsg::Background { sid, rows } => {
                    if let Some(a) = &mut self.active
                        && a.session.id == sid
                    {
                        a.bg = rows;
                        a.bg_loading = false;
                    }
                }
                UiMsg::ChatRows { sid, msgs } => {
                    // Idle-only, and it has to be: mid-turn `turn_row` is an index
                    // into the rows the stream is filling, and a wholesale
                    // replacement would move the ground under the turn writing
                    // itself.
                    if let Some(a) = &mut self.active
                        && a.session.id == sid
                        && !a.running
                    {
                        a.msgs = msgs;
                        a.turn_row = None;
                    }
                }
                UiMsg::SubagentsFailed { sid, note } => {
                    if let Some(a) = &mut self.active
                        && a.session.id == sid
                    {
                        // The rows it already has stay: a failed re-read of a
                        // panel is not a reason to erase what it last knew.
                        a.subagents_loading = false;
                        a.subagents_note = Some(note);
                    }
                }
                UiMsg::Toast(t) => {
                    let now = ctx.input(|i| i.time);
                    self.error = Some((t, now, true));
                }
                UiMsg::NotRunning(sid) => {
                    // Nothing to cancel and no `Idle` ever arriving: the composer
                    // unlocks here instead. Before this arm existed, pressing
                    // Interrupt on a session the daemon did not hold left the
                    // spinner spinning until that session was reopened.
                    if let Some(a) = &mut self.active
                        && a.session.id == sid
                        && a.running
                    {
                        a.running = false;
                        a.turn_row = None;
                        a.interrupting = false;
                        a.ask = None;
                    }
                }
                UiMsg::Error(e) => {
                    let t = ctx.input(|i| i.time);
                    self.error = Some((e, t, false));
                }
            }
        }
        arrived
    }

    /// `SessionOpened`: the answer to opening a session — refresh the active
    /// one in place, or rebuild with the stashed draft when another came up.
    fn on_session_opened(&mut self, init: Box<ActiveInit>) {
        // Every open a person asked for leaves its number, slow or
        // not: "no row in `perf.log`" must not be readable as "it was
        // fast" — that reading is what let 1500 ms hide for a day.
        // The worker writes a `read sid=…` line for the same click
        // with its queue share and its reading; what the person still
        // waited after that is this window's own share, and it is the
        // difference between the two lines.
        if let Some(at) = self.open_at.take() {
            let ms = at.elapsed().as_millis();
            crate::lifecycle::perf(&format!(
                "open sid={} total {ms} ms, {} rows",
                init.session.id,
                init.msgs.len()
            ));
        }
        self.retry_ready = init.retry;
        self.edit_user = None;
        let sid = init.session.id;
        // Opening a session is reading it: the bold title and the
        // attention counter stop claiming a turn that is on screen.
        self.unviewed.remove(&sid);
        self.errors.remove(&sid);
        let same = self.active.as_ref().map(|a| a.session.id) == Some(sid);
        if same {
            // Re-open of the active session (clicking its row or
            // switching models): refresh data in place — a full
            // rebuild would discard the unsent draft, pasted
            // images and open file tabs.
            let init = *init;
            let a = self.active.as_mut().unwrap();
            a.session = init.session;
            a.msgs = init.msgs;
            a.running = init.running;
            // The hold belongs to the turn being replaced; the
            // open flow re-sends the live state right after.
            a.paused = false;
            if !a.running {
                a.interrupting = false;
            }
            a.turn_row = None;
            if a.running {
                a.msgs.push(RenderMsg::new(Who::Assistant, ""));
                a.turn_row = Some(a.msgs.len() - 1);
            }
        } else {
            // Typed work belongs to the SESSION, not to this window:
            // an unsent message and the images pasted into it are
            // stashed when another session is opened and come back
            // when this one is. A click on a row must not eat a
            // half-typed prompt.
            if let Some(old) = self.active.take() {
                if old.input.trim().is_empty() && old.pending_images.is_empty() {
                    self.drafts.remove(&old.session.id);
                } else {
                    self.drafts
                        .insert(old.session.id, (old.input, old.pending_images));
                }
            }
            let mut act = Active::new(*init);
            if let Some((text, images)) = self.drafts.remove(&sid) {
                act.input = text;
                act.pending_images = images;
            }
            // A turn parked on a question is a state of the session,
            // not of this window: coming back has to find the card,
            // or what is left on screen is a spinner with no question
            // and nothing to answer.
            if self.ask_waiting.contains_key(&sid) {
                act.ask = parked_ask(&act.msgs);
            }
            self.active = Some(act);
            self.focus_input = true;
        }
        self.cmd(UiCmd::Files {
            sid,
            path: String::new(),
        });
        self.cmd(UiCmd::GitHead(sid));
    }

    /// The remembered view of the session just opened, applied only while
    /// the window for it is still pristine.
    fn on_view_restore(&mut self, sid: Uuid, view: ViewState, ctx: &Context) {
        // This answer lands just after the window for the session was
        // built, so it can lose to a click: if anything was opened,
        // expanded or picked in the meantime, that outranks a past
        // frame and the remembered view is dropped.
        let mut applied = false;
        let mut cmds = Vec::new();
        if let Some(a) = self.active.as_mut()
            && a.session.id == sid
            && a.is_pristine()
        {
            let dark = ctx.global_style().visuals.dark_mode;
            a.restore_view(&view, dark, &mut |c| cmds.push(c));
            applied = true;
        }
        if applied {
            for c in cmds {
                self.cmd(c);
            }
            self.cmd(UiCmd::Files {
                sid,
                path: String::new(),
            });
        }
    }

    /// One bus event: the session it belongs to folds it into its state, and
    /// the window decides what else it owes — a panel re-read, a call.
    fn on_event(&mut self, ev: BusEvent, ctx: &Context) {
        let sid = ev.session_id;
        self.track_events(sid, &ev.payload);
        if let Some(a) = &mut self.active {
            let tx = self.cmd_tx.clone();
            a.apply(&ev, &mut move |c| {
                let _ = tx.send(c);
            });
            // An open child tab is the transcript of its OWN session,
            // whose events ride the child's id. Without this fold the tab
            // would keep showing a frozen copy and lie about a child that
            // is still working. Its commands are dropped: the side panels
            // and the git chip belong to the session the person is in
            // (see `SubagentTab`).
            for t in a.tabs.iter_mut() {
                if let CenterTab::Subagent(sub) = t
                    && sub.chat.session.id == sid
                {
                    sub.chat.apply(&ev, &mut |_| {});
                }
            }
        }
        // out-of-window attention: the agent has a question or a run
        // just finished (skip while the user is looking, and for a
        // subagent, which would otherwise ring once per child for a turn
        // nobody waits on — the run a person is waiting for is the
        // spawner's. Nothing else is hidden by this: a child cannot ask
        // (the loop denies `ask` for children), so its `Idle` and its
        // `AskRequested` are the only things that ever ring from there.
        //
        // "Looking" is asked of the OS, not of egui: this drain also runs
        // from `App::logic`, the pass eframe uses while the window is
        // minimized, and there the last real frame's input is all that
        // exists — a stale "focused" would silence the one call whose
        // whole point is that nobody can see the window.
        if !self.is_looking(ctx) && !self.subagent_sids.contains(&sid) {
            match &ev.payload {
                AgentEvent::AskRequested { question, .. } => {
                    let name = self.session_name(sid);
                    let q = ellipsize(question, 140);
                    self.notify_outside("the agent asks", &format!("{name}: {q}"));
                }
                AgentEvent::Idle => {
                    let name = self.session_name(sid);
                    self.notify_outside("turn finished", &name);
                }
                _ => {}
            }
        }
    }

    /// The bookkeeping an event implies for sessions, wherever they are shown:
    /// ask bookkeeping and the panel re-reads it triggers.
    fn track_events(&mut self, sid: Uuid, payload: &AgentEvent) {
        // ask bookkeeping happens for every session (badges and
        // notifications must fire while its chat is not open)
        match payload {
            AgentEvent::AskRequested { call_id, .. } => {
                self.ask_waiting.insert(sid, call_id.clone());
            }
            // A turn ending while this window shows another session
            // is the moment the list owes a signal: the finished row
            // (bold + ✔) and, when it ended in an error, the ⚠ and the
            // attention counter. The ✔ claims nothing in the session on
            // screen — it is being read as it ends; the ⚠ lands wherever
            // the error ended, the list owing the word either way.
            AgentEvent::TurnEnd { stop_reason, .. } => {
                let shown = self.active.as_ref().is_some_and(|a| a.session.id == sid);
                if !shown {
                    self.unviewed.insert(sid);
                }
                if matches!(stop_reason, StopReason::Error) {
                    self.errors.insert(sid);
                } else {
                    // A later turn that ended clean retires an older
                    // error: the row's mark says what the LAST turn
                    // did, not the worst one ever seen.
                    self.errors.remove(&sid);
                }
            }
            // The same ending as `TurnEnd { Error }`, minus the event: a
            // turn that died before any answer arrived (a provider that
            // refused, a stream that never opened) bails out of the loop
            // to `run_turn`, which emits THIS instead — measured 2026-12-15
            // on a dead provider, where the list wore nothing because it
            // listened for the TurnEnd that never came. It marks the row
            // exactly the way the arm above does.
            AgentEvent::Error { .. } => {
                let shown = self.active.as_ref().is_some_and(|a| a.session.id == sid);
                if !shown {
                    self.unviewed.insert(sid);
                }
                self.errors.insert(sid);
            }
            // The answer IS the tool result, so the question stops
            // being open the moment it lands — even though the turn
            // runs on for a while afterwards and the old rule
            // ("clear on Idle") kept the "?" lit for the rest of it.
            AgentEvent::ToolCallEnd { call_id, .. }
                if self
                    .ask_waiting
                    .get(&sid)
                    .map(|c| c == call_id)
                    .unwrap_or(false) =>
            {
                self.ask_waiting.remove(&sid);
            }
            AgentEvent::SubagentProgress { child, .. } => {
                // A child started or stopped. The panel that lists
                // them is a frame out of date the moment that
                // happens, and it is the one panel a person sits
                // watching while a delegation runs.
                if let Some(a) = &self.active
                    && a.tab == SideTab::Subagents
                {
                    let sid = a.session.id;
                    let _ = self.cmd_tx.send(UiCmd::Subagents(sid));
                }
                self.subagent_sids.insert(*child);
            }
            // A job started, ended or was stopped. The tab that lists
            // them re-reads the registry: what the event carries is
            // THAT a row changed, never what that row says now.
            AgentEvent::BgJob { .. } => {
                if let Some(a) = &self.active
                    && a.tab == SideTab::Background
                {
                    let sid = a.session.id;
                    let _ = self.cmd_tx.send(UiCmd::Background(sid));
                }
            }
            // A notice is a row in the history with no stream
            // deltas around it. Written while the chat is idle:
            // re-read it at once. Written mid-turn: the boundary
            // re-read at `Idle` picks the row up by itself — a
            // wholesale replacement mid-turn would move the rows
            // the stream is filling (`turn_row` indexes into
            // them), and there is no debt to pay at the boundary
            // any more: every turn end re-reads the chat now.
            AgentEvent::BgNotice { .. } => {
                if let Some(a) = &self.active
                    && a.session.id == sid
                    && !a.running
                {
                    let _ = self.cmd_tx.send(UiCmd::RefreshChat(sid));
                }
            }
            AgentEvent::Idle => {
                self.ask_waiting.remove(&sid);
            }
            _ => {}
        }
    }
}

/// One frame with nothing in it, for tests that count frames rather than draw.
/// The texture deltas are cleared on purpose: a frame that uploads a font
/// texture hands them out, and epaint asserts when they are dropped unapplied —
/// which happens only when the fonts were not loaded yet, so a test that
/// ignored them passed on its own and failed inside the full suite.
#[cfg(test)]
pub(super) fn quiet_frame(ctx: &Context) {
    let mut out = ctx.run_ui(egui::RawInput::default(), |_ui| {});
    out.textures_delta.clear();
}
