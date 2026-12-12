use super::*;

#[test]
fn context_bar_maps_budget_onto_pixels() {
    let rect = egui::Rect::from_min_size(egui::pos2(10.0, 4.0), egui::vec2(100.0, 8.0));
    let b = ContextBudget {
        est_tokens: 30_000,
        window: 120_000,
        threshold: 90_000,
    };
    let (fill, tick) = context_bar_geometry(rect, &b);
    assert!(
        (fill.width() - 25.0).abs() < 0.01,
        "30k of 120k is a quarter: {fill:?}"
    );
    assert!(
        (tick.unwrap() - 85.0).abs() < 0.01,
        "fold at 90k of 120k: {tick:?}"
    );
    // an unknown window has no scale, so no tick either
    let unknown = ContextBudget {
        est_tokens: 10,
        window: 0,
        threshold: 0,
    };
    assert!(context_bar_geometry(rect, &unknown).1.is_none());
    // and an over-full context stops at the bar instead of overflowing it
    let over = ContextBudget {
        est_tokens: 400_000,
        window: 120_000,
        threshold: 90_000,
    };
    assert!((context_bar_geometry(rect, &over).0.width() - 100.0).abs() < 0.01);
    assert!(over.over());
}

/// The branch moved out of the composer and into the header: the open
/// session's context — project, title, path, branch — reads right of the
/// wordmark, and a directory that is not a repository shows no branch rather
/// than an error line on every frame.
#[test]
fn the_header_carries_the_open_sessions_context() {
    let (mut app, _cmd_rx, ctx) = harness();
    let parent = std::env::temp_dir().join(format!("sca-hdr-{}", Uuid::new_v4()));
    let repo = parent.join("kmark");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    let mut a = active_running(Uuid::new_v4(), false);
    a.session.cwd = repo.to_string_lossy().into_owned();
    a.session.title = "hdrtitle".into();
    a.head = Some(HeadRef {
        branch: Some("feature/mark".into()),
        short: "a1b2c3d4".into(),
        hash: "a1b2c3d4ef00".into(),
        base: Some("main".into()),
    });
    app.active = Some(a);
    for _ in 0..3 {
        frame(&mut app, &ctx, vec![]);
    }
    let mut out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
    let screen = raw_input(vec![]).screen_rect.unwrap();
    let painted = painted_text(&out);
    assert!(
        painted.iter().any(|t| t.contains("feature/mark")),
        "the header names the branch: {painted:?}"
    );
    assert!(
        painted.iter().any(|t| t.contains("hdrtitle")),
        "the header names the session: {painted:?}"
    );
    let at = painted_text_rects(&out, "feature/mark");
    assert!(
        at[0].min.y < screen.min.y + screen.height() * 0.25,
        "the context belongs in the header: {at:?} of {screen:?}"
    );
    out.textures_delta.clear();

    // Off git: no branch part, and nothing complaining about it.
    app.active.as_mut().unwrap().head = None;
    for _ in 0..3 {
        frame(&mut app, &ctx, vec![]);
    }
    let mut out2 = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
    assert!(
        !painted_text(&out2)
            .iter()
            .any(|t| t.contains("feature/mark")),
        "off git the header says no branch rather than complaining"
    );
    out2.textures_delta.clear();
    let _ = std::fs::remove_dir_all(&parent);
}

#[test]
fn context_bar_sits_in_the_composer_tray() {
    let (mut app, _cmd_rx, ctx) = harness();
    let sid = Uuid::new_v4();
    let mut a = active_running(sid, false);
    a.budget = Some(ContextBudget {
        est_tokens: 60_000,
        window: 128_000,
        threshold: 108_800,
    });
    app.active = Some(a);
    settle_composer(&mut app, &ctx);
    let bar = app.context_bar_rect.expect("context bar laid out");
    assert!(
        bar.width() > 40.0,
        "a bar nobody can see is not a bar: {bar:?}"
    );
    // It travels with the composer now: the instruments of a turn live where
    // the turn is started, and the header carries only identity and state.
    let screen = raw_input(vec![]).screen_rect.unwrap();
    assert!(
        bar.min.y > screen.min.y + screen.height() * 0.6,
        "the bar should be in the bottom tray: {bar:?} of {screen:?}"
    );
    assert!(
        bar.max.y < screen.max.y,
        "the tray must stay inside the window: {bar:?}"
    );
}

/// The row that starts a turn starts at the left edge, and the instruments
/// of the session are pinned to the right, right-to-left. Both halves are
/// asserted rather than eyeballed. The instruments are ONE control now — the
/// menu that holds retry/compact/dump/move — so what is pinned right is the
/// context bar and that button beside it.
#[test]
fn send_owns_the_left_edge_and_the_instruments_the_right() {
    let (mut app, _cmd_rx, ctx) = harness();
    let sid = Uuid::new_v4();
    let mut a = active_running(sid, false);
    a.budget = Some(ContextBudget {
        est_tokens: 60_000,
        window: 128_000,
        threshold: 108_800,
    });
    app.active = Some(a);
    settle_composer(&mut app, &ctx);
    let screen = raw_input(vec![]).screen_rect.unwrap();
    let send = app
        .active
        .as_ref()
        .unwrap()
        .composer_send_rect
        .expect("Send drawn");
    let bar = app.context_bar_rect.expect("context bar laid out");
    let actions = app.actions_rect.expect("actions button laid out");
    assert!(
        bar.right() > actions.right(),
        "right-to-left order context · actions: {bar:?} {actions:?}"
    );
    assert!(
        send.right() < bar.min.x,
        "Send belongs left of the instrument group, not inside it: {send:?} {bar:?}"
    );
    assert!(
        send.min.x < screen.min.x + screen.width() * 0.4,
        "Send must sit at the left edge: {send:?} of {screen:?}"
    );
    assert!(
        bar.right() > screen.min.x + screen.width() * 0.6,
        "the instruments must stay pinned to the right: {bar:?} of {screen:?}"
    );
    assert!(
        actions.min.y > screen.min.y + screen.height() * 0.6,
        "the whole row belongs below the chat: {actions:?}"
    );
}

#[test]
fn compact_button_asks_for_a_manual_fold_and_locks_the_session() {
    let (mut app, mut cmd_rx, ctx) = harness();
    let sid = Uuid::new_v4();
    app.active = Some(active_running(sid, false));
    open_actions(&mut app, &ctx);
    let pos = app.compact_rect.expect("compact item laid out").center();
    click_at(&mut app, &ctx, pos);
    let asked = took_cmd(&mut cmd_rx, |c| match c {
        UiCmd::CompactNow(s) => {
            assert_eq!(s, sid, "the fold is asked for THIS session");
            Some(())
        }
        _ => None,
    });
    assert!(asked, "the menu's compact item must ask the daemon to fold");
    assert!(
        app.active.as_ref().unwrap().running,
        "the session locks optimistically until the pass reports Idle"
    );
}

/// Retry is an offer the STORE makes. The window could infer it from the
/// events that streamed past, and that inference fails exactly where it is
/// needed: a session reopened after a restart has no events left at all,
/// and its tail IS the broken turn.
#[test]
fn retry_offers_itself_only_when_the_store_says_the_turn_ended_without_an_answer() {
    let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::unbounded_channel::<UiCmd>();
    let (mtx, mrx) = crossbeam_channel::unbounded::<UiMsg>();
    let ctx = Context::default();
    ctx.set_pixels_per_point(1.0);
    let mut app = App::new(cmd_tx, mrx);
    app.font_px = ctx.style_of(egui::Theme::Dark).text_styles[&egui::TextStyle::Body].size;
    let sid = Uuid::new_v4();
    app.active = Some(active_running(sid, false));
    open_actions(&mut app, &ctx);

    // An answer ended the turn, so there is nothing to repeat. The item is
    // still listed, inert, with the reason beside it — the person reads why
    // instead of finding out by pressing something that does nothing.
    assert!(
        !app.retry_ready,
        "a finished answer is not something to repeat"
    );
    let pos = app
        .retry_rect
        .expect("retry listed in the actions menu")
        .center();
    click_at(&mut app, &ctx, pos);
    while let Ok(c) = cmd_rx.try_recv() {
        assert!(
            !matches!(c, UiCmd::RetryTurn(_)),
            "an inert retry sends nothing"
        );
    }

    let _ = mtx.send(UiMsg::TailState { sid, broken: true });
    settle_composer(&mut app, &ctx);
    assert!(app.retry_ready, "the store says the tail is not an answer");
    // The press above shut the menu, exactly as it shuts it for a finger.
    open_actions(&mut app, &ctx);
    let pos = app.retry_rect.expect("retry listed again").center();
    click_at(&mut app, &ctx, pos);
    let asked = took_cmd(&mut cmd_rx, |c| match c {
        UiCmd::RetryTurn(s) => {
            assert_eq!(s, sid, "it repeats THIS session's turn");
            Some(())
        }
        _ => None,
    });
    assert!(
        asked,
        "the menu's retry item must ask the daemon to run the turn again"
    );
    assert!(
        app.active.as_ref().unwrap().running,
        "the session locks optimistically, like any other turn"
    );
    assert!(
        !app.retry_ready,
        "the offer retires until the next `Idle` asks the store again"
    );
}

/// Who asks the store: the turn boundary. Not a timer, not every frame — the
/// answer is one indexed query, and this is the moment the transcript
/// stopped moving, so it cannot change underneath the button.
#[test]
fn the_end_of_a_turn_asks_the_store_whether_there_is_something_to_retry() {
    let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::unbounded_channel::<UiCmd>();
    let (mtx, mrx) = crossbeam_channel::unbounded::<UiMsg>();
    let sid = Uuid::new_v4();
    let _ = mtx.send(UiMsg::Event(ev(sid, AgentEvent::Idle)));
    drop(mtx);
    let ctx = Context::default();
    ctx.set_pixels_per_point(1.0);
    let mut app = App::new(cmd_tx, mrx);
    app.font_px = ctx.style_of(egui::Theme::Dark).text_styles[&egui::TextStyle::Body].size;
    app.active = Some(active_running(sid, true));
    frame(&mut app, &ctx, vec![]);

    let mut asked = false;
    for _ in 0..16 {
        match cmd_rx.try_recv() {
            Ok(UiCmd::TailState(s)) => {
                assert_eq!(s, sid);
                asked = true;
                break;
            }
            Ok(_) => continue,
            Err(_) => break,
        }
    }
    assert!(
        asked,
        "`Idle` must re-ask the store, not trust what streamed past"
    );
}

#[test]
fn compact_button_is_disabled_while_the_session_runs() {
    let (mut app, mut cmd_rx, ctx) = harness();
    let sid = Uuid::new_v4();
    app.active = Some(active_running(sid, true));
    open_actions(&mut app, &ctx);
    let pos = app.compact_rect.expect("compact item laid out").center();
    click_at(&mut app, &ctx, pos);
    while let Ok(c) = cmd_rx.try_recv() {
        assert!(
            !matches!(c, UiCmd::CompactNow(_)),
            "a running turn owns the context — no fold on top of it"
        );
    }
    assert!(
        app.active.as_ref().unwrap().running,
        "an idle session was not required here"
    );
}

#[test]
fn the_actions_button_stays_inside_the_window_with_a_long_title() {
    // The header is one unwrapped horizontal row: title + cwd + model
    // combo + spinner + the menu button. If it overflows, the control the
    // user actually presses is the first to fall off the right edge — and
    // everything the menu holds falls off with it.
    let (mut app, _cmd_rx, ctx) = harness();
    let sid = Uuid::new_v4();
    app.active = Some(Active::new(ActiveInit {
            session: Session {
                id: sid,
                title: "a rather long session title that keeps on going and going".into(),
                cwd: "C:\\Users\\dev\\Workspace\\some\\deep\\worktree\\with\\a\\long\\tail\\crates\\gui\\src".into(),
                ..session()
            },
            msgs: vec![],
            running: false,
            retry: false,
        }));
    settle_composer(&mut app, &ctx);
    let rect = app.actions_rect.expect("actions button laid out");
    let right = raw_input(vec![]).screen_rect.unwrap().max.x;
    assert!(
        rect.right() < right - 40.0,
        "actions button at {rect:?} collides with the settings gear (viewport {right})"
    );
}

#[test]
fn the_dump_button_is_laid_out_where_the_user_can_reach_it() {
    // "dump is not visible" was a real report: the header row grows when a
    // session opens, egui sizes a panel from the PREVIOUS frame's content,
    // and the frame a widget first appears in clipped it. The repaint
    // trigger sits next to the button; this pins the visible geometry.
    let (mut app, _cmd_rx, ctx) = harness();
    let sid = Uuid::new_v4();
    app.active = Some(active_running(sid, false));
    open_actions(&mut app, &ctx);
    let rect = app.dump_rect.expect("dump item laid out");
    assert!(rect.width() > 20.0, "a clipped item is no item: {rect:?}");
    let screen = raw_input(vec![]).screen_rect.unwrap();
    assert!(
        rect.right() < screen.max.x,
        "dump at {rect:?} falls off the window"
    );
    assert!(
        rect.max.y < screen.max.y,
        "dump at {rect:?} falls below the window"
    );
    // The tray sits near the bottom edge, so the menu opens whichever way
    // fits — egui chooses. What must not change is that the item is at the
    // control that opened it: nobody chases an instrument across the screen.
    let at = app.actions_rect.expect("actions button laid out");
    assert!(
        rect.center().distance(at.center()) < 120.0,
        "the menu belongs at its button: {rect:?} of {at:?}"
    );
}

#[test]
fn the_dump_item_asks_the_daemon_for_the_wire_payload() {
    let (mut app, mut cmd_rx, ctx) = harness();
    let sid = Uuid::new_v4();
    app.active = Some(active_running(sid, false));
    open_actions(&mut app, &ctx);
    let pos = app.dump_rect.expect("dump item laid out").center();
    click_at(&mut app, &ctx, pos);
    let asked = took_cmd(&mut cmd_rx, |c| match c {
        UiCmd::DumpSession(s) => {
            assert_eq!(s, sid, "the payload is asked for THIS session");
            Some(())
        }
        _ => None,
    });
    assert!(
        asked,
        "the menu's dump item must hand the session to the daemon"
    );
}

/// `move to` opens the dialog prefilled with the directory the session works
/// in now: the person edits a path they can see instead of typing one from
/// memory, and the confirm moves THIS session and closes the dialog.
#[test]
fn the_move_item_opens_the_dialog_at_the_directory_in_use() {
    let (mut app, mut cmd_rx, ctx) = harness();
    let sid = Uuid::new_v4();
    let mut a = active_running(sid, false);
    a.session.cwd = "C:\\somewhere\\in\\use".into();
    app.active = Some(a);
    open_actions(&mut app, &ctx);
    let at = app.move_rect.expect("move item laid out").center();
    click_at(&mut app, &ctx, at);
    settle_composer(&mut app, &ctx);
    assert!(app.move_open, "the dialog opened");
    assert_eq!(
        app.move_sid,
        Some(sid),
        "for the session whose menu was pressed"
    );
    assert_eq!(
        app.move_cwd, "C:\\somewhere\\in\\use",
        "prefilled with the directory in use"
    );

    // A path that already IS where the session works cannot be confirmed: the
    // button is inert until the person changes it.
    let inert = app.move_confirm_rect.expect("confirm laid out");
    click_at(&mut app, &ctx, inert.center());
    assert!(
        !took_cmd(&mut cmd_rx, |c| match c {
            UiCmd::MoveSession { .. } => Some(()),
            _ => None,
        }),
        "confirming a move to where the session already works sends nothing"
    );

    // A directory that really exists can be, and the command carries the
    // session and the target the field holds.
    let target = std::env::temp_dir();
    app.move_cwd = target.to_string_lossy().into_owned();
    settle_composer(&mut app, &ctx);
    let pos = app.move_confirm_rect.expect("confirm laid out").center();
    click_at(&mut app, &ctx, pos);
    let wanted = target.to_string_lossy().into_owned();
    let mut moved = None;
    for _ in 0..300 {
        match cmd_rx.try_recv() {
            Ok(UiCmd::MoveSession { sid: s, cwd }) => {
                assert_eq!(s, sid, "the session whose menu was pressed");
                moved = Some(cwd);
                break;
            }
            Ok(_) => continue,
            Err(_) => break,
        }
    }
    assert_eq!(
        moved.as_deref(),
        Some(wanted.as_str()),
        "the directory in the field"
    );
    assert!(!app.move_open, "and the dialog closes once it has spoken");
}

/// What the Interrupt press owes the person who pressed it: an immediate
/// sign that it was taken, and an end to the waiting state even when the
/// daemon holds nothing to cancel. `Idle` is the only thing that ever
/// unlocks the composer, and it arrives once per turn the daemon really ran
/// therefore a session nothing is running used to keep its spinner until it was
/// reopened.
#[test]
fn an_interrupt_press_shows_and_ends_when_nothing_runs() {
    let (mut app, mut cmd_rx, ctx) = harness();
    let sid = Uuid::new_v4();
    app.active = Some(active_running(sid, true));
    // The composer strip moves while the panels settle; click the settled one.
    settle_composer(&mut app, &ctx);
    let out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
    let at = text_rects(&out, "interrupt")
        .first()
        .map(|r| r.center())
        .expect("a running session offers the Interrupt button");
    out.drop_without_applying_deltas();
    click_at(&mut app, &ctx, at);
    assert!(
        app.active.as_ref().unwrap().interrupting,
        "the press must show up on the frame it lands"
    );
    let mut sent = false;
    for _ in 0..300 {
        match cmd_rx.try_recv() {
            Ok(UiCmd::Interrupt(s)) if s == sid => {
                sent = true;
                break;
            }
            Ok(_) => continue,
            Err(_) => break,
        }
    }
    assert!(sent, "the press sends UiCmd::Interrupt for this session");
    {
        let out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
        let stopping = !text_rects(&out, "stopping\u{2026}").is_empty();
        out.drop_without_applying_deltas();
        assert!(
            stopping,
            "the button stops offering a second press and says why"
        );
    }
    // The worker answers "this session holds no turn" - and the wait is over.
    let (mtx, mrx) = crossbeam_channel::unbounded::<UiMsg>();
    let _ = mtx.send(UiMsg::NotRunning(sid));
    app.msg_rx_replace(&mrx);
    frame(&mut app, &ctx, vec![]);
    let a = app.active.as_ref().unwrap();
    assert!(
        !a.running && !a.interrupting && a.turn_row.is_none(),
        "NotRunning unwinds a composer that was waiting on a turn that never was"
    );
}
