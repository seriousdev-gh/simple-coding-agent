// The right column: the file tree, the Changes list and the subagents, in tabs
// that share one remembered view.
//
// The tree is drawn from the snapshot the worker sent (`UiMsg::DirEntries`), never
// from the disk: a frame must not block on a directory read.

use super::*;
use harness_core::text::take_graphemes;

impl App {
    pub(super) fn side_panel(&mut self, ui: &mut Ui) {
        let mut cmds: Vec<UiCmd> = Vec::new();
        let mut refresh_root = false;
        let mut open_wt = false;
        let Some(a) = &mut self.active else { return };
        ui.horizontal(|ui| {
            for (tab, label) in [
                (SideTab::Files, "files"),
                (SideTab::Git, "git"),
                (SideTab::Changes, "changes"),
                (SideTab::Todo, "todo"),
                (SideTab::Subagents, "subagents"),
                (SideTab::Background, "background"),
            ] {
                if ui.selectable_label(a.tab == tab, label).clicked() {
                    a.tab = tab;
                    a.panel_asks(&mut |c| cmds.push(c));
                }
            }
        });
        ui.separator();

        match a.tab {
            SideTab::Files => files_tab(ui, a, &mut cmds, &mut refresh_root),
            SideTab::Git => git_tab(ui, a, &mut cmds, &mut open_wt),
            SideTab::Changes => changes_tab(ui, a, &mut cmds),
            SideTab::Todo => todo_tab(ui, a),
            SideTab::Subagents => subagents_tab(ui, a, &mut cmds),
            SideTab::Background => background_tab(ui, a, &mut cmds),
        }
        if open_wt {
            self.wt_open = true;
            self.wt_branch.clear();
        }
        if refresh_root {
            a.tree_children.clear();
            a.tree_failed.clear();
            let sid = a.session.id;
            cmds.push(UiCmd::Files {
                sid,
                path: String::new(),
            });
        }
        for c in cmds {
            self.cmd(c);
        }
    }
}

/// Recursive lazy tree: renders cached children, requests missing ones.
///
/// `outside` says the row ABOVE this directory lives outside git (untracked
/// or ignored), so every row below inherits the gray: an ignored directory is
/// one record — git never lists its contents — so its children have no record
/// of their own to match.
pub(super) fn tree_rows(
    ui: &mut Ui,
    a: &mut Active,
    path: &str,
    depth: usize,
    outside: bool,
    cmds: &mut Vec<UiCmd>,
) {
    let rows = match a.tree_children.get(path) {
        Some(r) => r.clone(),
        None => {
            if a.tree_failed.contains(path) {
                ui.horizontal(|ui| {
                    ui.add_space(depth as f32 * 13.0);
                    ui.label(RichText::new("[unreadable]").weak().small().italics());
                });
                return;
            }
            if path.is_empty() || a.expanded.contains(path) {
                cmds.push(UiCmd::Files {
                    sid: a.session.id,
                    path: path.to_string(),
                });
            }
            ui.horizontal(|ui| {
                ui.add_space(depth as f32 * 13.0);
                ui.label(RichText::new("…").weak().small());
            });
            return;
        }
    };
    for e in rows {
        let joined = if path.is_empty() {
            e.name.clone()
        } else {
            format!("{path}/{}", e.name)
        };
        if e.is_dir {
            let open = a.expanded.contains(&joined);
            // The gray of a directory inherits to its children (see `outside`).
            let gray = row_is_outside(a, &joined, outside);
            // A gray row drops the bold: the muted colour IS the signal.
            let name = if gray {
                RichText::new(e.name.clone()).weak().small()
            } else {
                RichText::new(e.name.clone()).strong().small()
            };
            let clicked = ui
                .horizontal(|ui| {
                    ui.add_space(depth as f32 * 13.0);
                    let toggled = icon_button(ui, if open { "−" } else { "+" });
                    ui.link(name)
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .clicked()
                        || toggled.clicked()
                })
                .inner;
            if clicked {
                a.toggle_dir(joined.clone(), &mut |c| cmds.push(c));
            }
            if open {
                tree_rows(ui, a, &joined, depth + 1, gray, cmds);
            }
        } else {
            let active_file = matches!(
                a.tabs.get(a.tab_ix),
                Some(CenterTab::File(f)) if f.path == joined
            );
            // Gray wins over the open-file colour: the row's job here is to say
            // whether the entry lives in git, and a file outside git stays gray
            // whatever tabs hold it.
            let gray = row_is_outside(a, &joined, outside);
            let clicked = ui
                .horizontal(|ui| {
                    ui.add_space(depth as f32 * 13.0);
                    let rt = if gray {
                        RichText::new(e.name.clone()).weak().small()
                    } else if active_file {
                        RichText::new(e.name.clone())
                            .small()
                            .color(Color32::from_rgb(74, 158, 255))
                    } else {
                        RichText::new(e.name.clone()).small()
                    };
                    ui.link(rt).clicked()
                })
                .inner;
            if clicked {
                let dark = ui.style().visuals.dark_mode;
                a.open_file(joined, None, dark, &mut |c| cmds.push(c));
            }
        }
    }
}

/// Does this tree path live outside git — untracked or ignored — or stand
/// inside something that does? The two halves match differently, because git
/// reports them differently: an ignored entry appears as ITSELF (a directory
/// collapsed to one record by `--ignored=matching`, an ignored file by name),
/// while an untracked directory appears only through its files (`-uall`), so
/// its own row is matched by prefix. `inherited` carries the gray down from a
/// row above.
fn row_is_outside(a: &Active, path: &str, inherited: bool) -> bool {
    inherited
        || a.tree_ignored.contains(path)
        || a.tree_untracked.contains(path)
        || a.tree_untracked
            .iter()
            .any(|q| q.starts_with(path) && q.as_bytes().get(path.len()) == Some(&b'/'))
}

/// The Files tab: the ⟳ header row and the recursive tree.
fn files_tab(ui: &mut Ui, a: &mut Active, cmds: &mut Vec<UiCmd>, refresh_root: &mut bool) {
    ui.horizontal(|ui| {
        // right-to-left with the button first: a left-aligned full
        // path label set the panel's min width to the whole string,
        // so the pane refused to shrink and jumped when switching tabs
        // The path is NOT repeated here: the top header carries the
        // open session's context (project · title · ~/path ·
        // branch) and the row tooltips carry it per session, so a
        // third copy in the Files header was noise (spec §7).
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.small_button("⟳").clicked() {
                *refresh_root = true;
            }
        });
    });
    ui.separator();
    ScrollArea::vertical()
        .id_salt("filetree")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            tree_rows(ui, a, "", 0, false, cmds);
        });
}

/// The Git tab: the worktree button and the commit log.
fn git_tab(ui: &mut Ui, a: &mut Active, cmds: &mut Vec<UiCmd>, open_wt: &mut bool) {
    ui.horizontal(|ui| {
        if ui
            .small_button("worktree…")
            .on_hover_text("cut a branch from HEAD and check it out next to the project")
            .clicked()
        {
            *open_wt = true;
        }
    });
    ui.separator();
    let commits = a.commits.clone();
    let sid = a.session.id;
    if commits.is_empty() {
        ui.label(RichText::new("loading / no commits").weak().italics());
    }
    ui.label(
        RichText::new("click a commit to see what it changed, and what it said.")
            .weak()
            .small(),
    );
    ScrollArea::vertical().id_salt("gitlog").show(ui, |ui| {
        for c in commits {
            let marks = commit_marks(&c, a);
            let mut rt = RichText::new(format!("{} {}", c.short, shorten(&c.subject, 44))).small();
            if marks.contains(&"start") {
                rt = rt.strong().color(Color32::from_rgb(210, 153, 34));
            }
            let hash = c.hash.clone();
            let subject = c.subject.clone();
            // Bold while the Changes panel is showing THIS commit, so
            // the row that produced the list on the left is findable.
            let shown = matches!(
                &a.changes_pick,
                harness_core::git::ChangesTarget::Commit { hash: h } if h == &hash
            );
            if shown {
                rt = rt.strong();
            }
            ui.horizontal(|ui| {
                // The row opens the commit IN the Changes panel — its
                // files with its message above them. This used to send
                // `git show`'s whole body to a text pane that could not
                // open a file, fold a hunk, or say what a file was.
                if ui.link(rt).on_hover_text(subject).clicked() {
                    a.changes_pick =
                        harness_core::git::ChangesTarget::Commit { hash: hash.clone() };
                    a.tab = SideTab::Changes;
                    let target = a.changes_target();
                    cmds.push(UiCmd::Changes { sid, target });
                }
                for m in marks {
                    ui.label(RichText::new(format!("[{m}]")).weak().small());
                }
            });
            ui.label(
                RichText::new(format!("{} · {}", c.author, c.date))
                    .weak()
                    .small(),
            );
            ui.separator();
        }
    });
}

/// The Changes tab: the comparison question, then its answer as a list.
fn changes_tab(ui: &mut Ui, a: &mut Active, cmds: &mut Vec<UiCmd>) {
    let dark = ui.visuals().dark_mode;
    changes_picker(ui, a, cmds);
    // The commit whose files these are, in its own words. The panel
    // used to throw the message away with the whole `git show` body.
    if let Some(d) = a.changes.as_ref().and_then(|l| l.detail.clone()) {
        ui.separator();
        ui.add(
            egui::Label::new(RichText::new(d.commit.subject.clone()).size(12.5).strong())
                .wrap_mode(egui::TextWrapMode::Wrap),
        );
        ui.label(
            RichText::new(format!(
                "{} · {} · {}",
                d.commit.short, d.commit.author, d.commit.date
            ))
            .weak()
            .small(),
        );
        if !d.body.is_empty() {
            ui.add(
                egui::Label::new(RichText::new(d.body.clone()).small())
                    .wrap_mode(egui::TextWrapMode::Wrap),
            );
        }
    }
    // Waiting means git still owes this panel an answer to the question
    // it holds. A refusal IS an answer — the note under this row says
    // what git said — and a spinner above that sentence promised work
    // nobody was doing.
    let waiting = changes_waiting(a);
    ui.horizontal_wrapped(|ui| {
        if waiting {
            // ONE spinner: this line had a twin since 765c7db, and the
            // panel showed two of them turning over a single question.
            ui.spinner();
        }
        ui.label(RichText::new(changes_subtitle(a)).weak().small());
    });
    if let Some(note) = &a.changes_note {
        ui.label(
            RichText::new(note.clone())
                .small()
                .color(Color32::from_rgb(210, 153, 34)),
        );
    }
    if a.head.is_none() {
        // No `return` here or below: this arm lives in a function that
        // sends the collected commands AFTER the match, so an early
        // return would drop the request the panel just made.
        ui.label(
            RichText::new("no git information for this directory yet")
                .weak()
                .italics(),
        );
    } else if let Some(list) = a.changes.clone() {
        ui.separator();
        if list.files.is_empty() {
            ui.label(
                RichText::new(format!("nothing differs — {}", list.header()))
                    .weak()
                    .italics(),
            );
        }
        let cmp = list.cmp.clone();
        ScrollArea::vertical()
            .id_salt("changeslist")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for f in list.files {
                    ui.horizontal(|ui| {
                        // The path gets the width the row has left after the
                        // status character and the counts: a wide panel shows
                        // the whole path, a narrow one cuts it at the edge.
                        // The old fixed 44-grapheme cap did the opposite —
                        // truncated wide panels and could overflow narrow
                        // ones, for 44 graphemes measure whatever they
                        // measure in whatever font the panel wears.
                        let small = ui.style().text_styles[&egui::TextStyle::Small].clone();
                        let status_text = f.status.to_string();
                        let delta_text = format!("+{} −{}", f.adds, f.dels);
                        let gap = ui.spacing().item_spacing.x;
                        let budget = (ui.available_width()
                            - measure_one_line(ui, &status_text, &small)
                            - measure_one_line(ui, &delta_text, &small)
                            - 2.0 * gap)
                            .max(0.0);
                        let shown = shorten_to_width(ui, &f.path, &small, budget);
                        let rt = if f.status == '?' {
                            RichText::new(shown)
                                .small()
                                .color(Color32::from_rgb(210, 153, 34))
                        } else {
                            RichText::new(shown).small()
                        };
                        ui.label(RichText::new(status_text).weak().small());
                        let link = ui
                            .link(rt)
                            .on_hover_text(format!("{}  +{} −{}", f.path, f.adds, f.dels));
                        ui.label(RichText::new(delta_text).weak().small());
                        // The comparison the LIST was measured from, so
                        // the two copies opened here are the two the row
                        // counted, not wherever HEAD moved to meanwhile.
                        if link.clicked() {
                            let path = f.path.clone();
                            let cmp = cmp.clone();
                            a.open_changes(path, cmp, dark, &mut |c| cmds.push(c));
                        }
                    });
                }
            });
    }
}

/// The path cut to the width the row has left for it: the longest prefix
/// that still leaves room for the `…`, or nothing at all when even the
/// ellipsis is wider than the budget. The cut lands on a grapheme boundary
/// — a combining mark or a ZWJ sequence must not lose its base — and the
/// search is over MEASURED galley widths, so the cut happens where the
/// pixels run out and not where a character count guesses.
///
/// `layout_no_wrap` memoizes its galleys and a settled panel re-measures
/// the same prefixes every frame, so the binary search costs its first
/// frame only.
pub(super) fn shorten_to_width(ui: &Ui, path: &str, font: &FontId, budget_px: f32) -> String {
    let width = |s: &str| measure_one_line(ui, s, font);
    if width(path) <= budget_px {
        return path.to_string();
    }
    if width("…") > budget_px {
        return String::new();
    }
    // The whole path does not fit: binary-search the longest grapheme
    // prefix whose `prefix…` does. A longer prefix never measures narrower
    // than a shorter one, so the predicate is monotone and the search is
    // sound; the ellipsis fits (checked above), so a cut always exists.
    let mut lo = 0;
    let mut hi = path.chars().count(); // graphemes never outnumber chars
    let mut best = 0;
    while lo <= hi {
        let mid = (lo + hi) / 2;
        if width(&format!("{}…", take_graphemes(path, mid).0)) <= budget_px {
            best = mid;
            lo = mid + 1;
        } else {
            hi = mid.saturating_sub(1);
        }
    }
    format!("{}…", take_graphemes(path, best).0)
}

/// What to compare — working tree, one branch, or one commit — asked about
/// immediately, with the pick confirmed here: a re-ask writes it into the
/// session and sends the `Changes` command.
fn changes_picker(ui: &mut Ui, a: &mut Active, cmds: &mut Vec<UiCmd>) {
    use harness_core::git::ChangesTarget as T;
    let sid = a.session.id;
    // What to compare: the working tree as it stands, one branch since
    // it diverged, or one commit against its parent. The choice is
    // asked about immediately, and the list already on screen stays
    // there while git works — the panel never goes blank under the
    // pointer, and a stale answer says it is stale.
    let mut pick = a.changes_pick.clone();
    let mut reask = false;
    let keep_base = match &pick {
        T::Base { base } => base.clone(),
        _ => a
            .head
            .as_ref()
            .and_then(|h| h.base.clone())
            .unwrap_or_default(),
    };
    let keep_hash = match &pick {
        T::Commit { hash } => hash.clone(),
        _ => String::new(),
    };
    let mode = match &pick {
        T::Uncommitted => 0,
        T::Base { .. } => 1,
        T::Commit { .. } => 2,
    };
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new("compare").weak().small());
        for (ix, text, help) in [
            (
                0usize,
                "working tree",
                "everything not committed yet, untracked files included",
            ),
            (
                1,
                "branch",
                "this branch's own work since it diverged from the branch chosen here",
            ),
            (2, "commit", "one commit against the commit before it"),
        ] {
            if ui
                .selectable_label(mode == ix, text)
                .on_hover_text(help)
                .clicked()
            {
                pick = match ix {
                    0 => T::Uncommitted,
                    1 => T::Base {
                        base: keep_base.clone(),
                    },
                    _ => T::Commit {
                        hash: keep_hash.clone(),
                    },
                };
                reask = true;
            }
        }
        if ui
            .small_button("⟳")
            .on_hover_text("ask git again")
            .clicked()
        {
            reask = true;
        }
    });
    match &mut pick {
        T::Base { base } => {
            let branches = a.changes_branches.clone();
            ui.horizontal_wrapped(|ui| {
                egui::ComboBox::from_id_salt("changes-base")
                    .selected_text(if base.is_empty() {
                        "no branch found".to_string()
                    } else {
                        shorten(base, 26)
                    })
                    .show_ui(ui, |ui| {
                        if branches.is_empty() {
                            ui.label(
                                RichText::new("git named no branch yet")
                                    .weak()
                                    .italics()
                                    .small(),
                            );
                        }
                        for b in branches {
                            reask |= ui.selectable_value(base, b.clone(), &b).changed();
                        }
                    });
            });
        }
        T::Commit { hash } => {
            let commits = a.commits.clone();
            let commits_note = a.commits_note.clone();
            let chosen = commits
                .iter()
                .find(|c| &c.hash == hash)
                .map(|c| format!("{} {}", c.short, shorten(&c.subject, 30)))
                .unwrap_or_else(|| {
                    if hash.is_empty() {
                        "no commit chosen".to_string()
                    } else {
                        hash.chars().take(8).collect()
                    }
                });
            ui.horizontal_wrapped(|ui| {
                egui::ComboBox::from_id_salt("changes-commit")
                    .selected_text(shorten(&chosen, 34))
                    .show_ui(ui, |ui| {
                        if commits.is_empty() {
                            // An empty list used to be silent whether
                            // git refused it or nobody had asked: say
                            // which, in the place the list would be.
                            let why = commits_note
                                .clone()
                                .unwrap_or_else(|| "no commits listed yet".into());
                            ui.label(RichText::new(why).weak().italics().small());
                        }
                        for c in commits.iter().take(60) {
                            let label = format!("{} {}", c.short, shorten(&c.subject, 30));
                            reask |= ui.selectable_value(hash, c.hash.clone(), &label).changed();
                        }
                    });
            });
            // Said beside the chooser and not only inside it: whoever
            // cannot get a list open has nowhere to look for the reason,
            // and "git will not answer" must not read as "still loading".
            if commits.is_empty()
                && let Some(why) = &commits_note
            {
                ui.label(RichText::new(why.clone()).weak().italics().small());
            }
        }
        T::Uncommitted => {}
    }
    if reask {
        a.changes_note = None;
        a.changes_pick = pick;
        // What the panel ASKS is what the panel holds: the name that was
        // left out is filled in for both, since an answer counts as
        // current only when it names the question the panel holds.
        let target = a.changes_target();
        a.changes_pick = target.clone();
        cmds.push(UiCmd::Changes { sid, target });
    }
}

/// The Todo tab: the plan the agent is working through.
fn todo_tab(ui: &mut Ui, a: &Active) {
    if a.todo.is_empty() {
        ui.label(RichText::new("agent has no todo list yet").weak().italics());
    }
    for item in &a.todo {
        let status = item
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("pending");
        let content = item.get("content").and_then(Value::as_str).unwrap_or("");
        // The marks the tool prints, so a row read here and an
        // address typed there are the same line.
        let mark = match status {
            "done" => "[x]",
            "in_progress" => "[~]",
            "blocked" => "[!]",
            "abandoned" => "[-]",
            _ => "[ ]",
        };
        // The number the item is addressed by, printed the way the
        // tool prints its lines — otherwise "what is item 3?" has
        // no answer while this panel is open.
        let id = item.get("id").and_then(Value::as_u64).filter(|n| *n > 0);
        let mut rt = RichText::new(match id {
            Some(n) => format!("{mark} {n}: {content}"),
            None => format!("{mark} {content}"),
        });
        if status == "done" {
            rt = rt.weak().strikethrough();
        }
        if status == "abandoned" {
            // A decision, not finished work: dimmed and NOT struck,
            // because the line still has to read as "we chose not
            // to do this" rather than "this happened".
            rt = rt.weak();
        }
        ui.label(rt);
    }
}

/// The Subagents tab: this session's children and the state each is in.
fn subagents_tab(ui: &mut Ui, a: &mut Active, cmds: &mut Vec<UiCmd>) {
    // Three states, told apart out loud: asked-and-empty, still
    // waiting on the worker, and the read failed. A panel that
    // shows nothing in all three teaches the reader to distrust it.
    if let Some(note) = &a.subagents_note {
        let note = note.clone();
        ui.label(
            RichText::new(note)
                .color(egui::Color32::from_rgb(248, 81, 73))
                .small(),
        );
    }
    if a.subagents.is_empty() {
        let line = if a.subagents_loading {
            "reading…"
        } else {
            "this session has spawned no subagents"
        };
        ui.label(RichText::new(line).weak().italics());
    }
    for row in &a.subagents {
        let (state, color) = row.state();
        let short = row.info.id.to_string()[..8].to_string();
        // One word of state, in its colour, next to who the child is
        // and which session holds its transcript. The whole reason
        // this panel exists is that the roster on a `task` block
        // folds away and says nothing about yesterday's children.
        let head = format!("{} · {short} · {state}", row.info.agent);
        let hover = format!(
            "{}\n\nspawned {}, {} answer(s) in its transcript\n{} — click to read it \
                         in a tab beside the chat",
            row.info.title,
            row.info
                .created_at
                .with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M:%S"),
            row.info.turns,
            row.info.id,
        );
        // A child that is working also turns. The word is painted like
        // every other word in this list, and the list a person sits
        // watching during a delegation is read by movement: the row
        // they are waiting on is the one that has to look alive. The
        // spinner is the row's own widget, so it is the row that grows
        // and no other row shifts.
        let live = row.running;
        let resp = ui
            .horizontal(|ui| {
                if live {
                    ui.spinner();
                }
                ui.selectable_label(false, RichText::new(head).color(color))
                    .on_hover_text(hover)
            })
            .inner;
        #[cfg(test)]
        a.subagent_panel_rects.push((row.info.id, resp.rect));
        ui.add(
            egui::Label::new(RichText::new(ellipsize(&row.info.title, 64)).small().weak())
                .selectable(false),
        );
        ui.add(egui::Label::new(RichText::new(row.caption()).small().weak()).selectable(false));
        ui.separator();
        // The same response the spinner shared a row with decides the
        // click: the label is the widget that opens the child.
        if resp.clicked() {
            // Not OpenSession: the child is read ALONGSIDE this
            // conversation, which keeps the person's own panels,
            // draft and file tabs where they were.
            cmds.push(UiCmd::OpenSubagent(row.info.id));
        }
    }
}

/// The Background tab: what this session detached, and the stop button.
fn background_tab(ui: &mut Ui, a: &mut Active, cmds: &mut Vec<UiCmd>) {
    // What this session detached. Every number here comes off the
    // registry on the last read — the tab keeps no copy of its own,
    // because a copy of live state is a row that can outlive its job.
    ui.horizontal(|ui| {
        if ui.small_button("⟳").clicked() {
            cmds.push(UiCmd::Background(a.session.id));
        }
        ui.add(
            egui::Label::new(
                RichText::new("a finished job writes its result into the chat")
                    .weak()
                    .small(),
            )
            .selectable(false),
        );
    });
    ui.separator();
    if a.bg.is_empty() {
        // Two states, told apart: nothing was ever detached, and the
        // registry has not answered yet.
        let line = if a.bg_loading {
            "reading…"
        } else {
            "nothing is running in the background"
        };
        ui.label(RichText::new(line).weak().italics());
    }
    for job in &a.bg {
        let state = harness_core::jobs::status_of(job);
        let color = match state {
            "running" => egui::Color32::from_rgb(210, 153, 34),
            "done" => egui::Color32::from_rgb(63, 185, 80),
            "failed" => egui::Color32::from_rgb(248, 81, 73),
            _ => egui::Color32::GRAY,
        };
        // How long it ran (or has been running), from the row's own two
        // stamps. A live row repaints for its spinner, so the number
        // moves while a person is watching it, and stops moving with
        // the job.
        let secs = harness_core::jobs::elapsed_text(
            job.ended
                .unwrap_or_else(std::time::SystemTime::now)
                .duration_since(job.started)
                .unwrap_or_default(),
        );
        let head = format!("{} · {} · {state}", job.id, job.kind.label());
        let detail = if job.detail.is_empty() {
            "no detail".to_string()
        } else {
            job.detail.clone()
        };
        let hover = format!(
            "{head}
{}
{secs}
{detail}
{} — output beyond that was dropped,                          the tail is what the notice carried",
            job.label,
            match job.child {
                Some(_) => "click to read its transcript in a tab beside the chat",
                None => "this job has no transcript to open",
            },
        );
        let alive = job.running;
        let id = job.id.clone();
        let child = job.child;
        let sid = a.session.id;
        let (resp, stop) = ui
            .horizontal(|ui| {
                if alive {
                    ui.spinner();
                }
                let resp = ui
                    .selectable_label(false, RichText::new(head).color(color))
                    .on_hover_text(hover);
                // The one thing still worth asking of a live job. A
                // cancelled row answers itself: the registry stops
                // announcing it, and the person who pressed the button
                // is the last person who needs telling.
                let mut stop = false;
                if alive {
                    let btn = ui
                        .small_button("stop")
                        .on_hover_text("kill it and its children; the result is not announced");
                    #[cfg(test)]
                    a.bg_stop_rects.push((job.id.clone(), btn.rect));
                    stop = btn.clicked();
                }
                (resp, stop)
            })
            .inner;
        ui.add(
            egui::Label::new(RichText::new(ellipsize(&job.label, 64)).small().weak())
                .selectable(false),
        );
        ui.add(
            egui::Label::new(
                RichText::new(format!("{secs} · {}", ellipsize(&detail, 56)))
                    .small()
                    .weak(),
            )
            .selectable(false),
        );
        ui.separator();
        if stop {
            cmds.push(UiCmd::KillJob {
                sid,
                id: id.clone(),
            });
        }
        if resp.clicked()
            && let Some(child) = child
        {
            // ALONGSIDE the chat, as a subagent tab: this session's own
            // panels and draft stay where they were.
            cmds.push(UiCmd::OpenSubagent(child));
        }
    }
}
