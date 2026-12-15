//! A row in the list, the tab it opens, and the answer that fills it: a
//! view belongs to the comparison it was opened from, never to the file name.
use super::*;

/// The Changes list arrives carrying the comparison it was measured from, and
/// a click opens a split view that asks for THAT comparison: a file opened
/// against one base must not quietly start showing another one.
#[test]
fn the_changes_list_opens_a_view_on_the_comparison_it_came_with() {
    let (mut app, _rx, _ctx) = harness();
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
    let a = app.active.as_mut().unwrap();
    a.head = Some(HeadRef {
        branch: Some("feat".into()),
        short: "abcd1234".into(),
        hash: "abcd123400000000000000000000000000000000".into(),
        base: Some("main".into()),
    });
    let base = harness_core::git::Comparison::Refs {
        from: "deadbeefcafe".into(),
        to: "fedcbaefbeef".into(),
    };
    let mut cmds = vec![];
    a.open_changes("src/a.rs".into(), base.clone(), true, &mut |c| cmds.push(c));
    assert_eq!(a.tabs.len(), 2, "chat + the comparison view");
    assert!(matches!(&a.tabs[a.tab_ix], CenterTab::Changes(r) if r.loading && r.cmp == base));
    assert!(
        matches!(cmds.as_slice(),
                [UiCmd::ChangesFile { cmp, path, dark: true, .. }]
                if cmp == &base && path == "src/a.rs"),
        "{cmds:?}"
    );
    let before = cmds.len();
    a.open_changes("src/a.rs".into(), base.clone(), true, &mut |c| cmds.push(c));
    assert_eq!(
        cmds.len(),
        before,
        "focusing the same file must not fetch it again"
    );
    // The same path under ANOTHER comparison is a different question, so it
    // opens its own view instead of silently repainting the first one.
    a.open_changes(
        "src/a.rs".into(),
        harness_core::git::Comparison::Working {
            from: "HEAD".into(),
        },
        true,
        &mut |c| cmds.push(c),
    );
    assert_eq!(a.tabs.len(), 3, "two comparisons of one file are two views");
    assert_eq!(cmds.len(), before + 1, "{cmds:?}");
    // And the choice the panel makes on its own resolves to something git can
    // be told: no branch named yet still means HEAD, never an empty argument.
    assert_eq!(
        a.changes_target(),
        harness_core::git::ChangesTarget::Uncommitted
    );
    a.changes_pick = harness_core::git::ChangesTarget::Base {
        base: String::new(),
    };
    assert_eq!(
        a.changes_target(),
        harness_core::git::ChangesTarget::Base {
            base: "main".into()
        },
        "an unset base falls back to the branch HEAD was cut from"
    );
    a.head.as_mut().unwrap().base = None;
    assert_eq!(
        a.changes_target(),
        harness_core::git::ChangesTarget::Base {
            base: String::new()
        },
        "with nothing to fall back on the empty base is said plainly"
    );
}

/// What the worker hands over lands in the view that asked for it: the aligned
/// grid is stored exactly as given (a row with no counterpart on one side IS
/// the comparison), the view stops saying "loading", and what the reader had
/// revealed is dropped — those ranges counted lines of copies that just got
/// replaced.
#[test]
fn the_sides_the_worker_hands_over_replace_what_the_view_held() {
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
    let a = app.active.as_mut().unwrap();
    a.open_changes(
        "src/a.rs".into(),
        harness_core::git::Comparison::Working {
            from: "HEAD".into(),
        },
        true,
        &mut |_c| {},
    );
    a.tabs.iter_mut().for_each(|t| {
        if let CenterTab::Changes(v) = t {
            v.open.push((0, 40));
        }
    });
    let (tx, rx) = crossbeam_channel::unbounded::<UiMsg>();
    let span = |t: &str| {
        vec![crate::highlight::Span {
            text: t.into(),
            color: Color32::PLACEHOLDER,
        }]
    };
    tx.send(UiMsg::FileSides {
        sid,
        path: "src/a.rs".into(),
        cmp: harness_core::git::Comparison::Working {
            from: "HEAD".into(),
        },
        left: Some(vec![span("one")]),
        right: Some(vec![span("one"), span("two-and-longer")]),
        rows: vec![ar(Some(0), Some(0), false), ar(None, Some(1), true)],
        note: None,
    })
    .unwrap();
    app.msg_rx_replace(&rx);
    frame(&mut app, &ctx, vec![]);
    match &app.active.as_ref().unwrap().tabs[1] {
        CenterTab::Changes(r) => {
            assert!(!r.loading);
            assert_eq!((r.left.len(), r.right.len()), (1, 2));
            assert_eq!(
                r.rows
                    .iter()
                    .map(|x| (x.left, x.right, x.changed))
                    .collect::<Vec<_>>(),
                vec![(Some(0), Some(0), false), (None, Some(1), true)],
                "the view stores the grid it was handed: the added line has no counterpart"
            );
            assert!(
                r.open.is_empty(),
                "revealed ranges of gone copies: {:?}",
                r.open
            );
        }
        _ => panic!("the comparison view must still be the open one"),
    }
}

/// One file compared against two things is TWO tabs, so the reply has to say
/// which comparison it answers. Matching the reply by path alone — what this
/// did — handed the newer tab's content to the first tab of that path and left
/// the tab that had actually asked spinning: a diff under the wrong heading,
/// and a spinner that never ends.
#[test]
fn two_tabs_of_one_file_are_answered_by_their_own_comparison() {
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
    let commit_cmp = harness_core::git::Comparison::Refs {
        from: "aaaa1111".into(),
        to: "HEAD".into(),
    };
    let worktree_cmp = harness_core::git::Comparison::Working {
        from: "HEAD".into(),
    };
    {
        let a = app.active.as_mut().unwrap();
        a.open_changes("src/a.rs".into(), commit_cmp.clone(), true, &mut |_c| {});
        a.open_changes("src/a.rs".into(), worktree_cmp.clone(), true, &mut |_c| {});
        assert_eq!(
            a.tabs.len(),
            3,
            "one file under two comparisons is two tabs beside the chat"
        );
    }
    let spinning = |app: &App| -> Vec<bool> {
        app.active
            .as_ref()
            .unwrap()
            .tabs
            .iter()
            .map(|t| matches!(t, CenterTab::Changes(r) if r.loading))
            .collect()
    };
    let rows_of = |app: &App, ix: usize| -> usize {
        match &app.active.as_ref().unwrap().tabs[ix] {
            CenterTab::Changes(r) => r.rows.len(),
            _ => panic!("tab {ix} is not a comparison"),
        }
    };
    assert_eq!(
        spinning(&app),
        vec![false, true, true],
        "both tabs wait for an answer"
    );
    let (tx, rx) = crossbeam_channel::unbounded::<UiMsg>();
    tx.send(UiMsg::FileSides {
        sid,
        path: "src/a.rs".into(),
        cmp: worktree_cmp,
        left: Some(vec![]),
        right: Some(vec![]),
        rows: vec![ar(Some(0), Some(0), false)],
        note: None,
    })
    .unwrap();
    app.msg_rx_replace(&rx);
    frame(&mut app, &ctx, vec![]);
    assert_eq!(
        spinning(&app),
        vec![false, true, false],
        "only the tab whose comparison was answered stops spinning"
    );
    assert_eq!(rows_of(&app, 2), 1, "the answer reached its own tab");
    assert_eq!(
        rows_of(&app, 1),
        0,
        "and did not overwrite the other tab of the same file"
    );
    tx.send(UiMsg::FileSides {
        sid,
        path: "src/a.rs".into(),
        cmp: commit_cmp,
        left: Some(vec![]),
        right: Some(vec![]),
        rows: vec![
            ar(Some(0), Some(0), false),
            ar(None, Some(1), true),
            ar(Some(1), Some(2), false),
        ],
        note: None,
    })
    .unwrap();
    app.msg_rx_replace(&rx);
    frame(&mut app, &ctx, vec![]);
    assert_eq!(
        spinning(&app),
        vec![false, false, false],
        "every tab is answered by the reply that names it"
    );
    assert_eq!(rows_of(&app, 1), 3);
    assert_eq!(
        rows_of(&app, 2),
        1,
        "the first answer stayed with the tab that received it"
    );
}

/// A path far longer than any panel shows at once — the subject of the two
/// width tests below and of the cut they assert on.
const LONG_PATH: &str = "crates/gui/src/app/side_panel/is/a/reasonably/deep/path/that/no/fixed/count/should/cut/the_changes_list_row.rs";

/// An open session whose Changes tab holds one long-pathed file: the row all
/// three width tests look at. The list arrives through the worker's channel,
/// the way git's answer does.
fn changes_tab_with_one_long_file(app: &mut App) {
    use harness_core::git::{ChangesFile, ChangesTarget, Comparison};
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
    {
        let a = app.active.as_mut().unwrap();
        a.tab = SideTab::Changes;
        a.head = Some(HeadRef {
            branch: Some("work".into()),
            short: "abcd1234".into(),
            hash: "abcd1234".into(),
            base: None,
        });
    }
    let (tx, rx) = crossbeam_channel::unbounded::<UiMsg>();
    tx.send(UiMsg::Changes {
        sid,
        pick: ChangesTarget::Uncommitted,
        cmp: Comparison::Working {
            from: "HEAD".into(),
        },
        files: vec![ChangesFile {
            path: LONG_PATH.into(),
            status: 'M',
            adds: 12,
            dels: 3,
        }],
        detail: None,
    })
    .unwrap();
    app.msg_rx_replace(&rx);
}

/// The cut follows the WIDTH the panel gives it, not a fixed character count:
/// the old 44-grapheme cap truncated a wide panel that had room for the whole
/// path and could overflow a narrow one — 44 graphemes measure whatever they
/// measure, in whatever font the panel wears. The budget is spent on pixels:
/// a wider budget shows more of the path, and what is shown always fits.
#[test]
fn the_path_cut_follows_the_width_it_is_given() {
    let (_app, _rx, ctx) = harness();
    ctx.run_ui(raw_input(vec![]), |ui| {
        let font = ui.style().text_styles[&egui::TextStyle::Small].clone();
        let whole = side_panel::shorten_to_width(ui, LONG_PATH, &font, 5000.0);
        assert_eq!(whole, LONG_PATH, "a budget that fits shows the path whole");
        let wide = side_panel::shorten_to_width(ui, LONG_PATH, &font, 220.0);
        let narrow = side_panel::shorten_to_width(ui, LONG_PATH, &font, 110.0);
        for cut in [&wide, &narrow] {
            assert!(
                cut.ends_with('…'),
                "a budget that does not fit cuts with the ellipsis: {cut:?}"
            );
            assert!(
                LONG_PATH.starts_with(cut.trim_end_matches('…')),
                "the cut is a prefix of the path: {cut:?}"
            );
        }
        assert!(
            wide.chars().count() > narrow.chars().count(),
            "the wider budget shows more of the path: {wide:?} vs {narrow:?}"
        );
        assert!(
            measure_one_line(ui, &narrow, &font) <= 110.5,
            "and the cut really fits the budget it was given"
        );
        let tiny = side_panel::shorten_to_width(ui, LONG_PATH, &font, 1.0);
        assert!(
            tiny.is_empty() || measure_one_line(ui, &tiny, &font) <= 1.5,
            "a budget too small for the ellipsis itself shows nothing: {tiny:?}"
        );
    })
    .drop_without_applying_deltas();
}

/// The row in the panel at its default width: the path does not fit, so it is
/// painted CUT — wider than the old fixed cap ever allowed — with the status
/// character and the counts still on the row, inside the window.
#[test]
fn a_long_path_is_cut_to_the_panel_and_the_counts_stay() {
    let (mut app, _rx, ctx) = harness();
    changes_tab_with_one_long_file(&mut app);
    for _ in 0..3 {
        frame(&mut app, &ctx, vec![]);
    }
    let out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
    let texts = painted_text(&out);
    let cut = texts
        .iter()
        .find(|t| t.ends_with('…') && LONG_PATH.starts_with(t.trim_end_matches('…')))
        .cloned()
        .unwrap_or_else(|| panic!("the path is painted cut at the panel's edge: {texts:?}"));
    assert!(
        !texts.iter().any(|t| t == LONG_PATH),
        "the whole path does not fit the default panel: {texts:?}"
    );
    assert!(
        cut.trim_end_matches('…').chars().count() > 44,
        "and the cut is WIDER than the old fixed 44-grapheme cap: {cut:?}"
    );
    // The row's geometry: the counts sit after the cut, not under it, and the
    // row does not run past the window's right edge.
    let cut_rects = text_rects(&out, &cut);
    let delta_rects = text_rects(&out, "+12 −3");
    out.drop_without_applying_deltas();
    assert_eq!(
        cut_rects.len(),
        1,
        "the cut path is painted once: {texts:?}"
    );
    assert_eq!(
        delta_rects.len(),
        1,
        "the counts stay on the row: {texts:?}"
    );
    assert!(
        cut_rects[0].right() <= delta_rects[0].left() + 0.5,
        "the counts sit after the cut, not under it: {cut_rects:?} vs {delta_rects:?}"
    );
    assert!(
        delta_rects[0].right() <= 1180.0,
        "the row does not overflow the window: {delta_rects:?}"
    );
}

/// The same row in a WIDE panel: the whole path is painted — the cut follows
/// the width in both directions. The panel renders at the size it persisted
/// from the previous frame, so the test writes that size the way a drag would
/// have left it: the id is the root scope salted with the panel's name.
#[test]
fn a_wide_panel_shows_the_whole_path() {
    let (mut app, _rx, ctx) = harness();
    changes_tab_with_one_long_file(&mut app);
    let mut scope = egui::Id::NULL;
    let out = ctx.run_ui(raw_input(vec![]), |ui| {
        scope = ui.scope_id();
        app.render(ui)
    });
    out.drop_without_applying_deltas();
    ctx.data_mut(|d| {
        d.insert_persisted(
            scope.with("side"),
            egui::PanelState {
                outer_rect: egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(900.0, 760.0)),
            },
        )
    });
    for _ in 0..2 {
        frame(&mut app, &ctx, vec![]);
    }
    let out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
    let texts = painted_text(&out);
    out.drop_without_applying_deltas();
    assert!(
        texts.iter().any(|t| t == LONG_PATH),
        "the 900 px panel shows the whole path: {texts:?}"
    );
}
