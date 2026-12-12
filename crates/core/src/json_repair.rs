//! Lenient repair of the JSON a model actually types as tool arguments.
//!
//! Tool-call arguments arrive as JSON text the model wrote by hand, and the
//! escape grammar is the part it gets wrong. Only one of the two ways it goes
//! wrong is repaired here:
//!
//! - **A backslash JSON refuses.** `{"path":"C:\Users\me"}` — `\U` is not a
//!   valid escape, so `serde_json` fails the *whole* call and the loop ends up
//!   with `{"_raw": …}`: the tool never runs, and for `ask` the question never
//!   reaches the human at all. The reference tolerates exactly this: its lexer
//!   keeps such a backslash literal
//!   (`_refs/oh-my-pi/packages/utils/src/json-lexer.ts`, *"invalid escape — keep
//!   backslash literal"*) and its string-level `repairJson` does the same for raw
//!   control characters inside strings
//!   (`_refs/oh-my-pi/packages/utils/src/json-parse.ts`). [`repair_escapes`] is
//!   that rule, tried only after the strict parse failed.
//!
//! - **A backslash JSON swallows** — `C:\tools` arriving as `C:` + TAB + `ools` —
//!   is deliberately NOT repaired. It parses cleanly, so any fix is a guess about
//!   the text the model meant, and a wrong guess silently rewrites what a human is
//!   about to choose. The cost is bounded and the model can pay it: the `ask`
//!   description states the arguments are JSON and need escaping. A test below
//!   locks the mangled arrival, so replacing it with a heuristic stays a decision.

/// The JSON escape table, minus `u` (whose `\uXXXX` needs four hex digits).
fn is_valid_escape(next: u8) -> bool {
    matches!(next, b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't')
}

/// A raw control character as the escape sequence that keeps it.
fn escape_control(c: u8) -> String {
    match c {
        b'\n' => "\\n".to_string(),
        b'\r' => "\\r".to_string(),
        b'\t' => "\\t".to_string(),
        0x08 => "\\b".to_string(),
        0x0c => "\\f".to_string(),
        other => format!("\\u{other:04x}"),
    }
}

/// `raw` with every backslash JSON would refuse doubled, and every raw control
/// character inside a string escaped — the model's own characters preserved,
/// only the JSON text corrected. `None` when there is nothing to repair.
///
/// This never turns a payload that parses today into a different value: it is
/// reached only where the strict parse already failed, and every change inserts
/// a backslash (or its escape), so a payload that parses after it could not
/// have parsed before it.
pub fn repair_escapes(raw: &str) -> Option<String> {
    let b = raw.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(raw.len() + 16);
    let mut in_string = false;
    let mut i = 0usize;
    while i < b.len() {
        let c = b[i];
        if !in_string {
            out.push(c);
            if c == b'"' {
                in_string = true;
            }
            i += 1;
            continue;
        }
        if c == b'"' {
            out.push(c);
            in_string = false;
            i += 1;
            continue;
        }
        if c == b'\\' {
            let next = b.get(i + 1).copied();
            if let Some(n) = next {
                if is_valid_escape(n) {
                    out.push(b'\\');
                    out.push(n);
                    i += 2;
                    continue;
                }
                if n == b'u'
                    && i + 6 <= b.len()
                    && b[i + 2..i + 6].iter().all(u8::is_ascii_hexdigit)
                {
                    out.extend_from_slice(&b[i..i + 6]);
                    i += 6;
                    continue;
                }
            }
            // `\U`, `\d`, a lone tail `\`: JSON would eat it, so make it a
            // literal backslash and let the character behind it stand.
            out.extend_from_slice(b"\\\\");
            i += 1;
            continue;
        }
        if c < 0x20 {
            out.extend_from_slice(escape_control(c).as_bytes());
            i += 1;
            continue;
        }
        out.push(c);
        i += 1;
    }
    if out == b {
        return None;
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests;
