//! The review tab: two viewers of one diff, each with its own scroll, and
//! the wheel that keeps them on the same line.
use super::*;

/// One file, two viewers — and the painted truth about each half: a shared
/// line is at the SAME height in both halves even when the copies differ in
/// length above it (aligning by line NUMBER, how this was built first, put
/// `aaa` one row lower in the half that had an insertion above it), its code
/// is LEFT-aligned in its own column (the row grid this replaced placed lines
/// with `Ui::put`, which centers, and a file came out looking like a
/// two-column table), it numbers its own copy, it clips what does not fit
/// inside itself rather than wrapping it or pushing the other half over, a
/// changed line is tinted only on the side that has it, and the line the other
/// side does not have faces a void band instead of somebody's text.
#[test]
fn the_review_tab_opens_two_viewers_each_with_its_own_scroll() {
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
    let span = |t: &str| {
        vec![crate::highlight::Span {
            text: t.into(),
            color: Color32::PLACEHOLDER,
        }]
    };
    let wide = "x".repeat(400);
    let a = app.active.as_mut().unwrap();
    a.tabs.push(CenterTab::Changes(ChangesView {
        path: "a.txt".into(),
        cmp: harness_core::git::Comparison::Working {
            from: "abcd1234ef".into(),
        },
        loading: false,
        note: None,
        // The same two texts on both sides, so each appears twice — once per
        // half — and the tail/head that only one copy has tells them apart.
        left: vec![span("aaa"), span("bb"), span("gone")],
        right: vec![span(&wide), span("aaa"), span("bb")],
        // The grid a worker would hand over for exactly this pair of copies:
        // the inserted head and the deleted tail each own a row of their own,
        // and the two shared lines sit in the rows both sides have.
        rows: vec![
            ar(None, Some(0), true),
            ar(Some(0), Some(1), false),
            ar(Some(1), Some(2), false),
            ar(Some(2), None, true),
        ],
        // Every row is inside a hunk's own context, so nothing folds away.
        open: Vec::new(),
        dark: false,
    }));
    a.tab_ix = a.tabs.len() - 1;
    let out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));

    // (where painted, what it says, the background of each of its styles, and
    // the clip it was painted under — the half that hides the rest of it).
    let painted: Vec<(egui::Rect, String, Vec<Color32>, egui::Rect)> = out
        .shapes
        .iter()
        .filter_map(|cs| match &cs.shape {
            egui::Shape::Text(ts) => Some((
                egui::Rect::from_min_size(ts.pos, ts.galley.size()),
                ts.galley.text().to_string(),
                ts.galley
                    .job
                    .sections
                    .iter()
                    .map(|s| s.format.background)
                    .collect(),
                cs.clip_rect,
            )),
            _ => None,
        })
        .filter(|(_, t, _, _)| {
            // The void bands are of interest too, so their dot is a needle.
            ["  aaa", "  bb", "gone"].iter().any(|n| t.contains(n))
                || t.contains(&wide)
                || t.contains('·')
        })
        .collect();
    let dump: Vec<&str> = painted.iter().map(|(_, t, _, _)| t.as_str()).collect();
    out.drop_without_applying_deltas();
    let at = |needle: &str| -> Vec<(usize, f32)> {
        let mut hits: Vec<(usize, f32)> = painted
            .iter()
            .enumerate()
            .filter(|(_, (_, t, _, _))| t.contains(needle))
            .map(|(i, (r, _, _, _))| (i, r.min.x))
            .collect();
        hits.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap());
        hits
    };

    // Both copies are on screen, left one left of the right one.
    assert_eq!(
        at("  aaa").len(),
        2,
        "`aaa` belongs to both copies: {dump:?}"
    );
    assert_eq!(at("  bb").len(), 2, "`bb` too: {dump:?}");
    assert_eq!(
        at("gone").len(),
        1,
        "the deleted tail exists in one copy only"
    );
    assert_eq!(
        at(&wide).len(),
        1,
        "the inserted head exists in one copy only"
    );
    assert!(
        at("gone")[0].1 < at(&wide)[0].1,
        "the base copy is the left half"
    );
    assert!(
        at("  aaa")[0].1 < at("  aaa")[1].1,
        "the shared line is painted in both halves"
    );

    // Left-aligned, not centered: a 2-char line and a 3-char line in the same
    // half start at the SAME x. Centered, the short one would sit right of it.
    let (l_edge, r_edge) = (at("gone")[0].1, at(&wide)[0].1);
    for needle in ["  aaa", "  bb"] {
        let (left_ix, left_x) = at(needle)[0];
        let (right_ix, right_x) = at(needle)[1];
        let _ = left_ix;
        let tol = 0.5;
        assert!(
            (left_x - l_edge).abs() < tol,
            "`{needle}` in the left half must start where that half starts: {left_x} vs {l_edge}"
        );
        assert!(
            (right_x - r_edge).abs() < tol,
            "`{needle}` in the right half must start where that half starts: {right_x} vs {r_edge}"
        );
        let _ = right_ix;
    }

    // Each half numbers its own copy: the deleted tail is line 3 of the base,
    // the wide head is line 1 of the working copy, and the gutter carries the
    // sign git gave them.
    let text = |i: usize| painted[i].1.clone();
    assert!(
        text(at("gone")[0].0).starts_with("    3 - "),
        "{}",
        text(at("gone")[0].0)
    );
    assert!(
        text(at(&wide)[0].0).starts_with("    1 + "),
        "{}",
        text(at(&wide)[0].0)
    );
    assert!(
        text(at("  aaa")[0].0).starts_with("    1   "),
        "{}",
        text(at("aaa")[0].0)
    );

    // THE alignment, which is the point of the whole shape: a shared line sits
    // at the SAME height in both halves even though the right copy has a line
    // inserted above it and the left one has a line deleted below it. Aligned
    // by line NUMBER — how this was built first — `aaa` sat one row lower in
    // the right half than in the left, and everything below drifted too.
    let at_y = |needle: &str| -> Vec<f32> {
        let mut ys: Vec<f32> = painted
            .iter()
            .filter(|(_, t, _, _)| t.contains(needle))
            .map(|(r, _, _, _)| r.min.y)
            .collect();
        ys.sort_by(|a, b| a.partial_cmp(b).unwrap());
        ys
    };
    for needle in ["  aaa", "  bb"] {
        let ys = at_y(needle);
        assert_eq!(ys.len(), 2, "`{needle}` belongs to both copies: {dump:?}");
        assert!(
            (ys[0] - ys[1]).abs() < 0.5,
            "`{needle}` must face itself across the divider: {ys:?}"
        );
    }

    // The line a copy does not have faces a VOID on the other side: a neutral
    // band with a dot at the same height as the text it stands opposite. A
    // blank there would read as an empty line the file does have.
    let void_bg = Color32::from_rgba_unmultiplied(128, 128, 128, 22);
    let void_y: Vec<f32> = painted
        .iter()
        .filter(|(_, t, bgs, _)| t.contains('·') && bgs.contains(&void_bg))
        .map(|(r, _, _, _)| r.min.y)
        .collect();
    assert_eq!(
        void_y.len(),
        2,
        "one void per side, for the head and the tail: {dump:?}"
    );
    assert!(
        void_y.iter().any(|y| (y - at_y(&wide)[0]).abs() < 0.5),
        "the left void sits opposite the inserted head: {void_y:?}"
    );
    assert!(
        void_y.iter().any(|y| (y - at_y("gone")[0]).abs() < 0.5),
        "the right void sits opposite the deleted tail: {void_y:?}"
    );

    // Change highlight: tint behind the changed line's own spans, on the side
    // that changed, and nothing behind an unchanged one.
    let red = Color32::from_rgba_unmultiplied(248, 81, 73, 40);
    let green = Color32::from_rgba_unmultiplied(63, 185, 80, 40);
    let bgs = |i: usize| painted[i].2.clone();
    assert!(
        bgs(at("gone")[0].0).iter().all(|c| *c == red) && !bgs(at("gone")[0].0).is_empty(),
        "a removed line is tinted red across its own line"
    );
    assert!(
        bgs(at(&wide)[0].0).iter().all(|c| *c == green),
        "an added line green"
    );
    assert!(
        bgs(at("  aaa")[0].0)
            .iter()
            .all(|c| *c == Color32::TRANSPARENT),
        "and a context line is not tinted at all"
    );

    // The wide line does not fit its half: it is CLIPPED there, which is what
    // makes that half's horizontal scrollbar the way to the rest of it. The
    // two halves clip to different rects, so each scrolls on its own.
    let (wr, _, _, wclip) = &painted[at(&wide)[0].0];
    assert!(
        wr.max.x > wclip.max.x,
        "the wide line must run past its half: {wr:?} {wclip:?}"
    );
    assert!(
        wclip.width() < wr.width(),
        "and the half is narrower than the line"
    );
    let lclip = painted[at("gone")[0].0].3;
    assert!(
        lclip.max.x <= wclip.min.x,
        "each half clips inside itself: {lclip:?} {wclip:?}"
    );
}

/// What the halves DO share: the vertical offset. A diff is read across, so
/// the line facing `line 042` has to be `line 042`; two scroll areas drifting
/// apart vertically stop being a comparison. The half under the pointer leads,
/// so wheeling over either one moves both — and the other half has to arrive
/// at the same line, not merely head there.
#[test]
fn wheeling_one_half_takes_the_other_to_the_same_line() {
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
    let span = |n: usize| {
        vec![crate::highlight::Span {
            text: format!("line {n:03}"),
            color: Color32::PLACEHOLDER,
        }]
    };
    let body: Vec<crate::highlight::Line> = (0..200).map(span).collect();
    let a = app.active.as_mut().unwrap();
    a.tabs.push(CenterTab::Changes(ChangesView {
        path: "a.txt".into(),
        cmp: harness_core::git::Comparison::Working {
            from: "abcd1234ef".into(),
        },
        loading: false,
        note: None,
        left: body.clone(),
        right: body,
        // Two identical copies: every row is a pair, no voids anywhere.
        rows: (0..200).map(|i| ar(Some(i), Some(i), false)).collect(),
        // The whole file revealed: with nothing changed in it the view folds
        // everything away, and a scroll test needs lines to scroll through.
        open: vec![(0, 200)],
        dark: false,
    }));
    a.tab_ix = a.tabs.len() - 1;

    // Where the LEFT half is, so the wheel can be aimed at one half only.
    let out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
    let left = out
        .shapes
        .iter()
        .filter_map(|cs| match &cs.shape {
            egui::Shape::Text(ts) if ts.galley.text().contains("line 000") => Some(cs.clip_rect),
            _ => None,
        })
        .min_by(|a, b| a.min.x.total_cmp(&b.min.x))
        .expect("both copies paint their first line");
    out.drop_without_applying_deltas();

    for _ in 0..3 {
        frame(
            &mut app,
            &ctx,
            vec![
                Event::PointerMoved(left.center()),
                Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Line,
                    delta: egui::vec2(0.0, -3.0),
                    phase: egui::TouchPhase::Move,
                    source: egui::MouseWheelSource::Wheel,
                    modifiers: Modifiers::default(),
                },
            ],
        );
    }
    // Kinetic scrolling keeps decaying after the wheel stops, and the claim is
    // about where the two halves END UP: render until both have stopped.
    for _ in 0..40 {
        frame(&mut app, &ctx, vec![]);
    }
    let out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
    // Where one given line is painted in each half, by which side of the
    // divider its glyph landed on.
    let at = |needle: &str| -> (Option<f32>, Option<f32>) {
        let mut y = [None; 2];
        for cs in &out.shapes {
            if let egui::Shape::Text(ts) = &cs.shape
                && ts.galley.text().contains(needle)
            {
                y[usize::from(ts.pos.x > left.max.x)] = Some(ts.pos.y);
            }
        }
        (y[0], y[1])
    };
    let line0 = at("line 000");
    let line42 = at("line 042");
    let line43 = at("line 043");
    out.drop_without_applying_deltas();
    assert!(
        line0.0.is_none() && line0.1.is_none(),
        "the wheel must have scrolled the halves off their first line: {line0:?}"
    );
    // The claim, stated as a reader states it: the line that FACES a line
    // across the divider is the same line. Not "both scrolled by the same
    // amount", which a reader cannot check, but this, which they can.
    let face = |needle: &str, y: (Option<f32>, Option<f32>)| {
        let (l, r) = match y {
            (Some(l), Some(r)) => (l, r),
            _ => panic!("`{needle}` should be readable in both halves: {y:?}"),
        };
        assert!(
            (l - r).abs() < 1.0,
            "`{needle}` must face itself, not sit {l} vs {r}"
        );
    };
    face("line 042", line42);
    face("line 043", line43);
}
