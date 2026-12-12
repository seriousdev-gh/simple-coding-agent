// Where a message is typed: the editor, its tray of instruments, and the paste
// of a picture from the clipboard.
//
// The composer is the only place that WRITES; everything else in the window
// reads. That is why its image handling and its send/queue rules sit together.

use super::*;

/// The composer strip of the chat column, laid out in its own bottom panel
/// (see the call site): always on screen, and a growing multiline draft
/// shrinks the history area above it instead of covering it.
/// `snap_chat` asks the chat ScrollArea to jump to its tail, so a send
/// reveals the new row even when the user had scrolled up first.
/// The instruments that belong next to the composer: which model a turn goes
/// to, the debug dump, the manual fold and how full the window is. They came out
/// of the header so that the row starting a turn also carries what it runs with.
pub(super) struct Tray<'a> {
    /// `(pair id, model, provider name)` for the picker.
    pub(super) providers: &'a [(Uuid, String, String)],
    /// Rects the headless layout tests click, kept in the app so the frame that
    /// first lays a widget out can ask for the repaint that shows it.
    pub(super) dump_rect: &'a mut Option<egui::Rect>,
    pub(super) compact_rect: &'a mut Option<egui::Rect>,
    /// The Retry button and whether it has something to repeat.
    pub(super) retry_rect: &'a mut Option<egui::Rect>,
    pub(super) retry_ready: &'a mut bool,
    pub(super) context_bar_rect: &'a mut Option<egui::Rect>,
    /// The one menu button that carries the session's instruments, its `move to`
    /// item, and the request the item leaves behind for the frame that owns `App`.
    pub(super) actions_rect: &'a mut Option<egui::Rect>,
    pub(super) move_rect: &'a mut Option<egui::Rect>,
    pub(super) move_request: &'a mut Option<(Uuid, String)>,
}

pub(super) fn composer_inline(
    ui: &mut Ui,
    a: &mut Active,
    tx: &tokio::sync::mpsc::UnboundedSender<UiCmd>,
    focus_next: bool,
    input_rect: &mut Option<egui::Rect>,
    snap_chat: &mut bool,
    tray: &mut Tray<'_>,
) {
    // Ctrl/Cmd+V with an image in the clipboard attaches it to the draft;
    // text is left to egui's own TextEdit paste. egui-winit swallows the
    // Ctrl+V PRESS entirely (`Event::Paste` is emitted only when the
    // clipboard carries text, which an image-only clipboard lacks), so the
    // combo is detected on the physical-V RELEASE — layout-independent,
    // unlike the logical key which differs under non-Latin layouts.
    let paste = ui.input(|i| {
        i.events.iter().any(|e| {
            matches!(
                e,
                egui::Event::Key {
                    physical_key: Some(egui::Key::V),
                    pressed: false,
                    modifiers,
                    ..
                } if modifiers.command
            )
        })
    });

    // The draft grows with the text up to HALF THE WINDOW, then the field
    // stops growing and scrolls inside itself (egui keeps the cursor
    // visible). Half the window rather than a fixed row count: the taller
    // the window, the more of a long draft reads at once. The ceiling is
    // what keeps a very long draft from outgrowing the bottom panel and
    // painting over the chat above it.
    let line = ui.text_style_height(&egui::TextStyle::Body);
    let window_h = ui.ctx().input(|i| i.viewport_rect().height());
    let ceiling = (window_h / 2.0).max(4.0 * line);
    let resp = egui::ScrollArea::vertical()
        // The salt keeps the scroll offset under ONE stable id: an auto id
        // follows the position, and the position moves every time the draft
        // grows a row.
        .id_salt("composer-scroll")
        .max_height(ceiling)
        .show(ui, |ui| {
            ui.add(
                TextEdit::multiline(&mut a.input)
                    .desired_rows(1)
                    .desired_width(f32::INFINITY)
                    .hint_text("message the agent… (ctrl+enter to send, ctrl+v to paste image)"),
            )
        })
        .inner;
    if focus_next {
        resp.request_focus();
    }
    // egui measures a Panel one frame late: the strip is one row short on the
    // frame it appears (or when a newline grows the draft), which clips the
    // buttons below the window edge. Ask for another frame whenever the field
    // moved so the layout converges even without further input events.
    if input_rect.is_none_or(|r| r != resp.rect) {
        ui.ctx().request_repaint();
    }
    *input_rect = Some(resp.rect);
    #[cfg(test)]
    {
        a.composer_rect = Some(resp.rect);
    }

    if paste
        && resp.has_focus()
        && let Some(uri) = clipboard_image_uri()
    {
        // One Ctrl+V press can surface both press and release paths;
        // re-attaching the identical clipboard image is never intended.
        if !a.pending_images.contains(&uri) {
            a.pending_images.push(uri);
        }
    }

    pending_image_chips(ui, a);

    // Focus on PRESS, not on egui's usual click (press+release inside the
    // widget): a newline in the draft grows the strip and pushes the field a
    // few px between the two frames, and egui then treats the release as a
    // miss — single clicks silently failed to ever focus the field.
    // NOTE: `resp.has_focus()` re-enters the input lock, so it must never be
    // evaluated inside `ui.input(..)` — nesting them self-deadlocks.
    let input_rect = resp.rect;
    if ui.input(|i| {
        i.pointer.any_pressed()
            && i.pointer
                .interact_pos()
                .is_some_and(|p| input_rect.expand(6.0).contains(p))
    }) {
        resp.request_focus();
    }

    let ctrl_enter = ui.input(|i| i.modifiers.command && i.key_pressed(egui::Key::Enter));
    let alt_enter = ui.input(|i| i.modifiers.alt && i.key_pressed(egui::Key::Enter));
    let mut send = false;
    // while running: Ctrl+Enter steers (delivered before the next model
    // call), Alt+Enter queues for after the agent yields (oh-my-pi Ctrl+Q)
    let mut follow_up: Option<bool> = None;
    queue_chip_band(ui, a, tx);
    ui.horizontal(|ui| {
        // Send/Steer owns the LEFT edge: the row that starts a turn starts where
        // the eye starts. The session's instruments are the right-pinned group.
        let send_resp = if a.running {
            // steering never races the running turn: it lands in its queue
            ui.button("steer")
                .on_hover_text("queue for the next model call (Ctrl+Enter)\nAlt+Enter queues for after the agent yields")
        } else {
            ui.button("send")
        };
        // Queue is the Alt+Enter gesture given a button of its own, beside Steer:
        // "after the agent yields" is a different promise from "next model call",
        // and one that used to be reachable only from the keyboard.
        let queue_resp = if a.running {
            Some(
                ui.button("queue")
                    .on_hover_text("queue for after the agent yields (Alt+Enter)"),
            )
        } else {
            None
        };
        #[cfg(test)]
        {
            a.composer_send_rect = Some(send_resp.rect);
            a.composer_queue_rect = queue_resp.as_ref().map(|r| r.rect);
        }
        let send_btn = send_resp.clicked();
        let queue_btn = queue_resp.is_some_and(|r| r.clicked());
        if !a.running && ((resp.has_focus() && ctrl_enter) || send_btn) {
            send = true;
        }
        if a.running && resp.has_focus() && (ctrl_enter || alt_enter) {
            follow_up = Some(alt_enter);
        }
        if a.running && send_btn {
            follow_up = Some(false);
        }
        if a.running && queue_btn {
            follow_up = Some(true);
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            running_controls(ui, a, tx);
            // How full the model's window is, with the automatic fold marked on
            // the same scale.
            if let Some(b) = a.budget {
                let bar = ui.add(ContextBar { budget: b, width: 110.0 });
                *tray.context_bar_rect = Some(bar.rect);
            }
            actions_menu(ui, a, tx, tray);
            // Switch this session to any configured pair.
            let cur_provider = a.session.provider_id;
            let cur_name = tray
                .providers
                .iter()
                .find(|(id, _, _)| *id == cur_provider)
                .map(|(_, _, name)| name.clone())
                .unwrap_or_default();
            let cur_model = a.session.model.clone();
            egui::ComboBox::from_id_salt("session-model")
                .selected_text(RichText::new(format!("{cur_model} ({cur_name})")).small())
                .show_ui(ui, |ui| {
                    for (pid, model, name) in tray.providers {
                        if ui
                            .selectable_label(*pid == cur_provider, format!("{model} ({name})"))
                            .clicked()
                            && *pid != cur_provider
                        {
                            let _ = tx.send(UiCmd::SetModel { sid: a.session.id, pair_id: *pid });
                        }
                    }
                });
        });
    });

    if send {
        // only consume the buffer when actually sending — taking it every
        // frame wiped whatever the user had just typed
        let text = std::mem::take(&mut a.input);
        let images = std::mem::take(&mut a.pending_images);
        if !text.trim().is_empty() || !images.is_empty() {
            let sid = a.session.id;
            // optimistic local echo — the id is the server's too (the daemon
            // persists exactly this one), so the row is rewindable at once
            let message_id = Uuid::new_v4();
            let mut echo = RenderMsg::new(Who::User, text.clone());
            echo.images = images.clone();
            echo.msg_id = Some(message_id);
            a.msgs.push(echo);
            *snap_chat = true;
            a.running = true;
            let mut blocks = Vec::new();
            if !text.is_empty() {
                blocks.push(ContentBlock::Text { text });
            }
            for uri in images {
                if let Some((media_type, b64)) = split_data_uri(&uri) {
                    blocks.push(ContentBlock::Image {
                        media_type,
                        data_base64: b64,
                        note: None,
                    });
                }
            }
            let _ = tx.send(UiCmd::Prompt {
                sid,
                blocks,
                message_id,
            });
        }
    }
    if let Some(follow_up) = follow_up {
        let text = std::mem::take(&mut a.input);
        let images = std::mem::take(&mut a.pending_images);
        if !text.trim().is_empty() || !images.is_empty() {
            let sid = a.session.id;
            let id = Uuid::new_v4();
            // chip shows immediately; QueueUpdate/SteerDelivered reconcile
            a.queue.push((id, text.clone(), follow_up));
            let mut blocks = Vec::new();
            if !text.is_empty() {
                blocks.push(ContentBlock::Text { text });
            }
            for uri in images {
                if let Some((media_type, b64)) = split_data_uri(&uri) {
                    blocks.push(ContentBlock::Image {
                        media_type,
                        data_base64: b64,
                        note: None,
                    });
                }
            }
            let _ = tx.send(UiCmd::Steer {
                sid,
                id,
                blocks,
                follow_up,
            });
        }
    }
}

/// Pending image chips above the buttons: × or Ctrl+click drops one.
fn pending_image_chips(ui: &mut Ui, a: &mut Active) {
    // Pending image chips above the buttons.
    if !a.pending_images.is_empty() {
        let mut remove = None;
        ui.horizontal_wrapped(|ui| {
            for (ix, uri) in a.pending_images.iter().enumerate() {
                let img = ui.add(
                    egui::Image::from_uri(uri)
                        .fit_to_original_size(1.0)
                        .max_size(egui::vec2(72.0, 72.0))
                        .corner_radius(4.0),
                );
                let r = img.rect.shrink(2.0);
                let close = ui.put(
                    egui::Rect::from_min_size(
                        r.max - egui::vec2(16.0, 16.0),
                        egui::vec2(16.0, 16.0),
                    ),
                    egui::Button::new(RichText::new("×").small()).fill(ui.visuals().faint_bg_color),
                );
                if close.clicked() || (img.clicked() && ui.input(|i| i.modifiers.command)) {
                    remove = Some(ix);
                }
            }
        });
        if let Some(ix) = remove {
            a.pending_images.remove(ix);
        }
    }
}

/// The queued band: one chip per queued input, ✕ takes one back.
fn queue_chip_band(ui: &mut Ui, a: &mut Active, tx: &tokio::sync::mpsc::UnboundedSender<UiCmd>) {
    // pending chips band above the buttons (daemon snapshot keeps it true)
    if !a.queue.is_empty() {
        let mut popped: Option<Uuid> = None;
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("queued:").small().weak());
            for (id, text, fu) in a.queue.clone() {
                let kind = if fu { "later" } else { "steer" };
                let short = ellipsize(&text, 36);
                if ui
                    .small_button(format!("{kind} » {short}"))
                    .on_hover_text("queued for the next delivery point — ✕ to take it back")
                    .clicked()
                {
                    popped = Some(id);
                }
            }
        });
        if let Some(id) = popped {
            a.queue.retain(|(i, _, _)| *i != id);
            let _ = tx.send(UiCmd::Unqueue {
                sid: a.session.id,
                id,
            });
        }
    }
}

/// The controls a running session wears: interrupt and the hold.
fn running_controls(ui: &mut Ui, a: &mut Active, tx: &tokio::sync::mpsc::UnboundedSender<UiCmd>) {
    if a.running {
        // The press has to show up on screen. What it can promise is
        // narrow: the stream ends and a tool call in flight is
        // abandoned, but a process the tool already spawned keeps
        // running, so the unwind can take a moment.
        let b = if a.interrupting {
            ui.button("stopping…").on_hover_text(
                "interrupt requested - the stream and any waiting tool call \
                         end now; a process the tool already started is not killed \
                         and runs to its own end",
            )
        } else {
            ui.button("interrupt").on_hover_text(
                "stop this turn: the model stream ends, and a tool call in \
                         flight is abandoned (its result is dropped, and the \
                         history says so)",
            )
        };
        if b.clicked() {
            a.interrupting = true;
            let _ = tx.send(UiCmd::Interrupt(a.session.id));
        }
        // Hold the turn at its next boundary: what is in flight
        // finishes, but no new request leaves until it is released.
        // A queued steer releases the hold too — "keep going" is the
        // message that carries it — so this is the deliberate hold,
        // and steering is the way to keep going without the button.
        let pause_label = if a.paused { "resume" } else { "pause" };
        let pause_hover = if a.paused {
            "let the turn continue from where it was held"
        } else {
            "hold the turn at its next step: what is in flight finishes, \
                     but no new request is sent until you resume (or steer)"
        };
        let pb = ui.button(pause_label).on_hover_text(pause_hover);
        #[cfg(test)]
        {
            a.composer_pause_rect = Some(pb.rect);
        }
        if pb.clicked() {
            let _ = tx.send(UiCmd::SetPaused {
                sid: a.session.id,
                paused: !a.paused,
            });
        }
    }
}

/// The session's instruments behind ONE control: retry, compact, dump, move.
fn actions_menu(
    ui: &mut Ui,
    a: &mut Active,
    tx: &tokio::sync::mpsc::UnboundedSender<UiCmd>,
    tray: &mut Tray<'_>,
) {
    // The session's instruments behind ONE control, in the place the three
    // buttons had. They were neighbours in one row and did opposite things
    // to the history — `retry` runs the dead turn again, `compact` folds
    // the history into a summary — with a `dump` of a different size next
    // to them, so a press off by a few pixels could fold a history nobody
    // asked to fold. Opening a list first means the name is read before it
    // runs, and the reason a control is inert is spelled out beside it: a
    // disabled widget shows no hover text, because it is no longer a
    // widget, only its paint.
    let actions = ui
        .small_button("actions")
        .on_hover_text("this session: retry · compact · dump · move to");
    // egui measures a panel against the PREVIOUS frame's content, so the
    // frame in which a widget first appears is one row short and clips
    // whatever sits past its edge: a control that only just moved into
    // view is one the user cannot see, let alone press. Ask for the frame
    // that shows it; once the rect settles no repaint is asked for, so
    // this cannot loop.
    if *tray.actions_rect != Some(actions.rect) {
        *tray.actions_rect = Some(actions.rect);
        ui.ctx().request_repaint();
    }
    let mut moved_to: Option<(Uuid, String)> = None;
    let shown = egui::Popup::menu(&actions).show(|ui| {
        // One line per action: the control, and beside it either the
        // reason it cannot be pressed or the detail that names what it
        // touches. The rect is recorded as it is laid out — these exist
        // only while the menu is open, which is exactly when a test or a
        // finger can press them.
        let row = |ui: &mut egui::Ui,
                   label: &str,
                   note: &str,
                   enabled: bool,
                   rect: &mut Option<egui::Rect>| {
            ui.horizontal(|ui| {
                let b = ui.add_enabled(enabled, egui::Button::new(label).small());
                if *rect != Some(b.rect) {
                    *rect = Some(b.rect);
                    ui.ctx().request_repaint();
                }
                if !note.is_empty() {
                    ui.label(RichText::new(note).weak().small());
                }
                b
            })
            .inner
            .clicked()
        };
        // Retry's offer is a fact the STORE holds — the tail is not a
        // finished answer — so a session reopened after a restart still
        // offers it, when nothing live is left to infer it from. It comes
        // first: after a break this is the button that answers "okay, do
        // it again", and folding the history is what must not be pressed
        // by mistake instead.
        let why = if a.running {
            "the turn is running"
        } else if *tray.retry_ready {
            ""
        } else {
            "nothing to repeat"
        };
        if row(
            ui,
            "retry",
            why,
            !a.running && *tray.retry_ready,
            tray.retry_rect,
        ) {
            let _ = tx.send(UiCmd::RetryTurn(a.session.id));
            // optimistic: the daemon takes the running slot now, and the
            // `TailState` answer at the next `Idle` says whether anything
            // is still left to repeat
            a.running = true;
            *tray.retry_ready = false;
        }
        // Manual compaction: the same fold the turn loop applies at the
        // token threshold, on demand. Only while idle — a running turn
        // owns the context.
        let fold_note = if a.running { "the turn is running" } else { "" };
        if row(ui, "compact", fold_note, !a.running, tray.compact_rect) {
            let _ = tx.send(UiCmd::CompactNow(a.session.id));
            // optimistic busy: the daemon takes the session's running slot
            // for the summary call and frees it with `Idle` — also when it
            // refuses the request, so the lock can never outlive the pass
            a.running = true;
        }
        if row(ui, "dump", "payload → temp JSON", true, tray.dump_rect) {
            let _ = tx.send(UiCmd::DumpSession(a.session.id));
        }
        // A move during a turn would leave that turn working in the
        // directory it started from: the row would name one place and the
        // tools another. The turn owns the directory until it ends.
        let here = std::path::Path::new(&a.session.cwd)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| a.session.cwd.clone());
        let move_note = if a.running {
            "the turn is running"
        } else {
            &here
        };
        if row(ui, "move to", move_note, !a.running, tray.move_rect) {
            moved_to = Some((a.session.id, a.session.cwd.clone()));
        }
    });
    if !shown.is_some() {
        // The menu is shut, so the rects of its items are rects of
        // widgets that no longer exist. Keeping them would let the next
        // click land on whatever stands there now — a rect of a gone
        // widget must not outlive it.
        *tray.retry_rect = None;
        *tray.compact_rect = None;
        *tray.dump_rect = None;
        *tray.move_rect = None;
    }
    if let Some(r) = moved_to {
        *tray.move_request = Some(r);
    }
}

/// Ctrl/Cmd+V: pull an image from the OS clipboard as a PNG data URI.
/// Text clipboard content is deliberately ignored (TextEdit pastes it).
pub(super) fn clipboard_image_uri() -> Option<String> {
    use base64::Engine as _;
    let mut cb = arboard::Clipboard::new().ok()?;
    let img = cb.get_image().ok()?;
    let buf =
        image::RgbaImage::from_raw(img.width as u32, img.height as u32, img.bytes.into_owned())?;
    let mut png = Vec::new();
    image::ImageEncoder::write_image(
        image::codecs::png::PngEncoder::new(&mut png),
        buf.as_raw(),
        buf.width(),
        buf.height(),
        image::ExtendedColorType::Rgba8,
    )
    .ok()?;
    Some(format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(png)
    ))
}

/// `data:image/png;base64,AAA…` → ("image/png", "AAA…").
pub(super) fn split_data_uri(uri: &str) -> Option<(String, String)> {
    let rest = uri.strip_prefix("data:")?;
    let (media, b64) = rest.split_once(";base64,")?;
    Some((media.to_string(), b64.to_string()))
}
