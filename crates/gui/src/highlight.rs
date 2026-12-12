//! syntect-backed source highlighting for the file tabs and the Changes view.
//!
//! Files are highlighted once on open (whole-content pass); rendering then
//! just paints cached colored spans per line.
//!
//! What this module adds on top of syntect is a contrast floor: a theme's colours
//! were chosen against that theme's OWN background, while this app paints them on
//! egui's panel fill (and on the diff's tinted bands), so a colour can leave its
//! author readable and arrive unreadable. [`page_backgrounds`] is the page as this
//! app really paints it, and every colour is lifted to [`MIN_CONTRAST`] against it
//! once, at load.

use egui::Color32;
use syntect::easy::HighlightLines;
use syntect::highlighting::{Color, Theme, ThemeSet};
use syntect::parsing::{SyntaxReference, SyntaxSet};

/// The lowest contrast a painted colour may have against the page under it.
/// 4.5 is WCAG AA for small text, and this IS small text: the file tab and the
/// diff paint at 13.5 px. It is also roughly where a well-kept dark theme already
/// sits (VS Code Dark+'s comment green measures 4.9:1 on its own page), so
/// lifting to this line corrects what was genuinely unreadable and leaves a theme
/// that already reads exactly as its author drew it.
const MIN_CONTRAST: f32 = 4.5;

/// The diff's two colours, exactly as authored: git's green for an added line and
/// red for a removed one, at full strength for the gutter sign and at a low alpha
/// for the band a changed line sits on.
///
/// They live HERE because this module is what has to stay readable on the bands —
/// [`page_backgrounds`] composites them — and [`crate::app::pane`] paints these
/// same constants, so a palette tuned to this page reads on the bands too. Both
/// forms are written out because `Color32` stores its rgb PREMULTIPLIED: the
/// band's own bytes are `(10, 30, 13, 40)`, and un-premultiplying them rounds
/// (`to_opaque()` of that green is `#40b953`, not `#3fb950`), so the gutter sign
/// takes its colour from `ADDED`/`REMOVED` rather than from the band.
/// `highlight/tests.rs` pins both, and the composites, so the four cannot drift.
pub(crate) const ADDED: Color32 = Color32::from_rgb(63, 185, 80);
pub(crate) const REMOVED: Color32 = Color32::from_rgb(248, 81, 73);
pub(crate) const ADDED_TINT: Color32 = Color32::from_rgba_unmultiplied_const(63, 185, 80, 40);
pub(crate) const REMOVED_TINT: Color32 = Color32::from_rgba_unmultiplied_const(248, 81, 73, 40);

/// `tint` laid over the opaque `over`: the pixel that ends up on screen where the
/// diff paints a band.
///
/// The blend happens in separate-alpha space on purpose: `Color32` stores its rgb
/// PREMULTIPLIED, so `tint.r()` of an alpha-40 green is 10, not 63 — reading the
/// channels directly composites a colour three times too dark and quietly makes a
/// band look darker than the page it brightens.
fn composite(tint: Color32, over: Color32) -> Color32 {
    let [r, g, b, a] = tint.to_srgba_unmultiplied();
    let a = a as u32;
    let m = |t: u8, o: u8| (((t as u32 * a) + (o as u32 * (255 - a))) / 255) as u8;
    Color32::from_rgb(m(r, over.r()), m(g, over.g()), m(b, over.b()))
}

/// WCAG relative luminance.
fn luminance(c: Color32) -> f32 {
    let f = |v: u8| {
        let v = v as f32 / 255.0;
        if v <= 0.03928 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * f(c.r()) + 0.7152 * f(c.g()) + 0.0722 * f(c.b())
}

/// The WCAG contrast ratio of `fg` against `bg` (1.0 … 21.0).
pub(crate) fn contrast(fg: Color32, bg: Color32) -> f32 {
    let (a, b) = (luminance(fg), luminance(bg));
    let (hi, lo) = if a > b { (a, b) } else { (b, a) };
    (hi + 0.05) / (lo + 0.05)
}

/// The three backgrounds a highlighted line can sit on: the page itself, and the
/// two diff bands on top of it.
///
/// The fill is read off egui's own `Visuals` for the theme the window resolved to
/// — the same defaults the window paints with (dark: gray 27 = `#1b1b1b`, which is
/// what a screenshot of this app's Changes view measures). It cannot be read from
/// a live `Ui`, because highlighting runs off the window's thread.
pub(crate) fn page_backgrounds(dark: bool) -> [Color32; 3] {
    let visuals = if dark {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };
    let page = visuals.panel_fill;
    [
        page,
        composite(ADDED_TINT, page),
        composite(REMOVED_TINT, page),
    ]
}

/// `from` moved `t` of the way to `to`, per channel.
fn mix(from: Color32, to: Color32, t: f32) -> Color32 {
    let m = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * t).clamp(0.0, 255.0) as u8;
    Color32::from_rgb(
        m(from.r(), to.r()),
        m(from.g(), to.g()),
        m(from.b(), to.b()),
    )
}

/// The colour to paint with: `fg` itself once it clears [`MIN_CONTRAST`] on every
/// one of `bgs`, otherwise that same colour walked toward white (a dark page) or
/// black (a light one) until it does.
///
/// Walking toward the far end rather than re-deriving a hue keeps the colour the
/// reader recognizes — a lifted comment is still a gray comment, still bluer than
/// it is red — and the search stops at the FIRST step that clears every
/// background, so what is lifted is the minimum, not the whole range.
fn readable(fg: Color32, bgs: &[Color32]) -> Color32 {
    let clears = |c: Color32| bgs.iter().all(|b| contrast(c, *b) >= MIN_CONTRAST);
    if clears(fg) {
        return fg;
    }
    let far = if luminance(bgs[0]) < 0.5 {
        Color32::WHITE
    } else {
        Color32::BLACK
    };
    // Contrast is monotone along the segment (every channel moves the same way),
    // so a bisection finds the first step that clears rather than guessing one.
    let (mut lo, mut hi) = (0.0f32, 1.0f32);
    while hi - lo > 0.004 {
        let mid = (lo + hi) * 0.5;
        if clears(mix(fg, far, mid)) {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    mix(fg, far, hi)
}

/// Lift every colour a theme can hand out to the floor, once, at load.
///
/// It is done here and not at paint time because the lift is a property of the
/// palette, not of a line: a span's colour comes out of a scope match this module
/// owns, and doing it per span would redo a hundred rules per painted line.
/// `ThemeItem.style` is a `StyleModifier`, so a rule that names no colour keeps
/// `None` and inherits — only the colours a theme actually chose are touched, and
/// one that already reads is left byte for byte.
fn lift(theme: &mut Theme, dark: bool) {
    let bgs = page_backgrounds(dark);
    let one = |c: Color| {
        let lifted = readable(Color32::from_rgb(c.r, c.g, c.b), &bgs);
        Color {
            r: lifted.r(),
            g: lifted.g(),
            b: lifted.b(),
            // syntect keeps an alpha a tmTheme can carry; this app paints opaque
            // (`to_color32` drops it), so the lift moves the colour and leaves the
            // channel exactly as the theme wrote it.
            a: c.a,
        }
    };
    if let Some(fg) = theme.settings.foreground {
        theme.settings.foreground = Some(one(fg));
    }
    for item in &mut theme.scopes {
        if let Some(fg) = item.style.foreground {
            item.style.foreground = Some(one(fg));
        }
    }
}

#[cfg(test)]
mod tests;

/// One rendered line: colored (text, color) spans.
pub type Line = Vec<Span>;

#[derive(Clone, Debug)]
pub struct Span {
    pub text: String,
    pub color: Color32,
}

pub struct Highlighter {
    ss: SyntaxSet,
    default_fg: Color32,
    theme: Theme,
}

fn to_color32(c: Color) -> Color32 {
    Color32::from_rgb(c.r, c.g, c.b)
}

impl Highlighter {
    /// Loads the bundled syntaxes/themes — a few hundred ms; run it off the
    /// first frame (lazily, on the first file opened), once per theme.
    ///
    /// `dark` is the theme the WINDOW resolved to, and it has to be the right one:
    /// the light palette's default foreground is `#333` and this app's dark page is
    /// `#1b1b1b`, so a dark window handed the light palette draws every identifier
    /// and every argument list at 1.4:1 — the "variables are invisible" report of
    /// 2026-12-04, whose cause was one highlighter for the whole process rather
    /// than one per theme (`pump::highlighter`). Note that the floor below cannot
    /// rescue that: lifting is done per theme, so a wrong `dark` lifts the wrong
    /// palette.
    pub fn load(dark: bool) -> Self {
        let ss = SyntaxSet::load_defaults_newlines();
        let ts = ThemeSet::load_defaults();
        let want = if dark {
            "base16-ocean.dark"
        } else {
            "InspiredGitHub"
        };
        let mut theme = ts
            .themes
            .get(want)
            .or_else(|| ts.themes.get("base16-ocean.dark"))
            .cloned()
            .expect("syntect ships default themes");
        lift(&mut theme, dark);
        let default_fg = theme
            .settings
            .foreground
            .map(to_color32)
            // A theme without a foreground setting: this is what an unknown syntax
            // paints with, so it clears the floor too rather than trusting it.
            .unwrap_or_else(|| readable(Color32::from_rgb(205, 214, 224), &page_backgrounds(dark)));
        Self {
            ss,
            default_fg,
            theme,
        }
    }

    fn syntax_for(&self, path: &str) -> Option<&SyntaxReference> {
        let p = std::path::Path::new(path);
        if let Some(ext) = p.extension().and_then(|e| e.to_str())
            && let Some(s) = self.ss.find_syntax_by_extension(ext)
        {
            return Some(s);
        }
        // names the extension matcher misses (Dockerfile, Makefile…)
        let name = p.file_name()?.to_string_lossy().to_lowercase();
        match name.as_str() {
            "dockerfile" => self.ss.find_syntax_by_token("Dockerfile"),
            "makefile" => self.ss.find_syntax_by_token("Makefile"),
            _ => None,
        }
    }

    /// Plain uncolored lines (fallback for unknown syntaxes).
    fn plain_lines(&self, text: &str) -> Vec<Line> {
        text.lines()
            .map(|l| {
                vec![Span {
                    text: l.to_string(),
                    color: self.default_fg,
                }]
            })
            .collect()
    }

    pub fn highlight(&self, path: &str, text: &str) -> Vec<Line> {
        let Some(syntax) = self.syntax_for(path) else {
            return self.plain_lines(text);
        };
        let mut hl = HighlightLines::new(syntax, &self.theme);
        let mut out = Vec::with_capacity(text.lines().count());
        for line in text.lines() {
            match hl.highlight_line(line, &self.ss) {
                Ok(ranges) => out.push(
                    ranges
                        .into_iter()
                        .map(|(style, s)| Span {
                            text: s.to_string(),
                            color: to_color32(style.foreground),
                        })
                        .collect(),
                ),
                Err(_) => out.push(vec![Span {
                    text: line.to_string(),
                    color: self.default_fg,
                }]),
            }
        }
        out
    }
}
