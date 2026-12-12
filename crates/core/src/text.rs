//! Grapheme-safe shrinking for text a human reads.
//!
//! Two failure modes get confused with each other, so they are stated apart:
//!
//! - Cutting a `String` at a byte offset that is not a UTF-8 char boundary
//!   PANICS (`String::truncate`, `&s[..n]`). Payload and tool-output caps guard
//!   against exactly that with a `floor_char_boundary` helper (see
//!   `repetition.rs`, `tools/mod.rs`). That is the whole bar an LLM payload has
//!   to clear, and this module is not its business.
//! - Cutting at a *char* boundary produces valid UTF-8 but can land INSIDE an
//!   extended grapheme cluster: `е` + U+0301, a ZWJ family 👨‍👩‍👧, a flag made of two
//!   regional indicators, `❤` + U+FE0F. A half cluster renders as a broken
//!   glyph, and an orphan combining mark composes with whatever follows it, so
//!   the `…` appended after it inherits the accent. Only user-visible text needs
//!   this second, higher bar: titles, chips, previews, notifications.

use unicode_segmentation::UnicodeSegmentation;

/// First `n` extended grapheme clusters of `s`, and whether anything was left
/// off. One pass: it stops after `n` clusters and peeks for exactly one more.
pub fn take_graphemes(s: &str, n: usize) -> (String, bool) {
    let mut rest = s.graphemes(true);
    let mut out = String::with_capacity(s.len().min(n.saturating_mul(4)));
    for _ in 0..n {
        match rest.next() {
            Some(g) => out.push_str(g),
            None => return (out, false),
        }
    }
    (out, rest.next().is_some())
}

/// Last `n` graphemes of `s`, and whether anything was dropped from the FRONT.
/// The front needs the same care as the tail: text cut so that it starts
/// mid-cluster opens with a combining mark that has no base to sit on.
pub fn take_graphemes_tail(s: &str, n: usize) -> (String, bool) {
    let all: Vec<&str> = s.graphemes(true).collect();
    if all.len() <= n {
        return (s.to_string(), false);
    }
    (all[all.len() - n..].concat(), true)
}

/// The first `n` graphemes plus `…` when `s` was longer. `n` counts clusters,
/// not `chars`: a family emoji costs 1, not 7.
pub fn ellipsize(s: &str, n: usize) -> String {
    let (cut, rest) = take_graphemes(s, n);
    if rest { format!("{cut}…") } else { cut }
}

#[cfg(test)]
mod tests;
