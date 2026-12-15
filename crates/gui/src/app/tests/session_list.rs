use super::*;
/// The list starts folded, so a test that checks a session's ROW has to open
/// the group that holds it first — the same state a header click sets. The key
/// is whatever `project_root_cached` says the project is: the root as a
/// string, or the empty string for the nameless group (sessions in no
/// repository).
fn open_the_group_of(app: &mut App, cwd: &str) {
    let key = app
        .project_root_cached(cwd)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    app.project_expanded = Some(key);
}

#[test]
fn session_list_row_renders() {
    // regression: ui.indent inside a horizontal layout panicked here
    let (mut app, _rx, ctx) = harness();
    app.sessions = Arc::new(vec![SessionRow {
        session: session(),
        running: false,
        paused: false,
    }]);
    frame(&mut app, &ctx, vec![]);
}

/// Bug (reported 2026-11-29): while a session runs, its row drew a spinner
/// as a LAYOUT SIBLING of the title, so the row asked for more width than
/// the panel had. The panel grew to fit, the title stopped wrapping, and the
/// width could not be dragged back until the turn ended. The panel must stay
/// where `default_size` put it, and the title must paint on several rows.
#[test]
fn a_long_title_of_a_running_session_wraps_and_never_widens_the_panel() {
    use egui::Shape;
    let (mut app, _cmd_rx, ctx) = harness();
    let title = "session title that goes on and on and on with a genuinely unbreakable_tail_token_over_fifty_characters";
    app.sessions = Arc::new(vec![SessionRow {
        session: Session {
            title: title.into(),
            ..session()
        },
        running: true,
        paused: false,
    }]);
    open_the_group_of(&mut app, ".");
    // `frame` drops the output the way egui asks (unapplied texture deltas
    // panic on drop); only the last frame is kept, for its shapes.
    for _ in 0..4 {
        frame(&mut app, &ctx, vec![]);
    }
    let mut out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
    let w = app.panel_w;
    let mut rows = 0usize;
    for cs in &out.shapes {
        if let Shape::Text(ts) = &cs.shape
            && ts.galley.text().contains("unbreakable")
        {
            rows = rows.max(ts.galley.rows.len());
        }
    }
    out.textures_delta.clear();
    assert!(
        w <= 276.0,
        "the sessions panel grew to {w} to fit one title"
    );
    assert!(
        rows >= 2,
        "the title must paint on several rows, got {rows}"
    );
}

/// The row of a running session must reserve the height its title needs. The
/// spinner first sat beside the title as a layout sibling and widened the whole
/// panel; painting it into a left gutter stopped the widening but left the
/// title measured against the ScrollArea's width instead of the width it was
/// drawn in, so the galley came back ONE row tall, the row reserved one row,
/// and the second and third lines were painted over the path caption and over
/// the session below (the author's screenshot: three lines of one title under a
/// selection rectangle one line high). The text is what gets measured here, not
/// the selection rectangle - the rectangle is exactly what lied.
#[test]
fn a_wrapped_title_clears_the_row_below_it() {
    use egui::Shape;
    let (mut app, _cmd_rx, ctx) = harness();
    let long = "session title that goes on and on and on with a genuinely unbreakable_tail_token_over_fifty_characters";
    app.sessions = Arc::new(vec![
        SessionRow {
            session: Session {
                title: long.into(),
                cwd: "C:/repos/myharness/very/long/working/directory/alpha".into(),
                ..session()
            },
            running: true,
            paused: false,
        },
        SessionRow {
            session: Session {
                title: "secondrowtitle".into(),
                ..session()
            },
            running: false,
            paused: false,
        },
    ]);
    open_the_group_of(&mut app, ".");
    for _ in 0..4 {
        frame(&mut app, &ctx, vec![]);
    }
    let mut out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
    let span = |needle: &str| -> Option<(f32, f32)> {
        let mut r: Option<(f32, f32)> = None;
        for cs in &out.shapes {
            if let Shape::Text(ts) = &cs.shape
                && ts.galley.text().contains(needle)
            {
                let top = ts.pos.y;
                let bot = ts.pos.y + ts.galley.rect.height();
                r = Some(match r {
                    Some((a, b)) => (a.min(top), b.max(bot)),
                    None => (top, bot),
                });
            }
        }
        r
    };
    let title = span("unbreakable").expect("the long title was never painted");
    let next = span("secondrowtitle").expect("the next session was never painted");
    out.textures_delta.clear();
    assert!(
        next.0 >= title.1 - 1.0,
        "the next session's title starts at y={:.0} but this row's title ends at \
             y={:.0}: rows are painted on top of each other",
        next.0,
        title.1
    );
}

/// The badge of a running session sits in the MIDDLE of its row. It used to
/// be a layout sibling flowing beside the title, then a fixed 16 px column in
/// a row that is two lines tall: `ui.horizontal` centres each child on the
/// centre line of the row, and that line has already moved by the time the
/// second child is placed, so the spinner came out pinned to the top of the
/// row (author's screenshot, 2026-11-29). The spinner is painted as a
/// `Shape::Path` (the arc is a polyline), so the test compares the centre of
/// that path with the middle of the text it belongs to.
#[test]
fn a_running_rows_badge_sits_in_the_middle_of_its_row() {
    use egui::Shape;
    let (mut app, _cmd_rx, ctx) = harness();
    app.sessions = Arc::new(vec![SessionRow {
        session: Session {
            title: "a title long enough to wrap in the sessions panel and then some".into(),
            cwd: "C:/repos/myharness/very/long/working/directory/alpha".into(),
            ..session()
        },
        running: true,
        paused: false,
    }]);
    open_the_group_of(&mut app, ".");
    // The spinner's arc spans `240deg * sin(time)`, and a headless frame has
    // no clock: with time 0 the arc has no sweep at all and the widget is a
    // dot. The test supplies a time whose sine is 1, so the arc is the full
    // 240 deg and its bounding box is centred on the circle it came from.
    let clock = || RawInput {
        time: Some(std::f64::consts::FRAC_PI_2),
        ..raw_input(vec![])
    };
    for _ in 0..4 {
        ctx.run_ui(clock(), |ui| app.render(ui))
            .drop_without_applying_deltas();
    }
    let mut out = ctx.run_ui(clock(), |ui| app.render(ui));
    // The row is its title and the caption under it: that span is the row,
    // whatever height the row's own rect claims.
    let mut top = f32::INFINITY;
    let mut bottom = f32::MIN;
    let mut wrapped = 0usize;
    for cs in &out.shapes {
        if let Shape::Text(ts) = &cs.shape {
            let t = ts.galley.text();
            if t.contains("wrap") || t.contains("alpha") {
                wrapped = wrapped.max(ts.galley.rows.len());
                top = top.min(ts.pos.y);
                bottom = bottom.max(ts.pos.y + ts.galley.rect.height());
            }
        }
    }
    assert!(
        wrapped >= 2,
        "the title must wrap, else the row is one line and centring it proves nothing"
    );
    let mut badges: Vec<(egui::Pos2, egui::Vec2)> = Vec::new();
    for cs in &out.shapes {
        if let Shape::Path(p) = &cs.shape {
            let (mut lo, mut hi) = (egui::Pos2::new(1e9, 1e9), egui::Pos2::new(-1e9, -1e9));
            for pt in &p.points {
                lo = lo.min(*pt);
                hi = hi.max(*pt);
            }
            let size = hi - lo;
            if size.x >= 4.0 && size.x <= 24.0 && size.y <= 24.0 && lo.x < 60.0 {
                badges.push((lo + size * 0.5, size));
            }
        }
    }
    out.textures_delta.clear();
    assert_eq!(
        badges.len(),
        1,
        "expected the spinner as the only small path on the left edge, got {badges:?}"
    );
    let (center, size) = badges[0];
    let middle = (top + bottom) * 0.5;
    assert!(
        (center.y - middle).abs() <= 2.5,
        "the spinner is centred at y={:.1} while the row's text spans {top:.1}..{bottom:.1} \
             (middle {:.1}): the badge is not in the middle of its row",
        center.y,
        middle
    );
    assert!(
        size.x > 4.0 && size.y > 4.0,
        "the spinner collapsed to {size:?}"
    );
}

#[test]
fn rename_commits_command_and_updates_header() {
    let (mut app, mut cmd_rx, ctx) = harness();
    let sid = Uuid::new_v4();
    app.active = Some(Active::new(ActiveInit {
        session: Session {
            id: sid,
            title: "old".into(),
            ..session()
        },
        msgs: vec![],
        running: false,
        retry: false,
    }));
    // the rename editor lives in the sessions list row — it must be listed
    app.sessions = Arc::new(vec![SessionRow {
        session: Session {
            id: sid,
            title: "old".into(),
            ..session()
        },
        running: false,
        paused: false,
    }]);
    open_the_group_of(&mut app, ".");
    app.renaming = Some((sid, "new title".into()));
    frame(
        &mut app,
        &ctx,
        vec![Event::Key {
            key: Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::default(),
        }],
    );
    // the tree panel may auto-emit a root listing first — scan past it
    let mut got_rename = None;
    for _ in 0..8 {
        match cmd_rx.try_recv() {
            Ok(UiCmd::RenameSession { sid: got, title }) => {
                got_rename = Some((got, title));
                break;
            }
            Ok(_) => continue,
            Err(_) => break,
        }
    }
    let (got, title) = got_rename.expect("expected RenameSession among commands");
    assert_eq!(got, sid);
    assert_eq!(title, "new title");
    assert_eq!(app.active.as_ref().unwrap().session.title, "new title");
    assert!(app.renaming.is_none());
}

/// The one delete that loses something OUTSIDE the session — a worktree's
/// directory — is the one that asks. Nothing is sent before the answer, and the
/// ask names the directory it is about to erase.
#[test]
fn a_worktree_row_asks_before_its_directory_is_deleted() {
    // Rects of painted text whose galley says EXACTLY `needle`: the menu's
    // "delete" and the confirmation's "delete" are two widgets saying one word,
    // and the test has to press the right one.
    fn hits(out: &egui::FullOutput, needle: &str) -> Vec<egui::Rect> {
        out.shapes
            .iter()
            .filter_map(|cs| match &cs.shape {
                egui::Shape::Text(ts) if ts.galley.text() == needle => {
                    Some(egui::Rect::from_min_size(ts.pos, ts.galley.size()))
                }
                _ => None,
            })
            .collect()
    }
    let (mut app, mut rx, ctx) = harness();
    // A linked worktree marks itself: `.git` is a FILE naming the main
    // checkout's registry, where an ordinary checkout keeps a `.git`
    // DIRECTORY. That is the whole of what the row looks at.
    let base = std::env::temp_dir().join(format!("sca-arch-{}", Uuid::new_v4()));
    let wt = base.join("proj-worktree-side");
    std::fs::create_dir_all(&wt).unwrap();
    // The base is an ordinary checkout on purpose: with a `.git` directory
    // of its own, the plain row and the worktree row (whose main IS this
    // directory) land in ONE project group, so a single open group shows all
    // three rows — the accordion opens one project at a time.
    std::fs::create_dir_all(base.join(".git")).unwrap();
    std::fs::write(
        wt.join(".git"),
        format!("gitdir: {}/.git/worktrees/side\n", base.to_string_lossy()).replace('\\', "/"),
    )
    .unwrap();
    let row = |title: &str, dir: &std::path::Path, archived: bool| SessionRow {
        session: Session {
            title: title.into(),
            cwd: dir.to_string_lossy().into_owned(),
            archived,
            ..session()
        },
        running: false,
        paused: false,
    };
    let live = row("in a worktree", &wt, false);
    let wt_id = live.session.id;
    app.sessions = Arc::new(vec![
        live,
        row("plain checkout", &base, false),
        row("deleted earlier", &wt, true),
    ]);
    open_the_group_of(&mut app, &wt.to_string_lossy());
    // A Panel is sized from the previous frame, so the first layout is stale.
    for _ in 0..3 {
        frame(&mut app, &ctx, vec![]);
    }
    let painted = |app: &mut App, needle: &str| -> Vec<egui::Rect> {
        let out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
        let found = hits(&out, needle);
        out.drop_without_applying_deltas();
        found
    };

    // The actions of a row live under the right mouse button, so the test
    // opens the menu the way a person does.
    let open_menu = |app: &mut App, row: &str| {
        let at = painted(app, row)[0].center();
        right_click_at(app, &ctx, at);
    };
    assert!(
        painted(&mut app, "deleted earlier").is_empty(),
        "a deleted session is not on this half of the list"
    );
    open_menu(&mut app, "in a worktree");
    assert_eq!(
        painted(&mut app, "delete").len(),
        1,
        "the row whose directory IS a linked worktree offers the word"
    );
    assert_eq!(
        painted(&mut app, "plain checkout").len(),
        1,
        "the other rows stay listed — hiding them would hide the history"
    );

    // Choosing it asks; it does not delete.
    let at = painted(&mut app, "delete")[0].center();
    click_at(&mut app, &ctx, at);
    let out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
    let texts = painted_text(&out);
    out.drop_without_applying_deltas();
    assert_eq!(
        painted(&mut app, "delete this session and its worktree").len(),
        1,
        "the modal is open"
    );
    assert!(
        texts.iter().any(|t| t.contains("cannot be undone")),
        "a destructive operation has to be called one: {texts:?}"
    );
    assert!(
        texts
            .iter()
            .any(|t| t.contains(&wt.to_string_lossy().to_string())),
        "and name the directory it is about to delete: {texts:?}"
    );
    assert!(
        rx.try_recv().is_err(),
        "nothing may be sent before the answer"
    );

    // Cancelling is not a confirmation: nothing leaves, the row still offers it.
    let cancel = painted(&mut app, "cancel")[0].center();
    click_at(&mut app, &ctx, cancel);
    frame(&mut app, &ctx, vec![]);
    assert!(rx.try_recv().is_err(), "cancel sends nothing");
    assert!(
        painted(&mut app, "delete this session and its worktree").is_empty(),
        "closed"
    );
    open_menu(&mut app, "in a worktree");
    assert_eq!(
        painted(&mut app, "delete").len(),
        1,
        "the row is still there to answer"
    );

    // Confirming is the only thing that sends the command, and for that row. The
    // menu has closed by now, so the only "delete" on the screen is the modal's
    // own answer — which is why the word is safe to use twice.
    let at = painted(&mut app, "delete")[0].center();
    click_at(&mut app, &ctx, at);
    let fire = painted(&mut app, "delete")[0].center();
    click_at(&mut app, &ctx, fire);
    frame(&mut app, &ctx, vec![]);

    match rx.try_recv() {
        Ok(UiCmd::ArchiveWorktree { sid }) => {
            assert_eq!(
                sid, wt_id,
                "the command carries the worktree row, not another"
            )
        }
        other => panic!("expected ArchiveWorktree, got {other:?}"),
    }
    let _ = std::fs::remove_dir_all(&base);
}

/// The same word on a row that works in an ordinary checkout, with no modal in
/// front of it: nothing outside the row is at stake, so the press is the whole
/// answer. What it costs is the row's place in the active list — and the deleted
/// half of the list gives that back.
#[test]
fn a_plain_row_deletes_without_asking() {
    let (mut app, mut rx, ctx) = harness();
    let s = Session {
        title: "ordinary checkout".into(),
        ..session()
    };
    let sid = s.id;
    app.sessions = Arc::new(vec![SessionRow {
        session: s,
        running: false,
        paused: false,
    }]);
    open_the_group_of(&mut app, ".");
    for _ in 0..3 {
        frame(&mut app, &ctx, vec![]);
    }
    let painted = |app: &mut App, needle: &str| -> Vec<egui::Rect> {
        let out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
        let found = text_rects(&out, needle);
        out.drop_without_applying_deltas();
        found
    };
    let at = painted(&mut app, "ordinary checkout")[0].center();
    right_click_at(&mut app, &ctx, at);
    assert_eq!(
        painted(&mut app, "delete").len(),
        1,
        "the row offers the same word a worktree row offers"
    );
    let at = painted(&mut app, "delete")[0].center();
    click_at(&mut app, &ctx, at);
    assert!(
        painted(&mut app, "delete this session and its worktree").is_empty(),
        "nothing outside the row is lost, so nothing is asked first"
    );
    match rx.try_recv() {
        Ok(UiCmd::SetArchived { sid: got, archived }) => {
            assert_eq!(got, sid, "the command carries this row");
            assert!(archived, "deleting a session archives it");
        }
        other => panic!("expected SetArchived, got {other:?}"),
    }
}

/// One half of the list at a time. A deleted session stays in the store and
/// stays readable, but among the live rows it only pushes the work down, so the
/// panel's two words swap which half is painted — and the deleted half is where
/// a delete is undone.
#[test]
fn the_list_shows_one_half_of_the_sessions_at_a_time() {
    let (mut app, _rx, ctx) = harness();
    let live = Session {
        title: "being worked on".into(),
        ..session()
    };
    let gone = Session {
        title: "deleted earlier".into(),
        archived: true,
        ..session()
    };
    app.sessions = Arc::new(vec![
        SessionRow {
            session: live,
            running: false,
            paused: false,
        },
        SessionRow {
            session: gone,
            running: false,
            paused: false,
        },
    ]);
    open_the_group_of(&mut app, ".");
    for _ in 0..3 {
        frame(&mut app, &ctx, vec![]);
    }
    let says = |app: &mut App, needle: &str| {
        let out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
        let found = painted_text(&out).iter().any(|t| t == needle);
        out.drop_without_applying_deltas();
        found
    };
    let press = |app: &mut App, needle: &str| {
        let out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
        let at = text_rects(&out, needle)[0].center();
        out.drop_without_applying_deltas();
        click_at(app, &ctx, at);
    };
    assert!(says(&mut app, "being worked on"), "the live row is listed");
    assert!(
        !says(&mut app, "deleted earlier"),
        "a deleted row is not mixed in with the live ones"
    );
    press(&mut app, "deleted");
    assert!(
        says(&mut app, "deleted earlier"),
        "the deleted half shows what the other half hides"
    );
    assert!(
        !says(&mut app, "being worked on"),
        "and hides what the other half shows"
    );
    press(&mut app, "active");
    assert!(says(&mut app, "being worked on"), "the words switch back");
}

/// A deleted session is not finished: the menu that deleted it offers the way
/// back, and offers no delete a second time.
#[test]
fn a_deleted_row_offers_restore_in_the_same_menu() {
    let (mut app, mut rx, ctx) = harness();
    let gone = Session {
        title: "deleted earlier".into(),
        archived: true,
        ..session()
    };
    let sid = gone.id;
    app.sessions = Arc::new(vec![SessionRow {
        session: gone,
        running: false,
        paused: false,
    }]);
    open_the_group_of(&mut app, ".");
    // Reached the way a person reaches it: from the deleted half of the list.
    app.session_list = SessionList::Deleted;
    for _ in 0..3 {
        frame(&mut app, &ctx, vec![]);
    }
    let painted = |app: &mut App, needle: &str| -> Vec<egui::Rect> {
        let out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
        let found = text_rects(&out, needle);
        out.drop_without_applying_deltas();
        found
    };
    let at = painted(&mut app, "deleted earlier")[0].center();
    right_click_at(&mut app, &ctx, at);
    assert!(
        painted(&mut app, "delete").is_empty(),
        "a session already deleted offers no delete again"
    );
    let at = painted(&mut app, "restore")[0].center();
    click_at(&mut app, &ctx, at);
    match rx.try_recv() {
        Ok(UiCmd::SetArchived { sid: got, archived }) => {
            assert_eq!(got, sid, "the command carries this row");
            assert!(!archived, "restore clears the mark");
        }
        other => panic!("expected SetArchived, got {other:?}"),
    }
}

/// A double-click on a session's title renames it where it stands. The
/// pencil that used to sit on the row now lives in the right-click menu, and
/// double-clicking a name to rename it is the reflex this list has to answer.
#[test]
fn double_click_on_a_session_title_starts_the_inline_rename() {
    let (mut app, _rx, ctx) = harness();
    let s = Session {
        title: "rename me".into(),
        ..session()
    };
    let sid = s.id;
    app.sessions = Arc::new(vec![SessionRow {
        session: s,
        running: false,
        paused: false,
    }]);
    open_the_group_of(&mut app, ".");
    for _ in 0..3 {
        frame(&mut app, &ctx, vec![]);
    }
    // A Panel is sized from the previous frame, so look for the title where
    // it finally painted.
    let mut at = None;
    {
        let out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
        for cs in &out.shapes {
            if let egui::Shape::Text(ts) = &cs.shape
                && ts.galley.text() == "rename me"
            {
                at = Some(egui::Rect::from_min_size(ts.pos, ts.galley.size()).center());
            }
        }
        out.drop_without_applying_deltas();
    }
    let at = at.expect("the session title is painted");
    click_at(&mut app, &ctx, at); // first click: opens the session
    assert!(
        app.renaming.is_none(),
        "one click opens, it does not rename"
    );
    click_at(&mut app, &ctx, at); // the second click of the pair
    assert_eq!(
        app.renaming.as_ref().map(|(id, t)| (*id, t.clone())),
        Some((sid, "rename me".to_string())),
        "the double-click starts the inline editor with the current title"
    );
}

/// A click away from the inline rename is an answer, not an abandonment. The
/// editor used to end only on Enter or Escape: a click anywhere else left the
/// row sitting in edit mode with the typed name silently dropped (the author,
/// 2026-11-29: a click elsewhere must finish the edit and keep the name).
/// Escape stays the one key whose job is to cancel.
#[test]
fn a_click_away_commits_the_inline_rename() {
    let (mut app, mut rx, ctx) = harness();
    let s = Session {
        title: "old name".into(),
        ..session()
    };
    let sid = s.id;
    app.sessions = Arc::new(vec![SessionRow {
        session: s,
        running: false,
        paused: false,
    }]);
    open_the_group_of(&mut app, ".");
    for _ in 0..3 {
        frame(&mut app, &ctx, vec![]);
    }
    while rx.try_recv().is_ok() {}
    // Open the editor the way the context menu's "rename" does.
    app.renaming = Some((sid, "typed a new name".into()));
    app.rename_focus = true;
    frame(&mut app, &ctx, vec![]);
    assert!(
        app.renaming.is_some(),
        "the editor stays open while it has focus"
    );
    // Where the panel heading finally painted: a Panel is sized from the
    // previous frame, and the heading is the one thing in this window that is
    // far from the edit box and does nothing when clicked.
    let mut at = None;
    {
        let out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
        for cs in &out.shapes {
            if let egui::Shape::Text(ts) = &cs.shape
                && ts.galley.text() == "sessions"
            {
                at = Some(egui::Rect::from_min_size(ts.pos, ts.galley.size()).center());
            }
        }
        out.drop_without_applying_deltas();
    }
    click_at(&mut app, &ctx, at.expect("the Sessions heading is painted"));
    assert!(app.renaming.is_none(), "a click away ends the edit");
    match rx.try_recv() {
        Ok(UiCmd::RenameSession { sid: got, title }) => {
            assert_eq!(got, sid);
            assert_eq!(title, "typed a new name", "the typed name must be kept");
        }
        Ok(other) => panic!("the click away committed {other:?}, not the rename"),
        Err(e) => panic!("nothing was committed on the way out of the edit: {e:?}"),
    }
}

/// A panel nobody re-reads goes stale quietly: while this window sits in the
/// background another instance can create, rename, archive or delete a
/// session. So the list is asked again when the window comes back — once.
#[test]
fn the_session_list_is_re_read_when_the_window_regains_focus() {
    let (mut app, mut rx, ctx) = harness();
    let raw = |focused: bool| {
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1180.0, 760.0));
        let info = ViewportInfo {
            inner_rect: Some(rect),
            focused: Some(focused),
            ..Default::default()
        };
        let mut ri = RawInput {
            screen_rect: Some(rect),
            focused,
            events: vec![],
            ..Default::default()
        };
        ri.viewports.insert(ViewportId::ROOT, info);
        ri
    };
    let paint = |app: &mut App, focused: bool| {
        ctx.run_ui(raw(focused), |ui| app.render(ui))
            .drop_without_applying_deltas();
    };
    paint(&mut app, false);
    assert!(rx.try_recv().is_err(), "an unfocused window sends nothing");
    paint(&mut app, true);
    assert!(
        matches!(rx.try_recv(), Ok(UiCmd::RefreshSessions)),
        "focus returning must re-read the session list"
    );
    paint(&mut app, true);
    assert!(
        rx.try_recv().is_err(),
        "one re-read per focus return, not one per frame"
    );
}

/// The panel reads as PROJECTS now: a group header per repository, the
/// nameless group (sessions in no repository) pinned to the front. Everything
/// starts folded, so a header must be opened before its sessions show.
#[test]
fn the_list_groups_sessions_under_their_projects() {
    let (mut app, _rx, ctx) = harness();
    let parent = std::env::temp_dir().join(format!("sca-proj-{}", Uuid::new_v4()));
    // A repository: a directory with a `.git` in it. Its name is the project's.
    let repo = parent.join("zrepo");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    let sub = repo.join("src");
    std::fs::create_dir_all(&sub).unwrap();
    // A directory in no repository: its sessions have no project.
    let loose = parent.join("loose");
    std::fs::create_dir_all(&loose).unwrap();
    app.sessions = Arc::new(vec![
        SessionRow {
            session: Session {
                title: "alpha".into(),
                cwd: sub.to_string_lossy().into_owned(),
                ..session()
            },
            running: false,
            paused: false,
        },
        SessionRow {
            session: Session {
                title: "beta".into(),
                cwd: loose.to_string_lossy().into_owned(),
                ..session()
            },
            running: false,
            paused: false,
        },
    ]);
    for _ in 0..3 {
        frame(&mut app, &ctx, vec![]);
    }
    let out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
    let y_of = |needle: &str| {
        painted_text_rects(&out, needle)
            .iter()
            .map(|r| r.min.y)
            .fold(f32::INFINITY, f32::min)
    };
    // Both group headers are painted, nameless first. Everything starts
    // folded, and a folded group shows its preview: the newest rows up to
    // the cap stay listed without unfolding.
    assert!(
        painted_text(&out)
            .iter()
            .any(|t| t.contains("(no project)")),
        "the nameless group is missing"
    );
    assert!(
        painted_text(&out).iter().any(|t| t.contains("zrepo")),
        "the project group is missing"
    );
    assert!(
        !text_rects(&out, "alpha").is_empty(),
        "a folded project shows its preview rows"
    );
    assert!(
        !text_rects(&out, "beta").is_empty(),
        "the folded nameless group shows its preview rows"
    );
    // The nameless group comes FIRST, above the project group.
    assert!(
        y_of("(no project)") < y_of("zrepo"),
        "the nameless group must lead the list"
    );
    out.drop_without_applying_deltas();
    let _ = std::fs::remove_dir_all(&parent);
}

/// A group header opens its sessions — it starts folded — and folds them again.
#[test]
fn a_project_header_toggles_its_sessions() {
    let (mut app, _rx, ctx) = harness();
    let parent = std::env::temp_dir().join(format!("sca-fold-{}", Uuid::new_v4()));
    let loose = parent.join("loose");
    std::fs::create_dir_all(&loose).unwrap();
    // Six sessions in one group: the preview shows five, so the sixth —
    // last in the list order — is what folding hides and opening reveals.
    let mut rows: Vec<SessionRow> = (0..5)
        .map(|i| SessionRow {
            session: Session {
                title: format!("fill{i}"),
                cwd: loose.to_string_lossy().into_owned(),
                ..session()
            },
            running: false,
            paused: false,
        })
        .collect();
    rows.push(SessionRow {
        session: Session {
            title: "foldme".into(),
            cwd: loose.to_string_lossy().into_owned(),
            ..session()
        },
        running: false,
        paused: false,
    });
    app.sessions = Arc::new(rows);
    for _ in 0..3 {
        frame(&mut app, &ctx, vec![]);
    }
    // Folded by default: the header is there, the session is not.
    let at = {
        let out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
        assert!(
            !painted_text(&out).iter().any(|t| t == "foldme"),
            "the oldest session sits past the preview cap while folded"
        );
        let r = painted_text_rects(&out, "(no project)")[0];
        out.drop_without_applying_deltas();
        r.center()
    };
    // Open it: the session joins the list under the header.
    click_at(&mut app, &ctx, at);
    for _ in 0..3 {
        frame(&mut app, &ctx, vec![]);
    }
    let out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
    assert!(
        painted_text(&out).iter().any(|t| t == "foldme"),
        "opening the header lists the session"
    );
    out.drop_without_applying_deltas();
    // Fold it again: the session is gone, the header stays.
    click_at(&mut app, &ctx, at);
    for _ in 0..3 {
        frame(&mut app, &ctx, vec![]);
    }
    let out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
    assert!(
        painted_text(&out)
            .iter()
            .any(|t| t.contains("(no project)")),
        "the header stays"
    );
    assert!(
        !painted_text(&out).iter().any(|t| t == "foldme"),
        "folding hides the session again"
    );
    out.drop_without_applying_deltas();
    let _ = std::fs::remove_dir_all(&parent);
}

/// Opening one project is an accordion: it closes whichever project was open.
#[test]
fn opening_one_project_closes_another() {
    let (mut app, _rx, ctx) = harness();
    let parent = std::env::temp_dir().join(format!("sca-acc-{}", Uuid::new_v4()));
    let repo_a = parent.join("repo_a");
    std::fs::create_dir_all(repo_a.join(".git")).unwrap();
    let repo_b = parent.join("repo_b");
    std::fs::create_dir_all(repo_b.join(".git")).unwrap();
    // Six sessions per project: the sixth of each ("in_a", "in_b") sits
    // past the preview cap, so a folded project hides it and opening shows
    // it — the accordion is still what moves rows across the cap.
    let mut rows: Vec<SessionRow> = Vec::new();
    for (repo, tag) in [(&repo_a, "a"), (&repo_b, "b")] {
        for i in 0..5 {
            rows.push(SessionRow {
                session: Session {
                    title: format!("fill_{tag}{i}"),
                    cwd: repo.to_string_lossy().into_owned(),
                    ..session()
                },
                running: false,
                paused: false,
            });
        }
        rows.push(SessionRow {
            session: Session {
                title: format!("in_{tag}"),
                cwd: repo.to_string_lossy().into_owned(),
                ..session()
            },
            running: false,
            paused: false,
        });
    }
    app.sessions = Arc::new(rows);
    for _ in 0..3 {
        frame(&mut app, &ctx, vec![]);
    }
    // Both folded. Open repo_a; repo_b stays folded.
    let at_a = {
        let out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
        let r = painted_text_rects(&out, "repo_a")[0];
        out.drop_without_applying_deltas();
        r.center()
    };
    click_at(&mut app, &ctx, at_a);
    for _ in 0..3 {
        frame(&mut app, &ctx, vec![]);
    }
    let out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
    assert!(
        painted_text(&out).iter().any(|t| t == "in_a"),
        "repo_a opened"
    );
    assert!(
        !painted_text(&out).iter().any(|t| t == "in_b"),
        "repo_b is still folded"
    );
    out.drop_without_applying_deltas();
    // Open repo_b: the accordion must close repo_a.
    let at_b = {
        let out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
        let r = painted_text_rects(&out, "repo_b")[0];
        out.drop_without_applying_deltas();
        r.center()
    };
    click_at(&mut app, &ctx, at_b);
    for _ in 0..3 {
        frame(&mut app, &ctx, vec![]);
    }
    let out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
    assert!(
        painted_text(&out).iter().any(|t| t == "in_b"),
        "repo_b opened"
    );
    assert!(
        !painted_text(&out).iter().any(|t| t == "in_a"),
        "the accordion closed repo_a"
    );
    out.drop_without_applying_deltas();
    let _ = std::fs::remove_dir_all(&parent);
}

/// The new-session dialog opened from a project locks its working directory to
/// the project root, and a branch turns that directory into the worktree path
/// — automatically, and without giving the person a field to type over it.
#[test]
fn the_project_modal_locks_the_directory_and_follows_the_branch() {
    let (mut app, _rx, ctx) = harness();
    let parent = std::env::temp_dir().join(format!("sca-modal-{}", Uuid::new_v4()));
    let repo = parent.join("zrepo");
    std::fs::create_dir_all(&repo).unwrap();
    let repo_str = repo.to_string_lossy().into_owned();
    app.open_new_session_in_project(repo_str.clone());
    assert!(app.show_new, "the dialog opens");
    assert_eq!(app.new_project.as_deref(), Some(repo_str.as_str()));
    assert_eq!(app.new_cwd, repo_str, "the directory is filled in");
    for _ in 0..3 {
        frame(&mut app, &ctx, vec![]);
    }
    // The locked field shows the project root.
    let out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
    assert!(
        painted_text(&out).iter().any(|t| t.contains("zrepo")),
        "the project root is shown: {:?}",
        painted_text(&out)
    );
    out.drop_without_applying_deltas();
    // A valid branch turns the directory into the worktree path.
    app.new_branch = "feature/x".into();
    for _ in 0..3 {
        frame(&mut app, &ctx, vec![]);
    }
    let out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
    let texts = painted_text(&out);
    out.drop_without_applying_deltas();
    let wt = harness_core::git::worktree_dir_name("zrepo", "feature/x");
    assert!(
        texts.iter().any(|t| t.contains(&wt)),
        "the worktree path is shown: {texts:?} (expected {wt})"
    );
    let _ = std::fs::remove_dir_all(&parent);
}

/// The project's root was FILLED IN by the app, not typed by the person:
/// closing the dialog (cancel or dismiss) must not leave it sitting in the
/// plain dialog's cwd field as if they had picked it. A cwd they typed
/// themselves survives by design (see `open_new_session`).
#[test]
fn closing_the_project_dialog_does_not_leak_its_directory_into_the_plain_one() {
    let (mut app, _rx, ctx) = harness();
    let parent = std::env::temp_dir().join(format!("sca-leak-{}", Uuid::new_v4()));
    let repo = parent.join("zrepo");
    std::fs::create_dir_all(&repo).unwrap();
    app.open_new_session_in_project(repo.to_string_lossy().into_owned());
    for _ in 0..3 {
        frame(&mut app, &ctx, vec![]);
    }
    // Cancel the dialog.
    let out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
    let cancel = painted_text_rects(&out, "cancel");
    assert!(!cancel.is_empty(), "the cancel button was painted");
    let at = cancel[0].center();
    out.drop_without_applying_deltas();
    click_at(&mut app, &ctx, at);
    for _ in 0..3 {
        frame(&mut app, &ctx, vec![]);
    }
    assert!(!app.show_new, "cancel closed the dialog");
    assert!(
        app.new_cwd.is_empty(),
        "the project's root does not survive as a draft"
    );
    // The plain dialog opens with the working directory EMPTY: a path painted
    // here is the project's root having leaked in.
    app.open_new_session();
    for _ in 0..3 {
        frame(&mut app, &ctx, vec![]);
    }
    let out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
    let texts = painted_text(&out);
    out.drop_without_applying_deltas();
    assert!(
        texts.iter().any(|t| t.contains("working directory")),
        "the empty cwd field shows its hint: {texts:?}"
    );
    assert!(
        !texts.iter().any(|t| t.contains("zrepo")),
        "the project's path leaked into the plain dialog: {texts:?}"
    );
    let _ = std::fs::remove_dir_all(&parent);
}

/// carry uncommitted starts OFF every time the dialog opens — the state a
/// previous open left it in must not survive as this one's default.
#[test]
fn carry_uncommitted_starts_off_when_the_dialog_opens() {
    let (mut app, _rx, _ctx) = harness();
    app.new_carry = true; // as if a previous open had turned it on
    app.open_new_session();
    assert!(
        !app.new_carry,
        "the plain dialog opens with carry uncommitted off"
    );
    app.open_new_session_in_project("C:/some/project".into());
    assert!(
        !app.new_carry,
        "the project dialog opens with carry uncommitted off"
    );
}

/// The staleness rule reaches the open chat too: the window comes back from
/// the background and asks for the transcript once — a turn that ended, a
/// notice written, another instance at work while it was covered.
#[test]
fn the_open_chat_is_re_read_when_the_window_regains_focus() {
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
    let raw = |focused: bool| {
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1180.0, 760.0));
        let info = ViewportInfo {
            inner_rect: Some(rect),
            focused: Some(focused),
            ..Default::default()
        };
        let mut ri = RawInput {
            screen_rect: Some(rect),
            focused,
            events: vec![],
            ..Default::default()
        };
        ri.viewports.insert(ViewportId::ROOT, info);
        ri
    };
    let paint = |app: &mut App, focused: bool| {
        ctx.run_ui(raw(focused), |ui| app.render(ui))
            .drop_without_applying_deltas();
    };
    paint(&mut app, false);
    // Whatever the first frames asked for is not what this test counts.
    while rx.try_recv().is_ok() {}
    paint(&mut app, true);
    let mut refreshed = 0;
    while let Ok(c) = rx.try_recv() {
        if let UiCmd::RefreshChat(s) = c {
            assert_eq!(s, sid);
            refreshed += 1;
        }
    }
    assert_eq!(
        refreshed, 1,
        "coming back asks for the chat's rows once, not per frame"
    );
}

/// A folded group shows its newest `PREVIEW_LIMIT` rows and names what sits
/// behind: the count button under the last shown row unfolds the group — the
/// accordion press, offered where the list runs out.
#[test]
fn a_folded_project_shows_a_preview_and_a_hidden_count() {
    let (mut app, _rx, ctx) = harness();
    let parent = std::env::temp_dir().join(format!("sca-prev-{}", Uuid::new_v4()));
    let repo = parent.join("repo");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    let rows: Vec<SessionRow> = (0..7)
        .map(|i| SessionRow {
            session: Session {
                title: format!("s{i}"),
                cwd: repo.to_string_lossy().into_owned(),
                ..session()
            },
            running: false,
            paused: false,
        })
        .collect();
    app.sessions = Arc::new(rows);
    for _ in 0..3 {
        frame(&mut app, &ctx, vec![]);
    }
    let out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
    let painted = painted_text(&out);
    for i in 0..5 {
        assert!(
            painted.iter().any(|t| t == &format!("s{i}")),
            "the preview must show s{i}"
        );
    }
    assert!(
        !painted.iter().any(|t| t == "s5"),
        "s5 sits past the preview cap"
    );
    let more = painted_text_rects(&out, "\u{25b8} 2 more");
    assert_eq!(more.len(), 1, "the hidden count names what is behind");
    // The count belongs to the project's rows: it starts at the session
    // titles' indent, deeper than the group header it is counted under
    // (author's screenshot: it sat on the header's line and read as part of
    // the header).
    let head = painted_text_rects(&out, "\u{25b8} repo");
    assert_eq!(head.len(), 1, "the group header is painted once");
    assert!(
        more[0].min.x > head[0].min.x + 10.0,
        "the hidden count must sit at the session level, not the header's: \
             {:?} vs {:?}",
        more[0],
        head[0]
    );
    let at = more[0].center();
    out.drop_without_applying_deltas();
    click_at(&mut app, &ctx, at);
    for _ in 0..3 {
        frame(&mut app, &ctx, vec![]);
    }
    let out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
    let painted = painted_text(&out);
    assert!(
        painted.iter().any(|t| t == "s5") && painted.iter().any(|t| t == "s6"),
        "the count button unfolded the group"
    );
    out.drop_without_applying_deltas();
    let _ = std::fs::remove_dir_all(&parent);
}

/// A turn that ended while this window showed another session shows past the
/// preview cap of its folded group: the fold must not hide the answer to
/// "who is alive", which is exactly what the cap would hide.
#[test]
fn an_unviewed_session_shows_past_the_preview_cap() {
    let (mut app, _rx, ctx) = harness();
    let parent = std::env::temp_dir().join(format!("sca-unv-{}", Uuid::new_v4()));
    let repo = parent.join("repo");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    let rows: Vec<SessionRow> = (0..7)
        .map(|i| SessionRow {
            session: Session {
                title: format!("s{i}"),
                cwd: repo.to_string_lossy().into_owned(),
                ..session()
            },
            running: false,
            paused: false,
        })
        .collect();
    let unviewed_id = rows[5].session.id;
    app.sessions = Arc::new(rows);
    app.unviewed.insert(unviewed_id);
    for _ in 0..3 {
        frame(&mut app, &ctx, vec![]);
    }
    let out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
    let painted = painted_text(&out);
    assert!(
        painted.iter().any(|t| t == "s5"),
        "an unviewed session shows past the cap"
    );
    assert!(
        !painted.iter().any(|t| t == "s6"),
        "the cap still hides what nobody waits for"
    );
    assert_eq!(
        painted_text_rects(&out, "\u{25b8} 1 more").len(),
        1,
        "one row hides behind the unviewed one"
    );
    out.drop_without_applying_deltas();
    let _ = std::fs::remove_dir_all(&parent);
}

/// The attention counter: a row that finished a turn, ended in an error or
/// waits for an answer wears "! N" on the panel header and on its group's
/// header, folded away or not; clearing the states clears the counter with
/// them.
#[test]
fn the_attention_counter_names_what_waits() {
    let (mut app, _rx, ctx) = harness();
    let rows: Vec<SessionRow> = (0..3)
        .map(|i| SessionRow {
            session: Session {
                title: format!("w{i}"),
                cwd: ".".into(),
                ..session()
            },
            running: false,
            paused: false,
        })
        .collect();
    app.unviewed.insert(rows[2].session.id);
    app.errors.insert(rows[0].session.id);
    app.ask_waiting.insert(rows[1].session.id, "call-1".into());
    app.sessions = Arc::new(rows);
    for _ in 0..3 {
        frame(&mut app, &ctx, vec![]);
    }
    let out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
    assert!(
        painted_text(&out).iter().any(|t| t == "! 3"),
        "the counter names the sessions that wait"
    );
    out.drop_without_applying_deltas();
    app.errors.clear();
    app.ask_waiting.clear();
    app.unviewed.clear();
    for _ in 0..3 {
        frame(&mut app, &ctx, vec![]);
    }
    let out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
    assert!(
        !painted_text(&out).iter().any(|t| t == "! 3"),
        "clearing the states clears the counter"
    );
    out.drop_without_applying_deltas();
}

/// The colours of the GEOMETRY painted in the badge column (the panel's left
/// edge): what `check_glyph`/`warn_glyph` paint, and nothing a text badge or
/// the header's counter is — those are `Shape::Text`, and the spinner only
/// exists on a running row, which these tests do not set.
fn mark_colors(out: &egui::FullOutput) -> Vec<Color32> {
    use egui::epaint::ColorMode;
    let mut out_v = Vec::new();
    for cs in &out.shapes {
        let (x, color) = match &cs.shape {
            egui::Shape::Path(p) => (
                p.points.iter().map(|pt| pt.x).fold(f32::MAX, f32::min),
                match &p.stroke.color {
                    ColorMode::Solid(c) => Some(*c),
                    ColorMode::UV(_) => None,
                },
            ),
            egui::Shape::LineSegment { points, stroke } => (
                points.iter().map(|pt| pt.x).fold(f32::MAX, f32::min),
                Some(stroke.color),
            ),
            egui::Shape::Circle(c) => (c.center.x, Some(c.fill)),
            _ => continue,
        };
        if x < 60.0
            && let Some(c) = color
        {
            out_v.push(c);
        }
    }
    out_v
}

/// The bounding box `(min_x, max_x, min_y, max_y)` of the geometry painted in
/// the badge column that carries `color` — what the square-inscribed glyphs
/// must fit inside, and what a stretched one overflows.
fn mark_bbox(out: &egui::FullOutput, color: Color32) -> Option<(f32, f32, f32, f32)> {
    use egui::epaint::ColorMode;
    let mut bb: Option<(f32, f32, f32, f32)> = None;
    for cs in &out.shapes {
        let (pts, hit) = match &cs.shape {
            egui::Shape::Path(p) => (
                p.points.clone(),
                matches!(&p.stroke.color, ColorMode::Solid(c) if *c == color),
            ),
            egui::Shape::LineSegment { points, stroke } => (points.to_vec(), stroke.color == color),
            egui::Shape::Circle(c) if c.fill == color => (
                vec![
                    egui::pos2(c.center.x - c.radius, c.center.y - c.radius),
                    egui::pos2(c.center.x + c.radius, c.center.y + c.radius),
                ],
                true,
            ),
            _ => continue,
        };
        if !hit {
            continue;
        }
        for pt in pts {
            if pt.x >= 60.0 {
                continue;
            }
            bb = Some(match bb {
                None => (pt.x, pt.x, pt.y, pt.y),
                Some((x0, x1, y0, y1)) => (x0.min(pt.x), x1.max(pt.x), y0.min(pt.y), y1.max(pt.y)),
            });
        }
    }
    bb
}

/// One bus event folded through the reply pump, the way a worker's answer
/// arrives: the same shape `ask.rs` pushes its events with.
fn push_event(app: &mut App, ctx: &Context, sid: Uuid, payload: AgentEvent) {
    let (mtx, mrx) = crossbeam_channel::unbounded::<UiMsg>();
    mtx.send(UiMsg::Event(ev(sid, payload))).unwrap();
    drop(mtx);
    app.msg_rx_replace(&mrx);
    frame(app, ctx, vec![]);
}

/// The done mark: a session whose turn ended while another was on screen wears
/// a ✔ in the badge column, and opening the session retires it — the same life
/// as the bold title. The error row wears ⚠ instead, the warning outranking the
/// check, and opening retires that one too.
#[test]
fn the_done_and_error_marks_wear_icons_until_opened() {
    let (mut app, _rx, ctx) = harness();
    let (done_id, err_id) = (Uuid::new_v4(), Uuid::new_v4());
    app.sessions = Arc::new(vec![
        SessionRow {
            session: Session {
                id: done_id,
                title: "done".into(),
                ..session()
            },
            running: false,
            paused: false,
        },
        SessionRow {
            session: Session {
                id: err_id,
                title: "errored".into(),
                ..session()
            },
            running: false,
            paused: false,
        },
    ]);
    app.unviewed.insert(done_id);
    app.unviewed.insert(err_id);
    app.errors.insert(err_id);
    open_the_group_of(&mut app, ".");
    for _ in 0..3 {
        frame(&mut app, &ctx, vec![]);
    }
    let out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
    let colors = mark_colors(&out);
    let (done_bb, warn_bb) = (mark_bbox(&out, DONE_GREEN), mark_bbox(&out, WARN_AMBER));
    out.drop_without_applying_deltas();
    assert_eq!(
        colors.iter().filter(|c| **c == DONE_GREEN).count(),
        1,
        "exactly one ✔: the finished row's, and NOT the error row's"
    );
    assert!(
        colors.contains(&WARN_AMBER),
        "the error row wears the ⚠: {colors:?}"
    );
    // The glyphs fit the SQUARE inscribed in the badge (18 wide, 13 tall):
    // stretched across the column they came back wide and flat (the author's
    // screenshot, 2026-12-15).
    for (what, bb) in [("✔", done_bb), ("⚠", warn_bb)] {
        let (x0, x1, y0, y1) = bb.expect("the mark was never painted");
        assert!(
            x1 - x0 <= 13.5 && y1 - y0 <= 13.5,
            "the {what} is stretched to {:.1}x{:.1}: the badge is 18x13 and the glyph \
             must fit the square inscribed in it",
            x1 - x0,
            y1 - y0
        );
    }

    // Opening the errored session reads it: its warning retires, and the
    // other row's check stays.
    open_session(&mut app, &ctx, err_id, vec![], false);
    for _ in 0..3 {
        frame(&mut app, &ctx, vec![]);
    }
    let out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
    let colors = mark_colors(&out);
    out.drop_without_applying_deltas();
    assert!(
        !colors.contains(&WARN_AMBER),
        "opening the session retires the warning: {colors:?}"
    );
    assert_eq!(
        colors.iter().filter(|c| **c == DONE_GREEN).count(),
        1,
        "the other row keeps its check"
    );
}

/// What a turn ending owes the list. The ✔ (`unviewed`) is an out-of-window
/// signal: it marks a session whose turn ended while ANOTHER was on screen, and
/// a turn ending in the session on screen owes it nothing (it is being read as
/// it ends). The ⚠ (`errors`) is different — it marks the row wherever the
/// error ended, the session on screen included, because an error is a state of
/// the session, not a "you missed this" nudge. A later clean turn retires an
/// older error. And a turn that died before any answer arrived emits `Error`,
/// not `TurnEnd` — the same mark.
#[test]
fn a_turn_end_marks_the_row_with_what_the_last_turn_did() {
    let (mut app, _rx, ctx) = harness();
    let (a_sid, b_sid) = (Uuid::new_v4(), Uuid::new_v4());
    open_session(&mut app, &ctx, a_sid, vec![], false);
    open_session(&mut app, &ctx, b_sid, vec![], false);
    let end = |reason| AgentEvent::TurnEnd {
        stop_reason: reason,
        usage: Usage::default(),
    };

    // a_sid is NOT on screen (b_sid is the active one).
    push_event(&mut app, &ctx, a_sid, end(StopReason::Error));
    assert!(app.unviewed.contains(&a_sid), "the row is marked");
    assert!(app.errors.contains(&a_sid), "an error ending is the ⚠");

    push_event(&mut app, &ctx, a_sid, end(StopReason::Stop));
    assert!(app.unviewed.contains(&a_sid), "the ✔ stays");
    assert!(
        !app.errors.contains(&a_sid),
        "a clean turn retires an older error"
    );

    // b_sid IS on screen. Its error still marks the row — the ⚠ is a state of
    // the session, not a nudge for a turn nobody saw — but owes no ✔.
    push_event(&mut app, &ctx, b_sid, end(StopReason::Error));
    assert!(
        !app.unviewed.contains(&b_sid),
        "a turn ending in the session on screen owes no ✔"
    );
    assert!(
        app.errors.contains(&b_sid),
        "the ⚠ lands wherever the error ended, on screen included"
    );

    // The ending that carries no TurnEnd at all: a turn that died before any
    // answer arrived (a provider that refused) bails out of the loop to
    // `run_turn`, which emits `Error` — measured 2026-12-15 on a dead provider,
    // where the list wore nothing because it listened for a TurnEnd that never
    // came.
    push_event(
        &mut app,
        &ctx,
        a_sid,
        AgentEvent::Error {
            message: "the provider request failed before any answer arrived".into(),
        },
    );
    assert!(
        app.errors.contains(&a_sid),
        "an error with no TurnEnd behind it marks the row the same way"
    );
}

/// The held turn's badge: a paused row wears the pause mark — the two bars of
/// `pause_glyph` — where a spinner would be, so the list does not claim work is
/// moving while the turn is parked.
#[test]
fn a_paused_row_wears_the_pause_mark() {
    let (mut app, _rx, ctx) = harness();
    app.sessions = Arc::new(vec![SessionRow {
        session: session(),
        running: true,
        paused: true,
    }]);
    open_the_group_of(&mut app, ".");
    for _ in 0..3 {
        frame(&mut app, &ctx, vec![]);
    }
    let out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
    let weak = ctx.global_style().visuals.weak_text_color();
    let bars = out
        .shapes
        .iter()
        .filter(|cs| match &cs.shape {
            egui::Shape::Rect(r) => r.fill == weak && r.rect.width() < 24.0 && r.rect.min.x < 60.0,
            _ => false,
        })
        .count();
    out.drop_without_applying_deltas();
    assert_eq!(
        bars, 2,
        "the held row wears the two-bar pause mark, got {bars} rects"
    );
}
