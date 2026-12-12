//! The per-message copy button: the whole message, as plain text or as the
//! message's own markdown, off one menu.

use super::*;
use egui::{Context, Event, PointerButton, RawInput};

fn press(pos: egui::Pos2, pressed: bool) -> Event {
    Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    }
}

/// The visual rect of one painted text run, same match as the selection
/// tests use: a galley whose text equals the needle.
fn rect_of(out: &egui::FullOutput, needle: &str) -> Option<egui::Rect> {
    out.shapes.iter().find_map(|cs| match &cs.shape {
        egui::Shape::Text(ts) if ts.galley.text() == needle => {
            Some(egui::Rect::from_min_size(ts.pos, ts.galley.size()))
        }
        _ => None,
    })
}

fn pass(
    app: &mut App,
    ctx: &Context,
    events: Vec<Event>,
    needle: Option<&str>,
) -> (Vec<egui::OutputCommand>, Option<egui::Rect>) {
    let out = ctx.run_ui(
        RawInput {
            events,
            ..Default::default()
        },
        |ui| app.render(ui),
    );
    let cmds = out.platform_output.commands.clone();
    let rect = needle.and_then(|n| rect_of(&out, n));
    out.drop_without_applying_deltas();
    (cmds, rect)
}

fn copied_text(cmds: &[egui::OutputCommand]) -> Option<String> {
    cmds.iter().find_map(|c| match c {
        egui::OutputCommand::CopyText(t) => Some(t.clone()),
        _ => None,
    })
}

#[test]
fn the_copy_button_offers_plain_text_and_markdown() {
    let src = "pre\n```rust\nfn x() {}\n```\n**bold** `code` [link](http://u)\n";
    let (mut app, _rx, ctx) = harness();
    crate::app::theme::setup_fonts(&ctx);
    let sid = Uuid::new_v4();
    app.active = Some(Active::new(ActiveInit {
        session: Session {
            id: sid,
            ..session()
        },
        msgs: vec![RenderMsg::new(Who::Assistant, src.to_string())],
        running: false,
        retry: false,
    }));
    // The button rect from a settled frame.
    pass(&mut app, &ctx, vec![], None);
    let btn = app
        .active
        .as_ref()
        .unwrap()
        .copy_rects
        .last()
        .map(|(_, r)| *r)
        .expect("the copy button is drawn");

    // Plain flavour: click the button, click the menu item.
    pass(
        &mut app,
        &ctx,
        vec![press(btn.center(), true), press(btn.center(), false)],
        None,
    );
    let item = pass(&mut app, &ctx, vec![], Some("as plain text")).1;
    let item = item.expect("the menu is open with the plain item");
    let (cmds, _) = pass(
        &mut app,
        &ctx,
        vec![press(item.center(), true), press(item.center(), false)],
        None,
    );
    assert_eq!(
        copied_text(&cmds).as_deref(),
        Some("pre\nfn x() {}\nbold code link\n"),
        "the plain flavour must drop fences, hashes, emphasis and link targets"
    );

    // Markdown flavour: the message's own source, byte for byte.
    pass(&mut app, &ctx, vec![], None);
    let btn = app
        .active
        .as_ref()
        .unwrap()
        .copy_rects
        .last()
        .map(|(_, r)| *r)
        .expect("the button again");
    pass(
        &mut app,
        &ctx,
        vec![press(btn.center(), true), press(btn.center(), false)],
        None,
    );
    let item = pass(&mut app, &ctx, vec![], Some("as markdown")).1;
    let item = item.expect("the menu is open with the markdown item");
    let (cmds, _) = pass(
        &mut app,
        &ctx,
        vec![press(item.center(), true), press(item.center(), false)],
        None,
    );
    assert_eq!(
        copied_text(&cmds).as_deref(),
        Some(src),
        "the markdown flavour must be the source unchanged"
    );
}
