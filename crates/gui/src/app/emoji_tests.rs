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
