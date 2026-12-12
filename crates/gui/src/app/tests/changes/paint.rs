//! What the ceilings do to the picture: a long file that arrives as hunks,
//! a copy too big to paint, and the tab whose copies never came back.
use super::*;

/// The claim this whole view exists for: a long file opens as its HUNKS, not
/// as a file. One changed line among two hundred paints that line, five lines
/// of context on each side, and one strip naming what is hidden — and its
/// "10 lines below" click reveals exactly ten more.
#[test]
fn a_long_file_opens_as_its_hunks_and_a_fold_reveals_ten_at_a_time() {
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
    let body: Vec<crate::highlight::Line> = (0..201).map(span).collect();
    {
        let a = app.active.as_mut().unwrap();
        a.tabs.push(CenterTab::Changes(ChangesView {
            path: "a.txt".into(),
            cmp: harness_core::git::Comparison::Working {
                from: "HEAD".into(),
            },
            loading: false,
            note: None,
            left: body.clone(),
            right: body,
            // Two hundred unchanged lines and one changed one — what a
            // one-line fix looks like before any folding exists.
            rows: (0..201).map(|i| ar(Some(i), Some(i), i == 100)).collect(),
            open: Vec::new(),
            dark: false,
        }));
        a.tab_ix = a.tabs.len() - 1;
    }
    let shown = |app: &mut App| -> Vec<String> {
        let out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
        let t = painted_text(&out);
        out.drop_without_applying_deltas();
        t
    };
    // Both halves paint a strip per fold, so one label is painted four times:
    // the lowest one is the fold UNDER the change, which is the fold this click
    // is supposed to open.
    let button_at = |app: &mut App, label: &str| -> Option<egui::Pos2> {
        let out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
        let mut found: Vec<egui::Pos2> = out
            .shapes
            .iter()
            .filter_map(|cs| match &cs.shape {
                egui::Shape::Text(ts) if ts.galley.text() == label => {
                    Some(egui::Rect::from_min_size(ts.pos, ts.galley.size()).center())
                }
                _ => None,
            })
            .collect();
        out.drop_without_applying_deltas();
        found.sort_by(|a, b| a.y.total_cmp(&b.y));
        found.last().copied()
    };
    for _ in 0..3 {
        frame(&mut app, &ctx, vec![]);
    }
    let texts = shown(&mut app);
    let has = |needle: &str| texts.iter().any(|t| t.contains(needle));
    assert!(has("line 100"), "the change itself is painted: {texts:?}");
    assert!(
        has("line 095") && has("line 105"),
        "five unchanged lines of context on each side: {texts:?}"
    );
    assert!(
        !has("line 094") && !has("line 106"),
        "and not one line more: {texts:?}"
    );
    assert!(
        !has("line 000"),
        "the top of a 201-line file is nobody's default: {texts:?}"
    );
    assert!(
        has("… 95 unchanged lines"),
        "a strip names what it hides: {texts:?}"
    );
    let at = button_at(&mut app, "⌄ 10 lines below").expect("a fold strip offers its two buttons");
    click_at(&mut app, &ctx, at);
    for _ in 0..3 {
        frame(&mut app, &ctx, vec![]);
    }
    let texts = shown(&mut app);
    let has = |needle: &str| texts.iter().any(|t| t.contains(needle));
    assert!(
        has("line 106") && has("line 115"),
        "ten lines more: {texts:?}"
    );
    assert!(!has("line 116"), "and not eleven: {texts:?}");
    assert!(
        has("… 85 unchanged lines"),
        "the strip shrank by exactly ten: {texts:?}"
    );
    assert!(
        !has("line 000"),
        "the other fold stayed shut on its own: {texts:?}"
    );
}

/// A refused copy and an absent copy used to be the same value on the way in,
/// so the tab said "new file — the left copy does not exist" about
/// `crates/gui/src/app.rs` (648 KB, present on both sides, over the 512 KiB
/// cap the copies had then). One sentence per fact, and the sentence names the
/// cap the code actually applies.
#[test]
fn a_copy_too_big_to_paint_is_not_announced_as_a_missing_side() {
    let why = sides_note(false, true, true, true).expect("a reason for the empty page");
    assert!(why.contains("MiB"), "it names the cap: {why}");
    assert!(
        !why.contains("does not exist"),
        "and does not blame a side that is there: {why}"
    );
    // The facts next door keep their own words.
    assert_eq!(
        sides_note(false, false, true, false).as_deref(),
        Some("new file — the left copy does not exist"),
        "a genuinely new file"
    );
    assert_eq!(
        sides_note(false, false, false, true).as_deref(),
        Some("deleted — the right copy is gone"),
        "a genuinely deleted one"
    );
    assert_eq!(
        sides_note(true, false, false, false).as_deref(),
        Some("nothing to show — binary, over 1 MiB, or identical to the base")
    );
    assert_eq!(
        sides_note(false, false, false, false),
        None,
        "both copies here"
    );
}

/// The empty page itself: git's diff has no size cap, so a file too big to
/// paint still brought a row grid, and the grid painted line numbers and `+`
/// marks facing nothing — which reads as a broken viewer rather than as a
/// refused copy. With no text on either half the tab now says why and stops.
#[test]
fn a_diff_tab_whose_copies_never_arrived_paints_no_gutters() {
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
    let open_view = |app: &mut App, note: Option<String>| {
        let a = app.active.as_mut().unwrap();
        a.tabs.retain(|t| matches!(t, CenterTab::Chat));
        a.tabs.push(CenterTab::Changes(ChangesView {
            path: "big.rs".into(),
            cmp: harness_core::git::Comparison::Working {
                from: "HEAD".into(),
            },
            loading: false,
            note,
            // No copy came back; the rows did, because they are built from
            // git's diff and nothing caps that.
            left: Vec::new(),
            right: Vec::new(),
            rows: (0..201).map(|i| ar(Some(i), Some(i), i == 100)).collect(),
            open: Vec::new(),
            dark: false,
        }));
        a.tab_ix = a.tabs.len() - 1;
    };
    let painted = |app: &mut App| -> Vec<String> {
        for _ in 0..3 {
            frame(app, &ctx, vec![]);
        }
        let out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
        let t = painted_text(&out);
        out.drop_without_applying_deltas();
        t
    };
    open_view(&mut app, sides_note(false, true, true, true));
    let texts = painted(&mut app);
    let has = |needle: &str| texts.iter().any(|t| t.contains(needle));
    assert!(has("a copy is over 1 MiB"), "the tab says why: {texts:?}");
    assert!(
        !has("unchanged lines"),
        "no grid was painted, so no fold strips either: {texts:?}"
    );
    assert!(
        !has("      ·"),
        "and no gutter of voids down an empty page: {texts:?}"
    );
    // The same state with no reason on record still has to say something.
    open_view(&mut app, None);
    let texts = painted(&mut app);
    let has = |needle: &str| texts.iter().any(|t| t.contains(needle));
    assert!(
        has("neither copy came back"),
        "an unexplained empty page is still named: {texts:?}"
    );
}
