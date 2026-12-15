// The transcript column: the rows of a session, a tool block that opens, and a
// subagent read inside its parent window.

use super::*;

/// One child's transcript, rendered by the SAME `chat_body` a real session uses
/// — markdown, thinking, tool blocks, all of it — read-only and in its own
/// scroll area, so reading a child never moves the parent's chat.
pub(super) fn subagent_view(
    ui: &mut Ui,
    a: &mut Active,
    ix: usize,
    cm_cache: &mut CommonMarkCache,
    tx: &tokio::sync::mpsc::UnboundedSender<UiCmd>,
) {
    let CenterTab::Subagent(t) = &mut a.tabs[ix] else {
        return;
    };
    let sid = t.chat.session.id;
    let mut no_edit: Option<(Uuid, String, bool)> = None;
    ScrollArea::vertical()
        .id_salt(("subagent", sid))
        .auto_shrink([false, false])
        .stick_to_bottom(true)
        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible)
        .show(ui, |ui| {
            chat_body(ui, &mut t.chat, cm_cache, tx, &mut no_edit, true);
        });
}

pub(super) fn chat_body(
    ui: &mut Ui,
    a: &mut Active,
    cm_cache: &mut CommonMarkCache,
    tx: &tokio::sync::mpsc::UnboundedSender<UiCmd>,
    edit: &mut Option<(Uuid, String, bool)>,
    // A subagent's tab is the same transcript with no handles on it (a `//`
    // comment: rustc forbids doc comments on parameters) — rewinding another
    // session's message out of someone else's window is not a thing the chat
    // should offer.
    read_only: bool,
) {
    // Rewind submissions are applied after the loop: mutating a.msgs while
    // iterating it is a borrow error, and an out-of-loop action queue is the
    // same pattern the tab bar uses.
    // File-mention clicks, applied after the loop for the same reason the
    // rewinds are: `open_file` takes `&mut Active` and the loop holds a borrow
    // of `a.msgs`.
    let mut file_opens: Vec<(String, Option<usize>)> = Vec::new();
    let mut rewind: Option<(usize, Uuid, String)> = None;
    for (i, m) in a.msgs.iter().enumerate() {
        let (label, color) = match m.who {
            Who::User => ("user", Color32::from_rgb(74, 158, 255)),
            Who::Assistant => ("assistant", Color32::from_rgb(139, 152, 169)),
            Who::System => ("system", Color32::from_rgb(210, 153, 34)),
        };
        ui.horizontal(|ui| {
            ui.label(RichText::new(label).small().weak().color(color));
            if let Some(tag) = &m.tag {
                ui.label(RichText::new(format!("· {tag}")).small().weak());
            }
            // The per-message copy and edit buttons, right after the role
            // label (owner's request, 2026-12-14): copy offers a whole
            // message in two flavours — the text as the chat paints it
            // (plain) and the message's own markdown source. The selection is
            // a precision instrument with a long tail of artifacts; this
            // buttons are `ui.button` in the default style with small text,
            // so they share one height — `small_button` used to sit shorter
            // than the menu button next to it.
            let mut copy: Option<String> = None;
            let b = ui.menu_button(RichText::new("copy").small().weak(), |ui| {
                if ui.button("as plain text").clicked() {
                    copy = Some(match m.who {
                        Who::Assistant => super::plain_text::to_plain_text(&m.text),
                        _ => m.text.clone(),
                    });
                }
                if ui.button("as markdown").clicked() {
                    copy = Some(m.text.clone());
                }
            });
            #[cfg(not(test))]
            let _ = b;
            #[cfg(test)]
            a.copy_rects.push((i, b.response.rect));
            // edit this message: next to copy (owner's request,
            // 2026-12-10), a text label instead of the pencil icon
            if m.who == Who::User
                && m.editable
                && !read_only
                && let Some(mid) = m.msg_id
                && edit.is_none()
            {
                let b = ui.button(RichText::new("edit").small().weak());
                let b = b.on_hover_text("edit this message; the branch after it is discarded");
                #[cfg(test)]
                a.rewind_rects.push((mid, b.rect));
                if b.clicked() {
                    *edit = Some((mid, m.text.clone(), true));
                }
            }
            if let Some(text) = copy {
                ui.ctx().copy_text(text);
            }
        });
        let editing_here = matches!(
            (m.who, m.msg_id, &*edit),
            (Who::User, Some(id), Some((eid, _, _))) if eid == &id
        );
        if editing_here {
            let Some((eid, buf, fresh)) = edit.as_mut() else {
                return;
            };
            let te = TextEdit::multiline(buf)
                .desired_rows(4)
                .desired_width(f32::INFINITY);
            let resp = ui.add(te);
            if *fresh {
                resp.request_focus();
                *fresh = false;
            }
            let ctrl_enter = ui.input(|i| i.modifiers.command && i.key_pressed(egui::Key::Enter));
            let send_btn = ui.add(egui::Button::new(RichText::new("send").strong()));
            #[cfg(test)]
            {
                a.rewind_send_rect = Some(send_btn.rect);
            }
            let send = !buf.trim().is_empty() && (ctrl_enter || send_btn.clicked());
            if ui.button("cancel").clicked() {
                *edit = None;
            } else if send {
                rewind = Some((i, *eid, buf.trim().to_string()));
                *edit = None;
            }
            ui.label(
                RichText::new("send = Ctrl+Enter; everything after this message is lost")
                    .weak()
                    .small(),
            );
            ui.add_space(6.0);
            continue;
        }
        if !m.thinking.is_empty() {
            // Streaming message shows the reasoning live; once done, tuck it
            // away one click deep. egui persists CollapsingState per id and
            // honors default_open only for never-seen ids — so the salt
            // includes the session and the streaming transition: the flip
            // to "finished" is a fresh id that defaults to collapsed
            // (and session indices no longer inherit each other's state).
            let streaming = a.running && a.turn_row == Some(i);
            thinking_block(ui, m, i, streaming, a.session.id);
        }
        if !m.text.is_empty() {
            egui::Frame::group(ui.style()).show(ui, |ui| match m.who {
                Who::Assistant => {
                    // egui_commonmark derives its Grid/ScrollArea ids from
                    // `ui.make_persistent_id(("_table", n))` — the SAME ids for
                    // message A's table #0 and message B's table #0, because a
                    // Frame does not change ui.id(). Colliding tables share
                    // their layout/scroll state and paint over each other
                    // (the overlapping-columns bug). Scope every message's ui
                    // by its persistent id so ids are unique per message.
                    let scope = m
                        .msg_id
                        .map(|id| egui::Id::unique(("md", id)))
                        .unwrap_or_else(|| egui::Id::unique(("md", i)));
                    ui.push_id(scope, |ui| {
                        let clicked =
                            chat_markdown(ui, cm_cache, &m.text, &mut a.file_links, &a.session.cwd);
                        for dest in clicked {
                            // A destination that is not a file mention (a real
                            // web link never reaches the hook table — only the
                            // rewritten ones are registered) is skipped.
                            if let Some((path, line)) = parse_dest(&dest) {
                                file_opens.push((path, line));
                            }
                        }
                    });
                }
                _ => {
                    ui.add(egui::Label::new(&m.text).wrap());
                }
            });
        }
        for uri in &m.images {
            ui.add(
                egui::Image::from_uri(uri)
                    // Original fit: sized from the texture clamped to
                    // max_size. The default Fraction fit multiplies
                    // available_size by 0.5 — but widgets laid out below the
                    // fold of a ScrollArea report available.y = 0 in egui
                    // 0.37, so the image collapsed to a zero-size point
                    // (invisible tool images in long sessions).
                    .fit_to_original_size(1.0)
                    .max_size(egui::vec2(420.0, 420.0))
                    .corner_radius(6.0),
            );
        }
        for t in &m.tools {
            let status = match &t.out {
                None => "…",
                Some(_) if t.ok => "ok ",
                Some(_) => "ERR",
            };
            let title = format!("{status} {} {}", t.name, shorten(&t.args, 80));
            // The id changes when the call finishes, so `default_open(t.open)`
            // (auto-expand failed output) is honored at that transition —
            // egui only applies default_open to never-seen ids.
            egui::CollapsingHeader::new(RichText::new(title).monospace().small())
                .id_salt(("tool", a.session.id, t.call_id.clone(), t.out.is_some()))
                .default_open(t.open)
                .show(ui, |ui| {
                    ui.label(RichText::new(&t.args).monospace().small().weak());
                    if let Some(out) = &t.out {
                        ui.separator();
                        ui.add(
                            egui::Label::new(
                                RichText::new(shorten(out, 20_000)).monospace().small(),
                            )
                            .wrap(),
                        );
                    }
                    for k in &t.kids {
                        // The short id is the one the report quotes, and this button
                        // is the ONLY way to a child: the sidebar hides subagents on
                        // purpose, so a child that cannot be opened from here is a
                        // transcript nobody can read.
                        let short = k.sid.to_string()[..8].to_string();
                        let label = match (k.status.as_str(), k.detail.as_str()) {
                            ("", _) => format!("> {} {short}", k.agent),
                            (st, "") => format!("> {} {short} {st}", k.agent),
                            (st, d) => format!("> {} {short} {st} — {d}", k.agent),
                        };
                        let b = ui
                            .small_button(RichText::new(label).monospace().small())
                            .on_hover_text("open this subagent's session in a tab beside the chat");
                        #[cfg(test)]
                        a.subagent_rects.push((k.sid, b.rect));
                        if b.clicked() {
                            let _ = tx.send(UiCmd::OpenSubagent(k.sid));
                        }
                    }
                    for uri in &t.images {
                        ui.separator();
                        ui.add(
                            egui::Image::from_uri(uri)
                                .fit_to_original_size(1.0)
                                .max_size(egui::vec2(420.0, 420.0))
                                .corner_radius(6.0),
                        );
                    }
                });
        }
        ui.add_space(6.0);
    }
    // A file-mention click opens its file in a tab — after the loop, like the
    // rewinds below: `open_file` takes `&mut Active`.
    for (path, line) in file_opens {
        let dark = ui.style().visuals.dark_mode;
        a.open_file(path, line, dark, &mut |c| {
            let _ = tx.send(c);
        });
    }
    ask_card(ui, a, tx);
    if let Some((i, mid, text)) = rewind {
        let sid = a.session.id;
        // optimistic truncation: this row becomes the edited message, the
        // branch after it disappears exactly like it will on the server
        a.msgs.truncate(i + 1);
        a.msgs[i].text = text.clone();
        a.msgs[i].images.clear();
        a.turn_row = None;
        a.running = true;
        let _ = tx.send(UiCmd::Rewind {
            sid,
            message_id: mid,
            text,
        });
    }
    if a.running {
        if a.paused {
            // The hold, where the spinner would be: the pause mark, so the
            // tail of the chat does not claim work is moving while it is not.
            let (_id, rect) = ui.allocate_space(egui::vec2(18.0, 18.0));
            pause_glyph(ui, rect, ui.visuals().weak_text_color());
        } else {
            ui.spinner();
        }
    }
}

/// The thinking block: live while the turn streams it, folded away once
/// the answer is done.
fn thinking_block(ui: &mut Ui, m: &RenderMsg, i: usize, streaming: bool, sid: Uuid) {
    egui::CollapsingHeader::new(
        RichText::new(format!(
            "think · {}",
            shorten(m.thinking.lines().next().unwrap_or(""), 60)
        ))
        .italics()
        .small()
        .weak(),
    )
    .id_salt(("think", sid, i, streaming))
    .default_open(streaming)
    .show(ui, |ui| {
        // Italic and weaker than the answer (that is the point of a
        // note-to-self), but at full body size — the old tiny faint
        // italics were unreadable, and the strong-color fix over
        //corrected: the note outshone the answer.
        egui::Frame::new()
            .fill(ui.visuals().faint_bg_color)
            .corner_radius(6.0)
            .inner_margin(8.0)
            .show(ui, |ui| {
                ui.label(
                    RichText::new(shorten(&m.thinking, 30_000))
                        .italics()
                        .color(ui.visuals().weak_text_color()),
                );
            });
    });
}

/// A parked `ask`: the agent's turn is literally waiting on this card, so
/// the answer UI lives with the conversation, not the composer.
fn ask_card(ui: &mut Ui, a: &mut Active, tx: &tokio::sync::mpsc::UnboundedSender<UiCmd>) {
    if let Some(q) = a.ask.as_mut() {
        let call_id = q.call_id.clone();
        let mut send: Option<String> = None;
        egui::Frame::popup(ui.style()).show(ui, |ui| {
            ui.label(
                RichText::new("the agent is asking")
                    .strong()
                    .color(egui::Color32::from_rgb(210, 153, 34)),
            );
            ui.label(q.question.clone());
            if !q.options.is_empty() {
                ui.horizontal_wrapped(|ui| {
                    for opt in &q.options {
                        if ui.small_button(opt).clicked() {
                            send = Some(opt.clone());
                        }
                    }
                });
            }
            ui.horizontal(|ui| {
                let w = (ui.available_width() - 96.0).max(80.0);
                let re = ui.add(
                    TextEdit::singleline(&mut q.draft)
                        .hint_text("answer — Enter to send")
                        .desired_width(w),
                );
                let enter = re.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if (enter || ui.button("send").clicked()) && !q.draft.trim().is_empty() {
                    send = Some(std::mem::take(&mut q.draft));
                }
            });
            if ui
                .small_button("skip — no answer")
                .on_hover_text("the agent proceeds on its own judgment")
                .clicked()
            {
                send = Some("(no answer)".to_string());
            }
        });
        if let Some(answer) = send {
            let _ = tx.send(UiCmd::AnswerAsk {
                sid: a.session.id,
                call_id,
                answer,
            });
            // optimistic clear; the ToolCallEnd event confirms for real
            a.ask = None;
        }
    }
}
