//! The one claim this module makes about itself: a colour it hands out is
//! readable on the page this app paints. Everything below is measured against
//! [`page_backgrounds`] — the panel fill and the two diff bands — because that is
//! where the pixels land, not against the background a theme was authored on.

use crate::highlight::*;
use egui::Color32;

/// Float slack: the search stops within 0.004 of the boundary and keeps the side
/// that clears, so a lifted colour sits a hair over the floor, not on it.
const FLOOR: f32 = MIN_CONTRAST - 0.01;

/// Source that exercises the scopes the author could not read: doc and line
/// comments, an identifier each of `pub fn`, parameters, a number, a string.
const SRC: &str = "/// Docs for the widget.\npub fn render(ui: &mut Ui, alpha: u8) -> Color32 {\n    // a line comment\n    let total = ui.count() + 42;\n    format!(\"{} of {}\", total, alpha)\n}\n";

/// Every span of a highlighted file, with the text that carried it.
fn spans(dark: bool) -> Vec<(String, Color32)> {
    Highlighter::load(dark)
        .highlight("src/widget.rs", SRC)
        .into_iter()
        .flatten()
        .map(|s| (s.text, s.color))
        .collect()
}

#[test]
fn the_page_is_the_colour_a_screenshot_measured() {
    // The floor is only worth having if the page under it is the real one. Dark:
    // gray 27 = `#1b1b1b`, which is what a screenshot of this app's Changes view
    // measures behind the code.
    let dark = page_backgrounds(true);
    assert_eq!(dark[0], Color32::from_gray(27), "dark panel fill");
    let light = page_backgrounds(false);
    assert!(
        luminance(light[0]) > 0.7,
        "the light page should be a light page: {:?}",
        light[0]
    );
    // The bands are LIGHTER than a dark page — by about three times in relative
    // luminance — which is the whole reason they are part of the floor's input: a
    // palette tuned to the page alone arrives washed out on the changed lines.
    let page = dark[0];
    for band in &dark[1..] {
        assert!(
            luminance(*band) > luminance(page) * 2.0,
            "#{band:?} should be well off the page #{page:?}"
        );
    }
}

#[test]
fn a_colour_below_the_floor_is_lifted_and_stays_what_it_was() {
    let dark = page_backgrounds(true);
    // `base16-ocean.dark`'s comment gray: 3.4:1 on this page, 2.6:1 on a band.
    let comment = Color32::from_rgb(0x65, 0x73, 0x7E);
    assert!(contrast(comment, dark[0]) < MIN_CONTRAST);
    let lifted = readable(comment, &dark);
    for bg in dark {
        assert!(
            contrast(lifted, bg) >= FLOOR,
            "lifted {lifted:?} still fails on {bg:?}"
        );
    }
    // Still a cool gray, not white: the lift walks toward white by the smallest
    // step that reads, so the colour keeps the hue its reader recognizes.
    assert_ne!(lifted, Color32::WHITE);
    assert!(
        lifted.b() > lifted.r(),
        "a lifted blue-gray stays blue-gray: {lifted:?}"
    );
    assert!(lifted.g() > lifted.r(), "and stays off red: {lifted:?}");
}

#[test]
fn a_colour_that_already_reads_is_left_byte_for_byte() {
    let dark = page_backgrounds(true);
    let fg = Color32::from_rgb(0xC0, 0xC5, 0xCE);
    assert!(contrast(fg, dark[0]) > MIN_CONTRAST);
    assert_eq!(readable(fg, &dark), fg, "a readable colour is not re-tuned");
    let light = page_backgrounds(false);
    let ink = Color32::from_rgb(0x33, 0x33, 0x33);
    assert!(contrast(ink, light[0]) > MIN_CONTRAST);
    assert_eq!(readable(ink, &light), ink);
}

#[test]
fn nothing_the_highlighter_paints_falls_below_the_floor() {
    // The claim the whole module exists for, over both themes and all three
    // backgrounds: no span a tab can end up painting is unreadable. This is what
    // a screenshot of 2026-12-04 could not get — there the identifiers of a real
    // file were `#333` on `#1b1b1b`, 1.4:1.
    for dark in [true, false] {
        let bgs = page_backgrounds(dark);
        let painted = spans(dark);
        assert!(!painted.is_empty(), "highlighting produced nothing");
        for (text, color) in &painted {
            for bg in bgs {
                assert!(
                    contrast(*color, bg) >= FLOOR,
                    "theme dark={dark}: {color:?} on {bg:?} is {:.2}:1 for {text:?} (at least {} required)",
                    contrast(*color, bg),
                    MIN_CONTRAST
                );
            }
        }
    }
}

#[test]
fn the_two_palettes_are_opposites_not_copies() {
    // Guards the OTHER half of the 2026-12-04 bug. A palette is picked by the
    // `dark` flag, so a request that asks for the wrong one is NOT rescued by the
    // floor: it lifts the wrong palette. So the two must stay far apart — and each
    // must stay as unreadable on the other page as the bug made it, which is the
    // measurement behind `pump::Highlighters` keeping a slot per theme.
    let dk = Highlighter::load(true).default_fg;
    let lt = Highlighter::load(false).default_fg;
    let dark_page = page_backgrounds(true)[0];
    let light_page = page_backgrounds(false)[0];
    assert!(
        contrast(dk, dark_page) > 7.0,
        "a dark page's own foreground should be bright: {dk:?}"
    );
    assert!(
        contrast(lt, light_page) > 7.0,
        "a light page's own foreground should be dark: {lt:?}"
    );
    assert!(
        contrast(dk, light_page) < 2.0,
        "light ink on a light page: {dk:?}"
    );
    assert!(
        contrast(lt, dark_page) < 2.0,
        "dark ink on a dark page is {lt:?} — 1.4:1, what the author could not read"
    );
}

#[test]
fn an_unknown_syntax_still_clears_the_floor() {
    // No matching syntax: one plain span in the theme's fallback foreground.
    let bgs = page_backgrounds(true);
    for line in Highlighter::load(true).highlight("notes.zzz", "just some text\n") {
        for span in line {
            assert!(
                contrast(span.color, bgs[0]) >= FLOOR,
                "fallback colour {:?}",
                span.color
            );
        }
    }
}

#[test]
fn the_band_constants_are_the_colours_their_author_wrote() {
    // The gutter sign takes its colour from the authored constants, not from the
    // band: `Color32` stores its rgb PREMULTIPLIED, so un-premultiplying an
    // alpha-40 green rounds it (`to_opaque()` of the band is `#40b953`, not
    // `#3fb950`) and a sign painted from the band would carry a shade nobody
    // chose. The band's own bytes are `(10, 30, 13, 40)` for the same reason —
    // which is why `composite` blends in separate-alpha space.
    assert_eq!(ADDED, Color32::from_rgb(63, 185, 80));
    assert_eq!(REMOVED, Color32::from_rgb(248, 81, 73));
    assert_eq!(ADDED_TINT.to_srgba_unmultiplied()[3], 40);
    assert_eq!(REMOVED_TINT.to_srgba_unmultiplied()[3], 40);
    assert_eq!(ADDED_TINT.a(), 40);
    assert_eq!(REMOVED_TINT.a(), 40);
    // And the composites are the pixels behind a changed line on the dark page:
    // the green and red a screenshot measures there (~#203323, ~#3d2321). My blend
    // truncates where egui rounds, so these are within a unit of the painted
    // pixel — which is far below what any contrast decision turns on.
    let dark = page_backgrounds(true);
    assert_eq!(dark[1], Color32::from_rgb(32, 51, 35), "added band");
    assert_eq!(dark[2], Color32::from_rgb(61, 35, 33), "removed band");
    // A band colour must itself stay readable-against, i.e. never be so strong
    // that it eats the lifted palette.
    for bg in dark {
        assert!(
            luminance(bg) < 0.15,
            "a dark page's background should stay dark: {bg:?}"
        );
    }
}
