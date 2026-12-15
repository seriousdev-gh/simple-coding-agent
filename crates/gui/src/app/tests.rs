//! The headless render tests: `harness()` builds an `App` with a channel and a
//! `Context` no window is ever shown in, `frame()` runs one frame of scripted
//! input, and the helpers here read back what was painted. The files under
//! `tests/` hold the assertions, grouped by the part of the window they look at;
//! they are children of this module, so every helper below is theirs for free.

use super::*;
use egui::{Context, Event, Key, Modifiers, PointerButton, RawInput, ViewportId, ViewportInfo};

fn ev(session_id: Uuid, payload: AgentEvent) -> BusEvent {
    BusEvent {
        session_id,
        at: chrono::Utc::now(),
        payload,
    }
}

/// Where a piece of text painted. Buttons and labels are found by their own
/// words, so a test does not hard-code geometry that the panels move.
fn text_rects(out: &egui::FullOutput, needle: &str) -> Vec<egui::Rect> {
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

/// Run frames until what was queued before the call has been folded in. Not
/// `settle_composer`: the child's tab is read-only and has no composer to wait
/// for, and that helper spins looking for one and then panics.
fn settle_tabs(app: &mut App, ctx: &Context) {
    for _ in 0..3 {
        frame(app, ctx, vec![]);
    }
}

/// The right button, pressed and released: what opens a context menu.
fn right_click_at(app: &mut App, ctx: &Context, pos: egui::Pos2) {
    for pressed in [true, false] {
        frame(
            app,
            ctx,
            vec![Event::PointerButton {
                pos,
                button: PointerButton::Secondary,
                pressed,
                modifiers: Modifiers::default(),
            }],
        );
    }
}

/// Rects of painted text whose galley contains `needle`.
fn painted_text_rects(out: &egui::FullOutput, needle: &str) -> Vec<egui::Rect> {
    out.shapes
        .iter()
        .filter_map(|cs| match &cs.shape {
            egui::Shape::Text(ts) if ts.galley.text().contains(needle) => {
                Some(egui::Rect::from_min_size(ts.pos, ts.galley.size()))
            }
            _ => None,
        })
        .collect()
}

/// Painted strings of one frame — the only honest way to check what the
/// person can read, as every other render test here does.
fn painted_text(out: &egui::FullOutput) -> Vec<String> {
    out.shapes
        .iter()
        .filter_map(|cs| match &cs.shape {
            egui::Shape::Text(ts) => Some(ts.galley.text().to_string()),
            _ => None,
        })
        .collect()
}

/// The colour every painted string carries. The tree's gray is only visible
/// through it: `RichText::weak()` resolves to the theme's muted colour AT
/// PAINT TIME, so the assertion has to read the same visuals the panel did.
fn painted_colors(out: &egui::FullOutput) -> Vec<(String, Color32)> {
    out.shapes
        .iter()
        .filter_map(|cs| match &cs.shape {
            egui::Shape::Text(ts) => {
                let color = ts.galley.job.sections.first()?.format.color;
                // The painter replaces PLACEHOLDER section colours with the
                // shape's fallback — what a bare `ui.link` row ends up painted
                // in — so the assertion reads the colour the pixel will carry.
                let color = if color == Color32::PLACEHOLDER {
                    ts.fallback_color
                } else {
                    color
                };
                Some((ts.galley.text().to_string(), color))
            }
            _ => None,
        })
        .collect()
}

/// What a click on a session row does to the UI once the worker answers
/// `OpenSession`.
fn open_session(app: &mut App, ctx: &Context, sid: Uuid, msgs: Vec<RenderMsg>, running: bool) {
    let (mtx, mrx) = crossbeam_channel::unbounded::<UiMsg>();
    mtx.send(UiMsg::SessionOpened(Box::new(ActiveInit {
        session: Session {
            id: sid,
            ..session()
        },
        msgs,
        running,
        retry: false,
    })))
    .unwrap();
    drop(mtx);
    app.msg_rx_replace(&mrx);
    frame(app, ctx, vec![]);
}

/// Press + release at a point, one frame each (how winit delivers it).
fn click_at(app: &mut App, ctx: &Context, pos: egui::Pos2) {
    frame(
        app,
        ctx,
        vec![Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed: true,
            modifiers: Modifiers::default(),
        }],
    );
    frame(
        app,
        ctx,
        vec![Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed: false,
            modifiers: Modifiers::default(),
        }],
    );
}

/// Typing, sending, steering: what the input strip does with a key or a click.
mod composer;

/// The left column: rows, badges, inline rename, and what a row asks before it deletes.
mod session_list;
/// The notification card: how long it stays on the window, and how it is dismissed.
mod toast;

/// The settings window: theme, font size, page layout, and the providers form with its probe.
mod settings;

/// The transcript: folds, break notes, images, and the text a row is allowed to paint.
mod chat_render;

/// The instruments around the composer: context bar, branch chip, compact, retry, interrupt, menus.
mod instruments;

/// Children of a `task` call: the task block, the panel that lists them, the tabs that follow their work.
mod subagents;

/// What this session detached: the Background tab, what it asks and what it paints.
mod background;

/// A turn parked on a question: the card, its answers, and the question that survives a reopen.
mod ask;

/// Document tabs and the file tree: opening, focusing, closing, refreshing.
mod tabs_files;

/// The review: comparisons, hunks, folds, gutters, commit rows, and the spinners that mean "git is thinking".
mod changes;

/// The remembered view: what was open when the window last ran, and the questions it re-asks.
mod view_state;

/// Copying a selection out of the chat: a span inside one text run must not
/// drag the runs beside it onto the clipboard.
mod copy_selection;

/// The per-message copy button: the whole message, as plain text or as the
/// message's own markdown, off one menu.
mod copy_button;

/// Clickable file mentions: the scan that paints them, the colour they wear,
/// and the click that opens the file in a tab.
mod file_links;
/// The plan panel: what a row says, and the number it is addressed by.
mod todo_panel;

fn session() -> Session {
    Session {
        id: Uuid::new_v4(),
        title: "test".into(),
        cwd: ".".into(),
        provider_id: Uuid::new_v4(),
        model: "m".into(),
        created_at: chrono::Utc::now(),
        updated_at: chrono::Utc::now(),
        last_activity_at: chrono::Utc::now(),
        baseline_commit: None,
        archived: false,
        total_usage: Usage::default(),
    }
}

fn harness() -> (App, tokio::sync::mpsc::UnboundedReceiver<UiCmd>, Context) {
    let (cmd_tx, cmd_rx) = tokio::sync::mpsc::unbounded_channel::<UiCmd>();
    let (_msg_tx, msg_rx) = crossbeam_channel::unbounded::<UiMsg>();
    let ctx = Context::default();
    ctx.set_pixels_per_point(1.0);
    let mut app = App::new(cmd_tx, msg_rx);
    // Geometry assertions must not depend on which test touched the
    // settings file last: `font_size_setting_rescales_all_text_styles_once`
    // persists a 2x size through a process-wide env var, and a 2x font
    // moves every rect (the header row even overflows at 1180 px).
    app.font_px = ctx.style_of(egui::Theme::Dark).text_styles[&egui::TextStyle::Body].size;
    (app, cmd_rx, ctx)
}

/// The other half of the seam: `render` hands its window to `wake_ui` on the
/// first frame — before it there is nothing to wake — and never registers
/// the same window twice. That a registered window really is woken is
/// `a_worker_answer_asks_a_registered_window_for_a_frame`.
#[test]
fn the_app_registers_its_window_once() {
    let (mut app, _cmd_rx, ctx) = harness();
    assert!(
        app.wake.is_none(),
        "before the first frame nothing is registered"
    );
    let mut out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
    out.textures_delta.clear();
    assert!(app.wake.is_some(), "the first frame registers this window");
    assert!(
        !app.install_wake_once(&ctx),
        "a later frame registers nothing new: the registry is per window, not per frame"
    );
}

/// Profiling, not a claim: `cargo test -p simple-coding-agent --release
/// open_perf -- --ignored --nocapture`, with `SCA_PERF_DB` pointed at a
/// snapshot copy of `daemon.db` and `SCA_PERF_SESSION` at one session id.
/// Prints where a click on a chat row spends its time; ignored so the suite
/// never reads a real database.
#[test]
#[ignore]
fn open_perf() {
    use harness_core::{agent, compact, daemon::Daemon, prompt, types::Role};
    use std::time::Instant;
    let db = std::env::var("SCA_PERF_DB").expect("SCA_PERF_DB");
    let want = std::env::var("SCA_PERF_SESSION").unwrap_or_default();
    let bench = |label: &str, t: std::time::Duration| {
        println!("  {label:<28} {:8.1} ms", t.as_secs_f64() * 1e3)
    };

    let t = Instant::now();
    let daemon = Daemon::new(harness_core::store::Store::open(&db).unwrap());
    let store = daemon.store();
    let sessions = store.list_sessions().unwrap();
    bench("Store::open + list_sessions", t.elapsed());

    for s in sessions
        .iter()
        .filter(|s| want.is_empty() || s.id.to_string() == want)
    {
        println!("\n{} - cwd={}", s.title, s.cwd);
        let t = Instant::now();
        let session = store.get_session(s.id).unwrap().unwrap();
        bench("get_session", t.elapsed());

        let t = Instant::now();
        let sp = prompt::build_system_prompt(&session.cwd, session.id);
        bench("build_system_prompt", t.elapsed());

        let t = Instant::now();
        let full = agent::build_context(store.as_ref(), &session, &sp).unwrap();
        bench("build_context (load #1)", t.elapsed());

        let t = Instant::now();
        let budget = daemon.context_budget(&session);
        bench("context_budget (load #2)", t.elapsed());
        println!(
            "    budget {:?} over a {}-row context",
            budget.map(|b| (b.est_tokens, b.window)),
            full.len()
        );

        // Both reads, to keep the claim honest: the old whole-session load
        // and the windowed one the click now performs.
        let t = Instant::now();
        let raw = store.list_messages(s.id).unwrap();
        bench("list_messages (all rows)", t.elapsed());
        let t = Instant::now();
        let bounded = store.list_window_messages(s.id).unwrap();
        bench("list_window_messages", t.elapsed());
        let t = Instant::now();
        let win = compact::fold_window(raw.clone());
        bench("fold_window (of all)", t.elapsed());
        assert_eq!(
            win.iter().map(|m| m.seq).collect::<Vec<_>>(),
            compact::fold_window(bounded)
                .iter()
                .map(|m| m.seq)
                .collect::<Vec<_>>(),
            "the windowed read is the same window, only cheaper"
        );
        let t = Instant::now();
        let msgs = map_history(win.clone());
        bench("map_history", t.elapsed());
        println!(
            "    rows: loaded {} -> window {} -> msgs {} ({} user)",
            raw.len(),
            win.len(),
            msgs.len(),
            win.iter().filter(|m| m.role == Role::User).count()
        );

        let t = Instant::now();
        let _ = store.subagent_children(s.id).unwrap();
        let _ = store.tail_broken(s.id).unwrap();
        bench("roster + tail_broken", t.elapsed());

        // What the main thread then does with what it was handed.
        let (mut app, _rx, ctx) = harness();
        let t = Instant::now();
        open_session(&mut app, &ctx, s.id, msgs, false);
        bench("Active::new + first frame", t.elapsed());
        let t = Instant::now();
        for _ in 0..3 {
            frame(&mut app, &ctx, vec![]);
        }
        bench("3 more frames", t.elapsed());
    }

    // What one file tab asks of the pump: the same inline await the worker
    // performs for `UiCmd::FileContent` (main.rs), measured on a real file
    // of this repository. While it runs, no other command is served.
    let path = std::path::Path::new("src/app.rs");
    let text = std::fs::read_to_string(path).unwrap();
    let t = Instant::now();
    let h = crate::highlight::Highlighter::load(true);
    bench("Highlighter::load (cold)", t.elapsed());
    let t = Instant::now();
    let lines = h.highlight(&path.to_string_lossy(), &text);
    bench("highlight app.rs", t.elapsed());
    println!("    {} lines from {} bytes", lines.len(), text.len());
}

/// Focus the composer with a real click and return its center point.
fn focus_composer(app: &mut App, ctx: &Context) -> egui::Pos2 {
    frame(app, ctx, vec![]);
    let c = app.input_rect.expect("composer laid out").center();
    frame(
        app,
        ctx,
        vec![
            Event::PointerMoved(c),
            Event::PointerButton {
                pos: c,
                button: PointerButton::Primary,
                pressed: true,
                modifiers: Modifiers::default(),
            },
            Event::PointerButton {
                pos: c,
                button: PointerButton::Primary,
                pressed: false,
                modifiers: Modifiers::default(),
            },
        ],
    );
    c
}

fn type_into(app: &mut App, ctx: &Context, text: &str) {
    for ch in text.chars() {
        frame(app, ctx, vec![Event::Text(ch.to_string())]);
    }
}

fn send_key(app: &mut App, ctx: &Context, mods: Modifiers) {
    // egui's `i.modifiers` follows ModifiersChanged events; a bare Key
    // event's modifier snapshot does not update it
    frame(
        app,
        ctx,
        vec![
            Event::ModifiersChanged(mods),
            Event::Key {
                key: Key::Enter,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: mods,
            },
        ],
    );
}

fn active_running(sid: Uuid, running: bool) -> Active {
    Active::new(ActiveInit {
        session: Session {
            id: sid,
            ..session()
        },
        msgs: vec![],
        running,
        retry: false,
    })
}

fn take_steer(
    cmd_rx: &mut tokio::sync::mpsc::UnboundedReceiver<UiCmd>,
) -> Option<(Uuid, Uuid, bool)> {
    // the headless tree floods UiCmd::Files (nothing answers it here) —
    // scan generously past that noise
    for _ in 0..300 {
        match cmd_rx.try_recv() {
            Ok(UiCmd::Steer {
                sid, id, follow_up, ..
            }) => return Some((sid, id, follow_up)),
            Ok(UiCmd::Files { .. }) => continue,
            Ok(_) | Err(_) => return None,
        }
    }
    None
}

/// Scan past the same `Files` noise for the hold command the Pause/Resume
/// button sends. Returns `(sid, paused)`.
fn take_set_paused(
    cmd_rx: &mut tokio::sync::mpsc::UnboundedReceiver<UiCmd>,
) -> Option<(Uuid, bool)> {
    for _ in 0..300 {
        match cmd_rx.try_recv() {
            Ok(UiCmd::SetPaused { sid, paused }) => return Some((sid, paused)),
            Ok(UiCmd::Files { .. }) => continue,
            Ok(_) | Err(_) => return None,
        }
    }
    None
}

fn raw_input(events: Vec<Event>) -> RawInput {
    let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1180.0, 760.0));
    let mut ri = RawInput {
        screen_rect: Some(rect),
        focused: true,
        events,
        ..Default::default()
    };
    let info = ViewportInfo {
        inner_rect: Some(rect),
        focused: Some(true),
        ..Default::default()
    };
    ri.viewports.insert(ViewportId::ROOT, info);
    ri
}

fn frame(app: &mut App, ctx: &Context, events: Vec<Event>) {
    ctx.run_ui(raw_input(events), |ui| app.render(ui))
        .drop_without_applying_deltas();
}

/// Pump frames until the composer strip stops moving. egui sizes a Panel
/// from the PREVIOUS frame's content, so the very first layout is one row
/// short (its buttons sit below the window edge for that frame) and every
/// rect taken from it is stale — click only what has converged.
fn settle_composer(app: &mut App, ctx: &Context) {
    let mut prev = None;
    for _ in 0..30 {
        frame(app, ctx, vec![]);
        let now = app.active.as_ref().unwrap().composer_rect;
        if now.is_some() && now == prev {
            return;
        }
        prev = now;
    }
    panic!("composer rect never settled");
}

/// Open the composer's `actions` menu and pump until its items are laid out.
/// The instruments of the session live inside that menu now, so a test that
/// presses one has to open it first — exactly what a finger has to do.
///
/// The pumping matters: the frame a popup first appears in is a SIZING pass
/// (egui's `Area` runs with `sizing_pass` whenever the area had no response
/// last frame), where the items are measured but cannot be pressed. The click
/// therefore uses the rects the frame AFTER the opening produced.
fn open_actions(app: &mut App, ctx: &Context) {
    settle_composer(app, ctx);
    let pos = app.actions_rect.expect("actions button laid out").center();
    click_at(app, ctx, pos);
    settle_composer(app, ctx);
    assert!(app.retry_rect.is_some(), "the menu lists retry");
    assert!(app.compact_rect.is_some(), "the menu lists compact");
    assert!(app.dump_rect.is_some(), "the menu lists dump");
    assert!(app.move_rect.is_some(), "the menu lists move to");
}
/// One command of the wanted shape, out of the channel, scanning past the
/// `Files` noise: nothing answers a listing in the headless tree, so every
/// frame that touches the file panel queues another one (`take_steer` scans
/// 300 for the same reason). Opening the actions menu pumps frames of its own,
/// and a scan of eight could miss a command that really did arrive.
fn took_cmd(
    rx: &mut tokio::sync::mpsc::UnboundedReceiver<UiCmd>,
    mut take: impl FnMut(UiCmd) -> Option<()>,
) -> bool {
    for _ in 0..300 {
        match rx.try_recv() {
            Ok(c) => {
                if take(c).is_some() {
                    return true;
                }
            }
            Err(_) => return false,
        }
    }
    false
}
