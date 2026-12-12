//! Repetition-loop defense for streaming completions.
//!
//! Quantized local models (seen with Qwen3-Next @ NVFP4 locally) fall
//! into decoder attractors: a short unit — typically the tool-call parameter
//! being generated, e.g. `<parameter=offset>\n1988\n</parameter` — repeats
//! verbatim for tens of thousands of tokens. Once such a blob is persisted it
//! is replayed every turn and keeps re-igniting the loop (in-context
//! imitation). This module cuts loops while streaming and scrubs stored
//! residue from the wire so old, already-poisoned sessions self-heal.

/// Byte-level tail scan: does `s` end with a unit of `min_unit..=max_unit`
/// bytes repeated at least `min_reps` times? Returns (unit_len, reps).
/// Byte comparison may split UTF-8 mid-unit; the unit just becomes opaque
/// bytes, which is correct for detection (callers trim on char boundaries).
pub fn find_tail_cycle(s: &str, min_reps: usize) -> Option<(usize, usize)> {
    find_tail_cycle_in(
        &s.as_bytes()[s.len().saturating_sub(min_reps * 400)..],
        min_reps,
    )
}

/// A pure-layout unit is not a decoder loop. 24 consecutive spaces is
/// ordinary deep Rust nesting (8 copies of a 3-byte unit!), and treating it
/// as a cycle did two kinds of damage: the streaming watchdog cut a perfectly
/// legal `edit` call (finish = "repetition" ended the turn — the agent just
/// stopped), and the scrubber folded indentation in every `read` of indented
/// code, so the marker text itself leaked back into what the model writes.
/// Only a truly runaway run — [`LAYOUT_MIN_REPS`] copies — still counts, so a
/// stream of nothing but spaces/line breaks is caught as before.
const LAYOUT_MIN_REPS: usize = 64;

/// Bytes carrying no visible content. Two families, and the boundary matters:
///
/// * ASCII that is not a letter or a digit - whitespace, structural bytes
///   (`}`, `]`, `,`, `;`) and separators (`-`, `=`, `#`, `*`, `|`, `.`, `~`).
///   A separator rule IS one small unit tiled many times: 72 dashes are 24
///   copies of `---`, and the watchdog used to cut exactly that out of a
///   `write` call's arguments, after which the mutation was refused as
///   "repaired".
/// * the letters of a JSON-escaped `\n` / `\r` / `\t` - arguments reach us
///   JSON-escaped, so a blank indented line is `\n` + N spaces, 26 opaque
///   bytes that are still nothing but layout.
///
/// Everything else is content, INCLUDING non-ASCII bytes: a Russian word
/// tiled 12 times is the classic decoder attractor of a Cyrillic model and
/// must stay cuttable at the prose threshold. A truly runaway run -
/// [`LAYOUT_MIN_REPS`] copies - is still caught whatever it is made of.
fn is_layout_byte(b: u8) -> bool {
    b.is_ascii() && (!b.is_ascii_alphanumeric() || matches!(b, b'n' | b'r' | b't'))
}

fn is_layout(unit: &[u8], reps: usize) -> bool {
    reps < LAYOUT_MIN_REPS && unit.iter().all(|&b| is_layout_byte(b))
}

fn find_tail_cycle_in(b: &[u8], min_reps: usize) -> Option<(usize, usize)> {
    const MAX_UNIT: usize = 200;
    let max_unit = MAX_UNIT.min(b.len() / min_reps.max(2));
    for u in 3..=max_unit {
        let block = u * min_reps;
        if block > b.len() {
            break;
        }
        let tail = &b[b.len() - block..];
        let unit = &tail[..u];
        if tail.chunks_exact(u).all(|c| c == unit) {
            let mut reps = min_reps;
            while (reps + 1) * u <= b.len()
                && &b[b.len() - (reps + 1) * u..b.len() - reps * u] == unit
            {
                reps += 1;
            }
            if !is_layout(unit, reps) {
                return Some((u, reps));
            }
            // layout only: keep probing longer units, a real loop can hide
            // behind the gap (`N spaces + token` tiled)
            continue;
        }
    }
    None
}

fn floor_char_boundary(s: &str, mut i: usize) -> usize {
    if i >= s.len() {
        return s.len();
    }
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// Streaming watchdog: if `s` has run into a repetition cycle at its tail,
/// cut it down to a single copy plus a visible marker. Returns whether a cut
/// was made. One kept copy is deliberate: the marker reads as "the harness
/// stopped a loop here", and the model that self-recovered at 5 reps (seen
/// live) is not punished — the threshold is what separates those cases.
pub fn trim_repetition_tail(s: &mut String) -> Option<usize> {
    let (u, reps) = find_tail_cycle(s, 8)?;
    let keep_from = s.len() - reps * u;
    let cut = floor_char_boundary(s, keep_from + u);
    s.truncate(cut);
    s.push_str(&format!(" [repetition x{reps} cut by harness]"));
    Some(reps)
}
/// Tool-call arguments are the agent's payload, not prose, so the watchdog is
/// deliberately lazier on them. A decoder attractor crosses this count within
/// a few hundred streamed bytes (the extra bill is a rounding error next to a
/// runaway), while a `write` body legitimately tiles the same short line
/// dozens of times: imports, table rows, `}` closers, a divider.
pub const ARGS_MIN_REPS: usize = 32;

/// Where the watchdog cut: the byte offset of the kept copy inside the string
/// as it was before the cut, the unit itself, and how many times it ran.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cut {
    pub offset: usize,
    pub unit: String,
    pub reps: usize,
}

impl Cut {
    /// One line for a tool result: enough to rewrite the offending line.
    pub fn describe(&self) -> String {
        format!(
            "at byte {} of the arguments the {}-byte unit {:?} repeated {} times",
            self.offset,
            self.unit.len(),
            crate::text::ellipsize(&self.unit, 80),
            self.reps
        )
    }
}

/// `trim_repetition_tail` for tool-call arguments, and MARKER-FREE: a marker
/// inside a JSON document breaks the document, and its text then rides along
/// in whatever the model copies next. The caller gets a [`Cut`] and reports it
/// in its own words.
pub fn trim_args_repetition_tail(s: &mut String) -> Option<Cut> {
    let (u, reps) = find_tail_cycle(s, ARGS_MIN_REPS)?;
    let start = s.len() - reps * u;
    let keep = floor_char_boundary(s, start + u);
    let unit = String::from_utf8_lossy(&s.as_bytes()[start..keep]).into_owned();
    s.truncate(keep);
    Some(Cut {
        offset: start,
        unit,
        reps,
    })
}

/// Whole-string scrubber for persisted content and the wire: every run of a
/// unit repeated `min_reps`+ times collapses to one copy plus a count.
/// Longest unit wins at each position, so nested patterns report once.
/// Line-numbered tool output (`123: code`) is naturally non-repeating and
/// passes through untouched.
pub fn compress_repetitions(s: &str) -> String {
    const MIN_REPS: usize = 8;
    const MAX_UNIT: usize = 200;
    if s.len() < MIN_REPS * 3 {
        return s.to_string();
    }
    let b = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    // `i` is always a char boundary: the no-hit path advances one char.
    let mut i = 0usize;
    while i < b.len() {
        let mut hit: Option<(usize, usize)> = None;
        let max_unit = MAX_UNIT.min((b.len() - i) / MIN_REPS);
        // ascending: the smallest true period wins (a run of k×36-byte
        // units must collapse as the 36-byte unit × k, not as one mega-unit)
        for u in 3..=max_unit {
            let block = u * MIN_REPS;
            let unit = &b[i..i + u];
            // a unit starting mid-codepoint can never match cleanly later;
            // byte compare is still well defined, just opaque
            if b[i..i + block].chunks_exact(u).all(|c| c == unit) {
                let mut reps = MIN_REPS;
                while i + reps * u + u <= b.len() && &b[i + reps * u..i + reps * u + u] == unit {
                    reps += 1;
                }
                if !is_layout(unit, reps) {
                    hit = Some((u, reps));
                    break;
                }
                // layout only (indentation, blank lines): leave it verbatim,
                // but keep probing longer units — a real loop can hide behind
                // the gap (`N spaces + token` tiled)
                continue;
            }
        }
        match hit {
            Some((u, reps)) => {
                // keep exactly one copy of the unit on a char boundary
                let end = floor_char_boundary(s, i + u);
                out.push_str(&s[i..end]);
                out.push_str(&format!(" [x{reps} repeated unit compressed]"));
                // the run may end mid-codepoint; realign or the next &s[..] slice panics
                i = floor_char_boundary(s, i + reps * u);
            }
            None => {
                let end = floor_char_boundary(s, i + 4).max(i + 1);
                out.push_str(&s[i..end]);
                i = end;
            }
        }
    }
    out
}

/// The leaked call grammar's markers: a closing tag and an opening one, each
/// with and without the newline that usually stands in front of it.
///
/// Spelled as `concat!` on purpose. This file is ABOUT the cut, and a payload
/// that merely quotes the grammar used to be cut by it — the file that fixes
/// looping was edited with the tool that loops.
/// [`is_residue`] below already tells content from grammar; this way the rule
/// cannot also be what makes its own source uneditable.
const MARKERS: [&str; 4] = [
    concat!("\n</", "parameter"),
    concat!("</", "parameter"),
    concat!("\n<", "parameter="),
    concat!("<", "parameter="),
];

/// Where XML call-grammar residue ends an argument payload: the earliest
/// marker that is GRAMMAR rather than content, or the length of the string
/// when there is none. Cutting here happens BEFORE `json_repair` escapes a
/// raw control character: an escaped newline standing in front of a marker
/// would otherwise read as string content and survive the cut.
pub fn loop_marker_cut(v: &str) -> usize {
    let mut best = v.len();
    for m in MARKERS {
        let mut from = 0;
        while let Some(rel) = v[from..].find(m) {
            let at = from + rel;
            if is_residue(v, at + m.len()) {
                // scanned left to right, so this is the earliest of the marker
                best = best.min(at);
                break;
            }
            from = at + 1;
        }
    }
    best
}

/// Grammar or content? The grammar leaks as grammar: after the marker comes
/// more of it — the closing `>` of the tag, then the next `<` — or nothing at
/// all, because the stream died inside it. Content is a marker inside a
/// comment, a string literal or prose, and what follows it is whatever the
/// content had: a quote, a backtick, a comma.
///
/// The same eight bytes mean a loop in one payload and a test fixture in
/// another, and only what comes after them says which. Cutting at the first
/// occurrence either way is what turned a `write` about this module into a
/// REFUSED call with its tail gone.
fn is_residue(v: &str, after: usize) -> bool {
    let rest = v[after..].trim_start_matches([' ', '\t', '\r', '\n', '>']);
    matches!(rest.chars().next(), None | Some('<'))
}

/// Cut XML tool-call residue out of a JSON string value: a loop that stuffed
/// call-grammar cycles into a value still starts with the intended payload
/// (the live case was an `offset` whose digits ran on into the residue), so the
/// prefix before the first marker is exactly what the model meant to write.
pub fn sanitize_arg_value(v: &str) -> String {
    compress_repetitions(&v[..loop_marker_cut(v)])
}

/// Recursively clean a parsed arguments object (string values only).
pub fn sanitize_args_value(v: &serde_json::Value) -> serde_json::Value {
    use serde_json::{Map, Value};
    match v {
        Value::Object(map) => {
            let mut out = Map::new();
            for (k, child) in map {
                out.insert(k.clone(), sanitize_args_value(child));
            }
            Value::Object(out)
        }
        Value::Array(items) => items.iter().map(sanitize_args_value).collect(),
        Value::String(s) if s.contains("</parameter") || s.contains("<parameter=") => {
            Value::String(sanitize_arg_value(s))
        }
        other => other.clone(),
    }
}

/// Best-effort repair of a tool-call argument string cut off mid-generation.
///
/// Strips XML residue, closes an open string, drops a dangling `"key":`
/// fragment, balances brackets. Returns valid JSON, or None for input it cannot
/// save — the caller then keeps its `_raw` fallback.
///
/// Cannot panic for any `&str`: the only indices it slices at come from
/// `strip_suffix` or from `rfind` over `"`, `{`, `[`, `,` — all one byte wide,
/// so every one is a char boundary however far generation got. Its input is
/// text cut off at an arbitrary point by the provider, which is the whole reason
/// this function exists and why that is written down rather than assumed.
pub fn repair_tool_args(raw: &str) -> Option<String> {
    let mut closed = raw.trim().to_string();
    if closed.is_empty() {
        return None;
    }
    let cut = loop_marker_cut(&closed);
    closed.truncate(cut);
    // An odd number of quotes means the cut landed inside a string literal.
    if closed.trim_end().chars().filter(|&c| c == '"').count() % 2 == 1 {
        closed.push('"');
    }
    let mut t = closed.trim_end().trim_end_matches(',').trim_end();
    if let Some(before_colon) = t.strip_suffix(':') {
        // A dangling key: drop back over `"key"` and the comma that introduced
        // it. Cutting by suffix instead of `len() - 1` is what makes the two
        // slices here safe by construction: the suffix is present or the branch
        // is not entered, so there is no length to underflow and no way to land
        // between the bytes of a multibyte character.
        let no_key = before_colon.trim_end();
        let cut = match no_key.strip_suffix('"') {
            Some(body) => body.rfind('"')?,
            None => no_key.rfind(['{', '[', ',']).map_or(0, |p| p + 1),
        };
        t = no_key[..cut].trim_end().trim_end_matches(',').trim_end();
    }
    let opens = t.matches('{').count() as i32 - t.matches('}').count() as i32;
    let arr = t.matches('[').count() as i32 - t.matches(']').count() as i32;
    if opens < 0 || arr < 0 {
        return None;
    }
    // The one copy of the input this function makes. The trims above all borrow
    // `closed`, which lives long enough to be cut but not to grow.
    let mut t = t.to_string();
    for _ in 0..arr {
        t.push(']');
    }
    for _ in 0..opens {
        t.push('}');
    }
    serde_json::from_str::<serde_json::Value>(&t).ok()?;
    Some(t)
}

#[cfg(test)]
mod tests;
