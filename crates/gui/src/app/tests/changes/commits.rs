//! Choosing a commit to compare against: the row that opens one, the blank
//! that resolves to a real comparison, and the chooser with nothing in it.
use super::*;

/// The Git list has one action per commit and it is this: the commit becomes
/// what the Changes panel compares, the panel comes forward, and its message
/// arrives with its files. There used to be a second pane for the same job.
#[test]
fn a_commit_row_opens_that_commit_in_the_changes_panel() {
    use harness_core::git::ChangesTarget as T;
    let (mut app, mut rx, ctx) = harness();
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
        a.tab = SideTab::Git;
        a.commits = vec![Commit {
            hash: "0123456789abcdef".into(),
            short: "01234567".into(),
            subject: "the commit that matters".into(),
            author: "b".into(),
            date: "today".into(),
        }];
    }
    // A Panel is sized from the previous frame, so the first layout is stale.
    for _ in 0..3 {
        frame(&mut app, &ctx, vec![]);
    }
    let at = {
        let out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
        let found = painted_text_rects(&out, "01234567");
        out.drop_without_applying_deltas();
        found
            .first()
            .copied()
            .expect("the commit row is painted in the Git tab")
            .center()
    };
    click_at(&mut app, &ctx, at);
    frame(&mut app, &ctx, vec![]);
    let a = app.active.as_ref().unwrap();
    assert_eq!(
        a.changes_pick,
        T::Commit {
            hash: "0123456789abcdef".into()
        }
    );
    assert_eq!(
        a.tab,
        SideTab::Changes,
        "the answer shows where it was asked for"
    );
    // The window also remembers its view, and that bookkeeping is not what
    // this assertion is about: step over it to the command that was asked for.
    let asked = loop {
        match rx.try_recv() {
            Ok(UiCmd::SaveView { .. }) => continue,
            other => break other,
        }
    };
    match asked {
        Ok(UiCmd::Changes { sid: got, target }) => {
            assert_eq!(got, sid);
            assert_eq!(
                target,
                T::Commit {
                    hash: "0123456789abcdef".into()
                }
            );
        }
        other => panic!("expected the Changes ask for this commit, got {other:?}"),
    }
}

#[test]
fn the_session_start_commit_is_marked_but_never_preselected() {
    let hash = "0123456789abcdef";
    let mut a = Active::new(ActiveInit {
        session: Session {
            id: Uuid::new_v4(),
            baseline_commit: Some(hash.into()),
            ..session()
        },
        msgs: vec![],
        running: false,
        retry: false,
    });
    let c = Commit {
        hash: hash.into(),
        short: "0123456".into(),
        subject: "start".into(),
        author: "b".into(),
        date: "today".into(),
    };
    // Highlighted as the session's anchor, and marked ONLY: a row that is not
    // the panel's subject carries no mark of the comparison at all.
    assert_eq!(commit_marks(&c, &a), vec!["start"]);
    a.changes_pick = harness_core::git::ChangesTarget::Commit { hash: hash.into() };
    assert_eq!(
        commit_marks(&c, &a),
        vec!["start", "changes"],
        "the row whose commit the panel is listing says so"
    );
}

/// The repro from the chair: open a session that was not open, press Changes.
/// The panel compares the last commit — the blank choice names nothing, so the
/// worker is handed HEAD's hash — while the panel itself kept the BLANK as its
/// question. An answer counts as current only when it names the question the
/// panel holds, so the reply arrived, painted its commit above, and the spinner
/// below it waited for a question the panel would never ask.
///
/// The same press also asks for the commit list: the chooser names commits by
/// full hash, and only the Git tab used to fetch them, so it opened empty.
#[test]
fn opening_changes_asks_about_the_commit_the_blank_choice_resolved_to() {
    use harness_core::git::{ChangesTarget as T, Comparison};
    let (mut app, mut rx, ctx) = harness();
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
    let full = "abcd1234".repeat(5);
    {
        let a = app.active.as_mut().unwrap();
        a.changes_pick = T::Commit {
            hash: String::new(),
        };
        a.head = Some(HeadRef {
            branch: Some("work".into()),
            short: "abcd1234".into(),
            hash: full.clone(),
            base: Some("main".into()),
        });
    }
    for _ in 0..3 {
        frame(&mut app, &ctx, vec![]);
    }
    let at = {
        let out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
        let found = painted_text_rects(&out, "changes");
        out.drop_without_applying_deltas();
        found
            .first()
            .copied()
            .expect("the Changes tab is painted")
            .center()
    };
    click_at(&mut app, &ctx, at);
    let mut asked = vec![];
    while let Ok(c) = rx.try_recv() {
        asked.push(c);
    }
    let target = asked
        .iter()
        .find_map(|c| match c {
            UiCmd::Changes { sid: s, target } if *s == sid => Some(target.clone()),
            _ => None,
        })
        .expect("pressing Changes asks git to measure something");
    assert_eq!(
        target,
        T::Commit { hash: full.clone() },
        "the blank commit choice is asked about as the commit it names"
    );
    assert!(
        asked
            .iter()
            .any(|c| matches!(c, UiCmd::GitLog(s) if *s == sid)),
        "the commit chooser needs the log, and the panel that shows it must ask: {asked:?}"
    );
    let a = app.active.as_ref().unwrap();
    assert_eq!(
        a.changes_pick,
        T::Commit { hash: full.clone() },
        "the panel holds the question it actually asked, or no answer can ever be current"
    );
    assert_eq!(a.tab, SideTab::Changes);
    // The answer to that question now reads as current: this is the spinner.
    let (tx, mrx) = crossbeam_channel::unbounded::<UiMsg>();
    tx.send(UiMsg::Changes {
        sid,
        pick: T::Commit { hash: full.clone() },
        cmp: Comparison::Refs {
            from: "HEAD~".into(),
            to: full.clone(),
        },
        files: vec![],
        detail: None,
    })
    .unwrap();
    app.msg_rx_replace(&mrx);
    frame(&mut app, &ctx, vec![]);
    let a = app.active.as_ref().unwrap();
    assert!(a.changes.is_some(), "the answer lands");
    assert!(
        !changes_waiting(a),
        "and it stops the spinner instead of being called stale"
    );
}

/// An empty commit dropdown used to be silent whether git refused it or nobody
/// had asked, and a five-second toast is not the difference. The reason now
/// sits in the place the list would be.
#[test]
fn an_empty_commit_chooser_says_why_it_is_empty() {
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
        a.changes_pick = T::Commit {
            hash: "deadbeef".repeat(4),
        };
        a.commits_note = Some("git log: not a git repository".into());
    }
    for _ in 0..3 {
        frame(&mut app, &ctx, vec![]);
    }
    let out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
    let painted = painted_text(&out);
    out.drop_without_applying_deltas();
    assert!(
        painted.iter().any(|t| t.contains("not a git repository")),
        "the chooser says what git said instead of looking like a load: {painted:?}"
    );
}
