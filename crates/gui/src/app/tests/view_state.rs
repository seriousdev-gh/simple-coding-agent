use super::*;

/// Everything a frame can drain, so a test can say what the window asked for.
fn drain_cmds(rx: &mut tokio::sync::mpsc::UnboundedReceiver<UiCmd>) -> Vec<UiCmd> {
    let mut out = Vec::new();
    for _ in 0..2000 {
        match rx.try_recv() {
            Ok(c) => out.push(c),
            Err(_) => break,
        }
    }
    out
}

fn headless_app() -> (
    App,
    tokio::sync::mpsc::UnboundedReceiver<UiCmd>,
    crossbeam_channel::Sender<UiMsg>,
    Context,
) {
    use_settings_file(std::env::temp_dir().join("sca-gui-view-test.json"));
    let (cmd_tx, cmd_rx) = tokio::sync::mpsc::unbounded_channel();
    let (msg_tx, msg_rx) = crossbeam_channel::unbounded();
    let ctx = Context::default();
    ctx.set_pixels_per_point(1.0);
    setup_fonts(&ctx);
    (App::new(cmd_tx, msg_rx), cmd_rx, msg_tx, ctx)
}

/// A session comes back the way it was left: the same tabs in the same order,
/// the same one active, the tree expanded where it was expanded, and Changes
/// still comparing against the branch that was picked. Content is NOT
/// remembered — each tab asks again, so a file the agent rewrote in between
/// returns as it is now.
#[test]
fn a_session_reopens_with_its_tabs_its_tree_and_its_changes_choice() {
    let sid = Uuid::new_v4();
    let mut a = active_running(sid, false);
    a.open_file("crates/gui/src/app.rs".into(), None, false, &mut |_| {});
    a.open_file("ISSUES.md".into(), None, false, &mut |_| {});
    a.tabs.push(CenterTab::Changes(ChangesView {
        path: "crates/core/src/tools/read.rs".into(),
        cmp: harness_core::git::Comparison::Working {
            from: "HEAD".into(),
        },
        loading: false,
        note: None,
        left: vec![],
        right: vec![],
        rows: vec![],
        open: vec![],
        dark: false,
    }));
    a.tab_ix = 2;
    a.expanded.insert("crates/gui".into());
    a.expanded.insert("crates/core".into());
    a.tab = SideTab::Changes;
    a.changes_pick = harness_core::git::ChangesTarget::Base {
        base: "main".into(),
    };

    // Through the bytes it is stored as, so the claim is about the file and not
    // about a value copied in memory.
    let json = serde_json::to_string(&ViewState::of(&a)).unwrap();
    let restored: ViewState = serde_json::from_str(&json).unwrap();

    let mut b = active_running(sid, false);
    let mut asks = Vec::new();
    b.restore_view(&restored, true, &mut |c| asks.push(c));

    assert_eq!(
        ViewState::of(&b),
        ViewState::of(&a),
        "the reopened view is not the one left"
    );
    assert_eq!(b.tab_ix, 2, "another tab is the active one");
    assert!(b.expanded.contains("crates/gui") && b.expanded.contains("crates/core"));
    assert_eq!(b.tab, SideTab::Changes, "a different side panel came up");
    assert_eq!(
        b.changes_pick,
        harness_core::git::ChangesTarget::Base {
            base: "main".into()
        }
    );
    assert!(
        matches!(b.tabs[0], CenterTab::Chat),
        "the chat is not at index 0"
    );
    let asked = |want: &str| {
        asks.iter()
            .any(|c| matches!(c, UiCmd::FileContent { path, .. } if path == want))
    };
    assert!(
        asked("crates/gui/src/app.rs") && asked("ISSUES.md"),
        "restored file tabs asked for nothing: {asks:?}"
    );
    assert!(
            asks.iter()
                .any(|c| matches!(c, UiCmd::ChangesFile { path, .. } if path == "crates/core/src/tools/read.rs")),
            "the restored Changes tab did not re-ask its own comparison"
        );
    assert!(
        b.tabs.iter().skip(1).all(|t| match t {
            CenterTab::File(f) => f.loading && f.lines.is_empty(),
            CenterTab::Changes(r) => r.loading && r.left.is_empty(),
            CenterTab::Chat | CenterTab::Subagent(_) => true,
        }),
        "a restored tab must sit empty until its content arrives"
    );
}

/// A child's tab is a read of ANOTHER session, so this used to drop it: the
/// child could be archived or deleted before this session reopens, and a tab
/// that can never be filled is a dead end. The author asked for the tabs back
/// (2026-12-02), which stays honest only while the tab is rebuilt from an
/// answer that says the child still exists — so the view remembers the ID, and
/// reopening it is a question to the worker, asked as one batch so the order
/// and the focused tab survive the round trip.
#[test]
fn a_remembered_view_asks_for_its_child_tabs_and_takes_back_the_focused_one() {
    let sid = Uuid::new_v4();
    let child_id = Uuid::new_v4();
    let child_init = || ActiveInit {
        session: Session {
            id: child_id,
            ..session()
        },
        msgs: vec![],
        running: false,
        retry: false,
    };
    let mut a = active_running(sid, false);
    a.tabs.push(CenterTab::Subagent(Box::new(SubagentTab {
        chat: Active::new(child_init()),
        agent: "scout".into(),
    })));
    a.tab_ix = 1; // the child was what stood on screen when the session closed

    let v = ViewState::of(&a);
    assert_eq!(
        v.tabs,
        vec![TabSpec::Chat, TabSpec::Subagent { child: child_id }],
        "a child's tab is remembered by id, not by its transcript"
    );
    assert_eq!(v.active, 1, "which tab was looking is part of the view");

    let mut b = active_running(sid, false);
    let mut asks = Vec::new();
    b.restore_view(&v, false, &mut |c| asks.push(c));
    assert_eq!(
        b.tabs.len(),
        1,
        "a restored window holds the question, not a tab built out of a memory"
    );
    let asked = asks.iter().find_map(|c| match c {
        UiCmd::OpenSubagents { children, focus } => Some((children.clone(), *focus)),
        _ => None,
    });
    assert_eq!(
        asked,
        Some((vec![child_id], Some(child_id))),
        "restoring did not ask for the children it remembers: {asks:?}"
    );

    // The answer that carries the child rebuilds the tab and gives it back the
    // focus it had.
    let (mut app, _cmd_rx, ctx) = harness();
    app.active = Some(active_running(sid, false));
    let (mtx, mrx) = crossbeam_channel::unbounded::<UiMsg>();
    app.msg_rx_replace(&mrx);
    mtx.send(UiMsg::SubagentsOpened {
        rows: vec![(child_init(), "scout".into())],
        focus: Some(child_id),
    })
    .unwrap();
    settle_tabs(&mut app, &ctx);
    {
        let a = app.active.as_ref().unwrap();
        assert_eq!(a.tabs.len(), 2, "the chat and the child that came back");
        assert!(
            matches!(a.tabs[1], CenterTab::Subagent(_)),
            "a child's tab belongs right after the chat"
        );
        assert_eq!(a.tab_ix, 1, "the tab that was looking is the one open");
    }

    // The answer for a child that no longer exists carries nothing, and nothing
    // is invented for it: no tab, no focus, no error.
    let (mut app2, _cmd_rx2, ctx2) = harness();
    app2.active = Some(active_running(sid, false));
    let (mtx2, mrx2) = crossbeam_channel::unbounded::<UiMsg>();
    app2.msg_rx_replace(&mrx2);
    mtx2.send(UiMsg::SubagentsOpened {
        rows: vec![],
        focus: Some(child_id),
    })
    .unwrap();
    settle_tabs(&mut app2, &ctx2);
    let a = app2.active.as_ref().unwrap();
    assert_eq!(
        a.tabs.len(),
        1,
        "a deleted child came back as a tab nobody can read"
    );
    assert_eq!(a.tab_ix, 0, "focus was handed to a tab that is not there");
}

/// Writing the view is a response to a change, not a per-frame chore: a window
/// that only turned a spinner touches nothing, opening a file writes once, and
/// fifty more frames write nothing more.
#[test]
fn the_view_is_written_when_it_changes_and_not_one_frame_more() {
    let (mut app, mut cmd_rx, _msg_tx, ctx) = headless_app();
    app.active = Some(active_running(Uuid::new_v4(), false));
    let saves = |rx: &mut tokio::sync::mpsc::UnboundedReceiver<UiCmd>| -> Vec<ViewState> {
        drain_cmds(rx)
            .into_iter()
            .filter_map(|c| match c {
                UiCmd::SaveView { view, .. } => Some(view),
                _ => None,
            })
            .collect()
    };

    for _ in 0..3 {
        frame(&mut app, &ctx, vec![]);
    }
    assert!(
        saves(&mut cmd_rx).is_empty(),
        "an untouched session wrote a view nobody changed"
    );

    app.active
        .as_mut()
        .unwrap()
        .open_file("a.txt".into(), None, false, &mut |_| {});
    frame(&mut app, &ctx, vec![]);
    let wrote = saves(&mut cmd_rx);
    assert_eq!(
        wrote.len(),
        1,
        "opening a file must be remembered exactly once"
    );
    assert!(
        wrote[0]
            .tabs
            .iter()
            .any(|t| matches!(t, TabSpec::File { path } if path == "a.txt")),
        "what was written is not the view: {:?}",
        wrote[0]
    );

    for _ in 0..50 {
        frame(&mut app, &ctx, vec![]);
    }
    assert!(
        saves(&mut cmd_rx).is_empty(),
        "the same view was written again on a frame that changed nothing"
    );
}

/// The remembered view arrives just after the window for the session is built,
/// so it can lose to a click. What the person did in the new window outranks
/// what a past frame remembered — coming back must never undo what was just
/// opened.
#[test]
fn a_remembered_view_yields_to_what_was_clicked_in_the_meantime() {
    let sid = Uuid::new_v4();
    let view = ViewState {
        tabs: vec![
            TabSpec::Chat,
            TabSpec::File {
                path: "old.txt".into(),
            },
        ],
        active: 1,
        side: SideTab::Changes,
        expanded: vec!["crates".into()],
        pick: harness_core::git::ChangesTarget::Base {
            base: "main".into(),
        },
    };
    let open = |msg_tx: &crossbeam_channel::Sender<UiMsg>| {
        msg_tx
            .send(UiMsg::SessionOpened(Box::new(ActiveInit {
                session: Session {
                    id: sid,
                    ..session()
                },
                msgs: vec![],
                running: false,
                retry: false,
            })))
            .unwrap();
    };

    // Nobody touched the window: the remembered view is applied.
    let (mut app, mut cmd_rx, msg_tx, ctx) = headless_app();
    open(&msg_tx);
    frame(&mut app, &ctx, vec![]);
    drain_cmds(&mut cmd_rx);
    msg_tx
        .send(UiMsg::ViewRestore {
            sid,
            view: view.clone(),
        })
        .unwrap();
    frame(&mut app, &ctx, vec![]);
    assert_eq!(
        ViewState::of(app.active.as_ref().unwrap()),
        view,
        "the view was not restored"
    );
    let asked: Vec<UiCmd> = drain_cmds(&mut cmd_rx)
        .into_iter()
        .filter(|c| matches!(c, UiCmd::FileContent { .. }))
        .collect();
    assert_eq!(
        asked.len(),
        1,
        "the restored tab did not ask for its content"
    );

    // Someone opened a file first: that outranks the remembered view.
    let (mut app, _cmd_rx, msg_tx, ctx) = headless_app();
    open(&msg_tx);
    frame(&mut app, &ctx, vec![]);
    app.active
        .as_mut()
        .unwrap()
        .open_file("clicked.txt".into(), None, false, &mut |_| {});
    msg_tx
        .send(UiMsg::ViewRestore {
            sid,
            view: view.clone(),
        })
        .unwrap();
    frame(&mut app, &ctx, vec![]);
    let paths: Vec<String> = app
        .active
        .as_ref()
        .unwrap()
        .tabs
        .iter()
        .filter_map(|t| match t {
            CenterTab::File(f) => Some(f.path.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        paths,
        vec!["clicked.txt".to_string()],
        "a remembered view ate a fresh click"
    );
}

/// A restored panel shows a choice it never clicked, and a panel that holds a
/// question it did not send has nothing to stop its spinner: the Changes tab
/// reopened on a remembered branch spun forever over an empty list (observed
/// live 2026-12-01 when switching between sessions). So the restore asks what a
/// click asks, and the answer ends the wait.
#[test]
fn a_restored_changes_panel_asks_the_question_it_is_showing() {
    use harness_core::git::{ChangesTarget as T, Comparison as C};
    let sid = Uuid::new_v4();
    let mut a = active_running(sid, false);
    let mut asks = Vec::new();
    a.restore_view(
        &ViewState {
            tabs: vec![TabSpec::Chat],
            active: 0,
            side: SideTab::Changes,
            expanded: vec![],
            pick: T::Base {
                base: "main".into(),
            },
        },
        false,
        &mut |c| asks.push(c),
    );

    assert!(
        asks.iter().any(|c| matches!(
            c,
            UiCmd::Changes { target: T::Base { base }, .. } if base == "main"
        )),
        "the restored branch choice was never asked of git: {asks:?}"
    );
    assert!(
        asks.iter()
            .any(|c| matches!(c, UiCmd::Branches(got) if *got == sid)),
        "the base chooser was restored with no branches to choose from: {asks:?}"
    );
    assert!(
        asks.iter()
            .any(|c| matches!(c, UiCmd::GitLog(got) if *got == sid)),
        "the commit chooser was restored with no commits to name: {asks:?}"
    );
    // The wait is real until the answer comes — and it ends when it does.
    assert!(
        changes_waiting(&a),
        "an empty list should say a question is open"
    );
    a.changes = Some(ChangesList {
        pick: T::Base {
            base: "main".into(),
        },
        cmp: C::Working {
            from: "abc123".into(),
        },
        files: vec![],
        detail: None,
    });
    assert!(
        !changes_waiting(&a),
        "the answer arrived and the spinner kept turning"
    );
}

/// The same for the panels that do not spin: each restored side tab asks what
/// a click on it would ask, and the Files tab asks no git question at all.
#[test]
fn every_restored_side_tab_asks_what_a_click_would_ask() {
    let mut a = active_running(Uuid::new_v4(), false);
    let sid = a.session.id;
    let mut side = |tab: SideTab| -> Vec<UiCmd> {
        let mut asks = Vec::new();
        a.restore_view(
            &ViewState {
                tabs: vec![TabSpec::Chat],
                active: 0,
                side: tab,
                expanded: vec![],
                pick: harness_core::git::ChangesTarget::Uncommitted,
            },
            false,
            &mut |c| asks.push(c),
        );
        asks
    };
    let asked = |asks: &[UiCmd], want: &str| -> bool {
        match want {
            "GitLog" => asks
                .iter()
                .any(|c| matches!(c, UiCmd::GitLog(g) if *g == sid)),
            "Todo" => asks
                .iter()
                .any(|c| matches!(c, UiCmd::Todo(g) if *g == sid)),
            "Changes" => asks.iter().any(|c| matches!(c, UiCmd::Changes { .. })),
            "Subagents" => asks
                .iter()
                .any(|c| matches!(c, UiCmd::Subagents(g) if *g == sid)),
            // A tab added to the panel without a case here asks nothing and
            // this test passes it as "no question asked" — which is how the
            // list used to read a missing arm.
            other => panic!("no expectation written for the {other} tab"),
        }
    };
    assert!(
        asked(&side(SideTab::Git), "GitLog"),
        "the Git tab reopened with no commit list"
    );
    assert!(
        asked(&side(SideTab::Todo), "Todo"),
        "the Todo tab reopened with no list asked for"
    );
    assert!(
        asked(&side(SideTab::Subagents), "Subagents"),
        "the Subagents tab reopened with no list asked for"
    );
    assert!(
        asked(&side(SideTab::Changes), "Changes"),
        "the Changes tab reopened with nothing asked"
    );
    assert!(
        !asked(&side(SideTab::Files), "Changes"),
        "the Files tab asked a git question it does not show"
    );
}
