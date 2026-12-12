//! Copying a selection out of the chat: the 2026-12-08 report — selecting a
//! code span in the middle of a paragraph copied not the span but the text
//! around it. The chat paints one label per text run (egui_commonmark flushes
//! each `Event::Text`/`Event::Code`), and a run's galley is laid out in flow
//! space — its glyphs sit past the runs before it on the line, and the galley
//! rect spans the whole prefix — so these tests address a run by its glyphs
//! (`run_rect`), never by the prefix rect, and hold the copy to exactly what
//! the gesture selected.

use super::*;

/// The report's shape, verbatim from the session it came out of: a code
/// block, then a bullet whose FIRST line carries two code runs before the
/// prose (`is_layout_byte / is_layout`) and another code run after it
/// (`\n`).
const REPORT: &str = "```rust\nfn is_layout(unit: &[u8], reps: usize) -> bool {\n    reps < LAYOUT_MIN_REPS && unit.iter().all(|&b| b == b' ')\n}\n```\n\
**Что делает этот код:**\n\
Это защита от так называемых «аттракторов декодера»: квантованные модели иногда застревают в цикле и начинают генерировать один и тот же фрагмент десятками тысяч токенов подряд.\n\
- **`find_tail_cycle`** — публичная точка входа: берёт хвост строки (не больше `min_reps * 400` байт) и ищет в нём повторяющийся блок. Работает на уровне байтов, поэтому может разрезать UTF-8-символ пополам.\n\
- **`is_layout_byte` / `is_layout`** — ключевая эвристика: длинные цепочки «служебных» байтов (пробелы, отступы, дефисы, запятые, `\\n` внутри JSON-строки) — это НЕ зацикливание модели, а просто форматирование кода. Такие блоки игнорируются, пока их не станет больше `LAYOUT_MIN_REPS` (64 копий). При этом не-ASCII байты считаются контентом и режутся.\n\
- **`find_tail_cycle_in`** — сам поиск: перебирает длину блока `u` от 3 до 200 байт, проверяет, состоит ли хвост из одинаковых повторов этого блока.\n\
В блоке выше кода есть всё для проверки: doc-комментарии (`///`), обычные комментарии (`//`), сигнатуры функций с `Option`/`&str`.";

fn active_with_report() -> (App, tokio::sync::mpsc::UnboundedReceiver<UiCmd>, Context) {
    let (mut app, cmd_rx, ctx) = harness();
    let sid = Uuid::new_v4();
    app.active = Some(Active::new(ActiveInit {
        session: Session {
            id: sid,
            ..session()
        },
        msgs: vec![RenderMsg::new(Who::Assistant, REPORT)],
        running: false,
        retry: false,
    }));
    (app, cmd_rx, ctx)
}

/// The visual rect of ONE painted text run. The run's galley lives in flow
/// space: its glyphs are offset past the runs before it on the line, and the
/// galley rect spans the whole prefix — the run's own rect is where its
/// glyphs are.
fn run_rect(out: &egui::FullOutput, needle: &str) -> Option<egui::Rect> {
    out.shapes.iter().find_map(|cs| match &cs.shape {
        egui::Shape::Text(ts) if ts.galley.text() == needle => {
            let pr = ts.galley.rows.first()?;
            let mut x0 = f32::INFINITY;
            let mut x1 = f32::NEG_INFINITY;
            for g in &pr.row.glyphs {
                x0 = x0.min(g.pos.x);
                x1 = x1.max(g.pos.x + g.advance_width);
            }
            let top = ts.pos + pr.pos.to_vec2();
            Some(egui::Rect::from_min_size(
                top + egui::vec2(x0, 0.0),
                egui::vec2(x1 - x0, ts.galley.size().y),
            ))
        }
        _ => None,
    })
}

/// One frame of the window; returns the clipboard commands and the rect of
/// one painted run.
fn pass(
    app: &mut App,
    ctx: &Context,
    events: Vec<Event>,
    needle: Option<&str>,
) -> (Vec<egui::OutputCommand>, Option<egui::Rect>) {
    let out = ctx.run_ui(raw_input(events), |ui| app.render(ui));
    let cmds = out.platform_output.commands.clone();
    let rect = needle.and_then(|n| run_rect(&out, n));
    out.drop_without_applying_deltas();
    (cmds, rect)
}

/// Pump frames until the run's rect stops changing, then return it. egui
/// sizes a Panel from the PREVIOUS frame's content — tests.rs says it for the
/// composer ("the very first layout is one row short … every rect taken from
/// it is stale"), and the chat feels it harder: on the first frame the panels
/// have not converged, prose is laid out against an unconverged width, and a
/// span measured there sits far from where the next frames paint it (at 2x
/// scaling the drift was 90 pt — a drag aimed at the stale rect selects the
/// paragraph above). A finger can only ever meet the converged layout, so the
/// gesture must be aimed there too.
fn settled_span(app: &mut App, ctx: &Context, needle: &str) -> egui::Rect {
    let mut prev: Option<egui::Rect> = None;
    for _ in 0..30 {
        let (_, rect) = pass(app, ctx, vec![], Some(needle));
        // A run the first frames do not paint yet (the composer's tray is a
        // sizing pass on the first frame) simply does not settle the loop.
        if let Some(r) = rect {
            if prev == Some(r) {
                return r;
            }
            prev = Some(r);
        }
    }
    panic!("the run's rect never settled");
}

fn copied_text(cmds: &[egui::OutputCommand]) -> Option<String> {
    cmds.iter().find_map(|c| match c {
        egui::OutputCommand::CopyText(t) => Some(t.clone()),
        _ => None,
    })
}

fn press(pos: egui::Pos2, pressed: bool) -> Event {
    Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    }
}

/// Press, drag, release — the whole gesture, one frame per input step.
fn drag(app: &mut App, ctx: &Context, from: egui::Pos2, to: egui::Pos2) {
    pass(app, ctx, vec![Event::PointerMoved(from)], None);
    pass(app, ctx, vec![press(from, true)], None);
    pass(
        app,
        ctx,
        vec![Event::PointerMoved(from + (to - from) * 0.5)],
        None,
    );
    pass(app, ctx, vec![Event::PointerMoved(to)], None);
    pass(app, ctx, vec![press(to, false)], None);
    pass(app, ctx, vec![], None);
}

#[test]
fn selecting_a_code_span_copies_exactly_it() {
    let (mut app, _cmd_rx, ctx) = active_with_report();
    let span = settled_span(&mut app, &ctx, "is_layout");

    // Drag across the span — the run that sits AFTER `is_layout_byte / ` on
    // the line — and release inside it.
    let y = span.center().y;
    drag(
        &mut app,
        &ctx,
        egui::pos2(span.min.x + 1.0, y),
        egui::pos2(span.max.x - 1.0, y),
    );

    let (cmds, _) = pass(&mut app, &ctx, vec![Event::Copy], None);
    assert_eq!(
        copied_text(&cmds).as_deref(),
        Some("is_layout"),
        "the copy dragged in text that was not selected"
    );
}

#[test]
fn double_clicking_a_code_span_copies_just_the_word() {
    let (mut app, _cmd_rx, ctx) = active_with_report();
    let center = settled_span(&mut app, &ctx, "is_layout").center();

    // Two clicks at the same point: the second is a double-click, and it
    // selects the word under the pointer — the span itself.
    pass(&mut app, &ctx, vec![Event::PointerMoved(center)], None);
    pass(&mut app, &ctx, vec![press(center, true)], None);
    pass(&mut app, &ctx, vec![press(center, false)], None);
    pass(&mut app, &ctx, vec![press(center, true)], None);
    pass(&mut app, &ctx, vec![press(center, false)], None);
    pass(&mut app, &ctx, vec![], None);

    let (cmds, _) = pass(&mut app, &ctx, vec![Event::Copy], None);
    assert_eq!(
        copied_text(&cmds).as_deref(),
        Some("is_layout"),
        "double-clicking a code span copied more than the word"
    );
}

#[test]
fn a_drag_that_ends_on_the_next_code_token_copies_the_text_between() {
    let (mut app, _cmd_rx, ctx) = active_with_report();
    let from = settled_span(&mut app, &ctx, "is_layout");
    let to = settled_span(&mut app, &ctx, "\\n");

    // From the START of the span to the next code token: the selection
    // covers the prose between them, and the copy must cover exactly that.
    let y = from.center().y;
    drag(&mut app, &ctx, egui::pos2(from.min.x + 1.0, y), to.center());

    let (cmds, _) = pass(&mut app, &ctx, vec![Event::Copy], None);
    let copied = copied_text(&cmds).unwrap_or_default();
    assert!(
        copied.starts_with("is_layout") && copied.contains("ключевая эвристика"),
        "the text between the spans was copied: {copied:?}"
    );
    assert!(
        !copied.contains("внутри"),
        "the copy stopped at the next code token: {copied:?}"
    );
}

#[test]
fn a_fresh_drag_after_a_wide_selection_copies_only_its_own_span() {
    let (mut app, _cmd_rx, ctx) = active_with_report();
    let from = settled_span(&mut app, &ctx, "is_layout");
    let to = settled_span(&mut app, &ctx, "\\n");

    // A wide selection first: the span to the next code token…
    drag(&mut app, &ctx, from.center(), to.center());

    // …then a fresh drag that stays inside the span. The old selection must
    // not leak into the new copy.
    let y = from.center().y;
    drag(
        &mut app,
        &ctx,
        egui::pos2(from.min.x + 1.0, y),
        egui::pos2(from.max.x - 1.0, y),
    );

    let (cmds, _) = pass(&mut app, &ctx, vec![Event::Copy], None);
    assert_eq!(
        copied_text(&cmds).as_deref(),
        Some("is_layout"),
        "the wide selection leaked into the fresh one"
    );
}

#[test]
fn selecting_a_line_of_a_code_block_copies_only_that_line() {
    let (mut app, _cmd_rx, ctx) = harness();
    let sid = Uuid::new_v4();
    app.active = Some(Active::new(ActiveInit {
        session: Session {
            id: sid,
            ..session()
        },
        msgs: vec![RenderMsg::new(
            Who::Assistant,
            "```rust\nfn first_line() {}\nfn second_line() {}\n```\n",
        )],
        running: false,
        retry: false,
    }));

    let block = settled_span(&mut app, &ctx, "fn first_line() {}\nfn second_line() {}");

    // Drag across the FIRST line of the block: a quarter of the way down a
    // two-line block is inside the first line's band.
    let y = block.min.y + block.height() * 0.25;
    drag(
        &mut app,
        &ctx,
        egui::pos2(block.min.x + 2.0, y),
        egui::pos2(block.max.x - 2.0, y),
    );

    let cmds = {
        let out = ctx.run_ui(raw_input(vec![Event::Copy]), |ui| app.render(ui));
        let cmds = out.platform_output.commands.clone();
        out.drop_without_applying_deltas();
        cmds
    };
    assert_eq!(
        copied_text(&cmds).as_deref(),
        Some("fn first_line() {}"),
        "the selection leaked out of the code line"
    );
}
#[test]
fn selecting_a_code_span_at_two_pixels_per_point_copies_exactly_it() {
    let (mut app, _cmd_rx, ctx) = active_with_report();
    ctx.set_pixels_per_point(2.0);
    let span = settled_span(&mut app, &ctx, "is_layout");

    let y = span.center().y;
    drag(
        &mut app,
        &ctx,
        egui::pos2(span.min.x + 1.0, y),
        egui::pos2(span.max.x - 1.0, y),
    );

    let (cmds, _) = pass(&mut app, &ctx, vec![Event::Copy], None);
    assert_eq!(
        copied_text(&cmds).as_deref(),
        Some("is_layout"),
        "at 2x scaling the copy dragged in text that was not selected"
    );
}

#[test]
fn a_drag_across_two_bullets_copies_exactly_the_text_between() {
    let (mut app, _cmd_rx, ctx) = active_with_report();
    // From the START of the first bullet's code token to the END of the third
    // bullet's: the gesture crosses whole visual lines and other galleys — the
    // copy must cover exactly the text between those two points.
    let from = settled_span(&mut app, &ctx, "find_tail_cycle");
    let to = settled_span(&mut app, &ctx, "find_tail_cycle_in");

    drag(
        &mut app,
        &ctx,
        egui::pos2(from.min.x + 1.0, from.center().y),
        egui::pos2(to.max.x - 1.0, to.center().y),
    );

    let (cmds, _) = pass(&mut app, &ctx, vec![Event::Copy], None);
    let copied = copied_text(&cmds).unwrap_or_default();
    assert!(
        copied.starts_with("find_tail_cycle"),
        "the selection started at the first bullet's token: {copied:?}"
    );
    assert!(
        copied.contains("публичная точка входа") && copied.contains("ключевая эвристика"),
        "the selection covered the bullets in between: {copied:?}"
    );
    assert!(
        copied.ends_with("find_tail_cycle_in"),
        "the selection ended at the third bullet's token: {copied:?}"
    );
}
/// The branch reads in the header's context line, and that line is selectable
/// like any other span: the same drag-and-copy gesture that copies out of
/// the chat copies the name out of the header.
/// The branch reads in the header's context line, and that line is selectable
/// like any other span: the same drag-and-copy gesture that copies out of
/// the chat copies the name out of the header. The line is one galley holding
/// project, title, path and branch, so it is addressed by what it CONTAINS:
/// `run_rect` demands an exact match, and no single run is the branch alone.
#[test]
fn the_header_context_copies_the_branch_name() {
    let (mut app, _cmd_rx, ctx) = harness();
    let sid = Uuid::new_v4();
    let mut a = active_running(sid, false);
    a.head = Some(HeadRef {
        branch: Some("feature/mark".into()),
        short: "a1b2c3d4".into(),
        hash: "a1b2c3d4e5f6a7b8c9d0e1f2a3b4c5d4e5f6a7b8".into(),
        base: Some("master".into()),
    });
    app.active = Some(a);

    // Settle on the context line's rect the way `settled_span` does for a
    // chat run: the header measures the right cluster a frame behind, so the
    // first frames' widths are stale.
    let mut line: Option<egui::Rect> = None;
    let mut prev: Option<egui::Rect> = None;
    for _ in 0..30 {
        let out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
        line = out.shapes.iter().find_map(|cs| match &cs.shape {
            egui::Shape::Text(ts) if ts.galley.text().contains("feature/mark") => {
                let pr = ts.galley.rows.first()?;
                let mut x0 = f32::INFINITY;
                let mut x1 = f32::NEG_INFINITY;
                for g in &pr.row.glyphs {
                    x0 = x0.min(g.pos.x);
                    x1 = x1.max(g.pos.x + g.advance_width);
                }
                Some(egui::Rect::from_min_size(
                    ts.pos + pr.pos.to_vec2() + egui::vec2(x0, 0.0),
                    egui::vec2(x1 - x0, ts.galley.size().y),
                ))
            }
            _ => None,
        });
        if let Some(r) = line {
            if prev == Some(r) {
                out.drop_without_applying_deltas();
                break;
            }
            prev = Some(r);
        }
        out.drop_without_applying_deltas();
    }
    let line = line.expect("the header's context line was never painted");

    drag(
        &mut app,
        &ctx,
        egui::pos2(line.min.x + 1.0, line.center().y),
        egui::pos2(line.max.x - 1.0, line.center().y),
    );

    let (cmds, _) = pass(&mut app, &ctx, vec![Event::Copy], None);
    let copied = copied_text(&cmds).unwrap_or_default();
    assert!(
        copied.contains("feature/mark"),
        "the header line did not copy the branch name: {copied:?}"
    );
}

#[test]
fn a_release_past_the_run_edge_copies_only_the_dragged_span() {
    // The live bug (2026-12-08): dragging a code span and releasing two
    // pixels past its edge copied the whole following run into the clipboard
    // — the empty cross-widget range met `copy_everything` in egui's
    // `selected_text` and took the next galley whole. The vendored egui now
    // copies nothing for an empty range, so the copy stays what the drag
    // covered. Repro of the live gesture: press inside `b37cc68`, drag past
    // its end, release there.
    let line = "Состояние репозитория: коммиты `b37cc68` (зонд указателя) и `c32c818` (ожидание); fmt, 520 тестов, clippy — ноль.";
    let (mut app, _rx, ctx) = harness();
    crate::app::theme::setup_fonts(&ctx);
    ctx.set_pixels_per_point(2.0);
    let sid = Uuid::new_v4();
    app.active = Some(Active::new(ActiveInit {
        session: Session {
            id: sid,
            ..session()
        },
        msgs: vec![RenderMsg::new(Who::Assistant, line.to_string())],
        running: false,
        retry: false,
    }));
    let span = settled_span(&mut app, &ctx, "b37cc68");
    let y = span.center().y;
    let x0 = span.min.x + 1.0;
    let x_rel = span.max.x + 2.0; // past the token's edge — the live gesture
    pass(
        &mut app,
        &ctx,
        vec![Event::PointerMoved(egui::pos2(x0, y))],
        None,
    );
    pass(&mut app, &ctx, vec![press(egui::pos2(x0, y), true)], None);
    pass(
        &mut app,
        &ctx,
        vec![Event::PointerMoved(egui::pos2(x_rel, y))],
        None,
    );
    pass(
        &mut app,
        &ctx,
        vec![press(egui::pos2(x_rel, y), false)],
        None,
    );
    pass(&mut app, &ctx, vec![], None);
    let (cmds, _) = pass(&mut app, &ctx, vec![Event::Copy], None);
    assert_eq!(
        copied_text(&cmds).as_deref(),
        Some("b37cc68"),
        "releasing past the run's edge dragged the following run into the copy"
    );
}

#[test]
fn ctrl_a_with_the_input_focused_leaves_the_chat_selection_alone() {
    // Reported 2026-12-08: with the message input focused and a chat selection
    // alive, Ctrl+A selected the input's text AND the whole chat label that
    // owns the selection. The vendored egui now gives keyboard selection
    // commands to the focused widget only, so the chat selection stays put.
    let (mut app, _rx, ctx) = harness();
    crate::app::theme::setup_fonts(&ctx);
    let line = "Состояние репозитория: коммиты `b37cc68` (зонд указателя) и `c32c818` (ожидание).";
    let sid = Uuid::new_v4();
    app.active = Some(Active::new(ActiveInit {
        session: Session {
            id: sid,
            ..session()
        },
        msgs: vec![RenderMsg::new(Who::Assistant, line.to_string())],
        running: false,
        retry: false,
    }));
    // Focus the composer: click its input. The rect is stale for a frame
    // after the first layout (composer.rs tests settle the same way).
    pass(&mut app, &ctx, vec![], None);
    pass(&mut app, &ctx, vec![], None);
    let pos = app
        .input_rect
        .expect("the composer input is drawn")
        .center();
    pass(
        &mut app,
        &ctx,
        vec![press(pos, true), press(pos, false)],
        None,
    );
    pass(&mut app, &ctx, vec![], None);
    assert!(
        ctx.memory(|m| m.focused().is_some()),
        "the click did not focus the input"
    );
    // Drag the token, release past its edge.
    let span = settled_span(&mut app, &ctx, "b37cc68");
    let y = span.center().y;
    let x0 = span.min.x + 1.0;
    let x1 = span.max.x + 2.0;
    pass(
        &mut app,
        &ctx,
        vec![Event::PointerMoved(egui::pos2(x0, y))],
        None,
    );
    pass(&mut app, &ctx, vec![press(egui::pos2(x0, y), true)], None);
    pass(
        &mut app,
        &ctx,
        vec![Event::PointerMoved(egui::pos2(x1, y))],
        None,
    );
    pass(&mut app, &ctx, vec![press(egui::pos2(x1, y), false)], None);
    pass(&mut app, &ctx, vec![], None);
    // Ctrl+A with the input focused: the chat selection must not grow to the
    // whole label, and the copy must stay what the drag covered.
    pass(
        &mut app,
        &ctx,
        vec![Event::Key {
            key: egui::Key::A,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::COMMAND,
        }],
        None,
    );
    pass(&mut app, &ctx, vec![], None);
    let (cmds, _) = pass(&mut app, &ctx, vec![Event::Copy], None);
    let copied = copied_text(&cmds).expect("the chat selection copies");
    assert_eq!(
        copied, "b37cc68",
        "Ctrl+A grew the chat selection to the whole label"
    );
}

#[test]
fn a_selection_survives_being_scrolled_out_of_view() {
    // Reported 2026-12-08: scroll until one endpoint of the selection leaves
    // the viewport and the whole highlight disappears — egui's `on_end_pass`
    // deselects when a label's cursor was not reached that frame, and a
    // scrolled-out label never reaches the plugin. The fork keeps the
    // bookkeeping for off-screen labels, so the selection lives on.
    let mut long = "Начало: коммит `b37cc68` зафиксирован.\n\n".to_string();
    for i in 0..30 {
        long.push_str(&format!(
            "Параграф {i}: заполнитель, чтобы чат был высоким и выбранный фрагмент уезжал из вида при прокрутке.\n\n"
        ));
    }
    let (mut app, _rx, ctx) = harness();
    crate::app::theme::setup_fonts(&ctx);
    let sid = Uuid::new_v4();
    app.active = Some(Active::new(ActiveInit {
        session: Session {
            id: sid,
            ..session()
        },
        msgs: vec![RenderMsg::new(Who::Assistant, long)],
        running: false,
        retry: false,
    }));
    for i in 0..3 {
        let out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
        let texts: Vec<String> = out
            .shapes
            .iter()
            .filter_map(|cs| match &cs.shape {
                egui::Shape::Text(t) => Some(t.galley.text().chars().take(40).collect::<String>()),
                _ => None,
            })
            .filter(|t| t.contains("b37") || t.contains("Начало"))
            .collect();
        let all: Vec<String> = out
            .shapes
            .iter()
            .filter_map(|cs| match &cs.shape {
                egui::Shape::Text(t) => Some(t.galley.text().chars().take(24).collect::<String>()),
                _ => None,
            })
            .collect();
        eprintln!(
            "DBG frame {i}: n={} first={all:?} match={texts:?}",
            all.len()
        );
        out.drop_without_applying_deltas();
    }
    // The chat auto-scrolls to the bottom once the long content converges,
    // which culls the token at the top of the message; scroll back up until
    // the run is on screen and still.
    let mut prev = None;
    let mut span = None;
    for _ in 0..80 {
        let (_, r) = pass(&mut app, &ctx, vec![], Some("b37cc68"));
        if let Some(r) = r {
            if prev == Some(r) {
                span = Some(r);
                break;
            }
            prev = Some(r);
        }
        // The wheel only reaches the chat's ScrollArea under the pointer.
        pass(
            &mut app,
            &ctx,
            vec![
                Event::PointerMoved(egui::pos2(700.0, 400.0)),
                Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Line,
                    delta: egui::vec2(0.0, 10.0),
                    phase: egui::TouchPhase::Move,
                    source: egui::MouseWheelSource::Unknown,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            None,
        );
    }
    let span = span.expect("the token never came into view");
    let y = span.center().y;
    let x0 = span.min.x + 1.0;
    let x1 = span.max.x - 1.0;
    pass(
        &mut app,
        &ctx,
        vec![Event::PointerMoved(egui::pos2(x0, y))],
        None,
    );
    pass(&mut app, &ctx, vec![press(egui::pos2(x0, y), true)], None);
    pass(
        &mut app,
        &ctx,
        vec![Event::PointerMoved(egui::pos2(x1, y))],
        None,
    );
    pass(&mut app, &ctx, vec![press(egui::pos2(x1, y), false)], None);
    pass(&mut app, &ctx, vec![], None);
    let (cmds, _) = pass(&mut app, &ctx, vec![Event::Copy], None);
    assert_eq!(
        copied_text(&cmds).as_deref(),
        Some("b37cc68"),
        "the drag did not select the token"
    );
    // Scroll the token out of the viewport, then copy again.
    for _ in 0..40 {
        pass(
            &mut app,
            &ctx,
            vec![Event::MouseWheel {
                unit: egui::MouseWheelUnit::Line,
                delta: egui::vec2(0.0, -10.0),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Unknown,
                modifiers: egui::Modifiers::NONE,
            }],
            None,
        );
    }
    pass(&mut app, &ctx, vec![], None);
    // A scrolled-out run is culled: no shape, no rect. Still painting it
    // would mean the scroll never happened and the test passes vacuously.
    let (_, off) = pass(&mut app, &ctx, vec![], Some("b37cc68"));
    assert!(
        off.is_none(),
        "the token is still painted — it never left the viewport ({off:?})"
    );
    let (cmds, _) = pass(&mut app, &ctx, vec![Event::Copy], None);
    assert_eq!(
        copied_text(&cmds).as_deref(),
        Some("b37cc68"),
        "the selection died when it scrolled out of view"
    );
}

#[test]
fn dbg_four_chars_then_slight_down() {
    // The user's gesture 2026-12-09: select four letters, move the mouse a
    // little down, release — the selection grew from the start point to the
    // next sentence and included it. Repro aims at the same shape: a wrapped
    // paragraph with a code span, press+release across four letters, then a
    // small downward move before releasing.
    let line = "Коммит `b37cc68` (зонд указателя) и `c32c818` (ожидание); fmt, 520 тестов, clippy — ноль. Ещё одно предложение для переноса на вторую строку.";
    let (mut app, _rx, ctx) = harness();
    crate::app::theme::setup_fonts(&ctx);
    let sid = Uuid::new_v4();
    app.active = Some(Active::new(ActiveInit {
        session: Session {
            id: sid,
            ..session()
        },
        msgs: vec![RenderMsg::new(Who::Assistant, line.to_string())],
        running: false,
        retry: false,
    }));
    let span = settled_span(&mut app, &ctx, "b37cc68");
    eprintln!("GEO span={span:?}");
    let y = span.center().y;
    let x0 = span.min.x + 1.0;
    let x4 = span.min.x + 40.0; // ~four letters at 1x
    pass(
        &mut app,
        &ctx,
        vec![Event::PointerMoved(egui::pos2(x0, y))],
        None,
    );
    pass(&mut app, &ctx, vec![press(egui::pos2(x0, y), true)], None);
    pass(
        &mut app,
        &ctx,
        vec![Event::PointerMoved(egui::pos2(x4, y))],
        None,
    );
    pass(&mut app, &ctx, vec![press(egui::pos2(x4, y), false)], None);
    pass(&mut app, &ctx, vec![], None);
    let (cmds, _) = pass(&mut app, &ctx, vec![Event::Copy], None);
    eprintln!("AFTER-4: {:?} copied", copied_text(&cmds));
    // Now the small downward move BEFORE releasing: a second press-drag is a
    // new selection, so instead: press on the four letters, hold, move down.
    let (mut app, _rx, ctx) = harness();
    crate::app::theme::setup_fonts(&ctx);
    let sid = Uuid::new_v4();
    app.active = Some(Active::new(ActiveInit {
        session: Session {
            id: sid,
            ..session()
        },
        msgs: vec![RenderMsg::new(Who::Assistant, line.to_string())],
        running: false,
        retry: false,
    }));
    let span = settled_span(&mut app, &ctx, "b37cc68");
    let y = span.center().y;
    let x0 = span.min.x + 1.0;
    let x4 = span.min.x + 40.0;
    pass(
        &mut app,
        &ctx,
        vec![Event::PointerMoved(egui::pos2(x0, y))],
        None,
    );
    pass(&mut app, &ctx, vec![press(egui::pos2(x0, y), true)], None);
    pass(
        &mut app,
        &ctx,
        vec![Event::PointerMoved(egui::pos2(x4, y))],
        None,
    );
    // Hold, drift down onto the wrapped second line:
    pass(
        &mut app,
        &ctx,
        vec![Event::PointerMoved(egui::pos2(x4, y + 26.0))],
        None,
    );
    pass(&mut app, &ctx, vec![], None);
    pass(
        &mut app,
        &ctx,
        vec![press(egui::pos2(x4, y + 26.0), false)],
        None,
    );
    pass(&mut app, &ctx, vec![], None);
    let (cmds, _) = pass(&mut app, &ctx, vec![Event::Copy], None);
    eprintln!(
        "AFTER-DOWN all cmds: {:?}",
        cmds.iter()
            .map(|c| match c {
                egui::OutputCommand::CopyText(t) => t.chars().take(30).collect::<String>(),
                _ => "?".into(),
            })
            .collect::<Vec<String>>()
    );
    eprintln!("AFTER-DOWN: {:?} copied", copied_text(&cmds));
}
