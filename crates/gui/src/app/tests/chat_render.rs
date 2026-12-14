use super::*;

#[test]
fn tool_blocks_with_images_start_expanded() {
    let (mut app, _cmd_rx, ctx) = harness();
    let sid = Uuid::new_v4();
    app.active = Some(Active::new(ActiveInit {
        session: Session {
            id: sid,
            ..session()
        },
        msgs: vec![],
        running: false,
        retry: false,
    }));
    let mut keep = vec![];
    for payload in [
        AgentEvent::TurnStart {
            message_id: Uuid::new_v4(),
        },
        // successful read of an image: ok=true, but it carries a picture —
        // collapsed, the image would be invisible in the chat
        AgentEvent::ToolCallBegin {
            call_id: "img".into(),
            name: "read".into(),
            arguments: serde_json::json!({"path": "photo.jpg"}),
        },
        AgentEvent::ToolCallEnd {
            call_id: "img".into(),
            ok: true,
            output: "image attached".into(),
            truncated: false,
            images: vec!["data:image/jpeg;base64,/9j/AAAA".into()],
        },
        // a plain successful call stays collapsed
        AgentEvent::ToolCallBegin {
            call_id: "txt".into(),
            name: "bash".into(),
            arguments: serde_json::json!({"command": "ls"}),
        },
        AgentEvent::ToolCallEnd {
            call_id: "txt".into(),
            ok: true,
            output: "file.txt".into(),
            truncated: false,
            images: vec![],
        },
    ] {
        let (tx, rx) = {
            let (mtx, mrx) = crossbeam_channel::unbounded::<UiMsg>();
            let _ = mtx.send(UiMsg::Event(ev(sid, payload)));
            (mtx, mrx)
        };
        app.msg_rx_replace(&rx);
        frame(&mut app, &ctx, vec![]);
        keep.push(tx);
    }
    let a = app.active.as_ref().unwrap();
    let row = a
        .msgs
        .iter()
        .find(|m| !m.tools.is_empty())
        .expect("assistant row with tools");
    assert_eq!(row.tools.len(), 2);
    assert!(
        row.tools[0].open,
        "image-bearing tool block must default to expanded"
    );
    assert!(!row.tools[1].open, "plain successful call stays collapsed");
}

#[test]
fn tail_path_keeps_the_identifying_tail() {
    assert_eq!(tail_path("C:/a", 40), "C:/a");
    let t = tail_path("C:\\Users\\dev\\Workspace\\cool-project", 20);
    assert!(t.starts_with('…'), "{t}");
    assert!(t.ends_with("cool-project"), "{t}");
    assert_eq!(t.chars().count(), 20);
}

#[test]
fn a_clipped_label_loses_whole_graphemes_only() {
    let family = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}";
    assert_eq!(shorten(&format!("{family}abc"), 1), format!("{family}…"));
    assert_eq!(shorten("hello", 5), "hello");
    // same budget, old code: 7 CHARS > 3, so it took the last 3 chars and
    // landed inside the family, opening the label with a bare ZWJ; the
    // grapheme walk counts 3 clusters and returns the path intact
    assert_eq!(tail_path(&format!("x/{family}"), 3), format!("x/{family}"));
    // one slot tighter: the `…` plus a WHOLE family, never half of it
    assert_eq!(tail_path(&format!("x/{family}"), 2), format!("…{family}"));
}

/// The pane shown with no session open used to be the provider table - an
/// unlabelled grid of edit/check buttons people could not name. It is the
/// agent's mark now, and "centered" is judged by the tessellated rects, not
/// by intent: an estimate drifts the moment the font-size setting moves.

#[test]
fn the_landing_page_is_the_mark_centered_and_nothing_else() {
    use_settings_file(std::env::temp_dir().join("sca-gui-landing-settings.json"));
    let ctx = Context::default();
    let (cmd_tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let (_tx, msg_rx) = crossbeam_channel::unbounded();
    let mut app = App::new(cmd_tx, msg_rx);
    // two frames: the first sizes the panels, the second lays out what a
    // person actually sees
    frame(&mut app, &ctx, vec![]);
    let out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));

    // egui 0.37 paints an unrotated image as a filled `RectShape` carrying a
    // texture, so the logo is found by the texture it fills with, not by a
    // shape variant called "image"
    let logo_id = app
        .logo_tex
        .as_ref()
        .expect("the landing page must load the baked logo")
        .id();
    let mut title: Option<egui::Rect> = None;
    let mut logo: Option<egui::Rect> = None;
    let mut words = String::new();
    for clipped in &out.shapes {
        match &clipped.shape {
            egui::Shape::Text(t) => {
                let txt = t.galley.text().to_string();
                words.push_str(&txt);
                words.push('\n');
                if txt.trim() == APP_NAME {
                    title = Some(egui::Rect::from_min_size(t.pos, t.galley.size()));
                }
            }
            egui::Shape::Rect(r) if r.fill_texture_id() == logo_id => {
                logo = Some(r.rect);
            }
            _ => {}
        }
    }

    let avail = app
        .landing_avail
        .expect("the landing page reports its space");
    let title = title.expect("the agent's name must be painted");
    let logo = logo.expect("the logo must be painted");
    let block = logo.union(title);
    let (got, want) = (block.center(), avail.center());
    assert!(
        (got.x - want.x).abs() <= 2.0 && (got.y - want.y).abs() <= 2.0,
        "the mark is centered at {got:?}, the offered space at {want:?} ({avail:?}); \
             logo {logo:?}, title {title:?}"
    );
    for gone in ["Model entries", "one entry = one endpoint"] {
        assert!(
            !words.contains(gone),
            "the provider table is back ({gone:?}):\n{words}"
        );
    }
    // no renderer here to upload them to, and egui debug-asserts on deltas
    // dropped unapplied
    out.drop_without_applying_deltas();
}

#[test]
fn images_below_the_fold_keep_a_real_rect() {
    use base64::Engine as _;
    struct UriBytes;
    impl egui::load::BytesLoader for UriBytes {
        fn id(&self) -> &str {
            "test-uri-bytes"
        }
        fn load(&self, _ctx: &egui::Context, uri: &str) -> egui::load::BytesLoadResult {
            let Some(rest) = uri.strip_prefix("data:") else {
                return Err(egui::load::LoadError::NotSupported);
            };
            let b64 = rest.split_once(',').unwrap().1;
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(b64)
                .unwrap();
            Ok(egui::load::BytesPoll::Ready {
                size: None,
                bytes: egui::load::Bytes::Shared(Arc::from(bytes.into_boxed_slice())),
                mime: None,
            })
        }
        fn forget(&self, _uri: &str) {}
        fn forget_all(&self) {}
        fn byte_size(&self) -> usize {
            0
        }
    }
    let img = image::DynamicImage::new_rgba8(200, 300);
    let mut png = std::io::Cursor::new(Vec::new());
    img.write_to(&mut png, image::ImageFormat::Png).unwrap();
    let uri = format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(png.into_inner())
    );

    let ctx = egui::Context::default();
    ctx.set_pixels_per_point(1.0);
    egui_extras::install_image_loaders(&ctx);
    ctx.add_bytes_loader(Arc::new(UriBytes));

    let mut last = None;
    // background decode needs a few passes; pump until the rect settles
    // (generous bound: under parallel machine load the decode worker can
    // take dozens of passes to be scheduled)
    for _ in 0..400 {
        last = None;
        let mut out = ctx.run_ui(raw_input(vec![]), |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("chat")
                    .stick_to_bottom(true)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        // push the image below the viewport: inside a
                        // ScrollArea egui 0.37 lays content out at
                        // unscrolled coords with max_rect = viewport, so
                        // here available_size() is (w, 0) — the trap that
                        // collapsed Fraction-fit images to a point
                        for i in 0..40 {
                            ui.label(format!("filler message {i}"));
                        }
                        ui.label("above");
                        egui::CollapsingHeader::new("tool")
                            .id_salt(("tool", "x"))
                            .default_open(true)
                            .show(ui, |ui| {
                                ui.label("out label with some text");
                                ui.separator();
                                let r = ui.add(
                                    egui::Image::from_uri(&uri)
                                        .fit_to_original_size(1.0)
                                        .max_size(egui::vec2(420.0, 420.0))
                                        .corner_radius(6.0),
                                );
                                last = Some(r.rect);
                            });
                        ui.label("below");
                    });
            });
        });
        out.textures_delta.clear();
        if last.unwrap().height() > 50.0 {
            break;
        }
    }
    let rect = last.unwrap();
    assert!(
        rect.width() > 50.0 && rect.height() > 50.0,
        "image rect {rect:?}"
    );
}

/// A retry notice is the only thing that explains a spinner that has gone
/// quiet for another minute, so it belongs in the chat, in the same weak
/// voice the compaction lines use.
#[test]
fn a_provider_retry_is_said_out_loud_in_the_chat() {
    let (cmd_tx, _cmd_rx) = tokio::sync::mpsc::unbounded_channel::<UiCmd>();
    let (mtx, mrx) = crossbeam_channel::unbounded::<UiMsg>();
    let sid = Uuid::new_v4();
    let notice = "the provider died before answering (connection reset); \
                      sending again in 2 s (attempt 2 of 3)";
    let _ = mtx.send(UiMsg::Event(ev(
        sid,
        AgentEvent::Notice {
            text: notice.to_string(),
        },
    )));
    drop(mtx);
    let ctx = Context::default();
    ctx.set_pixels_per_point(1.0);
    let mut app = App::new(cmd_tx, mrx);
    app.font_px = ctx.style_of(egui::Theme::Dark).text_styles[&egui::TextStyle::Body].size;
    app.active = Some(active_running(sid, true));
    settle_composer(&mut app, &ctx);
    let tail = app
        .active
        .as_ref()
        .unwrap()
        .msgs
        .iter()
        .rev()
        .find_map(|m| matches!(m.who, Who::System).then(|| m.text.clone()));
    assert_eq!(
        tail.as_deref(),
        Some(notice),
        "the line the person needs to read"
    );
}

#[test]
fn a_fold_that_replaced_nothing_says_so_instead_of_looking_broken() {
    let (mut app, _cmd_rx, ctx) = harness();
    let sid = Uuid::new_v4();
    app.active = Some(active_running(sid, false));
    let (mtx, mrx) = crossbeam_channel::unbounded::<UiMsg>();
    let _ = mtx.send(UiMsg::Event(ev(
        sid,
        AgentEvent::CompactionEnd {
            summary_message_id: Uuid::nil(),
            replaced_messages: 0,
        },
    )));
    app.msg_rx_replace(&mrx);
    frame(&mut app, &ctx, vec![]);
    let a = app.active.as_ref().unwrap();
    let row = a
        .msgs
        .iter()
        .rev()
        .find(|m| m.who == Who::System)
        .expect("system row");
    assert!(
        row.text.contains("nothing to fold"),
        "row said: {}",
        row.text
    );
    drop(mtx);
}

/// A fold puts the turns it kept verbatim back on screen — to read. Rewinding
/// one of them would take the session back to a point the summary marker
/// already stands over, and nothing about a fold says what such a rewind
/// should become, so those rows come without a pencil. The messages that came
/// after the fold keep theirs.
#[test]
fn the_history_a_fold_retained_is_read_only() {
    let (mut app, _cmd_rx, ctx) = harness();
    let sid = Uuid::new_v4();
    let note = |seq: i64, role: Role, text: &str| {
        let mut m = Message::note(sid, role, text);
        m.seq = seq;
        m
    };
    let kept = note(1, Role::User, "the ask a fold kept verbatim");
    let kept_id = kept.id;
    let mut marker = note(
        4,
        Role::User,
        "[Context compaction — 3 earlier messages summarized]",
    );
    marker.is_compaction = true;
    marker.first_kept_seq = Some(1);
    let after = note(5, Role::User, "the ask after the fold");
    let after_id = after.id;
    // database order: the kept turns, the summary appended last, the new ask
    app.active = Some(Active::new(ActiveInit {
        session: Session {
            id: sid,
            ..session()
        },
        msgs: map_history(compact::fold_window(vec![kept, marker, after])),
        running: false,
        retry: false,
    }));
    frame(&mut app, &ctx, vec![]);
    let a = app.active.as_ref().unwrap();
    assert!(
        a.msgs.iter().any(|m| m.text.contains("kept verbatim")),
        "the retained history is not even on screen"
    );
    assert!(
        a.rewind_rects.iter().any(|(id, _)| *id == after_id),
        "the message after the fold lost its edit handle"
    );
    assert!(
        !a.rewind_rects.iter().any(|(id, _)| *id == kept_id),
        "a turn the fold retained is still rewritable"
    );
}

/// A break note is ONE row that used to have two identities. While the turn
/// was alive it rendered as a system line (the break reaches the UI as
/// `AgentEvent::Error`); the stored row, being `Role::User`, rendered after the
/// next re-read as something the person had typed — same text, different owner,
/// and an edit handle that would rewind the session to a turn nobody wrote.
#[test]
fn a_break_note_is_not_a_message_the_person_wrote() {
    let (mut app, _cmd_rx, ctx) = harness();
    let sid = Uuid::new_v4();
    let mut ask = Message::note(sid, Role::User, "do the thing");
    ask.seq = 1;
    let ask_id = ask.id;
    let mut note = Message::note(
        sid,
        Role::User,
        harness_core::agent::break_note_text("the provider request failed"),
    );
    note.seq = 2;
    note.break_kind = BreakKind::Note;
    let note_id = note.id;
    app.active = Some(Active::new(ActiveInit {
        session: Session {
            id: sid,
            ..session()
        },
        msgs: map_history(vec![ask, note]),
        running: false,
        retry: false,
    }));
    frame(&mut app, &ctx, vec![]);
    let a = app.active.as_ref().unwrap();
    let who = |needle: &str| -> Who {
        a.msgs
            .iter()
            .find(|m| m.text.contains(needle))
            .unwrap_or_else(|| panic!("no chat row containing {needle:?}"))
            .who
    };
    assert_eq!(who("do the thing"), Who::User, "the person's ask is theirs");
    assert_eq!(
        who("[harness note]"),
        Who::System,
        "the harness's line is the harness's, on a re-read too"
    );
    assert!(
        a.msgs
            .iter()
            .any(|m| m.text.contains("[harness note]") && m.msg_id.is_none()),
        "a synthesized row carries no message id"
    );
    assert!(
        a.rewind_rects.iter().any(|(id, _)| *id == ask_id),
        "the ask keeps its edit handle"
    );
    assert!(
        !a.rewind_rects.iter().any(|(id, _)| *id == note_id),
        "a row nobody typed must not offer to rewind the session to itself"
    );
}

#[test]
fn editing_a_user_message_rewinds_the_session() {
    let (mut app, mut cmd_rx, ctx) = harness();
    let sid = Uuid::new_v4();
    let first = Uuid::new_v4();
    let mut m1 = RenderMsg::new(Who::User, "first ask");
    m1.msg_id = Some(first);
    app.active = Some(Active::new(ActiveInit {
        session: Session {
            id: sid,
            ..session()
        },
        msgs: vec![m1, RenderMsg::new(Who::Assistant, "answer one")],
        running: false,
        retry: false,
    }));

    // frame 1 lays out the pencil; click it
    frame(&mut app, &ctx, vec![]);
    let pencil = {
        let a = app.active.as_ref().unwrap();
        a.rewind_rects
            .iter()
            .find(|(id, _)| *id == first)
            .map(|(_, r)| *r)
            .expect("pencil drawn")
    };
    let pos = pencil.center();
    frame(
        &mut app,
        &ctx,
        vec![Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed: true,
            modifiers: Modifiers::default(),
        }],
    );
    frame(
        &mut app,
        &ctx,
        vec![Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed: false,
            modifiers: Modifiers::default(),
        }],
    );

    // editor open: type an edit, then click send
    frame(&mut app, &ctx, vec![]);
    let _send_rect = app
        .active
        .as_ref()
        .unwrap()
        .rewind_send_rect
        .expect("send button drawn");
    ctx.run_ui(raw_input(vec![Event::Text("!".into())]), |ui| {
        app.render(ui)
    })
    .drop_without_applying_deltas();
    let spos = app
        .active
        .as_ref()
        .unwrap()
        .rewind_send_rect
        .unwrap()
        .center();
    frame(
        &mut app,
        &ctx,
        vec![Event::PointerButton {
            pos: spos,
            button: PointerButton::Primary,
            pressed: true,
            modifiers: Modifiers::default(),
        }],
    );
    frame(
        &mut app,
        &ctx,
        vec![Event::PointerButton {
            pos: spos,
            button: PointerButton::Primary,
            pressed: false,
            modifiers: Modifiers::default(),
        }],
    );

    let a = app.active.as_ref().unwrap();
    assert_eq!(
        a.msgs.len(),
        1,
        "the branch after the edited row is dropped from the view"
    );
    assert_eq!(
        a.msgs[0].text, "first ask!",
        "the row shows the edited text"
    );
    assert!(a.running, "a fresh turn starts");

    // opening the session queues incidental side-tab loads; dig for the
    // rewind command among them
    let mut found = None;
    while let Ok(cmd) = cmd_rx.try_recv() {
        if let UiCmd::Rewind {
            message_id, text, ..
        } = cmd
        {
            found = Some((message_id, text));
        }
    }
    let (message_id, text) = found.expect("a Rewind command was sent");
    assert_eq!(message_id, first);
    assert_eq!(text, "first ask!");
}

/// The edit button sits right after the role label, next to copy (owner's
/// request, 2026-12-14) and says what it does in words: the label is the
/// word "edit", the pencil glyph is gone.
#[test]
fn the_edit_button_sits_next_to_copy_and_says_edit() {
    let (mut app, _cmd_rx, ctx) = harness();
    let sid = Uuid::new_v4();
    let first = Uuid::new_v4();
    let mut m1 = RenderMsg::new(Who::User, "first ask");
    m1.msg_id = Some(first);
    app.active = Some(Active::new(ActiveInit {
        session: Session {
            id: sid,
            ..session()
        },
        msgs: vec![m1],
        running: false,
        retry: false,
    }));
    let out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
    let a = app.active.as_ref().unwrap();
    let (_, edit_rect) = a
        .rewind_rects
        .iter()
        .find(|(id, _)| *id == first)
        .copied()
        .expect("the edit button is drawn for a user message");
    let (_, copy_rect) = a
        .copy_rects
        .iter()
        .find(|(i, _)| *i == 0)
        .copied()
        .expect("the copy button is drawn");
    assert!(
        edit_rect.center().y > copy_rect.top() && edit_rect.center().y < copy_rect.bottom(),
        "the two buttons are not on one row: {edit_rect:?} vs {copy_rect:?}"
    );
    assert!(
        (edit_rect.height() - copy_rect.height()).abs() < 0.5,
        "the buttons differ in height: {edit_rect:?} vs {copy_rect:?}"
    );
    let gap = edit_rect.left() - copy_rect.right();
    assert!(
        (0.0..=12.0).contains(&gap),
        "edit is not adjacent to copy: gap {gap} ({edit_rect:?} vs {copy_rect:?})"
    );
    let mut labelled = false;
    for clipped in &out.shapes {
        if let egui::Shape::Text(t) = &clipped.shape
            && t.galley.text().trim() == "edit"
            && egui::Rect::from_min_size(t.pos, t.galley.size()).intersects(edit_rect)
        {
            labelled = true;
        }
    }
    assert!(labelled, "the button does not say 'edit'");
    out.drop_without_applying_deltas();
}
