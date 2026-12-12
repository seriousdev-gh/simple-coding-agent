//! The panel as a requester: when it asks, what it says it is showing, and
//! the one spinner that stands for the one question it has in flight.
use super::*;

/// A failing comparison is an answer too. A toast alone fades, and the tab
/// keeps spinning over a question that will never be answered.
#[test]
fn a_comparison_that_cannot_be_measured_stops_looking_like_it_still_is() {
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
    let gone = harness_core::git::Comparison::Refs {
        from: "ffff9999".into(),
        to: "HEAD".into(),
    };
    app.active
        .as_mut()
        .unwrap()
        .open_changes("src/a.rs".into(), gone.clone(), true, &mut |_c| {});
    let (tx, rx) = crossbeam_channel::unbounded::<UiMsg>();
    tx.send(UiMsg::FileSides {
        sid,
        path: "src/a.rs".into(),
        cmp: gone,
        left: None,
        right: None,
        rows: Vec::new(),
        note: Some("cannot compare: bad object ffff9999".into()),
    })
    .unwrap();
    app.msg_rx_replace(&rx);
    frame(&mut app, &ctx, vec![]);
    match &app.active.as_ref().unwrap().tabs[1] {
        CenterTab::Changes(r) => {
            assert!(!r.loading, "the spinner stops on a failed answer");
            assert_eq!(
                r.note.as_deref(),
                Some("cannot compare: bad object ffff9999"),
                "and the reason is on the tab that asked"
            );
        }
        _ => panic!("expected the comparison tab, the only tab besides the chat here"),
    }
}

/// The Changes panel measures itself: opening it and the end of a turn are
/// both asks, and what is asked is the CURRENT choice — not the one the list on
/// screen happens to answer.
#[test]
fn the_changes_panel_asks_on_open_and_at_every_turn_boundary() {
    use harness_core::git::ChangesTarget as T;
    let mut a = Active::new(ActiveInit {
        session: Session {
            id: Uuid::new_v4(),
            ..session()
        },
        msgs: vec![],
        running: false,
        retry: false,
    });
    let mut cmds = vec![];
    a.refresh_files(&mut |c| cmds.push(c));
    assert!(
        !cmds.iter().any(|c| matches!(c, UiCmd::Changes { .. })),
        "a panel nobody opened must not cost a git run per turn: {cmds:?}"
    );
    cmds.clear();
    a.tab = SideTab::Changes;
    a.refresh_files(&mut |c| cmds.push(c));
    assert!(
        matches!(
            cmds.as_slice(),
            [UiCmd::Changes {
                target: T::Uncommitted,
                ..
            }]
        ),
        "the working tree is the question that always has an answer: {cmds:?}"
    );
    // An answer has arrived for the working tree, but the reader has since
    // chosen a commit: the re-ask follows the choice, not the answer.
    a.changes = Some(ChangesList {
        pick: T::Uncommitted,
        cmp: harness_core::git::Comparison::Working {
            from: "HEAD".into(),
        },
        files: vec![],
        detail: None,
    });
    a.changes_pick = T::Commit {
        hash: "abc123".into(),
    };
    cmds.clear();
    a.refresh_files(&mut |c| cmds.push(c));
    assert!(
        matches!(cmds.as_slice(), [UiCmd::Changes { target, .. }] if *target == T::Commit { hash: "abc123".into() }),
        "{cmds:?}"
    );
}

/// The panel's own words, painted: the comparison, how much there is to read,
/// and — when the comparison is one commit — its subject and its paragraph,
/// which used to be thrown away along with the whole `git show` body.
#[test]
fn the_changes_panel_names_the_comparison_and_shows_the_commit_message() {
    use harness_core::git::{ChangesFile, ChangesTarget, CommitDetail, Comparison};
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
    {
        let a = app.active.as_mut().unwrap();
        a.tab = SideTab::Changes;
        a.head = Some(HeadRef {
            branch: Some("work".into()),
            short: "abcd1234".into(),
            hash: "abcd123400000000000000000000000000000000".into(),
            base: Some("main".into()),
        });
    }
    let (tx, rx) = crossbeam_channel::unbounded::<UiMsg>();
    tx.send(UiMsg::Changes {
        sid,
        pick: ChangesTarget::Commit {
            hash: "0123456789abcdef".into(),
        },
        cmp: Comparison::Refs {
            from: "ffee11aa".into(),
            to: "0123456789abcdef".into(),
        },
        files: vec![ChangesFile {
            path: "src/a.rs".into(),
            status: 'M',
            adds: 12,
            dels: 3,
        }],
        detail: Some(CommitDetail {
            commit: Commit {
                hash: "0123456789abcdef".into(),
                short: "01234567".into(),
                subject: "the change that mattered".into(),
                author: "b".into(),
                date: "today".into(),
            },
            body: "because a panel that cannot say why is not a review".into(),
        }),
    })
    .unwrap();
    app.msg_rx_replace(&rx);
    for _ in 0..3 {
        frame(&mut app, &ctx, vec![]);
    }
    let out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
    let texts = painted_text(&out);
    out.drop_without_applying_deltas();
    let has = |needle: &str| texts.iter().any(|t| t.contains(needle));
    assert!(
        has("the change that mattered"),
        "the subject above the list: {texts:?}"
    );
    assert!(
        has("because a panel that cannot say why"),
        "and its body: {texts:?}"
    );
    assert!(has("01234567"), "named by the hash it is about: {texts:?}");
    assert!(has("src/a.rs"), "with the file it touched: {texts:?}");
    assert!(has("+12 −3"), "and that file's own counts: {texts:?}");
    assert!(has("1 file · "), "and the total to read: {texts:?}");
}

/// A refusal IS an answer. `changes_note` says in words what git said, and the
/// spinner above that sentence promised work nobody was doing — with the list
/// dropped on the floor, that spinner was forever, escapable only by pressing
/// ⟳ and hoping.
#[test]
fn a_refused_measurement_stops_the_spinner_and_says_so() {
    let mut a = active_running(Uuid::new_v4(), false);
    assert!(
        changes_waiting(&a),
        "nothing has arrived and nothing refused: that IS waiting"
    );
    a.changes_note = Some("git refused: index.lock exists".into());
    assert!(
        !changes_waiting(&a),
        "git answered NO; spinning over that lies"
    );
    a.changes = Some(ChangesList {
        pick: harness_core::git::ChangesTarget::Uncommitted,
        cmp: harness_core::git::Comparison::Working {
            from: "HEAD".into(),
        },
        files: vec![],
        detail: None,
    });
    a.changes_note = None;
    assert!(
        !changes_waiting(&a),
        "the list answers the question the panel holds"
    );
    a.changes_pick = harness_core::git::ChangesTarget::Commit { hash: "abc".into() };
    assert!(
        changes_waiting(&a),
        "a list of another comparison is stale: THAT is when to spin"
    );
}

#[test]
fn the_changes_panel_paints_one_spinner_for_its_one_question() {
    fn spinners(out: &egui::FullOutput) -> usize {
        out.shapes
            .iter()
            .filter(|cs| {
                matches!(&cs.shape, egui::Shape::Path(p)
                        if !p.closed && (p.stroke.width - 3.0).abs() < 0.01)
            })
            .count()
    }
    use harness_core::git::ChangesTarget as T;
    let (mut app, _rx, ctx) = harness();
    app.active = Some(Active::new(ActiveInit {
        session: Session {
            id: Uuid::new_v4(),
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
            hash: "abcd1234".repeat(5),
            base: Some("main".into()),
        });
        // Nothing has arrived and nothing refused: the panel is waiting.
        a.changes_pick = T::Commit {
            hash: "abcd1234".repeat(5),
        };
    }
    assert!(
        changes_waiting(app.active.as_ref().unwrap()),
        "the panel waits"
    );
    for _ in 0..3 {
        frame(&mut app, &ctx, vec![]);
    }
    let out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
    let seen = spinners(&out);
    out.drop_without_applying_deltas();
    assert_eq!(seen, 1, "one question the panel holds, one spinner turning");
}
