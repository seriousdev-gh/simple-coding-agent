use super::*;

#[test]
fn font_size_setting_rescales_all_text_styles_once() {
    let ctx = Context::default();
    let base_body = ctx.style_of(egui::Theme::Dark).text_styles[&egui::TextStyle::Body].size;
    // isolate persistence from the user's real settings file
    use_settings_file(std::env::temp_dir().join("sca-gui-test-settings.json"));
    let (cmd_tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let (_tx, msg_rx) = crossbeam_channel::unbounded();
    let mut app = App::new(cmd_tx, msg_rx);
    app.font_px = base_body * 2.0;

    let ri = raw_input(vec![]);
    ctx.run_ui(ri, |ui| app.render(ui))
        .drop_without_applying_deltas();
    let st = ctx.style_of(egui::Theme::Dark);
    assert_eq!(st.text_styles[&egui::TextStyle::Body].size, base_body * 2.0);
    // button scales by the same factor — everything is proportional
    let btn = st.text_styles[&egui::TextStyle::Button].size;
    let base_btn = app.style_base.as_ref().unwrap().0.text_styles[&egui::TextStyle::Button].size;
    assert_eq!(btn, (base_btn * 2.0).round().max(6.0));
}

/// The theme control does what its label says: clicking "light" makes the
/// next frame light, and the same choice is what a restart reads back. Both
/// halves are worth testing - a switch that only repaints is forgotten at the
/// next start, one that only saves is invisible until then.
#[test]
fn the_theme_switch_repaints_and_survives_a_restart() {
    let file = std::env::temp_dir().join("sca-gui-theme-test.json");
    std::fs::remove_file(&file).ok();
    use_settings_file(file.clone());
    let ctx = Context::default();
    ctx.set_pixels_per_point(1.0);
    setup_fonts(&ctx);
    let (cmd_tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let (_tx, msg_rx) = crossbeam_channel::unbounded();
    let mut app = App::new(cmd_tx, msg_rx);
    app.settings_open = true;
    assert_eq!(app.theme, "system", "a first run follows the OS");
    // Aim where the button was actually painted: the window positions itself.
    let mut pos = None;
    for _ in 0..4 {
        let out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
        for cs in &out.shapes {
            if let egui::Shape::Text(ts) = &cs.shape
                && ts.galley.text() == "light"
            {
                pos = Some(ts.pos + ts.galley.rect.center().to_vec2());
            }
        }
        out.drop_without_applying_deltas();
        if pos.is_some() {
            break;
        }
    }
    let pos = pos.expect("no 'light' button painted on the appearance page");
    for pressed in [true, false] {
        frame(
            &mut app,
            &ctx,
            vec![Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::default(),
            }],
        );
    }
    frame(&mut app, &ctx, vec![]);
    assert!(
        !ctx.global_style().visuals.dark_mode,
        "clicking light left the window dark"
    );
    assert_eq!(
        load_look().theme,
        "light",
        "the choice was not written down"
    );
    let (cmd_tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let (_tx, msg_rx) = crossbeam_channel::unbounded();
    assert_eq!(
        App::new(cmd_tx, msg_rx).theme,
        "light",
        "a restart forgot it"
    );

    // "system" is not a decision this app makes: eframe hands over the OS
    // theme every frame and egui resolves it (memory::Options::resolve_theme).
    // Dark here on purpose - the app itself still holds "system", so only the
    // OS can be what turned this window dark.
    app.theme = "system".into();
    for _ in 0..2 {
        let mut ri = raw_input(vec![]);
        ri.system_theme = Some(egui::Theme::Dark);
        ctx.run_ui(ri, |ui| app.render(ui))
            .drop_without_applying_deltas();
    }
    assert!(
        ctx.global_style().visuals.dark_mode,
        "'system' ignored the OS theme"
    );
    let (cmd_tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let (_tx, msg_rx) = crossbeam_channel::unbounded();
    assert_eq!(
        App::new(cmd_tx, msg_rx).theme,
        "system",
        "'system' was not kept"
    );
}

/// What a first run shows is decided by the OS, and the settings row offers
/// What a first run shows is decided by the OS, and the settings row offers
/// `system` first. Both halves are measured, not read off the code: the OS
/// answer is something a headless frame can set (`system_theme`), so the
/// machine running this test is not part of the claim, and the row's order is
/// read back from where its labels were painted.
#[test]
fn a_first_run_follows_the_os_and_system_leads_the_theme_row() {
    use_settings_file(std::env::temp_dir().join("sca-gui-default-theme.json"));
    let file = std::env::temp_dir().join("sca-gui-default-theme.json");
    std::fs::remove_file(&file).ok();
    let ctx = Context::default();
    ctx.set_pixels_per_point(1.0);
    setup_fonts(&ctx);
    let (cmd_tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let (_tx, msg_rx) = crossbeam_channel::unbounded();
    let mut app = App::new(cmd_tx, msg_rx);
    app.settings_open = true;
    assert_eq!(
        load_look().theme,
        "system",
        "the fallback theme is not the OS's"
    );

    for (os, dark) in [(egui::Theme::Light, false), (egui::Theme::Dark, true)] {
        let mut ri = raw_input(vec![]);
        ri.system_theme = Some(os);
        ctx.run_ui(ri, |ui| app.render(ui))
            .drop_without_applying_deltas();
        assert_eq!(
            ctx.global_style().visuals.dark_mode,
            dark,
            "a first run ignored the OS answering {os:?}"
        );
    }

    // Where the three labels landed: one row means one y, and "first" means
    // the smallest x.
    let mut found: Vec<(f32, String)> = Vec::new();
    for _ in 0..4 {
        let out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
        found.clear();
        for cs in &out.shapes {
            if let egui::Shape::Text(ts) = &cs.shape {
                let t = ts.galley.text();
                if matches!(t, "system" | "light" | "dark") {
                    found.push((ts.pos.x, t.to_string()));
                }
            }
        }
        out.drop_without_applying_deltas();
        if found.len() == 3 {
            break;
        }
    }
    assert_eq!(found.len(), 3, "the theme row was not painted: {found:?}");
    found.sort_by(|a, b| a.0.total_cmp(&b.0));
    let order: Vec<&str> = found.iter().map(|(_, t)| t.as_str()).collect();
    assert_eq!(
        order,
        vec!["system", "light", "dark"],
        "the theme row is ordered wrong"
    );
}

/// One page at a time. Appearance, Tools and Providers used to be stacked in
/// a single scroll, so every switch was in front of you whether you had come
/// for it or not.
#[test]
fn the_settings_window_shows_one_page_at_a_time() {
    use_settings_file(std::env::temp_dir().join("sca-gui-pages-test.json"));
    let ctx = Context::default();
    ctx.set_pixels_per_point(1.0);
    setup_fonts(&ctx);
    let (cmd_tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let (_tx, msg_rx) = crossbeam_channel::unbounded();
    let mut app = App::new(cmd_tx, msg_rx);
    app.settings_open = true;
    let painted = |app: &mut App| -> String {
        let out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
        let mut t = String::new();
        for cs in &out.shapes {
            if let egui::Shape::Text(ts) = &cs.shape {
                t.push_str(ts.galley.text());
                t.push('\n');
            }
        }
        out.drop_without_applying_deltas();
        t
    };
    // A first frame lays out nothing but the panels' own edges: egui sizes a
    // Panel from the previous frame, so read the paint once it has settled.
    for _ in 0..3 {
        frame(&mut app, &ctx, vec![]);
    }
    let page0 = painted(&mut app);
    assert!(
        page0.contains("theme") && page0.contains("font size"),
        "the Appearance page shows neither control: {page0}"
    );
    assert!(
        !page0.contains("edit tool"),
        "the Appearance page carries Tools: {page0}"
    );
    app.settings_section = 1;
    let page1 = painted(&mut app);
    assert!(
        page1.contains("edit tool"),
        "the Tools page lost the edit tool: {page1}"
    );
    assert!(
        !page1.contains("font size"),
        "the Tools page carries Appearance: {page1}"
    );
    app.settings_section = 2;
    let page2 = painted(&mut app);
    assert!(
        page2.contains("one entry = one endpoint"),
        "the Providers page lost the provider list: {page2}"
    );
    assert!(
        !page2.contains("edit tool"),
        "the Providers page carries Tools: {page2}"
    );
    // The page list is on every page - it is how you get back.
    assert!(
        page2.contains("appearance") && page2.contains("tools"),
        "the page list vanished from the Providers page: {page2}"
    );
}

/// The settings window opens at its floor and answers to a drag of its
/// corner in both directions. Two reports from the author, one per day of
/// one bug: "the height of the window cannot be changed, it always matches
/// the length of the content" (a `max_height(520)` on the PAGE had capped
/// the WINDOW at 568 px, and with that ceiling gone the window measured its
/// page and opened 780, then 1052 tall), and "make it open at min_size
/// [520,420]". So what is measured is what the author can see and do: the
/// size it opens at, a corner drag down, a corner drag back into the floor.
#[test]
fn the_settings_window_follows_a_drag_of_its_corner() {
    let (mut app, _cmd_rx, ctx) = harness();
    // A screen with room to drag: the window opens 520x420 at 140,90, and a
    // 300 px drag down has to end at 720 without touching the bottom edge.
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1500.0, 1300.0));
    let raw = |events: Vec<Event>| {
        let mut ri = RawInput {
            screen_rect: Some(screen),
            focused: true,
            events,
            ..Default::default()
        };
        ri.viewports.insert(
            ViewportId::ROOT,
            ViewportInfo {
                inner_rect: Some(screen),
                focused: Some(true),
                ..Default::default()
            },
        );
        ri
    };
    let paint = |app: &mut App, events: Vec<Event>| -> egui::FullOutput {
        let mut out = ctx.run_ui(raw(events), |ui| app.render(ui));
        out.textures_delta.clear();
        out
    };
    // The window's own rect, out of egui's memory: it is what the layout is
    // built from and what a corner drag changes. Nothing painted answers the
    // question - the window's frame is filled, not stroked, so no drawn rect
    // says where the window ends - and the area's Id is not derivable from the
    // title, so this is the smallest floating area whose rect carries the
    // window's title (the background area covers the whole screen and contains
    // the same title, which is why "smallest" is the whole filter).
    let window_rect = |out: &egui::FullOutput| -> egui::Rect {
        let title = text_rects(out, "settings")
            .pop()
            .expect("the settings window paints its title");
        ctx.memory(|m| {
            m.areas()
                .visible_layer_ids()
                .iter()
                .filter_map(|l| m.area_rect(l.id))
                .filter(|r| r.contains(title.min) && r.contains(title.max))
                .min_by(|a, b| a.area().partial_cmp(&b.area()).unwrap())
                .expect("a floating area carries the settings title")
        })
    };
    app.settings_open = true;
    app.settings_section = 2;
    let mut out = paint(&mut app, vec![]);
    for _ in 0..5 {
        out = paint(&mut app, vec![]);
    }
    let r0 = window_rect(&out);
    assert!(
        (r0.height() - SETTINGS_MIN.y).abs() < 2.0 && (r0.width() - SETTINGS_MIN.x).abs() < 2.0,
        "the settings window opens {:.0}x{:.0}; it is meant to open at its floor \
             {SETTINGS_MIN:?}, which is what the author asked for on 2026-11-29",
        r0.width(),
        r0.height()
    );
    let drag = |app: &mut App, dy: f32| -> f32 {
        let mut out = paint(app, vec![]);
        let rb = window_rect(&out).right_bottom();
        let from = rb - egui::vec2(4.0, 4.0);
        paint(
            app,
            vec![Event::PointerButton {
                pos: from,
                button: PointerButton::Primary,
                pressed: true,
                modifiers: Modifiers::default(),
            }],
        );
        for i in 1..=8 {
            let pos = from + egui::vec2(0.0, dy * i as f32 / 8.0);
            out = paint(app, vec![Event::PointerMoved(pos)]);
        }
        paint(
            app,
            vec![Event::PointerButton {
                pos: from + egui::vec2(0.0, dy),
                button: PointerButton::Primary,
                pressed: false,
                modifiers: Modifiers::default(),
            }],
        );
        for _ in 0..3 {
            out = paint(app, vec![]);
        }
        window_rect(&out).height()
    };
    let down = drag(&mut app, 300.0);
    assert!(
        down > r0.height() + 200.0,
        "dragging the corner down 300 px left the window {down:.0} px tall (it was \
             {:.0}): the window cannot be made taller than the page it holds",
        r0.height()
    );
    let up = drag(&mut app, -400.0);
    assert!(
        (up - SETTINGS_MIN.y).abs() < 2.0,
        "dragging the corner up 400 px left the window {up:.0} px tall: it should stop at \
             the floor it opened at ({:.0}), neither cross it nor stay above it",
        SETTINGS_MIN.y
    );
}

/// A spinner is drawn, not written, so no painted-text assertion of this file
/// can see one: the panel grew a SECOND `ui.spinner()` in the same row (765c7db
/// added a line where one already stood) and the author saw two of them turning
/// over a single question. `Spinner::paint_at` adds one open path with the
/// widget's own 3 px stroke, so that is what gets counted here.
/// `update` saves the look on its first frame, so every rendering test used to
/// write the author's real settings file; one run in five left the theme
/// `dark` behind (measured 2026-12-01, five runs from `light`). A test build
/// may write only a file a test named for itself.
#[test]
fn a_test_build_writes_no_settings_file_the_test_did_not_name() {
    // This thread never called `use_settings_file`, so a save has nowhere to
    // go — and the only other place it could go is the real `gui_settings.json`.
    assert!(
        named_settings_file().is_none(),
        "this thread named a file, so it cannot check the refusal"
    );
    let before = std::fs::read_to_string(harness_core::paths::data_dir().join("gui_settings.json"))
        .unwrap_or_default();
    save_look(&GuiLook {
        font_px: 27.0,
        theme: "dark".into(),
    });
    let after = std::fs::read_to_string(harness_core::paths::data_dir().join("gui_settings.json"))
        .unwrap_or_default();
    assert_eq!(
        before, after,
        "a test wrote the settings file of the real app"
    );

    // A thread that DID name a file still gets it written, whole.
    let p = std::env::temp_dir().join("sca-look-guard-settings.json");
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d).ok();
    }
    std::fs::remove_file(&p).ok();
    use_settings_file(p.clone());
    save_look(&GuiLook {
        font_px: 14.0,
        theme: "light".into(),
    });
    let text = std::fs::read_to_string(&p).expect("the named file was not written");
    assert!(
        text.contains("light"),
        "the saved look lost its theme: {text}"
    );
    assert!(
        !p.with_extension("json.tmp").exists(),
        "the temp file survived the rename — the write is not atomic"
    );
}

/// The settings page must follow its window, not the other way round. Two
/// measured failures: a `max_height(520)` on the page capped the WINDOW at 568
/// px and no drag grew it past that (the author, 2026-11-29: the settings window
/// cannot be resized vertically, and it opens too short); and with that ceiling
/// removed the window sized itself to its content instead - 1052 px tall for the
/// provider page, past the bottom edge of this 1080-logical screen, and 99 px
/// for a short one. So the window's rect is pinned and restated every frame
/// (`current_size`) and the page has a floor with no ceiling: the page then takes
/// the height the window has, whatever the page contains.
#[test]
fn the_settings_page_follows_the_height_of_its_window() {
    // A page with far more rows than the window can show: what the window
    // settled at, and how much of that height the page took. Old code: 568 px of
    // window with 520 px of page, and no drag could grow it.
    let (win, page) = settings_window_sizes(780.0, 70);
    assert!(
        (win - 780.0).abs() < 2.0,
        "a settings window given 780 px ended up {win:.0}: the page is sizing the              window instead of the other way round"
    );
    assert!(
        page > win - 80.0,
        "in a {win:.0} px window the page took only {page:.0} px: it does not fill              the height it was given, which is what a `max_height` on the page did"
    );
    // The window also has a ceiling of its own now, because a window in 0.37
    // ratchets up to whatever its content last asked for: measured at 1052 px for
    // a long page, which on this 1080-logical screen puts its bottom edge off the
    // screen and its title bar out of reach.
    let (huge, _) = settings_window_sizes(780.0, 400);
    assert!(
        huge < 1010.0,
        "a very long page grew the settings window to {huge:.0} px, past what this              screen shows"
    );
}

/// Paint the settings window the way `render` does - resizable, and pinned to a
/// size only a drag may change - around a page of `rows` rows, and report the
/// height the window settled at and the height the page took.
fn settings_window_sizes(win_h: f32, rows: usize) -> (f32, f32) {
    let ctx = Context::default();
    ctx.set_pixels_per_point(1.0);
    let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1200.0, 1600.0));
    let mut ri = RawInput {
        screen_rect: Some(rect),
        ..Default::default()
    };
    ri.viewports.insert(
        ViewportId::ROOT,
        ViewportInfo {
            inner_rect: Some(rect),
            ..Default::default()
        },
    );
    // the window's bounds are the app's; `size` is what it settled at
    let mut size = egui::Vec2::ZERO;
    let mut page = 0.0;
    for _ in 0..12 {
        let mut out = ctx.run_ui(ri.clone(), |ui| {
            let r = egui::Window::new("Settings")
                .resizable(true)
                .min_size([520.0, 420.0])
                .max_size([1200.0, 1000.0])
                .default_pos([140.0, 90.0])
                .default_size([680.0, win_h])
                .show(ui, |ui| {
                    page = settings_page()
                        .show(ui, |ui| {
                            for i in 0..rows {
                                ui.label(format!("row number {i}"));
                            }
                        })
                        .inner_rect
                        .height();
                });
            size = r
                .map(|ir| ir.response.rect.size())
                .unwrap_or(egui::Vec2::ZERO);
        });
        out.textures_delta.clear();
    }
    (size.y, page)
}

// --- the context window of a model entry: a field, not a probe's rumour ---

/// The settings form, laid out: page 2 is the model entries, and a Panel is
/// sized from the PREVIOUS frame's content, so the first frames put the form
/// one row off where it ends up.
fn providers_form() -> (App, tokio::sync::mpsc::UnboundedReceiver<UiCmd>, Context) {
    use_settings_file(std::env::temp_dir().join("sca-gui-window-field-test.json"));
    let (mut app, rx, ctx) = harness();
    app.settings_open = true;
    app.settings_section = 2;
    for _ in 0..3 {
        frame(&mut app, &ctx, vec![]);
    }
    (app, rx, ctx)
}

/// The rect of a painted galley whose text is EXACTLY `label`, pumped until it
/// shows up. Exact rather than "contains": this page also paints "add one
/// below", and a model id contains its own prefix.
fn painted_label(app: &mut App, ctx: &Context, label: &str) -> egui::Rect {
    let mut found = None;
    for _ in 0..5 {
        let out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
        found = out.shapes.iter().find_map(|cs| match &cs.shape {
            egui::Shape::Text(ts) if ts.galley.text() == label => {
                Some(egui::Rect::from_min_size(ts.pos, ts.galley.size()))
            }
            _ => None,
        });
        out.drop_without_applying_deltas();
        if found.is_some() {
            break;
        }
    }
    found.unwrap_or_else(|| panic!("nothing painted the label {label:?}"))
}

/// Open the model combo box (whose button shows `selected`) and press the row
/// painted as `row`. The list is content that first exists in the frame AFTER
/// the press, so it has to be measured again before the second click.
fn pick_probed_model(app: &mut App, ctx: &Context, selected: &str, row: &str) {
    let at = painted_label(app, ctx, selected).center();
    click_at(app, ctx, at);
    frame(app, ctx, vec![]);
    let at = painted_label(app, ctx, row).center();
    click_at(app, ctx, at);
}

fn probed(id: &str, context_length: Option<u64>) -> ModelInfo {
    ModelInfo {
        id: id.into(),
        name: None,
        created: None,
        context_length,
    }
}

/// What the window field is for: the number every session on this entry is
/// measured against, visible and typed rather than guessed from a probe.
#[test]
fn a_new_entry_starts_at_the_default_window_and_saves_the_number_it_shows() {
    let (mut app, mut rx, ctx) = providers_form();
    assert_eq!(
        app.p_window, "128000",
        "a new entry does not start at the default"
    );
    app.p_name = "srv".into();
    app.p_url = "http://127.0.0.1:9/v1".into();
    app.p_model = "srv/big".into();
    app.p_window = "262144".into();
    let at = painted_label(&mut app, &ctx, "add").center();
    click_at(&mut app, &ctx, at);
    match rx.try_recv().expect("pressing add sent nothing at all") {
        UiCmd::AddProvider { context_window, .. } => assert_eq!(
            context_window, 262_144,
            "the entry was saved with another number than the field showed"
        ),
        other => panic!("expected AddProvider, got {other:?}"),
    }
    // The form is ready for the next entry at the default, not at the number
    // the entry before it happened to carry.
    assert_eq!(
        app.p_window, "128000",
        "the field kept the last entry's window"
    );
    // Below the believable floor nothing is sent: the button stays off rather
    // than storing a limit nobody chose.
    app.p_window = "1000".into();
    frame(&mut app, &ctx, vec![]);
    let at = painted_label(&mut app, &ctx, "add").center();
    click_at(&mut app, &ctx, at);
    assert!(
        rx.try_recv().is_err(),
        "a 1000-token window was sent to be stored"
    );
}

/// Picking a model out of a fetched list is the one moment a machine writes
/// this number, and only because a person picked that model.
#[test]
fn picking_a_probed_model_fills_the_window_with_what_the_server_said() {
    let (mut app, _rx, ctx) = providers_form();
    app.probed = vec![probed("srv/big", Some(262_144))];
    frame(&mut app, &ctx, vec![]);
    pick_probed_model(
        &mut app,
        &ctx,
        "— model (fetch or type below) —",
        "srv/big · 262144 ctx",
    );
    assert_eq!(app.p_model, "srv/big", "the model itself was not picked");
    assert_eq!(
        app.p_window, "262144",
        "the fetched number never reached the field"
    );
    assert!(
        app.error.is_none(),
        "a probe that answered still warned: {:?}",
        app.error
    );
}

/// `0` is what an endpoint answers while it is still loading its models. It
/// is not a small window but an answer about nothing, so a DIFFERENT model
/// than the one in the form starts at the default - out loud, because a quiet
/// 128000 beside a model serving 262144 is the mistake this field exists to
/// make impossible.
#[test]
fn a_model_that_states_no_window_starts_at_the_default_and_says_so() {
    let (mut app, _rx, ctx) = providers_form();
    app.probed = vec![probed("srv/quiet", Some(0))];
    app.p_window = "999999".into();
    frame(&mut app, &ctx, vec![]);
    pick_probed_model(
        &mut app,
        &ctx,
        "— model (fetch or type below) —",
        "srv/quiet · 0 ctx",
    );
    assert_eq!(
        app.p_window, "128000",
        "an unusable probe number was taken for a window"
    );
    let (msg, _, ok) = app
        .error
        .clone()
        .expect("the fallback was taken in silence");
    assert!(!ok, "a warning was painted as a confirmation: {msg}");
    assert!(
        msg.contains("srv/quiet") && msg.contains("128000"),
        "the warning does not say what fell back to what: {msg}"
    );
}

/// The same model picked again is not a new decision: the field already holds
/// the number this entry carries - or one a person typed and meant - and a
/// probe with nothing to say does not get to spend it.
#[test]
fn a_probe_that_says_nothing_about_the_model_already_chosen_keeps_its_number() {
    let (mut app, _rx, ctx) = providers_form();
    app.probed = vec![probed("srv/quiet", Some(0))];
    app.p_model = "srv/quiet".into();
    app.p_window = "131072".into();
    frame(&mut app, &ctx, vec![]);
    pick_probed_model(&mut app, &ctx, "srv/quiet", "srv/quiet · 0 ctx");
    assert_eq!(
        app.p_window, "131072",
        "a probe that answered nothing overwrote the window this entry carries"
    );
    assert!(
        app.error.is_some(),
        "the failed probe passed without a word"
    );
}

/// The fold algorithm is a decision a person makes in the window, so the test
/// drives the control the way a click does: Settings, the Tools page, the
/// Compaction combo, "digest". What must leave the app is the COMMAND — the
/// daemon's half of this is `daemon::tests::compaction`.
#[test]
fn the_compaction_choice_is_one_click_away_and_leaves_the_app_as_a_command() {
    use_settings_file(std::env::temp_dir().join("sca-gui-fold-algo-test.json"));
    let ctx = Context::default();
    ctx.set_pixels_per_point(1.0);
    setup_fonts(&ctx);
    let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::unbounded_channel();
    let (_tx, msg_rx) = crossbeam_channel::unbounded();
    let mut app = App::new(cmd_tx, msg_rx);
    app.settings_open = true;
    // A first frame lays out panels from the previous frame's sizes: click only
    // what has converged.
    for _ in 0..3 {
        frame(&mut app, &ctx, vec![]);
    }
    let text_at = |app: &mut App, want: &str| -> Option<egui::Pos2> {
        let out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
        let mut pos = None;
        for cs in &out.shapes {
            if let egui::Shape::Text(ts) = &cs.shape
                && ts.galley.text() == want
            {
                pos = Some(ts.pos + ts.galley.rect.center().to_vec2());
            }
        }
        out.drop_without_applying_deltas();
        pos
    };
    let click = |app: &mut App, pos: egui::Pos2| {
        for pressed in [true, false] {
            frame(
                app,
                &ctx,
                vec![Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::default(),
                }],
            );
        }
    };

    let painted = text_at(&mut app, "edit tool").is_none();
    assert!(
        painted,
        "the Tools page must not be open before the nav is clicked"
    );
    let nav = text_at(&mut app, "tools").expect("no tools page in the nav");
    click(&mut app, nav);
    let combo = text_at(&mut app, "llm summary").expect("the Compaction combo shows no choice");
    click(&mut app, combo);
    let digest = text_at(&mut app, "digest").expect("the combo opened with nothing to pick");
    click(&mut app, digest);
    frame(&mut app, &ctx, vec![]);

    assert_eq!(
        app.fold_algo,
        harness_core::compact::FoldAlgo::Digest,
        "picking digest did not reach the app"
    );
    match cmd_rx.try_recv() {
        Ok(UiCmd::SetFoldAlgo(harness_core::compact::FoldAlgo::Digest)) => {}
        other => panic!("the choice did not leave as a command: {other:?}"),
    }
}

/// The proxy page delivers its form to the worker: the checkbox switch sends
/// on the click, and "apply" sends host + port — and stays off while the port
/// is not a number, so a half-typed form never reaches the daemon.
#[test]
fn the_proxy_page_sends_its_form_to_the_worker() {
    let (mut app, mut cmd_rx, ctx) = harness();
    app.settings_open = true;
    app.settings_section = 3;
    // Let the window's layout converge: egui sizes a window from the previous
    // frame, so rects taken from the first frame are stale.
    for _ in 0..4 {
        frame(&mut app, &ctx, vec![]);
    }
    // The centre of a painted target; the deltas are dropped before the click.
    let center_of = |app: &mut App, needle: &str| -> egui::Pos2 {
        let out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
        let pos = text_rects(&out, needle)
            .first()
            .map(|r| r.center())
            .unwrap_or_else(|| panic!("{needle} was not painted"));
        out.drop_without_applying_deltas();
        pos
    };
    let click = |app: &mut App, pos: egui::Pos2| {
        for pressed in [true, false] {
            frame(
                app,
                &ctx,
                vec![Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::default(),
                }],
            );
        }
        frame(app, &ctx, vec![]);
    };

    // The checkbox flips and sends the form as it stands — empty fields, port 0.
    let cb = center_of(&mut app, "send all provider traffic through it");
    click(&mut app, cb);
    match cmd_rx.try_recv() {
        Ok(UiCmd::SetProxy {
            enabled,
            host,
            port,
        }) => {
            assert!(enabled);
            assert_eq!(host, "");
            assert_eq!(port, 0);
        }
        other => panic!("the checkbox did not send the form: {other:?}"),
    }

    // A typed form: apply sends it — and stays off while the port is not a
    // number, so a half-typed form never reaches the daemon.
    app.proxy_host = "127.0.0.1".into();
    app.proxy_port = "70000".into(); // out of u16 range
    frame(&mut app, &ctx, vec![]);
    let apply = center_of(&mut app, "apply");
    click(&mut app, apply);
    assert!(
        cmd_rx.try_recv().is_err(),
        "apply sent a port it cannot parse"
    );

    app.proxy_port = "2080".into();
    frame(&mut app, &ctx, vec![]);
    let apply = center_of(&mut app, "apply");
    click(&mut app, apply);
    match cmd_rx.try_recv() {
        Ok(UiCmd::SetProxy {
            enabled,
            host,
            port,
        }) => {
            assert!(enabled);
            assert_eq!(host, "127.0.0.1");
            assert_eq!(port, 2080);
        }
        other => panic!("apply did not send the form: {other:?}"),
    }
}
