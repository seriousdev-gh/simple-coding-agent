// The windows own skin: what it looks like, where that is stored, and the
// sizes the settings window opens at.
//
// Nothing here knows about sessions or the daemon. This is the half of the GUI
// that survives a restart unchanged, which is why it reads and writes its own
// small file (gui_settings_path) instead of the session database.

use super::*;

/// A hint paragraph of a settings page, PLACED at a rect no wider than
/// `SETTINGS_HINT_W` instead of flowed into the page. A `Label` wraps at
/// `available_width`, and a scroll area measures its content with UNBOUNDED
/// width, so a flowed hint hands the settings window its own unwrapped length to
/// open at: measured 2026-11-29, one hint 375 px long opened the window 534 px
/// wide against a floor of 520, and the 14 px were never handed back. Placed, it
/// wraps where the narrowest window would wrap it and stops deciding the size of
/// the window it sits in.
pub(super) fn settings_hint(ui: &mut Ui, text: RichText) {
    let w = ui.available_width().min(SETTINGS_HINT_W);
    let at = ui.cursor().min;
    ui.scope_builder(
        egui::UiBuilder::new()
            .max_rect(egui::Rect::from_min_size(at, egui::vec2(w, 0.0)))
            .layout(egui::Layout::top_down(egui::Align::Min)),
        |ui| {
            ui.add(egui::Label::new(text).wrap());
        },
    );
}

/// The settings page's scroll area, in one place because its bounds are the
/// whole story of that window.
///
/// A window in 0.37 has NO size of its own: `Window::show_dyn` hands its
/// `Resize` a `resizable(false)` ("we resize it manually") and `Resize::end`
/// then takes `size = last_content_size` on both axes - the comment there reads
/// "probably a window". `min_size`, `max_size` and `default_size` on the Window
/// only decide the rect the page is OFFERED. So the page decides:
///
/// * shrunk to its content (the default `auto_shrink`): a three-control page was
///   a 99 px window, and no drag of the corner could grow it - the author's "the
///   height always matches the length of the content", 2026-11-29;
/// * capped (`max_height(520)`, which used to sit here): the page capped the
///   WINDOW at 568 px and the bottom edge had nothing to grow into;
/// * with neither: the provider page grew the window to 1052 px, past the bottom
///   edge of this 1080-logical screen.
///
/// `auto_shrink([false, false])` is the answer: the page takes the height the
/// window offers, so the window keeps the height it was given and a drag has
/// `SETTINGS_MIN.y..SETTINGS_MAX.y` to work in. The FLOOR is only insurance
/// against a page that asks for nothing, and it stays under the window's floor
/// on purpose: at the full 420 it outvotes `min_size` by the title bar and the
/// window margins, and the window opens taller than the size it is meant to.
pub(super) fn settings_page() -> ScrollArea {
    ScrollArea::vertical()
        .id_salt("settings-page")
        .auto_shrink([false, false])
        .min_scrolled_height(SETTINGS_MIN.y - 120.0)
}

/// The width a settings-page hint wraps at: what the page has left in the
/// narrowest window it may be — 520 less the window margins, the 132 px tab
/// column and the gutter between them.
pub(super) const SETTINGS_HINT_W: f32 = 356.0;

pub fn setup_fonts(ctx: &Context) {
    let mut fonts = egui::FontDefinitions::default();
    let mut loaded = false;
    if let Ok(data) = std::fs::read("C:/Windows/Fonts/segoeui.ttf") {
        fonts.font_data.insert(
            "segoe".to_owned(),
            Arc::new(egui::FontData::from_owned(data)),
        );
        loaded = true;
    }
    // Iosevka is baked into the binary (OFL; assets/) so the app's look never
    // depends on which fonts the user happens to have installed. It leads
    // BOTH families (below): one face for text and code also removes the
    // cross-face baseline problem entirely — egui_commonmark bottom-aligns
    // every markdown segment as its own label, and a proportional/monospace
    // mix shows that as inline code floating off the text line (Consolas sat
    // 2.2px above Segoe UI; the Cascadia replacement needed a y-offset
    // nudge). The baked subset holds everything the app renders as text —
    // Latin, Cyrillic, Greek, punctuation, arrows, box drawing, Powerline —
    // and deliberately NOTHING >= U+2600, so pictographs and emoji keep
    // resolving through the symbols face and the OS COLOR provider (see the
    // symbols block: a curated face answering 🎉-range glyphs once produced
    // half-color chat).
    fonts.font_data.insert(
        "iosevka".to_owned(),
        Arc::new(egui::FontData::from_owned(IOSEVKA_TEXT.to_vec())),
    );
    if loaded && let Some(prop) = fonts.families.get_mut(&egui::FontFamily::Proportional) {
        prop.insert(0, "segoe".to_owned());
    }
    // Iosevka leads both families; Segoe UI and the egui defaults stay behind
    // it as Latin fallback, the curated symbols face and the system provider
    // close the chain.
    for family in [egui::FontFamily::Monospace, egui::FontFamily::Proportional] {
        if let Some(list) = fonts.families.get_mut(&family) {
            list.insert(0, "iosevka".to_owned());
        }
    }
    // Symbols face, baked in: a DejaVu Sans SUBSET holding only the glyphs
    // the machine's fonts cannot answer deterministically (★☆⟳ …) plus the
    // text-adjacent ranges (arrows, math, box drawing — deliberately
    // monochrome). Pictographic emoji (>= U+2600 that Segoe UI Emoji also
    // covers) were subset OUT on purpose: as the last curated face this font
    // used to answer ❤☀⛄🎉 with monochrome outlines before the system
    // provider could, producing half-color/half-mono chat. Without them every
    // emoji resolves through the provider to the OS COLOR emoji font.
    // DejaVu changes are public domain (see assets/DejaVu-LICENSE.txt).
    {
        fonts.font_data.insert(
            "symbols".to_owned(),
            Arc::new(egui::FontData::from_owned(DEJAVU_SYMBOLS.to_vec())),
        );
        for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
            if let Some(list) = fonts.families.get_mut(&family) {
                list.push("symbols".to_owned());
            }
        }
    }
    ctx.set_fonts(fonts);

    // Everything the curated fonts don't cover — CJK, symbol icons, and
    // color emoji (Segoe UI Emoji on Windows) — is fetched from the OS font
    // catalog on demand by fontique.
    ctx.add_font_provider(Arc::new(
        egui_system_font_provider::SystemFontProvider::new(),
    ));

    // Buttons only change the OS cursor through this global option in egui
    // 0.31; without it clickable widgets keep the I-beam of the text under
    // them.
    ctx.all_styles_mut(|style| {
        style.visuals.interact_cursor = Some(egui::CursorIcon::PointingHand);
    });

    // egui's default Monospace is 13px while Body is 14px; markdown inline
    // code renders as a separate label bottom-aligned against body text, and
    // the size/metrics gap shifts its baseline visibly upward.
    ctx.all_styles_mut(|style| {
        let body = style.text_styles[&egui::TextStyle::Body].size;
        style
            .text_styles
            .insert(egui::TextStyle::Monospace, egui::FontId::monospace(body));
    });
}

/// The settings window's bounds, in one place. It OPENS at the floor (the
/// `default_size` in `render` is `SETTINGS_MIN`) because the author works in one
/// page at a time and drags the corner when a list needs the room — 2026-11-29:
/// "make it open at min_size [520,420], it opens too tall", after it had opened
/// at 680x780 for a month. One constant for the opening size and for what a drag
/// may not go below, so the two cannot drift apart.
pub(super) const SETTINGS_MIN: egui::Vec2 = egui::Vec2::new(520.0, 420.0);
pub(super) const SETTINGS_MAX: egui::Vec2 = egui::Vec2::new(1200.0, 1000.0);

// A test can name its OWN settings file, and that choice is per THREAD, not
// process-wide. `SCA_GUI_SETTINGS` is process-wide, so a test that set it moved
// every test running beside it onto that path, and `save_look` — which reads the
// variable at the moment of a click — wrote one test's settings into another
// test's file. That is how a theme assert started failing in a test that never
// touched the theme ("clicking Light left the window dark"), and no amount of
// retaking the same temp path fixes a race over one shared variable.
thread_local! {
    static TEST_SETTINGS_PATH: std::cell::RefCell<Option<std::path::PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

/// Route THIS THREAD's settings reads and writes to `p`. The whole point is that a
/// test doing so cannot disturb a test running next to it.
#[cfg(test)]
pub(super) fn use_settings_file(p: std::path::PathBuf) {
    TEST_SETTINGS_PATH.with(|s| *s.borrow_mut() = Some(p));
}

/// Where this run keeps its GUI prefs: next to the daemon db, unless a test named
/// its own file for this thread, or `SCA_GUI_SETTINGS` names one for the process.
pub(super) fn gui_settings_path() -> std::path::PathBuf {
    if let Some(p) = TEST_SETTINGS_PATH.with(|s| s.borrow().clone()) {
        return p;
    }
    match std::env::var_os("SCA_GUI_SETTINGS") {
        Some(p) => std::path::PathBuf::from(p),
        None => harness_core::paths::data_dir().join("gui_settings.json"),
    }
}

/// What the GUI keeps for itself between runs: how it looks. One file, one save
/// path - a setting that saved only its own key used to erase the others.
#[derive(Clone)]
pub struct GuiLook {
    pub font_px: f32,
    /// "dark" | "light" | "system"
    pub theme: String,
}

pub fn load_look() -> GuiLook {
    // A first run, and any unreadable or half-written file, follow the OS at the
    // size egui ships with: a look nobody chose should be the one the machine
    // already shows, not a preference this app imposes on a light desktop.
    let d = GuiLook {
        font_px: 14.0,
        theme: "system".into(),
    };
    let p = gui_settings_path();
    let Ok(text) = std::fs::read_to_string(&p) else {
        return d;
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else {
        // A file that exists but does not parse is left behind rather than
        // silently replaced: the first frame saves the default over it, and
        // without this the person's choice would vanish with no trace to read.
        std::fs::rename(&p, p.with_extension("json.corrupt")).ok();
        return d;
    };
    let num = |k: &str| v.get(k).and_then(|x| x.as_f64());
    GuiLook {
        font_px: num("font_px")
            .map(|f| f.clamp(10.0, 28.0) as f32)
            .unwrap_or(d.font_px),
        theme: match v.get("theme").and_then(|x| x.as_str()) {
            Some(t @ ("dark" | "light" | "system")) => t.to_string(),
            _ => d.theme,
        },
    }
}

/// The file THIS THREAD was told to use, if any. Tests name one for themselves;
/// nothing else does, which is also how `save_look` knows it may not write.
pub(super) fn named_settings_file() -> Option<std::path::PathBuf> {
    TEST_SETTINGS_PATH.with(|s| s.borrow().clone())
}

/// Save the look without losing a key this build does not know about: the file
/// is read, patched and written back, never replaced wholesale.
pub(super) fn save_look(look: &GuiLook) {
    // A TEST BUILD WRITES ONLY WHERE A TEST ASKED IT TO. `update` saves on its
    // first frame (the font branch, where `font_applied` starts as `None`), so
    // every test that renders an `App` was writing the author's real
    // `gui_settings.json` — ~100 of them, in parallel, at one file, and a read
    // landing inside somebody's write parses as nothing, which `load_look` reads
    // as "dark" and then happily saves back. Measured on 2026-12-01: starting
    // from `light`, one run in five left the file `dark`. That is the whole of
    // "restart turns the theme dark, sometimes not", and it was paid for by
    // whoever ran `cargo test` last. Same rule as `publish_running`, which a test
    // build likewise refuses to write.
    if cfg!(test) && named_settings_file().is_none() {
        return;
    }
    let p = gui_settings_path();
    if let Some(parent) = p.parent() {
        std::fs::create_dir_all(parent).ok();
    }
    let mut v = std::fs::read_to_string(&p)
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .unwrap_or_else(|| serde_json::json!({}));
    if !v.is_object() {
        v = serde_json::json!({});
    }
    if let Some(o) = v.as_object_mut() {
        o.insert("font_px".into(), serde_json::json!(look.font_px));
        o.insert("theme".into(), serde_json::json!(look.theme));
    }
    // Whole or not at all. `fs::write` truncates the file first, so any reader
    // arriving between the truncate and the last byte reads half a document and
    // gets the dark default from `load_look` — and this ran twice per restart in
    // one window (old instance closing, new one starting), so the window for it
    // was real. A rename replaces the target in one step.
    let tmp = p.with_extension("json.tmp");
    if std::fs::write(&tmp, v.to_string()).is_ok() {
        std::fs::rename(&tmp, &p).ok();
    }
}

/// Put a saved preference onto egui. "system" is deliberately not a decision
/// this app makes: it hands the theme back to the OS, and egui follows it - so a
/// laptop that goes dark at dusk takes this window with it. It is also the
/// default (`load_look`), and anything it does not recognize lands there rather
/// than on one fixed look.
pub fn apply_theme(ctx: &egui::Context, pref: &str) {
    match pref {
        "light" => ctx.set_theme(egui::Theme::Light),
        "dark" => ctx.set_theme(egui::Theme::Dark),
        _ => ctx.set_theme(egui::ThemePreference::System),
    }
}

// ---------------------------------------------------------------------------
// Fonts: one baked-in monospace face (Iosevka) leads everything; the app is
// fully monospace, fallbacks cover what its subset does not hold.
// ---------------------------------------------------------------------------

/// Text+code face, baked in (SIL OFL 1.1, see assets/Iosevka-LICENSE.txt).
pub(super) const IOSEVKA_TEXT: &[u8] = include_bytes!("../../assets/Iosevka-Regular.ttf");
/// The one place the agent's name is written, so the window title and the
/// landing page cannot drift apart.
pub(crate) const APP_NAME: &str = "Simple Coding Agent";
/// Same art as the window/taskbar icon (`assets/app.png`), baked in.
pub(super) const LOGO_PNG: &[u8] = include_bytes!("../../assets/app.png");

/// Misc-symbols face, baked in (public domain / Bitstream Vera, see
/// assets/DejaVu-LICENSE.txt).
pub(super) const DEJAVU_SYMBOLS: &[u8] = include_bytes!("../../assets/DejaVuSans.ttf");

/// Small clickable glyph (+/−/×): pointing-hand cursor and a soft circle
/// behind the glyph on hover, so it reads as a button.
pub(super) fn icon_button(ui: &mut Ui, glyph: &str) -> Response {
    let side = 16.0;
    let (_alloc, resp) = ui.allocate_at_least(egui::vec2(side, side), Sense::click());
    let rect = resp.rect;
    if resp.hovered() {
        let fill = if ui.visuals().dark_mode {
            Color32::from_gray(70)
        } else {
            Color32::from_gray(215)
        };
        ui.painter().circle_filled(rect.center(), 7.5, fill);
    }
    let color = if resp.hovered() {
        ui.visuals().strong_text_color()
    } else {
        ui.visuals().weak_text_color()
    };
    let font_id = ui
        .style()
        .text_styles
        .get(&egui::TextStyle::Small)
        .cloned()
        .unwrap_or_else(|| FontId::proportional(11.0));
    let galley = ui
        .painter()
        .layout_no_wrap(glyph.to_owned(), font_id, color);
    ui.painter()
        .galley(rect.center() - galley.size() * 0.5, galley, color);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}
