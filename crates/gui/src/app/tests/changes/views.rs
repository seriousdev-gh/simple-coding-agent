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
