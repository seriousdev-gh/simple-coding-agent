//! Clickable file mentions end to end: the scan turns a mention of a file
//! that exists into a link, the link is painted in the mention colour, and a
//! click on it opens the file in a tab — at the line the mention named.

use super::*;

/// Removes its directory when dropped, so a failing assert does not leave the
/// temp dir behind either.
struct TmpDir(std::path::PathBuf);
impl Drop for TmpDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// An app with one session whose cwd holds `src/app.rs`, and one assistant
/// message carrying `text`.
fn mentioning_app(
    text: &str,
) -> (
    TmpDir,
    App,
    tokio::sync::mpsc::UnboundedReceiver<UiCmd>,
    Context,
) {
    let dir = std::env::temp_dir().join(format!("sca-mention-{}", Uuid::new_v4()));
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("src").join("app.rs"), "one\ntwo\nthree\n").unwrap();
    let (mut app, cmd_rx, ctx) = harness();
    let sid = Uuid::new_v4();
    app.active = Some(Active::new(ActiveInit {
        session: Session {
            id: sid,
            cwd: dir.display().to_string(),
            ..session()
        },
        msgs: vec![RenderMsg::new(Who::Assistant, text)],
        running: false,
        retry: false,
    }));
    (TmpDir(dir), app, cmd_rx, ctx)
}

/// The rect of the painted mention link, from a settled frame.
fn mention_rect(app: &mut App, ctx: &Context, needle: &str) -> egui::Pos2 {
    let out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
    let rects = painted_text_rects(&out, needle);
    out.drop_without_applying_deltas();
    assert!(
        !rects.is_empty(),
        "no link painted for {needle:?} — the mention was not picked up"
    );
    rects[0].center()
}

/// The background colours carried by the painted galleys containing `needle`
/// — the flash wears its tint as a text-run background, the way the changes
/// view's bands do.
fn painted_backgrounds(out: &egui::FullOutput, needle: &str) -> Vec<Color32> {
    out.shapes
        .iter()
        .filter_map(|cs| match &cs.shape {
            egui::Shape::Text(ts) if ts.galley.text().contains(needle) => {
                Some(ts.galley.job.sections.iter().map(|s| s.format.background))
            }
            _ => None,
        })
        .flatten()
        .collect()
}

#[test]
fn a_mention_click_opens_the_file_at_the_line() {
    let (_guard, mut app, mut cmd_rx, ctx) =
        mentioning_app("fixed it in src/app.rs:2 — take a look");
    settle_tabs(&mut app, &ctx);
    let at = mention_rect(&mut app, &ctx, "src/app.rs:2");
    click_at(&mut app, &ctx, at);
    let a = app.active.as_ref().unwrap();
    assert_eq!(a.tabs.len(), 2, "the chat and the file tab");
    match &a.tabs[1] {
        CenterTab::File(f) => {
            assert_eq!(f.path, "src/app.rs");
            assert_eq!(f.goto, Some(2), "the tab must land on the line");
            assert!(f.loading, "the content is still on its way");
        }
        _ => panic!("expected a file tab, got another tab"),
    }
    let mut asked = false;
    while let Ok(c) = cmd_rx.try_recv() {
        asked |= matches!(c, UiCmd::FileContent { path, .. } if path == "src/app.rs");
    }
    assert!(asked, "the worker must be asked for the file's content");
}

#[test]
fn a_mention_is_painted_in_the_mention_colour() {
    let (_guard, mut app, _cmd_rx, ctx) = mentioning_app("see src/app.rs");
    frame(&mut app, &ctx, vec![]);
    let out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
    let colors = painted_colors(&out);
    out.drop_without_applying_deltas();
    let mention = colors.iter().find(|(t, _)| t == "src/app.rs");
    assert_eq!(
        mention.map(|(_, c)| *c),
        Some(FILE_LINK_COLOR),
        "the mention must wear the mention colour, not the theme's link blue: {colors:?}"
    );
}

#[test]
fn a_mention_of_an_open_tab_focuses_it_and_jumps_to_the_line() {
    let (_guard, mut app, mut cmd_rx, ctx) = mentioning_app("see src/app.rs:2");
    {
        let a = app.active.as_mut().unwrap();
        a.open_file("src/app.rs".into(), None, false, &mut |_| {});
        // The chat is what carries the mention; put it back on screen.
        a.tab_ix = 0;
    }
    settle_tabs(&mut app, &ctx);
    let at = mention_rect(&mut app, &ctx, "src/app.rs:2");
    click_at(&mut app, &ctx, at);
    let a = app.active.as_ref().unwrap();
    assert_eq!(a.tabs.len(), 2, "no duplicate tab");
    match &a.tabs[1] {
        CenterTab::File(f) => {
            assert_eq!(f.goto, Some(2), "the click moves the open tab to the line");
        }
        _ => panic!("expected a file tab, got another tab"),
    }
    let mut fetched = false;
    while let Ok(c) = cmd_rx.try_recv() {
        fetched |= matches!(c, UiCmd::FileContent { .. });
    }
    assert!(
        !fetched,
        "a tab that already holds the file is not fetched twice"
    );
}

/// The `:line` half of the feature, on the viewer side: a tab with a `goto`
/// centres on that line the first frame it can paint, and the `goto` is then
/// consumed — the scroll after that frame is the reader's own.
#[test]
fn a_goto_line_centers_the_file_tab_on_it_and_is_consumed() {
    let (mut app, _cmd_rx, ctx) = harness();
    let sid = Uuid::new_v4();
    let a = app.active.get_or_insert_with(|| {
        Active::new(ActiveInit {
            session: Session {
                id: sid,
                ..session()
            },
            msgs: vec![],
            running: false,
            retry: false,
        })
    });
    a.tabs.push(CenterTab::File(FileTab {
        path: "big.rs".into(),
        loading: false,
        lines: (1..=200)
            .map(|n| {
                vec![crate::highlight::Span {
                    text: format!("line {n}"),
                    color: Color32::PLACEHOLDER,
                }]
            })
            .collect(),
        status: None,
        dark: false,
        goto: Some(100),
        flash: None,
    }));
    a.tab_ix = 1;
    // One frame is enough: the tab is not loading, so the very first paint
    // carries the offset, the flash band, and consumes the `goto`.
    let out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
    let painted = painted_text(&out);
    out.drop_without_applying_deltas();
    assert!(
        painted.iter().any(|t| t.contains("  100  line 100")),
        "line 100 is not on screen: {}",
        painted.len()
    );
    assert!(
        !painted.iter().any(|t| t.contains("    1  line 1")),
        "the view did not scroll: line 1 is still painted"
    );
    match &app.active.as_ref().unwrap().tabs[1] {
        CenterTab::File(f) => {
            assert_eq!(f.goto, None, "the goto is consumed");
            assert!(
                f.flash.is_some_and(|(line, _)| line == 100),
                "the jump must leave a flash on the line it landed on: {:?}",
                f.flash
            );
        }
        _ => panic!("expected a file tab, got another tab"),
    }
    // The flash is painted on the landed line and ONLY there: the band is a
    // text-run background, so it is read off the galleys themselves.
    let out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
    let peak = super::super::center::flash_color(0.0).unwrap();
    let landed = painted_backgrounds(&out, "  100  line 100");
    let neighbour = painted_backgrounds(&out, "  99  line 99");
    out.drop_without_applying_deltas();
    assert!(
        !landed.is_empty() && landed.iter().all(|c| *c == peak),
        "the landed line does not wear the flash tint: {landed:?}"
    );
    assert!(
        neighbour.iter().all(|c| *c == Color32::TRANSPARENT),
        "a line that was not jumped to must not flash: {neighbour:?}"
    );
}
