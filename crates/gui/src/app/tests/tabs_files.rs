use super::*;

#[test]
fn side_panel_messages_update_active() {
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

    let (tx, rx) = crossbeam_channel::unbounded::<UiMsg>();
    tx.send(UiMsg::Files {
        sid,
        path: String::new(),
        rows: vec![FileRow {
            name: "x.txt".into(),
            is_dir: false,
        }],
    })
    .unwrap();
    tx.send(UiMsg::FileContent {
        sid,
        path: "x.txt".into(),
        lines: Some(vec![vec![crate::highlight::Span {
            text: "body".into(),
            color: Color32::PLACEHOLDER,
        }]]),
    })
    .unwrap();
    app.msg_rx_replace(&rx);
    frame(&mut app, &ctx, vec![]);
    // file content lands only in an open tab — open it, then re-deliver
    let mut cmds = vec![];
    app.active
        .as_mut()
        .unwrap()
        .open_file("x.txt".into(), None, false, &mut |c| cmds.push(c));
    assert!(matches!(cmds.as_slice(), [UiCmd::FileContent { path, .. }] if path == "x.txt"));
    tx.send(UiMsg::FileContent {
        sid,
        path: "x.txt".into(),
        lines: Some(vec![vec![crate::highlight::Span {
            text: "body".into(),
            color: Color32::PLACEHOLDER,
        }]]),
    })
    .unwrap();
    tx.send(UiMsg::GitLog {
        sid,
        commits: vec![Commit {
            hash: "0123456789abcdef".into(),
            short: "0123456".into(),
            subject: "init".into(),
            author: "b".into(),
            date: "today".into(),
        }],
    })
    .unwrap();
    tx.send(UiMsg::Changes {
        sid,
        pick: harness_core::git::ChangesTarget::Uncommitted,
        cmp: harness_core::git::Comparison::Working {
            from: "HEAD".into(),
        },
        files: vec![harness_core::git::ChangesFile {
            path: "x.txt".into(),
            status: 'M',
            adds: 1,
            dels: 0,
        }],
        detail: None,
    })
    .unwrap();
    tx.send(UiMsg::Branches {
        sid,
        branches: vec!["main".into(), "next".into()],
    })
    .unwrap();
    tx.send(UiMsg::Todo {
        sid,
        items: serde_json::from_str(r#"[{"content":"t","status":"pending"}]"#).unwrap(),
    })
    .unwrap();
    app.msg_rx_replace(&rx);
    frame(&mut app, &ctx, vec![]);

    let a = app.active.as_ref().unwrap();
    assert_eq!(a.tree_children.get("").unwrap().len(), 1);
    match &a.tabs[a.tab_ix] {
        CenterTab::File(f) => {
            assert!(!f.loading);
            assert_eq!(f.lines[0][0].text, "body");
        }
        _other => panic!("expected active file tab, got chat"),
    }
    assert_eq!(a.commits.len(), 1);
    // The list and the branch choices land where the panel can show them,
    // and the list keeps the comparison its rows were measured from.
    let list = a.changes.as_ref().unwrap();
    assert_eq!(list.files.len(), 1);
    assert_eq!(list.cmp.label(), "against HEAD", "{}", list.cmp.label());
    assert_eq!(a.changes_branches, vec!["main", "next"]);
    assert_eq!(
        a.changes_pick,
        harness_core::git::ChangesTarget::Uncommitted
    );
    assert_eq!(a.todo.len(), 1);
}

#[test]
fn file_tabs_open_focus_and_close() {
    let (mut app, _rx, _ctx) = harness();
    let a = app.active.get_or_insert_with(|| {
        Active::new(ActiveInit {
            session: session(),
            msgs: vec![],
            running: false,
            retry: false,
        })
    });
    let mut cmds = vec![];
    a.open_file("a.txt".into(), None, false, &mut |c| cmds.push(c));
    a.open_file("b.txt".into(), None, false, &mut |c| cmds.push(c));
    assert_eq!(a.tabs.len(), 3); // chat + 2 files
    assert_eq!(a.tab_ix, 2);
    // reopening an existing file focuses it, no duplicate fetch
    a.open_file("a.txt".into(), None, false, &mut |c| cmds.push(c));
    assert_eq!(a.tab_ix, 1);
    assert_eq!(cmds.len(), 2, "one FileContent per distinct file");
    a.close_tab(1); // close a.txt while it is active
    assert_eq!(a.tabs.len(), 2);
    assert_eq!(a.tab_ix, 1); // clamped onto b.txt
    a.close_tab(0); // chat cannot be closed
    assert_eq!(a.tabs.len(), 2);
}

/// The agent rewrites files while the user watches: when a turn ends, every
/// open tab is re-read and the cached tree is dropped, so what the panels
/// show is the working tree, not the moment a tab happened to be opened.
#[test]
fn the_turn_ending_refreshes_the_open_file_tabs() {
    let (mut app, _rx, _ctx) = harness();
    let sid = Uuid::new_v4();
    let a = app.active.get_or_insert_with(|| {
        Active::new(ActiveInit {
            session: Session {
                id: sid,
                ..session()
            },
            msgs: vec![],
            running: true,
            retry: false,
        })
    });
    a.open_file("a.txt".into(), None, true, &mut |_| {});
    a.tree_children.insert("src".into(), vec![]);
    let mut cmds = vec![];
    a.apply(&ev(sid, AgentEvent::Idle), &mut |c| cmds.push(c));
    assert!(
        cmds.iter().any(|c| matches!(
            c,
            UiCmd::FileContent { path, dark: true, .. } if path == "a.txt"
        )),
        "an open tab must be re-read when the turn ends: {cmds:?}"
    );
    assert!(
        a.tree_children.is_empty(),
        "the cached tree is dropped so expanded directories re-list: {:?}",
        a.tree_children.keys().collect::<Vec<_>>()
    );
}

/// What the tab's right mouse button offers and what the pick does. The ×
/// button can only ever close the one tab it stands on, and a session worked
/// on for an hour leaves a dozen of them to click through.
#[test]
fn the_tab_right_button_closes_every_document_tab_and_keeps_the_chat() {
    let (mut app, _rx, ctx) = harness();
    app.active = Some(Active::new(ActiveInit {
        session: session(),
        msgs: vec![],
        running: false,
        retry: false,
    }));
    {
        let a = app.active.as_mut().unwrap();
        a.open_file("C:/x/README.md".into(), None, false, &mut |_c| {});
        a.open_file("C:/x/RELEASES.md".into(), None, false, &mut |_c| {});
        a.open_file("C:/x/AGENTS.md".into(), None, false, &mut |_c| {});
        a.tab_ix = 3;
        assert_eq!(a.tabs.len(), 4, "three document tabs and the chat");
    }
    // A Panel is sized from the previous frame, so the first layout is stale.
    for _ in 0..3 {
        frame(&mut app, &ctx, vec![]);
    }
    let painted = |app: &mut App, needle: &str| -> Vec<egui::Rect> {
        let out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
        let found = painted_text_rects(&out, needle);
        out.drop_without_applying_deltas();
        found
    };
    let at = painted(&mut app, "RELEASES.md")[0].center();
    right_click_at(&mut app, &ctx, at);
    assert_eq!(
        painted(&mut app, "close all tabs").len(),
        1,
        "the tab offers it under the right button"
    );
    assert_eq!(
        painted(&mut app, "close other tabs").len(),
        1,
        "and the version that keeps the tab it was opened on"
    );
    let at = painted(&mut app, "close all tabs")[0].center();
    click_at(&mut app, &ctx, at);
    assert_eq!(
        painted(&mut app, "close all tabs").len(),
        0,
        "the pick dismisses the menu: a menu left open over a tab row that has \
             nothing left to close is the same lie as a spinner that never ends"
    );
    let a = app.active.as_ref().unwrap();
    assert_eq!(a.tabs.len(), 1, "every document tab is gone");
    assert!(
        matches!(a.tabs[0], CenterTab::Chat),
        "the conversation is not a document: it stays, and it is showing"
    );
    assert_eq!(a.tab_ix, 0);
}

/// "Close all" on the tab that was read last usually means the same thing as
/// "close the others": the one under the cursor stays.
#[test]
fn the_tab_menu_keeps_the_tab_it_was_opened_on() {
    let (mut app, _rx, ctx) = harness();
    app.active = Some(Active::new(ActiveInit {
        session: session(),
        msgs: vec![],
        running: false,
        retry: false,
    }));
    {
        let a = app.active.as_mut().unwrap();
        a.open_file("C:/x/README.md".into(), None, false, &mut |_c| {});
        a.open_file("C:/x/RELEASES.md".into(), None, false, &mut |_c| {});
        a.open_file("C:/x/AGENTS.md".into(), None, false, &mut |_c| {});
    }
    for _ in 0..3 {
        frame(&mut app, &ctx, vec![]);
    }
    let painted = |app: &mut App, needle: &str| -> Vec<egui::Rect> {
        let out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
        let found = painted_text_rects(&out, needle);
        out.drop_without_applying_deltas();
        found
    };
    let at = painted(&mut app, "RELEASES.md")[0].center();
    right_click_at(&mut app, &ctx, at);
    let at = painted(&mut app, "close other tabs")[0].center();
    click_at(&mut app, &ctx, at);
    let a = app.active.as_ref().unwrap();
    assert_eq!(a.tabs.len(), 2, "the chat and the tab under the cursor");
    assert!(
        matches!(&a.tabs[1], CenterTab::File(f) if f.path.ends_with("RELEASES.md")),
        "the kept tab is the one that was clicked"
    );
    assert_eq!(a.tab_ix, 1, "and it is the one showing");
}

#[test]
fn tree_dir_toggle_fetches_children_once() {
    let (mut app, _rx, _ctx) = harness();
    let a = app.active.get_or_insert_with(|| {
        Active::new(ActiveInit {
            session: session(),
            msgs: vec![],
            running: false,
            retry: false,
        })
    });
    let mut cmds = vec![];
    a.toggle_dir("src".into(), &mut |c| cmds.push(c));
    assert!(matches!(cmds.as_slice(), [UiCmd::Files { path, .. }] if path == "src"));
    a.tree_children.insert("src".into(), vec![]);
    a.toggle_dir("src".into(), &mut |c| cmds.push(c)); // collapse
    assert_eq!(cmds.len(), 1, "collapse must not fetch");
    a.toggle_dir("src".into(), &mut |c| cmds.push(c)); // expand again: cached
    assert_eq!(cmds.len(), 1);
    assert!(a.expanded.contains("src"));
}

/// Everything the worker has been asked for so far.
fn asked(rx: &mut tokio::sync::mpsc::UnboundedReceiver<UiCmd>) -> Vec<UiCmd> {
    let mut out = Vec::new();
    while let Ok(c) = rx.try_recv() {
        out.push(c);
    }
    out
}

/// A theme flip re-asks the open tabs, and re-asks them for the OTHER palette.
///
/// A tab holds lines syntect painted for ONE palette, and the palettes are not
/// interchangeable: the light theme's own foreground is `#333`, which on this
/// app's dark page measures 1.4:1 — the "variables and arguments are invisible"
/// report of 2026-12-04. Driving a real frame matters here: the hook that notices
/// the flip lives in `App::render`, and a unit call on `Active::retheme` would
/// pass without it.
#[test]
fn a_theme_flip_asks_the_open_tabs_again_under_the_new_palette() {
    // The flip only registers as a flip when the preference it writes DIFFERS
    // from the one the App has already applied — and `harness()` builds the App
    // from the PERSISTED look. On a machine whose `gui_settings.json` says
    // `light` (measured 2026-12-04: the file the live window keeps for this
    // desktop does say that) the App started light/light, this test wrote
    // `light`, `apply_theme` never ran, the resolved colour never moved, and the
    // test failed with nothing about the theme code changed. Same seam as
    // `the_theme_switch_repaints_and_survives_a_restart`: name a settings file of
    // this test's own, so the run begins from a stated first-run value rather
    // than from whatever the machine happens to hold.
    let look_file = std::env::temp_dir().join("sca-gui-theme-flip-test.json");
    std::fs::remove_file(&look_file).ok();
    use_settings_file(look_file);
    let (mut app, mut cmd_rx, ctx) = harness();
    assert_eq!(
        app.theme, "system",
        "a named empty settings file is a first run"
    );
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
    // The first frame only records the page the window resolved to.
    frame(&mut app, &ctx, vec![]);
    let painted = app.hl_dark.expect("the first frame records the page");
    let mut opening = vec![];
    app.active
        .as_mut()
        .unwrap()
        .open_file("x.txt".into(), None, painted, &mut |c| opening.push(c));
    app.active.as_mut().unwrap().open_changes(
        "y.rs".into(),
        harness_core::git::Comparison::Working {
            from: "HEAD".into(),
        },
        painted,
        &mut |c| opening.push(c),
    );
    assert_eq!(opening.len(), 2, "both tabs asked for their content");
    asked(&mut cmd_rx);

    // Flip it the way the settings page does, and let one frame pass.
    app.theme = if painted { "light" } else { "dark" }.to_string();
    frame(&mut app, &ctx, vec![]);

    let asks = asked(&mut cmd_rx);
    assert!(
        asks.iter()
            .any(|c| matches!(c, UiCmd::FileContent { path, dark, .. }
                if path == "x.txt" && *dark == !painted)),
        "the file tab was not re-asked for the new palette: {asks:?}"
    );
    assert!(
        asks.iter()
            .any(|c| matches!(c, UiCmd::ChangesFile { path, dark, .. }
                if path == "y.rs" && *dark == !painted)),
        "the comparison view was not re-asked for the new palette: {asks:?}"
    );
    let a = app.active.as_ref().unwrap();
    for tab in &a.tabs {
        let want = match tab {
            CenterTab::File(f) => Some(f.dark),
            CenterTab::Changes(r) => Some(r.dark),
            _ => None,
        };
        if let Some(dark) = want {
            assert_eq!(dark, !painted, "a tab still carries the old theme");
        }
    }
    // And it settles: a second frame with the same theme asks nothing more, or a
    // flip would re-read the file every frame forever.
    frame(&mut app, &ctx, vec![]);
    let again = asked(&mut cmd_rx);
    assert!(
        !again.iter().any(|c| matches!(
            c,
            UiCmd::FileContent { path, .. } | UiCmd::ChangesFile { path, .. } if path == "x.txt" || path == "y.rs"
        )),
        "the re-theme repeats itself: {again:?}"
    );
}

/// The tree's gray: untracked files and ignored entries paint in the muted
/// colour, tracked entries keep the one they had. Both halves arrive as ONE
/// answer that rides with the root listing — the panel never walks the disk to
/// find out what git does not know.
#[test]
fn the_file_tree_paints_untracked_and_ignored_rows_gray() {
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
    let (tx, rx) = crossbeam_channel::unbounded::<UiMsg>();
    tx.send(UiMsg::Files {
        sid,
        path: String::new(),
        rows: vec![
            FileRow {
                name: "tracked.txt".into(),
                is_dir: false,
            },
            FileRow {
                name: "fresh.txt".into(),
                is_dir: false,
            },
            FileRow {
                name: "build".into(),
                is_dir: true,
            },
            FileRow {
                name: "skip.log".into(),
                is_dir: false,
            },
        ],
    })
    .unwrap();
    tx.send(UiMsg::GitOutside {
        sid,
        untracked: vec!["fresh.txt".into()],
        ignored: vec!["build".into(), "skip.log".into()],
    })
    .unwrap();
    app.msg_rx_replace(&rx);
    let mut weak = Color32::PLACEHOLDER;
    let mut link = Color32::PLACEHOLDER;
    let out = ctx.run_ui(raw_input(vec![]), |ui| {
        // The panel paints with THIS ui's visuals, so the expectations are
        // read from it in the same frame, not re-derived from another style.
        weak = ui.visuals().weak_text_color();
        link = ui.visuals().hyperlink_color;
        app.render(ui)
    });
    let colors = painted_colors(&out);
    out.drop_without_applying_deltas();
    let color_of = |name: &str| {
        colors
            .iter()
            .find(|(t, _)| t == name)
            .unwrap_or_else(|| panic!("no row painted for {name}: {colors:?}"))
            .1
    };
    assert_eq!(
        color_of("tracked.txt"),
        link,
        "a tracked file keeps its colour"
    );
    assert_eq!(color_of("fresh.txt"), weak, "an untracked file paints gray");
    assert_eq!(color_of("build"), weak, "an ignored directory paints gray");
    assert_eq!(color_of("skip.log"), weak, "an ignored file paints gray");
}

/// The gray is re-measured, not cached: the turn boundary (`refresh_files`,
/// what Idle drives) clears the tree and asks again, and the answer that
/// follows paints the NEW status — a file git now knows about loses its gray.
#[test]
fn a_status_change_repaints_the_tree_after_the_next_read() {
    let (mut app, mut cmd_rx, ctx) = harness();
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
    let (tx, rx) = crossbeam_channel::unbounded::<UiMsg>();
    let rows = vec![
        FileRow {
            name: "tracked.txt".into(),
            is_dir: false,
        },
        FileRow {
            name: "fresh.txt".into(),
            is_dir: false,
        },
    ];
    tx.send(UiMsg::Files {
        sid,
        path: String::new(),
        rows: rows.clone(),
    })
    .unwrap();
    tx.send(UiMsg::GitOutside {
        sid,
        untracked: vec!["fresh.txt".into()],
        ignored: vec![],
    })
    .unwrap();
    app.msg_rx_replace(&rx);
    let mut weak = Color32::PLACEHOLDER;
    let out = ctx.run_ui(raw_input(vec![]), |ui| {
        weak = ui.visuals().weak_text_color();
        app.render(ui)
    });
    let colors = painted_colors(&out);
    out.drop_without_applying_deltas();
    let fresh = |colors: &[(String, Color32)]| {
        colors
            .iter()
            .find(|(t, _)| t == "fresh.txt")
            .map(|(_, c)| *c)
    };
    assert_eq!(fresh(&colors), Some(weak), "the untracked file starts gray");

    // The turn boundary: the tree is cleared, and the next frame asks for the
    // root listing again — with it, the git status (one root request, one
    // status on the worker side).
    app.active.as_mut().unwrap().refresh_files(&mut |_c| {});
    assert!(
        app.active.as_ref().unwrap().tree_children.is_empty(),
        "the boundary clears the tree"
    );
    frame(&mut app, &ctx, vec![]);
    let asks = asked(&mut cmd_rx);
    assert!(
        asks.iter()
            .any(|c| matches!(c, UiCmd::Files { path, .. } if path.is_empty())),
        "the tree re-reads its root after the boundary: {asks:?}"
    );

    // The new answer: fresh.txt is tracked now.
    tx.send(UiMsg::Files {
        sid,
        path: String::new(),
        rows,
    })
    .unwrap();
    tx.send(UiMsg::GitOutside {
        sid,
        untracked: vec![],
        ignored: vec![],
    })
    .unwrap();
    app.msg_rx_replace(&rx);
    let mut link = Color32::PLACEHOLDER;
    let out = ctx.run_ui(raw_input(vec![]), |ui| {
        link = ui.visuals().hyperlink_color;
        app.render(ui)
    });
    let colors = painted_colors(&out);
    out.drop_without_applying_deltas();
    assert_eq!(
        fresh(&colors),
        Some(link),
        "the file git now knows about lost its gray on the re-read"
    );
}
