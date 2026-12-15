// The left column: the list of sessions, what a row can be asked to do, and the
// landing page a window with no session shows.
//
// A row is where a session is chosen, renamed, deleted and — for a session
// already deleted — restored, so the confirmation for the one delete that loses
// something outside the session lives next to the row that offers it.

use super::*;

/// Which half of the sessions the left panel lists. Deleting a session archives
/// it, so the store keeps both kinds for ever; shown together, the deleted rows
/// would push the live ones down as they piled up, so the panel shows one kind
/// at a time and the deleted half is where a delete is undone.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SessionList {
    Active,
    Deleted,
}

/// How many rows a folded project shows: the preview the list owes its
/// "who is alive" answer without unfolding everything. A session whose turn
/// ended while another was on screen is shown past the cap — it is exactly
/// what the fold would hide.
const PREVIEW_LIMIT: usize = 5;

impl App {
    /// Cached "this session lives in a linked worktree", which is what decides
    /// whether its row offers to finish it off. The check reads `<cwd>/.git` — a
    /// file for a linked worktree, a directory for an ordinary checkout — so it
    /// costs a stat per session; the cache is for the painting, which happens
    /// every frame. A negative answer is cached too, because the rows that
    /// cannot be finished off are the majority of the list.
    pub(super) fn worktree_cached(
        &mut self,
        sid: Uuid,
        cwd: &str,
    ) -> Option<harness_core::git::LinkedWorktree> {
        if let Some(known) = self.worktrees.get(&sid) {
            return known.clone();
        }
        let found = harness_core::git::linked_worktree(cwd);
        self.worktrees.insert(sid, found.clone());
        found
    }

    /// cwd → its project root, cached: the list groups every row every frame,
    /// and `project_root` is a filesystem walk. Dropped and re-read whenever
    /// the session list is re-read (see `drain`), so a repository that appeared
    /// or moved is noticed. `None` = the directory is in no repository, which
    /// is the list's nameless first group.
    pub(super) fn project_root_cached(&mut self, cwd: &str) -> Option<std::path::PathBuf> {
        if let Some(hit) = self.project_roots.get(cwd) {
            return hit.clone();
        }
        let found = harness_core::git::project_root(cwd);
        self.project_roots.insert(cwd.to_string(), found.clone());
        found
    }

    /// cwd → its HEAD branch, cached: every painted row's tooltip names the
    /// branch, and `checkout_head` reads the files git wrote — once per
    /// directory per list re-read, not once per frame.
    pub(super) fn branch_cached(&mut self, cwd: &str) -> Option<String> {
        if let Some(known) = self.branches.get(cwd) {
            return known.clone();
        }
        let found = match harness_core::git::checkout_head(cwd) {
            harness_core::git::CheckoutHead::Branch(b) => Some(b),
            harness_core::git::CheckoutHead::Detached => Some("HEAD (detached)".to_string()),
            harness_core::git::CheckoutHead::NotGit => None,
        };
        self.branches.insert(cwd.to_string(), found.clone());
        found
    }

    pub(super) fn sessions_panel(&mut self, ui: &mut Ui) {
        self.sessions_header(ui);
        let filter = self.search.trim().to_lowercase();
        let hits = self.search_hits.clone();
        // The panel's inner width, measured OUTSIDE the ScrollArea and handed to
        // every row: inside a ScrollArea the width a widget measures itself
        // against is not the width it is drawn in, which is how a wrapped title
        // came back one line tall (see the row below).
        let inner_w = ui.available_width().max(120.0);
        let want_deleted = self.session_list == SessionList::Deleted;
        ScrollArea::vertical().show(ui, |ui| {
            let sessions = self.sessions.clone();
            let active_id = self.active.as_ref().map(|a| a.session.id);
            let sessions: Vec<&SessionRow> = sessions
                .iter()
                .filter(|row| {
                    row.session.archived == want_deleted
                        && (filter.is_empty()
                            || row.session.title.to_lowercase().contains(&filter)
                            || row.session.cwd.to_lowercase().contains(&filter)
                            || hits.contains(&row.session.id))
                })
                .collect();
            // Group the filtered rows by project, so the list reads as projects
            // with their sessions underneath. The nameless group (sessions in no
            // repository — scratch dirs, temp) is pinned to the front; the real
            // projects follow in the order their first, most recent, session
            // appears. The sort is stable, so each project's own sessions keep
            // the list's recency order.
            let mut rank_of: HashMap<Option<std::path::PathBuf>, usize> = HashMap::new();
            let mut next_rank = 1usize;
            let mut ranked: Vec<(usize, &SessionRow)> = Vec::new();
            for row in sessions.iter() {
                let root = self.project_root_cached(&row.session.cwd);
                let rank = match rank_of.get(&root) {
                    Some(r) => *r,
                    None => {
                        let r = if root.is_none() { 0 } else { next_rank };
                        if root.is_some() {
                            next_rank += 1;
                        }
                        rank_of.insert(root.clone(), r);
                        r
                    }
                };
                ranked.push((rank, *row));
            }
            ranked.sort_by_key(|(rank, _)| *rank);
            // The rows of each group as contiguous spans: the preview cap and
            // the group's attention counter read the group, not the loop's
            // position in it.
            let mut spans: Vec<(usize, usize, usize)> = Vec::new();
            for (i, &(rank, _)) in ranked.iter().enumerate() {
                match spans.last_mut() {
                    Some((r, _, len)) if *r == rank => *len += 1,
                    _ => spans.push((rank, i, 1)),
                }
            }
            let mut last_rank: Option<usize> = None;
            let mut group_collapsed = false;
            let mut cur_span: (usize, usize, usize) = (0, 0, 0);
            for (ri, &(rank, row)) in ranked.iter().enumerate() {
                // The group header, painted once when the rank changes. Its two
                // presses are recorded in locals and applied after the header, so
                // neither closure has to borrow `self` (a closure nested in
                // `ui.horizontal` cannot also hand `self` to the frame).
                if last_rank != Some(rank) {
                    last_rank = Some(rank);
                    let span = spans
                        .iter()
                        .find(|(r, _, _)| *r == rank)
                        .copied()
                        .unwrap_or((rank, ri, 1));
                    let collapsed = self.group_header(ui, row, span, &ranked, &filter);
                    cur_span = span;
                    group_collapsed = collapsed;
                }
                let s = &row.session;
                // A folded group still shows its most recent rows: the answer
                // to "who is alive" does not require unfolding every project.
                // The cap is the preview; a session whose turn ended while
                // another was on screen is shown past the cap — it is exactly
                // what the fold would hide.
                let gidx = ri - cur_span.1;
                if group_collapsed && gidx >= PREVIEW_LIMIT && !self.unviewed.contains(&s.id) {
                    continue;
                }
                // Which rows have a directory of their own is a property of the
                // directory the session works in, not of the session: only a
                // linked worktree does. A deleted session offers no delete to
                // answer, so its directory is not even looked at.
                let wt = if s.archived {
                    None
                } else {
                    self.worktree_cached(s.id, &s.cwd)
                };
                let renaming_this = self.renaming.as_ref().map(|(id, _)| *id) == Some(s.id);
                if renaming_this {
                    self.rename_edit(ui, s.id);
                    continue;
                }
                let badge_w = 18.0;
                let gap = ui.spacing().item_spacing.x;
                let resp = self.session_row(ui, row, active_id, inner_w, badge_w, gap);
                // The count a folded group hides, under its last shown row:
                // pressing it unfolds the project — the accordion press the
                // header wears, offered where the list runs out.
                let last_vis = (gidx..cur_span.2)
                    .rev()
                    .find(|k| {
                        *k < PREVIEW_LIMIT
                            || self
                                .unviewed
                                .contains(&ranked[cur_span.1 + *k].1.session.id)
                    })
                    .unwrap_or(gidx);
                if group_collapsed && gidx == last_vis && gidx + 1 < cur_span.2 {
                    let hidden = cur_span.2 - gidx - 1;
                    // Indented to the session titles, not the group header:
                    // the count belongs to the project's rows, under the last
                    // one of them, so it reads as part of the project.
                    ui.horizontal(|ui| {
                        ui.add_space(badge_w + gap);
                        if ui
                            .small_button(format!("▸ {hidden} more"))
                            .on_hover_text("show the rest of this project")
                            .clicked()
                        {
                            let key = self
                                .project_root_cached(&s.cwd)
                                .map(|p| p.to_string_lossy().into_owned())
                                .unwrap_or_default();
                            self.project_expanded = Some(key);
                        }
                    });
                }
                // What a row can do is in the menu under the right mouse button,
                // and rename also answers a double-click on its title. Three
                // always-visible buttons per row made the list unreadable and
                // gave delete a single press with no confirmation at all.
                if resp.double_clicked() {
                    self.renaming = Some((s.id, s.title.clone()));
                    self.rename_focus = true;
                } else if resp.clicked() {
                    let at = std::time::Instant::now();
                    self.open_at = Some(at);
                    self.cmd(UiCmd::OpenSession {
                        sid: s.id,
                        clicked: Some(at),
                    });
                }
                resp.context_menu(|ui| self.row_menu(ui, s, wt));
            }
            if sessions.is_empty() {
                let line = if want_deleted {
                    "nothing deleted"
                } else {
                    "no sessions yet"
                };
                ui.label(RichText::new(line).weak().italics());
            }
        });
    }

    /// The panel's top strip: the title, the attention counter, the half
    /// switch and the search box.
    fn sessions_header(&mut self, ui: &mut Ui) {
        // The attention counter: how many sessions of the half being shown
        // carry a mark to look at — a turn that ended, a question, an error.
        // Computed over the whole list, not the painted rows: a session
        // folded away still counts, and a session in two sets is one session.
        let want_deleted = self.session_list == SessionList::Deleted;
        let attention: usize = self
            .sessions
            .iter()
            .filter(|r| r.session.archived == want_deleted)
            .filter(|r| {
                self.unviewed.contains(&r.session.id)
                    || self.errors.contains(&r.session.id)
                    || self.ask_waiting.contains_key(&r.session.id)
            })
            .count();
        ui.horizontal(|ui| {
            ui.label(RichText::new("sessions").strong());
            if attention > 0 {
                ui.label(
                    RichText::new(format!("! {attention}"))
                        .strong()
                        .color(egui::Color32::from_rgb(210, 153, 34)),
                )
                .on_hover_text(format!(
                    "{attention} session(s) finished a turn, wait for your answer \
                     or ended with an error"
                ));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                // No refresh button: the worker re-reads the list at every
                // boundary that can change it (turn start/end, create, rename,
                // archive, delete, open) and again after a dropped bus event, so
                // a manual refresh had nothing left to do except look pressable.
                // creating lives in a modal (reached from here, and from the
                // welcome pane) so the form stays reachable no matter how
                // long the list below grows
                if ui.button("+").on_hover_text("new session").clicked() {
                    self.open_new_session();
                }
                // One pair of words for the half of the list that is shown. No
                // counts beside them: the panel is 270 px wide, and a number
                // that changes while a turn runs is one more thing to repaint.
                let shown_deleted = ui.selectable_label(
                    self.session_list == SessionList::Deleted,
                    RichText::new("deleted").small(),
                );
                if shown_deleted.clicked() {
                    self.session_list = SessionList::Deleted;
                }
                let shown_active = ui.selectable_label(
                    self.session_list == SessionList::Active,
                    RichText::new("active").small(),
                );
                if shown_active.clicked() {
                    self.session_list = SessionList::Active;
                }
                shown_deleted.on_hover_text("sessions that were deleted — restore them here");
                shown_active.on_hover_text("sessions that are not deleted");
            });
        });
        // filter box: titles match live client-side; message content hits
        // arrive via UiMsg::SessionHits (worker runs the SQLite search).
        // NOTE: f32::INFINITY here would propagate through the panel's
        // min-size measurement and inflate the whole sessions panel
        let se = ui.add(
            TextEdit::singleline(&mut self.search)
                .desired_width(ui.available_width().max(80.0))
                .hint_text("search sessions…"),
        );
        if se.changed() {
            let q = self.search.trim().to_string();
            self.search_hits.clear();
            if q.chars().count() >= 2 {
                self.cmd(UiCmd::SearchSessions(q));
            }
        }
    }

    /// A project group's header, painted once when the rank changes: its
    /// accordion press and its `+` are applied here. Returns whether the
    /// group is collapsed — a folded group shows only its preview.
    fn group_header(
        &mut self,
        ui: &mut Ui,
        row: &SessionRow,
        span: (usize, usize, usize),
        ranked: &[(usize, &SessionRow)],
        filter: &str,
    ) -> bool {
        // The counter a group's header wears: rows of this group
        // that carry a mark to look at — a turn that ended, a question, an error.
        let group_attention = ranked[span.1..span.1 + span.2]
            .iter()
            .filter(|(_, r)| {
                self.unviewed.contains(&r.session.id)
                    || self.errors.contains(&r.session.id)
                    || self.ask_waiting.contains_key(&r.session.id)
            })
            .count();
        let root = self.project_root_cached(&row.session.cwd);
        let key = root
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        let name = match &root {
            Some(p) => p
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| p.to_string_lossy().into_owned()),
            None => "(no project)".to_string(),
        };
        // A search overrides the collapse state: what matched has to
        // be seen, whether or not its project was folded away.
        let collapsed = filter.is_empty() && self.project_expanded.as_deref() != Some(key.as_str());
        let arrow = if collapsed { "▸" } else { "▾" };
        let title = format!("{arrow} {}", ellipsize(&name, 24));
        let path_hint = root.as_ref().map(|p| p.to_string_lossy().into_owned());
        let mut toggle = false;
        let mut pressed_plus = false;
        ui.horizontal(|ui| {
            let head = ui.selectable_label(false, RichText::new(title).strong());
            let head = match &path_hint {
                Some(p) => head.on_hover_text(p.clone()),
                None => head,
            };
            if head.clicked() {
                toggle = true;
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .button("+")
                    .on_hover_text("new session in this project")
                    .clicked()
                {
                    pressed_plus = true;
                }
                if group_attention > 0 {
                    ui.label(
                        RichText::new(format!("! {group_attention}"))
                            .strong()
                            .color(egui::Color32::from_rgb(210, 153, 34)),
                    )
                    .on_hover_text(format!(
                        "{group_attention} session(s) in this project finished \
                                     a turn, wait for your answer or ended with an error"
                    ));
                }
            });
        });
        if toggle {
            // accordion: opening a project closes whichever one was
            // open; clicking the open one closes it
            self.project_expanded = if collapsed { Some(key) } else { None };
        }
        if pressed_plus {
            match &root {
                Some(p) => self.open_new_session_in_project(p.to_string_lossy().into_owned()),
                None => self.open_new_session(),
            }
        }
        collapsed
    }

    /// The inline rename box of one row, answered in place: Enter or leaving
    /// the box commits the typed name, Escape cancels.
    fn rename_edit(&mut self, ui: &mut Ui, sid: Uuid) {
        let mut buf = self.renaming.take().unwrap();
        let width = ui.available_width();
        let resp = ui.add(TextEdit::singleline(&mut buf.1).desired_width(width));
        if self.rename_focus {
            // grab once at rename start; re-grabbing every frame
            // yanks focus away from the composer meanwhile
            resp.request_focus();
            self.rename_focus = false;
        }
        let enter = ui.input(|i| i.key_pressed(egui::Key::Enter));
        let esc = ui.input(|i| i.key_pressed(egui::Key::Escape));
        // Leaving the box is an answer as good as Enter: the name that
        // was typed is what the session is to be called. Only Escape
        // says "nothing changed" - a click on another row was never
        // that, and used to leave the row sitting in edit mode with the
        // typed name silently discarded. Escape keeps precedence, being
        // the one key whose whole job is to cancel.
        if esc {
            self.renaming = None;
        } else if enter || resp.lost_focus() {
            let title = buf.1.trim().to_string();
            if !title.is_empty() {
                self.cmd(UiCmd::RenameSession {
                    sid,
                    title: title.clone(),
                });
                if let Some(a) = &mut self.active
                    && a.session.id == sid
                {
                    a.session.title = title;
                }
            }
            self.renaming = None;
        } else {
            self.renaming = Some(buf);
        }
    }

    /// One session row: the text column, the badge column, and the cursor
    /// advanced past the whole row. Returns the response the row's presses
    /// and its menu read.
    fn session_row(
        &mut self,
        ui: &mut Ui,
        row: &SessionRow,
        active_id: Option<Uuid>,
        inner_w: f32,
        badge_w: f32,
        gap: f32,
    ) -> egui::Response {
        let s = &row.session;
        let waiting = row.running && self.ask_waiting.contains_key(&s.id);
        // Two columns, and the badge is not inside the title block. It was
        // painted into a left gutter on the theory that a layout sibling
        // would widen the panel - true (270 px became 649 for one long
        // running title, and the width could not be dragged back while the
        // turn ran) - but the gutter left the title measured against the
        // ScrollArea's own width, which is not the width it is drawn in:
        // the label came back ONE line tall and then wrapped into three,
        // and the extra lines ran over the path and over the session below
        // it. So: a badge column with a fixed width, and a text column
        // handed its width rather than asking for one.
        //
        // Both are then PLACED, not flowed. `ui.horizontal` centres every
        // child on the centre line of its row, and that line MOVES while
        // the row is built - the second child is centred against a row
        // already grown by the first - so a badge handed a 16 px column in
        // a two-line row came out pinned to the top of it, which is the
        // spinner sitting at the top of a running session's row (author,
        // 2026-11-29). Here the text column is laid out first and decides
        // the row's height, the badge is centred in that height, and the
        // cursor is advanced once, past the whole row.
        let text_w = (inner_w - badge_w - gap).max(40.0);
        let left = ui.cursor().min.x;
        let top = ui.cursor().min.y;
        // What the row's tooltip and bold read: the project's name and
        // branch (cached off the files git wrote), and whether this
        // turn ended while another session was on screen.
        let unviewed_here = self.unviewed.contains(&s.id);
        let branch_here = self.branch_cached(&s.cwd);
        let project_here = self.project_root_cached(&s.cwd).map(|p| {
            p.file_name()
                .map(|f| f.to_string_lossy().into_owned())
                .unwrap_or_else(|| p.to_string_lossy().into_owned())
        });
        let text_ir = ui.scope_builder(
            egui::UiBuilder::new()
                .max_rect(egui::Rect::from_min_size(
                    egui::pos2(left + badge_w + gap, top),
                    egui::vec2(text_w, 0.0),
                ))
                .layout(egui::Layout::top_down(egui::Align::Min)),
            |ui| {
                let text = RichText::new(s.title.clone());
                // A deleted session reads as what it is: history that is
                // still there to read, not something to run. It sits on
                // the deleted half of the list, where every row is one
                // restore away from being live again.
                let title = if s.archived {
                    text.weak()
                } else if unviewed_here {
                    text.strong()
                } else {
                    text
                };
                // The tooltip carries what the header carries for the
                // open session: project, title, branch, full path.
                let mut tip: Vec<&str> = Vec::new();
                if let Some(p) = &project_here {
                    tip.push(p.as_str());
                }
                tip.push(&s.title);
                if let Some(b) = &branch_here {
                    tip.push(b.as_str());
                }
                tip.push(&s.cwd);
                ui.selectable_label(Some(s.id) == active_id, title)
                    .on_hover_text(tip.join("\n"))
            },
        );
        let resp = text_ir.inner;
        let row_h = text_ir.response.rect.height().max(18.0);
        // The badge in the middle of the row it belongs to. The `?` has
        // its height measured, because centring means knowing what is
        // being centred; the spinner is painted at a rect, so it cannot
        // disagree with the row about where it is.
        let badge_h = if waiting {
            // measured through the same RichText the label is built from:
            // egui resolves the font by `RichText`'s own rules, and a
            // hand-built FontId is a guess about the line height, which
            // is precisely what the centring is about to divide.
            let mut job = LayoutJob::default();
            RichText::new("?").strong().append_to(
                &mut job,
                ui.style(),
                egui::FontSelection::Default,
                egui::Align::Center,
            );
            ui.painter().layout_job(job).rect.height()
        } else {
            13.0
        };
        let badge = egui::Rect::from_min_size(
            egui::pos2(left, top + ((row_h - badge_h) / 2.0).max(0.0)),
            egui::vec2(badge_w, badge_h),
        );
        if waiting {
            // the turn is parked on a question, not streaming
            ui.scope_builder(
                egui::UiBuilder::new()
                    .max_rect(badge)
                    .layout(egui::Layout::top_down(egui::Align::Center)),
                |ui| {
                    ui.add(
                        egui::Label::new(
                            RichText::new("?")
                                .strong()
                                .color(egui::Color32::from_rgb(210, 153, 34)),
                        )
                        .selectable(false),
                    )
                    .on_hover_text("the agent is waiting for your answer");
                },
            );
        } else if row.running {
            // A held turn wears the pause mark where a spinner would
            // be, so the list does not claim work is moving while it
            // is parked. The hold is the daemon's own answer per
            // session (`SessionRow.paused`), so a folded project's row
            // wears the mark too, not only the open session's.
            let held = row.paused;
            if held {
                pause_glyph(ui, badge, ui.visuals().weak_text_color());
            } else {
                // running sessions wear a spinner: the list otherwise
                // looks inert while the agent streams
                egui::Spinner::new().size(13.0).paint_at(ui, badge);
            }
        } else if self.errors.contains(&s.id) {
            // A turn that ended in an error, wherever it ended — the row
            // on screen included: the warning wears where a spinner would,
            // and retires on open or when a later turn ends clean.
            warn_glyph(ui, badge, WARN_AMBER);
            ui.interact(badge, ui.scope_id().with(("warn", s.id)), Sense::hover())
                .on_hover_text("the turn ended with an error");
        } else if unviewed_here {
            // A turn that ended while another session was on screen: the
            // check is the bold title's twin — both retire on open.
            check_glyph(ui, badge, DONE_GREEN);
            ui.interact(badge, ui.scope_id().with(("done", s.id)), Sense::hover())
                .on_hover_text("the turn ended while another session was on screen");
        }
        ui.advance_cursor_after_rect(egui::Rect::from_min_max(
            egui::pos2(left, top),
            egui::pos2(left + badge_w + gap + text_w, top + row_h),
        ));
        resp
    }

    /// What a row can do is in the menu under the right mouse button.
    fn row_menu(
        &mut self,
        ui: &mut Ui,
        s: &Session,
        wt: Option<harness_core::git::LinkedWorktree>,
    ) {
        if ui.button("rename").clicked() {
            self.renaming = Some((s.id, s.title.clone()));
            self.rename_focus = true;
            ui.close();
        }
        ui.separator();
        // ONE word for both kinds of session, because from here they
        // read the same: the row leaves the list, and what a person
        // expects back is the conversation. What differs is whether
        // anything ELSE goes with it, and that is what the hover text
        // and — for a worktree — the modal answer.
        if s.archived {
            if ui
                .button("restore")
                .on_hover_text("put this session back in the active list")
                .clicked()
            {
                self.cmd(UiCmd::SetArchived {
                    sid: s.id,
                    archived: false,
                });
                ui.close();
            }
        } else {
            let named = wt
                .as_ref()
                .and_then(|w| w.branch.as_deref())
                .map(|b| format!(" (on branch {b})"))
                .unwrap_or_default();
            let hover = match &wt {
                // A worktree owns a DIRECTORY: what goes with the row
                // does not come back, so this is the one session type
                // that is asked first.
                Some(_) => format!(
                    "delete the session and its worktree directory{named}\n\
                                 the branch and its commits stay"
                ),
                None => "delete the session — the conversation stays and\n\
                                     comes back from the deleted list"
                    .to_string(),
            };
            if ui.button("delete").on_hover_text(hover).clicked() {
                match wt {
                    Some(w) => {
                        self.archive_wt = Some(ArchiveAsk {
                            sid: s.id,
                            path: s.cwd.clone(),
                            branch: w.branch,
                        });
                    }
                    None => {
                        // Nothing but the row is at stake, so the press
                        // is the whole answer: no modal between an
                        // intention this small and the list it changes.
                        // The window lets go of the session it was
                        // showing, exactly as the worktree path does:
                        // what is open must not stay open as a session
                        // that no longer takes turns.
                        if self.active.as_ref().map(|a| a.session.id) == Some(s.id) {
                            self.active = None;
                        }
                        self.cmd(UiCmd::SetArchived {
                            sid: s.id,
                            archived: true,
                        });
                    }
                }
                ui.close();
            }
        }
    }

    /// The landing page, when no session is open: nothing but the agent's own
    /// mark, centered. What used to sit here was the provider/model table
    /// ("Model entries", refresh / edit / check / ×) — an unlabelled grid that
    /// read like an error screen, while configuring an endpoint is not what one
    /// looks for on a landing page. Both doors stay where they always were and
    /// stay reachable without a session: `+` in the Sessions panel, `⚙` in the
    /// header (which also carries the settings window).
    pub(super) fn welcome(&mut self, ui: &mut Ui) {
        let avail = ui.available_rect_before_wrap();
        // Scaled to the panel, but clamped: this machine is 3840x2160 at 200%,
        // where an unclamped mark would fill the whole central panel.
        let box_px = (avail.height().min(avail.width()) * 0.26).clamp(88.0, 190.0);
        let title_px = (box_px * 0.19).clamp(17.0, 30.0);
        let gap = (box_px * 0.12).round();

        let ppp = ui.ctx().pixels_per_point().max(0.5);
        let mut logo_h = 0.0f32;
        let logo = self.logo_texture(ui).map(|tex| {
            // the art is square today; keep the ratio anyway so a replaced PNG
            // never gets stretched
            let sz = tex.size_vec2();
            let aspect = sz.x / sz.y.max(1.0);
            // ...but never past the art's own pixels: the icon is 256 px, and on
            // this 3840x2160 @200% screen the panel-based size would ask for 380
            // physical px of detail that does not exist, i.e. a blurry mark
            let box_px = box_px.min(sz.x.max(sz.y) / ppp);
            let size = if aspect >= 1.0 {
                egui::vec2(box_px, box_px / aspect)
            } else {
                egui::vec2(box_px * aspect, box_px)
            };
            logo_h = size.y;
            (tex.id(), size)
        });

        // Measure the title before painting it, through the same RichText the
        // label will use: egui resolves the font through `RichText`'s own rules,
        // so a hand-built FontId is a guess, and a guessed line height puts the
        // block above or below the middle as soon as the font-size setting moves.
        let mut job = LayoutJob::default();
        RichText::new(APP_NAME).size(title_px).strong().append_to(
            &mut job,
            ui.style(),
            egui::FontSelection::Default,
            egui::Align::Center,
        );
        let title = ui.painter().layout_job(job);
        let block_h = logo_h + if logo.is_some() { gap } else { 0.0 } + title.rect.height();
        // Both parts are placed by explicit rects. egui 0.37 will not center a
        // `Label` for us: in a centered layout AND inside `Ui::put`, the galley
        // starts AT the center (measured: a label in a rect 300..580 paints its
        // glyphs from x=440), which is half the text width off. The headless test
        // below catches exactly that; a screenshot of this window would not,
        // because external captures of it come back white.
        // The title is painted as a galley rather than a `Label` widget: nothing
        // on this page is interactive, and only the direct paint honors the
        // computed position.
        let x = avail.center().x;
        let mut y = avail.min.y + ((avail.height() - block_h) * 0.5).max(0.0);
        if let Some((id, size)) = logo {
            let rect = egui::Rect::from_min_size(egui::pos2(x - size.x * 0.5, y), size);
            ui.put(rect, egui::Image::new((id, size)));
            y += size.y + gap;
        }
        ui.painter().galley(
            egui::pos2(x - title.rect.width() * 0.5, y),
            title,
            ui.visuals().strong_text_color(),
        );
        #[cfg(test)]
        {
            self.landing_avail = Some(avail);
        }
    }

    /// The baked PNG decoded into a texture, once per process. egui cannot paint
    /// a PNG without a loader, and the `data:` loader in main.rs exists for the
    /// user's pictures; decoding the bundled art here keeps the landing page out
    /// of that pipeline. No art (or a broken PNG) means no image, not a placeholder.
    pub(super) fn logo_texture(&mut self, ui: &Ui) -> Option<egui::TextureHandle> {
        if self.logo_tex.is_none() {
            let img = image::load_from_memory(LOGO_PNG).ok()?.to_rgba8();
            let (w, h) = img.dimensions();
            self.logo_tex = Some(ui.ctx().load_texture(
                "app-logo",
                egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &img.into_raw()),
                egui::TextureOptions::LINEAR,
            ));
        }
        self.logo_tex.clone()
    }
}

/// The pending confirmation of `ArchiveWorktree`: what the dialog has to name
/// before the click — the session, the directory that will be deleted, the
/// branch that will be left alone. Captured when the button is pressed, so the
/// warning describes the state the reader agreed to.
#[derive(Clone)]
pub(super) struct ArchiveAsk {
    pub(super) sid: Uuid,
    pub(super) path: String,
    pub(super) branch: Option<String>,
}

/// The directory the dialog promises, computed from the session's cwd. The
/// worker asks git for the repository's top level, which can sit above the
/// session directory; the toast after the click names the path really made.
pub(super) fn worktree_preview(cwd: &str, branch: &str) -> String {
    let root = std::path::Path::new(cwd);
    let name = root
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let parent = root
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| root.to_path_buf());
    parent
        .join(harness_core::git::worktree_dir_name(&name, branch))
        .to_string_lossy()
        .into_owned()
}

/// What the move dialog says about a directory, and whether it will let the
/// session move there. The line answers "what changes if this is pressed", and a
/// branch is part of what changes: the header chip reads HEAD of the cwd. So a
/// target that is a checkout names its branch, a target that is somebody else's
/// worktree names whose, and a directory that is nobody's repository says the
/// chip will go blank. The worker applies the same refusals again — this line is
/// drawn from what was on disk a frame ago, and a path typed by hand is not
/// trusted on sight.
pub(super) fn describe_move(from: &str, target: &str) -> (String, bool) {
    use harness_core::git::CheckoutHead;
    if target.is_empty() {
        return ("type or pick a directory".into(), false);
    }
    let at = std::path::Path::new(target);
    if !at.is_absolute() {
        return ("an absolute path is expected".into(), false);
    }
    if !at.is_dir() {
        return ("no such directory".into(), false);
    }
    if !from.is_empty() && std::path::Path::new(from) == at {
        return ("this is where the session already works".into(), false);
    }
    let head = match harness_core::git::checkout_head(target) {
        CheckoutHead::Branch(b) => format!("branch there: {b}"),
        CheckoutHead::Detached => "detached HEAD there — no branch to name".into(),
        CheckoutHead::NotGit => "not a git checkout — the branch chip goes blank".into(),
    };
    let line = match harness_core::git::linked_worktree(target) {
        Some(w) => format!("{head} · a worktree of {}", w.main.display()),
        None => head,
    };
    (line, true)
}

/// What a row in the Git list has to say about itself: the commit the session
/// started on (the anchor of the whole conversation), and the commit the Changes
/// panel is currently showing. Marks only — a row is never pre-selected as
/// anything, which is what used to make the comparison start from a choice nobody
/// had made.
pub(super) fn commit_marks(c: &Commit, a: &Active) -> Vec<&'static str> {
    let mut m = Vec::new();
    if a.session
        .baseline_commit
        .as_deref()
        .is_some_and(|b| b == c.hash || b.starts_with(&c.short))
    {
        m.push("start");
    }
    // The commit whose files the Changes panel is listing right now.
    if matches!(&a.changes_pick, harness_core::git::ChangesTarget::Commit { hash } if hash == &c.hash)
    {
        m.push("changes");
    }
    m
}
