use super::*;

/// The whole reason for the 0.37 upgrade: emoji must come back as real
/// COLOR glyphs (Segoe UI Emoji via the system font provider), not as
/// tofu or monochrome outlines. `Glyph::is_color` is set by epaint
/// exactly when the glyph was rasterized from a color font.
#[test]
fn star_glyphs_not_tofu() {
    let ctx = Context::default();
    ctx.set_pixels_per_point(1.0);
    setup_fonts(&ctx);
    ctx.set_missing_glyph_policy(egui::MissingGlyphPolicy::Panic);
    ctx.run_ui(egui::RawInput::default(), |ui| {
        ui.label("a ★ b ☆ c ⚙ d ⟳ e ✓ f ✏ g ↻");
    })
    .drop_without_applying_deltas();
}

/// Needs an OS color-emoji font (Segoe UI Emoji here), i.e. the shipped
/// Windows target: a bare Linux box (CI containers) installs no emoji
/// font at all, so the provider answers nothing and this has nothing to
/// assert — the face chain itself is covered by the other font tests.
#[cfg(windows)]
#[test]
fn emoji_render_as_color_glyphs() {
    let ctx = Context::default();
    ctx.set_pixels_per_point(1.0);
    setup_fonts(&ctx);
    let out = ctx.run_ui(egui::RawInput::default(), |ui| {
        ui.label(
            "smile \u{1F642} rocket \u{1F680} family \u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}",
        );
    });
    let mut color = 0;
    let mut tofu = 0;
    for cs in &out.shapes {
        if let egui::Shape::Text(ts) = &cs.shape {
            for row in &ts.galley.rows {
                for g in &row.glyphs {
                    if g.chr == '\u{FFFD}' || g.is_color {
                        if g.is_color {
                            color += 1;
                        } else {
                            tofu += 1;
                        }
                    }
                }
            }
        }
    }
    let mut out = out;
    out.textures_delta.clear();
    assert!(
        color >= 3,
        "expected color emoji glyphs, got {color} (tofu: {tofu})"
    );
    assert_eq!(tofu, 0, "some emoji fell back to tofu");
}

/// The code block's copy button must not carry egui's hover outline: a
/// rounded-rect stroke hugging the galley reads as a mis-shaped frame the
/// icon touches (owner's report, 2026-12-14). Hover feedback is a soft fill
/// behind the glyph instead.
#[cfg(windows)]
#[test]
fn code_block_copy_button_hover_has_no_outline() {
    use egui_commonmark::CommonMarkViewer;
    let ctx = Context::default();
    ctx.set_pixels_per_point(1.0);
    setup_fonts(&ctx);
    let md = "```\nhello\n```\n";
    let mut cache = egui_commonmark::CommonMarkCache::default();
    let out = ctx.run_ui(egui::RawInput::default(), |ui| {
        CommonMarkViewer::new().show(ui, &mut cache, md);
    });
    let mut btn = None;
    for cs in &out.shapes {
        if let egui::Shape::Text(ts) = &cs.shape
            && ts.galley.text().trim() == "\u{1F4CB}"
        {
            btn = Some(egui::Rect::from_min_size(ts.pos, ts.galley.size()));
        }
    }
    let btn = btn.expect("copy button painted");
    let mut out = out;
    out.textures_delta.clear();
    let mut raw = egui::RawInput::default();
    raw.events.push(egui::Event::PointerMoved(btn.center()));
    let out = ctx.run_ui(raw, |ui| {
        CommonMarkViewer::new().show(ui, &mut cache, md);
    });
    // The code block's own frame spans the whole row; only shapes hugging the
    // button count.
    let near = |r: egui::Rect| r.left() >= btn.left() - 14.0 && r.right() <= btn.right() + 14.0;
    let mut outline = 0;
    let mut hover_fill = 0;
    for cs in &out.shapes {
        if let egui::Shape::Rect(r) = &cs.shape
            && near(r.rect)
        {
            if r.stroke.width > 0.0 {
                outline += 1;
            } else if r.fill != egui::Color32::TRANSPARENT {
                hover_fill += 1;
            }
        }
    }
    let mut out = out;
    out.textures_delta.clear();
    assert_eq!(
        outline, 0,
        "a hover outline is painted around the copy button"
    );
    assert_eq!(hover_fill, 1, "the soft hover fill is missing");
}
