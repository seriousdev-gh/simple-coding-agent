use super::*;

#[test]
fn ctrl_enter_while_running_steers_and_delivers_a_bubble() {
    let (mut app, mut cmd_rx, ctx) = harness();
    let sid = Uuid::new_v4();
    app.active = Some(active_running(sid, true));
    focus_composer(&mut app, &ctx);
    type_into(&mut app, &ctx, "go now");
    send_key(&mut app, &ctx, Modifiers::COMMAND);

    let (_g, id, fu) = take_steer(&mut cmd_rx).expect("Ctrl+Enter while running must steer");
    assert!(!fu, "Ctrl+Enter is steering, not a follow-up");
    {
        let a = app.active.as_ref().unwrap();
        assert!(
            a.queue
                .iter()
                .any(|(i, t, f)| *i == id && t == "go now" && !*f),
            "chip shows at once"
        );
        assert!(
            a.msgs.iter().all(|m| m.who != Who::User),
            "no optimistic bubble before delivery"
        );
    }

    // the daemon delivers it at the next boundary -> chip pops, bubble lands
    let (mtx, mrx) = crossbeam_channel::unbounded::<UiMsg>();
    let _ = mtx.send(UiMsg::Event(ev(
        sid,
        AgentEvent::SteerDelivered {
            message_id: id,
            follow_up: false,
        },
    )));
    app.msg_rx_replace(&mrx);
    frame(&mut app, &ctx, vec![]);
    let a = app.active.as_ref().unwrap();
    assert!(
        a.queue.iter().all(|(i, _, _)| *i != id),
        "delivered chip is gone"
    );
    let row = a
        .msgs
        .iter()
        .rev()
        .find(|m| m.who == Who::User)
        .expect("steer bubble");
    assert_eq!(row.text, "go now");
    assert_eq!(row.tag.as_deref(), Some("steered"));
    assert_eq!(
        row.msg_id,
        Some(id),
        "delivered steer stays rewindable by its id"
    );
    drop(mtx);
}

#[test]
fn alt_enter_queues_a_follow_up() {
    let (mut app, mut cmd_rx, ctx) = harness();
    let sid = Uuid::new_v4();
    app.active = Some(active_running(sid, true));
    focus_composer(&mut app, &ctx);
    type_into(&mut app, &ctx, "later task");
    send_key(
        &mut app,
        &ctx,
        Modifiers {
            alt: true,
            ..Default::default()
        },
    );
    let (_g, _id, fu) = take_steer(&mut cmd_rx).expect("Alt+Enter while running must queue");
    assert!(fu, "Alt+Enter is the follow-up lane");
}

#[test]
fn ctrl_enter_when_idle_is_a_plain_prompt() {
    let (mut app, mut cmd_rx, ctx) = harness();
    let sid = Uuid::new_v4();
    app.active = Some(active_running(sid, false));
    focus_composer(&mut app, &ctx);
    type_into(&mut app, &ctx, "hello");
    send_key(&mut app, &ctx, Modifiers::COMMAND);
    for _ in 0..300 {
        match cmd_rx.try_recv() {
            Ok(UiCmd::Prompt { sid: g, .. }) => {
                assert_eq!(g, sid);
                return;
            }
            Ok(UiCmd::Steer { .. }) => panic!("idle session must not steer"),
            Ok(UiCmd::Files { .. }) => continue,
            Ok(_) | Err(_) => break,
        }
    }
    panic!("idle Ctrl+Enter must send UiCmd::Prompt");
}

#[test]
fn queue_update_replaces_chips_and_unqueue_sends_command() {
    let (mut app, _cmd_rx, ctx) = harness();
    let sid = Uuid::new_v4();
    app.active = Some(active_running(sid, true));
    let s_id = Uuid::new_v4();
    let f_id = Uuid::new_v4();
    let (mtx, mrx) = crossbeam_channel::unbounded::<UiMsg>();
    let _ = mtx.send(UiMsg::Event(ev(
        sid,
        AgentEvent::QueueUpdate {
            steering: vec![QueueChip {
                id: s_id,
                text: "steer one".into(),
            }],
            follow_ups: vec![QueueChip {
                id: f_id,
                text: "follow one".into(),
            }],
        },
    )));
    app.msg_rx_replace(&mrx);
    frame(&mut app, &ctx, vec![]);
    {
        let a = app.active.as_ref().unwrap();
        assert_eq!(
            a.queue,
            vec![
                (s_id, "steer one".to_string(), false),
                (f_id, "follow one".to_string(), true)
            ]
        );
    }
    drop(mtx);
}

#[test]
fn scrollarea_response_rects_follow_scroll_vanilla() {
    // control: same ScrollArea options, no app chrome — does egui report
    // the painted (scrolled) rect for a widget below the fold?
    let ctx = Context::default();
    let ri = raw_input(vec![]);
    let vh = ri.screen_rect.unwrap().max.y;
    let mut out = None;
    for round in 0..2 {
        let ri2 = raw_input(vec![]);
        out = None;
        ctx.run_ui(ri2, |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("vanilla")
                    .stick_to_bottom(true)
                    .auto_shrink([false, false])
                    .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible)
                    .show(ui, |ui| {
                        for i in 0..40 {
                            ui.label(format!("line {i} filler filler filler filler"));
                        }
                        let r =
                            ui.add(egui::TextEdit::multiline(&mut String::new()).desired_rows(1));
                        out = Some(r.rect);
                    });
            });
        })
        .drop_without_applying_deltas();
        println!("round{round} rect={:?}", out.unwrap());
    }
    let r = out.unwrap();
    println!("vanilla rect={r:?}");
    assert!(
        r.max.y <= vh && r.min.y > 0.0,
        "vanilla egui must report the on-screen rect of a scrolled child, got {r:?}"
    );
}

#[test]
fn clicking_the_composer_focuses_it_for_typing() {
    let (mut app, _rx, ctx) = harness();
    let sid = Uuid::new_v4();
    app.active = Some(Active::new(ActiveInit {
        session: Session {
            id: sid,
            ..session()
        },
        // long enough that the chat ScrollArea actually scrolls:
        // the composer then draws below the fold — the response rect
        // must follow the painting, not the unscrolled layout
        msgs: (0..40)
            .map(|i| {
                RenderMsg::new(
                    Who::Assistant,
                    format!("answer number {i} with some more words to take vertical space"),
                )
            })
            .collect(),
        running: false,
        retry: false,
    }));
    // the composer's rect is stale for a frame after the first layout,
    // and clicking a stale rect aims above the field
    settle_composer(&mut app, &ctx);
    let rect = app.active.as_ref().unwrap().composer_rect.unwrap();
    let pos = rect.center();
    // what is actually painted at that point? the clip rect of the
    // scroll viewport must contain pos for the click to be real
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
    // keystroke as winit delivers it when the TextEdit holds focus
    frame(&mut app, &ctx, vec![Event::Text("h".into())]);
    assert_eq!(
        app.active.as_ref().unwrap().input,
        "h",
        "click on the composer must focus it so typing lands"
    );
}

#[test]
fn the_queue_button_queues_for_after_the_agent_yields() {
    let (mut app, mut cmd_rx, ctx) = harness();
    let sid = Uuid::new_v4();
    app.active = Some(active_running(sid, true));
    app.active.as_mut().unwrap().input = "later please".into();

    settle_composer(&mut app, &ctx);
    let pos = app
        .active
        .as_ref()
        .unwrap()
        .composer_queue_rect
        .expect("Queue drawn while a turn runs")
        .center();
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

    let (_g, id, fu) =
        take_steer(&mut cmd_rx).expect("the Queue button must steer with follow_up set");
    assert!(
        fu,
        "the Queue button queues for after the agent yields, not the next model call"
    );
    let a = app.active.as_ref().unwrap();
    assert!(
        a.queue
            .iter()
            .any(|(i, t, f)| *i == id && t == "later please" && *f),
        "chip shows at once, marked as a follow-up"
    );
}

/// The pause button holds a running turn: while the turn runs free the button
/// reads "pause", and the click becomes `SetPaused { paused: true }` for THIS
/// session.
#[test]
fn the_pause_button_holds_a_running_turn() {
    let (mut app, mut cmd_rx, ctx) = harness();
    let sid = Uuid::new_v4();
    app.active = Some(active_running(sid, true));

    settle_composer(&mut app, &ctx);
    let out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
    let painted = text_rects(&out, "pause");
    out.drop_without_applying_deltas();
    assert!(
        !painted.is_empty(),
        "a running, free turn offers a Pause button"
    );

    let pos = app
        .active
        .as_ref()
        .unwrap()
        .composer_pause_rect
        .expect("Pause drawn while a turn runs")
        .center();
    click_at(&mut app, &ctx, pos);

    let held = take_set_paused(&mut cmd_rx).expect("the Pause button holds the turn");
    assert_eq!(held, (sid, true), "Pause sets the hold on THIS session");
}

/// While held, the same button reads "resume" and releases the hold — the
/// deliberate counterpart to steering through a pause.
#[test]
fn the_resume_button_releases_a_held_turn() {
    let (mut app, mut cmd_rx, ctx) = harness();
    let sid = Uuid::new_v4();
    app.active = Some(active_running(sid, true));
    app.active.as_mut().unwrap().paused = true;

    settle_composer(&mut app, &ctx);
    let out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
    let painted = text_rects(&out, "resume");
    out.drop_without_applying_deltas();
    assert!(
        !painted.is_empty(),
        "a held turn offers Resume in place of Pause"
    );

    let pos = app
        .active
        .as_ref()
        .unwrap()
        .composer_pause_rect
        .expect("Resume drawn while a turn is held")
        .center();
    click_at(&mut app, &ctx, pos);

    let released = take_set_paused(&mut cmd_rx).expect("the Resume button releases the hold");
    assert_eq!(
        released,
        (sid, false),
        "Resume clears the hold on THIS session"
    );
}

/// The pause mark itself: two filled bars — the shape a spinner becomes when
/// its turn is held. Measured as the delta a frame adds over a baseline, so
/// nothing else the harness paints interferes with the count.
#[test]
fn the_pause_glyph_is_two_bars() {
    let (_app, _rx, ctx) = harness();
    ctx.set_pixels_per_point(1.0);
    let box_ = || egui::Rect::from_min_size(egui::pos2(4.0, 4.0), egui::vec2(13.0, 13.0));

    let baseline = ctx.run_ui(raw_input(vec![]), |ui| {
        ui.label("baseline");
    });
    let base = baseline.shapes.len();
    baseline.drop_without_applying_deltas();

    let drawn = ctx.run_ui(raw_input(vec![]), |ui| {
        ui.label("baseline");
        pause_glyph(ui, box_(), egui::Color32::WHITE);
    });
    let added = drawn.shapes.len() - base;
    drawn.drop_without_applying_deltas();
    assert_eq!(added, 2, "the pause mark is two bars, got {added}");
}

#[test]
fn clicking_composer_send_emits_prompt() {
    let (mut app, mut cmd_rx, ctx) = harness();
    let sid = Uuid::new_v4();
    app.active = Some(Active::new(ActiveInit {
        session: Session {
            id: sid,
            ..session()
        },
        msgs: vec![RenderMsg::new(Who::Assistant, "earlier")],
        running: false,
        retry: false,
    }));
    app.active.as_mut().unwrap().input = "hello agent".into();
    settle_composer(&mut app, &ctx);
    let pos = app
        .active
        .as_ref()
        .unwrap()
        .composer_send_rect
        .expect("Send drawn")
        .center();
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
    let mut got = None;
    for _ in 0..8 {
        match cmd_rx.try_recv() {
            Ok(UiCmd::Prompt {
                sid: got_sid,
                blocks,
                ..
            }) => {
                got = Some((got_sid, blocks));
                break;
            }
            Ok(_) => continue,
            Err(_) => break,
        }
    }
    let (got_sid, blocks) = got.expect("composer Send emits UiCmd::Prompt");
    assert_eq!(got_sid, sid);
    assert!(matches!(blocks.first(), Some(ContentBlock::Text { text }) if text == "hello agent"));
    assert!(
        app.active.as_ref().unwrap().running,
        "optimistic running state"
    );
}

#[test]
fn typing_reaches_composer_and_ctrl_enter_sends() {
    let (mut app, mut cmd_rx, ctx) = harness();
    app.active = Some(Active::new(ActiveInit {
        session: session(),
        msgs: vec![],
        running: false,
        retry: false,
    }));

    // frame 1 materializes widget rects; then click the composer input
    frame(&mut app, &ctx, vec![]);
    let input_rect = app.input_rect.expect("composer input must be drawn");
    let pos = input_rect.center();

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
    for ch in "hi".chars() {
        frame(&mut app, &ctx, vec![Event::Text(ch.to_string())]);
    }

    // regression: the old code took() the input buffer every frame, so
    // this is where it used to be empty
    assert_eq!(app.active.as_ref().unwrap().input, "hi");

    // 0.37: frame-wide modifier state is fed by ModifiersChanged events
    // (what real backends send when Ctrl goes down), not by key events.
    let cmd = Modifiers {
        command: true,
        ..Default::default()
    };
    let ri = raw_input(vec![
        Event::ModifiersChanged(cmd),
        Event::Key {
            key: Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: cmd,
        },
    ]);
    ctx.run_ui(ri, |ui| app.render(ui))
        .drop_without_applying_deltas();

    let mut sent = None;
    for _ in 0..8 {
        match cmd_rx.try_recv() {
            Ok(UiCmd::Prompt { blocks, .. }) => {
                sent = Some(blocks.iter().filter_map(|b| b.text()).collect::<String>());
                break;
            }
            Ok(_) => continue,
            Err(_) => break,
        }
    }
    assert_eq!(sent.as_deref(), Some("hi"), "ctrl+enter must send a Prompt");
    let a = app.active.as_ref().unwrap();
    assert_eq!(a.input, "");
    assert!(a.running);
    assert_eq!(a.msgs.len(), 1); // optimistic user echo
}

#[test]
fn send_button_is_inside_the_viewport() {
    // regression: desired_width(INFINITY) pushed Send off the panel
    let (mut app, _rx, ctx) = harness();
    app.active = Some(Active::new(ActiveInit {
        session: session(),
        msgs: vec![],
        running: false,
        retry: false,
    }));
    frame(&mut app, &ctx, vec![]);
    let input_rect = app.input_rect.expect("composer input must be drawn");
    // the input must not span past the viewport; buttons live below it
    assert!(
        input_rect.max.x <= 1180.0,
        "input escaped viewport: {input_rect:?}"
    );
    assert!(
        input_rect.max.y < 760.0,
        "input escaped viewport: {input_rect:?}"
    );
}

#[test]
fn composer_stays_in_view_after_sending_into_a_scrolling_chat() {
    // Regression: the composer used to be the LAST item inside the chat
    // ScrollArea. Typing there issues an explicit (animated) scroll
    // request, which makes egui drop `stick_to_bottom`, so the message
    // that lands one frame later grew the content past the stale offset —
    // the field slid below the fold and never came back.
    let (mut app, mut cmd_rx, ctx) = harness();
    let sid = Uuid::new_v4();
    app.active = Some(Active::new(ActiveInit {
        session: Session {
            id: sid,
            ..session()
        },
        msgs: (0..40)
            .map(|i| {
                RenderMsg::new(
                    Who::Assistant,
                    format!("answer number {i} with some more words to take vertical space"),
                )
            })
            .collect(),
        running: false,
        retry: false,
    }));
    settle_composer(&mut app, &ctx);

    // the real send path: click into the field, type, Ctrl+Enter. Typing
    // is what breaks the old layout: every keystroke asks the chat
    // ScrollArea for an (animated) snap to the composer, which drops its
    // stickiness, and the message that lands right after leaves the field
    // below the fold for good.
    focus_composer(&mut app, &ctx);
    for ch in "hi".chars() {
        frame(&mut app, &ctx, vec![Event::Text(ch.to_string())]);
    }
    assert_eq!(
        app.active.as_ref().unwrap().input,
        "hi",
        "typing must reach the field"
    );
    let cmd = Modifiers {
        command: true,
        ..Default::default()
    };
    ctx.run_ui(
        raw_input(vec![
            Event::ModifiersChanged(cmd),
            Event::Key {
                key: Key::Enter,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: cmd,
            },
        ]),
        |ui| app.render(ui),
    )
    .drop_without_applying_deltas();
    let mut sent = None;
    while let Ok(c) = cmd_rx.try_recv() {
        if let UiCmd::Prompt { message_id, .. } = c {
            sent = Some(message_id);
        }
    }
    let prompt_id = sent.expect("Ctrl+Enter must send the draft");
    assert_eq!(
        app.active.as_ref().unwrap().msgs.len(),
        41,
        "user echo appended"
    );
    for _ in 0..4 {
        frame(&mut app, &ctx, vec![]);
    }
    let r = app
        .active
        .as_ref()
        .unwrap()
        .composer_rect
        .expect("composer drawn");
    assert!(
        r.min.y > 0.0 && r.max.y <= 760.0,
        "composer must stay on screen after Send, got {r:?}"
    );
    let echo = app.active.as_ref().unwrap().msgs.last().unwrap();
    assert_eq!(
        echo.msg_id,
        Some(prompt_id),
        "the echo row must keep the id the daemon persists — that is what makes it rewindable"
    );
}

#[test]
fn scrolling_the_history_leaves_the_composer_in_place() {
    // The other half of the same report: the field must not move when the
    // history above scrolls — it has its own strip below the chat now.
    let (mut app, _rx, ctx) = harness();
    app.active = Some(Active::new(ActiveInit {
        session: session(),
        msgs: (0..40)
            .map(|i| {
                RenderMsg::new(
                    Who::Assistant,
                    format!("answer number {i} with some more words to take vertical space"),
                )
            })
            .collect(),
        running: false,
        retry: false,
    }));
    settle_composer(&mut app, &ctx);
    let before = app.input_rect.expect("composer drawn");
    let over_chat = egui::pos2(before.center().x, before.min.y - 200.0);
    let shot = |app: &mut App, ctx: &Context, evs: Vec<Event>| -> egui::FullOutput {
        let mut o = ctx.run_ui(raw_input(evs), |ui| app.render(ui));
        o.textures_delta.clear();
        o
    };
    // A POSITIVE y delta reveals what is ABOVE (a wheel delta names the
    // direction the content moves). The 3-line NEGATIVE wheel this test sent
    // asked a chat already stuck at its bottom to go further down, so nothing
    // ever scrolled and the assertion below held without the history moving a
    // pixel — found 2026-11-29 while testing per-session scroll.
    for _ in 0..4 {
        // only the frame after the last wheel is measured
        let _ = shot(
            &mut app,
            &ctx,
            vec![
                Event::PointerMoved(over_chat),
                Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: egui::vec2(0.0, 900.0),
                    phase: egui::TouchPhase::Move,
                    source: egui::MouseWheelSource::Wheel,
                    modifiers: Modifiers::default(),
                },
            ],
        );
    }
    let out = shot(&mut app, &ctx, vec![]);
    assert!(
        painted_text_rects(&out, "answer number 39").is_empty(),
        "the wheel must really have carried the history up, or nothing below proves anything"
    );
    assert_eq!(
        app.input_rect.expect("composer drawn"),
        before,
        "scrolling the history must not move the composer"
    );
    assert!(
        before.min.y > 0.0 && before.max.y <= 760.0,
        "composer off screen: {before:?}"
    );
}

/// Each session keeps its own place in its own transcript.
///
/// The chat ScrollArea used to carry the plain id `chat`, and egui keys a
/// scroll area's offset to that id — so every session of one process shared a
/// SINGLE scroll position: pull one transcript to its top and the next session
/// opened at that same top, and coming back lost the place (reported by the
/// author 2026-11-29, who also set the rule for restarts: none of it may
/// survive one, so every session starts at its bottom again). Measured here on
/// painted rows, four ways.
#[test]
fn each_session_keeps_its_own_place_in_the_transcript() {
    let rows = |tag: &str| -> Vec<RenderMsg> {
        (0..40)
            .map(|i| {
                RenderMsg::new(
                    Who::Assistant,
                    format!("{tag} row {i} of a transcript long enough to scroll"),
                )
            })
            .collect()
    };
    // A row counts as seen only when the clip rect it was emitted under covers
    // it: a ScrollArea lays its whole transcript into one layer, so the rows
    // above and below the fold are in the shape list as well.
    let on_screen = |out: &egui::FullOutput, needle: &str| -> bool {
        out.shapes.iter().any(|cs| match &cs.shape {
            egui::Shape::Text(ts) => {
                ts.galley.text().contains(needle) && cs.clip_rect.contains(ts.pos)
            }
            _ => false,
        })
    };
    let shot = |app: &mut App, ctx: &Context, evs: Vec<Event>| -> egui::FullOutput {
        let mut o = ctx.run_ui(raw_input(evs), |ui| app.render(ui));
        o.textures_delta.clear();
        o
    };
    let settle = |app: &mut App, ctx: &Context| {
        // Close the scroll action the wheel opened. `WheelState` dribbles a
        // large wheel delta out over the frames that follow it, and whatever is
        // under the pointer while it dribbles is what gets scrolled - so a
        // flick made in one session drags the next one up as it opens (found the
        // hard way here: a fresh session opened five rows above its own tail).
        // `TouchPhase::End` is what a trackpad sends when the fingers leave, and
        // it drops what is still queued.
        shot(
            app,
            ctx,
            vec![Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::Vec2::ZERO,
                phase: egui::TouchPhase::End,
                source: egui::MouseWheelSource::Wheel,
                modifiers: Modifiers::default(),
            }],
        );
        // then pump until the rows stop moving, and measure only there
        let where_ = |o: &egui::FullOutput| -> Vec<String> {
            let mut v: Vec<String> = o
                .shapes
                .iter()
                .filter_map(|cs| match &cs.shape {
                    egui::Shape::Text(ts)
                        if cs.clip_rect.contains(ts.pos)
                            && (ts.galley.text().starts_with("alpha row ")
                                || ts.galley.text().starts_with("beta row ")) =>
                    {
                        Some(format!(
                            "{}@{:.0}",
                            ts.galley.text().chars().take(11).collect::<String>(),
                            ts.pos.y
                        ))
                    }
                    _ => None,
                })
                .collect();
            v.sort();
            v
        };
        let mut prev: Option<Vec<String>> = None;
        for _ in 0..60 {
            let now = where_(&shot(app, ctx, vec![]));
            if !now.is_empty() && prev.as_ref() == Some(&now) {
                return;
            }
            prev = Some(now);
        }
    };

    let (mut app, _rx, ctx) = harness();
    let (sa, sb) = (Uuid::new_v4(), Uuid::new_v4());
    app.active = Some(Active::new(ActiveInit {
        session: Session {
            id: sa,
            ..session()
        },
        msgs: rows("alpha"),
        running: false,
        retry: false,
    }));
    settle_composer(&mut app, &ctx);
    let out = shot(&mut app, &ctx, vec![]);
    assert!(
        on_screen(&out, "alpha row 39 of"),
        "a session opens at the bottom of its own transcript"
    );
    assert!(
        !on_screen(&out, "alpha row 0 of"),
        "40 rows do not fit: its first row must be above the fold"
    );

    // Pull A to its top. The wheel must land on the transcript, so it is aimed
    // at the composer's column, well above the composer strip — and its y delta
    // is POSITIVE: a wheel delta names the direction the CONTENT moves, so
    // +y reveals what is above, and `scroll_physics::wheel` (which gets it
    // negated once already) refuses anything that would go past the end. From a
    // chat stuck at its bottom, a negative delta is therefore a no-op.
    let composer = app.input_rect.expect("composer drawn");
    let over_chat = egui::pos2(composer.center().x, composer.min.y - 200.0);
    for _ in 0..4 {
        shot(
            &mut app,
            &ctx,
            vec![
                Event::PointerMoved(over_chat),
                Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: egui::vec2(0.0, 900.0),
                    phase: egui::TouchPhase::Move,
                    source: egui::MouseWheelSource::Wheel,
                    modifiers: Modifiers::default(),
                },
            ],
        );
    }
    settle(&mut app, &ctx);
    let out = shot(&mut app, &ctx, vec![]);
    assert!(
        on_screen(&out, "alpha row 0 of"),
        "the wheel took A to its top"
    );
    assert!(
        !on_screen(&out, "alpha row 39 of"),
        "A sits at its top, so its tail is below the fold"
    );

    // Open B. It has never been scrolled, so it opens at ITS bottom; the old
    // shared offset opened it at whatever place A happened to be in.
    open_session(&mut app, &ctx, sb, rows("beta"), false);
    settle(&mut app, &ctx);
    let out = shot(&mut app, &ctx, vec![]);
    // what the frame shows, for the failure message
    let shown = |out: &egui::FullOutput, prefix: &str| -> String {
        let mut v: Vec<String> = out
            .shapes
            .iter()
            .filter_map(|cs| match &cs.shape {
                egui::Shape::Text(ts)
                    if cs.clip_rect.contains(ts.pos) && ts.galley.text().starts_with(prefix) =>
                {
                    Some(ts.galley.text().chars().take(11).collect())
                }
                _ => None,
            })
            .collect();
        v.sort();
        v.join(" | ")
    };
    assert!(
        on_screen(&out, "beta row 39 of"),
        "B must open at its own bottom, not at the top A scrolled A to; showing {:?}",
        shown(&out, "beta row ")
    );
    assert!(!on_screen(&out, "beta row 0 of"), "B opens at its bottom");

    // Back to A: the place it was left in — neither its bottom nor B's top.
    open_session(&mut app, &ctx, sa, rows("alpha"), false);
    settle(&mut app, &ctx);
    let out = shot(&mut app, &ctx, vec![]);
    assert!(
        on_screen(&out, "alpha row 0 of"),
        "A keeps the place it was left in"
    );
    assert!(
        !on_screen(&out, "alpha row 39 of"),
        "returning to a session must not snap it to its bottom"
    );

    // A restart is a new process with a new egui Context, and these offsets
    // live in that Context's memory: A opens at its bottom again.
    let (mut fresh, _rx2, ctx2) = harness();
    fresh.active = Some(Active::new(ActiveInit {
        session: Session {
            id: sa,
            ..session()
        },
        msgs: rows("alpha"),
        running: false,
        retry: false,
    }));
    settle_composer(&mut fresh, &ctx2);
    let out = shot(&mut fresh, &ctx2, vec![]);
    assert!(
        on_screen(&out, "alpha row 39 of"),
        "after a restart a session opens at its bottom"
    );
    assert!(
        !on_screen(&out, "alpha row 0 of"),
        "no scroll position survives a restart"
    );
}

/// The draft grows with the text up to half the window, and past it scrolls
/// inside the field: the composer strip (the bottom panel) stops growing at
/// that ceiling, so the history above keeps its space. Without a ceiling a
/// 200-line draft made the strip taller than the window and the field painted
/// over the chat (author's report, 2026-12-08).
#[test]
fn a_very_long_draft_grows_to_a_ceiling_and_stops() {
    let (mut app, _rx, ctx) = harness();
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
    // The strip's TOP is what a growing draft moves: the panel is pinned to
    // the window's bottom, so everything it gains in height it takes from the
    // history above. One painted row is the unit of measure.
    let strip = |app: &mut App| {
        settle_composer(app, &ctx);
        let top = app.composer_top.expect("the composer panel is laid out");
        let one = app
            .active
            .as_ref()
            .unwrap()
            .composer_rect
            .expect("the field is painted")
            .height();
        (top, one)
    };
    app.active.as_mut().unwrap().input = "x".into();
    let (top_short, one_row) = strip(&mut app);
    app.active.as_mut().unwrap().input = "x\n".repeat(200);
    let (top_huge, _) = strip(&mut app);
    let grown = top_short - top_huge;
    // The ceiling is HALF THE WINDOW: the strip's growth must settle near
    // that — far below the ~200 rows an unbounded field would add, and not
    // stopped at some smaller fixed row count either.
    let window_h = ctx.input(|i| i.viewport_rect().height());
    let half = window_h / 2.0;
    assert!(
        (grown - half).abs() <= 6.0 * one_row,
        "a 200-line draft grew the strip by {grown} px; half a {window_h}-px window \
         is ~{half} px ({one_row} px is one row) — the ceiling should hold the growth \
         near it, not at 200 rows and not at a small fixed count"
    );
}
