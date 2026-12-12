//! `repair_tool_args` cuts a JSON argument string at byte indices chosen by
//! pattern, and what it is handed is a call the provider stopped anywhere —
//! inside a value, after a comma, after a key's colon, between the bytes of a
//! multibyte character. Two properties matter and neither shows from one
//! example: no input may panic it, and rewriting its cuts as `strip_suffix` must
//! repair exactly what the index arithmetic repaired.
//!
//! `by_index_arithmetic` is the previous implementation kept verbatim, which is
//! what makes the second test a comparison rather than an opinion.

use harness_core::repetition::{loop_marker_cut, repair_tool_args};

fn by_index_arithmetic(raw: &str) -> Option<String> {
    let mut s = raw.trim().to_string();
    if s.is_empty() {
        return None;
    }
    let cut = loop_marker_cut(&s);
    s.truncate(cut);
    let trimmed = s.trim_end();
    let quote_open = trimmed.chars().filter(|&c| c == '"').count() % 2 == 1;
    let mut t = trimmed.to_string();
    if quote_open {
        t.push('"');
    }
    let t = t.trim_end().to_string();
    let t = t.trim_end_matches(',').trim_end().to_string();
    let mut t = t;
    if t.ends_with(':') {
        let no_key = t[..t.len() - 1].trim_end().to_string();
        let cut = if no_key.ends_with('"') {
            let body = &no_key[..no_key.len() - 1];
            body.rfind('"')?
        } else {
            no_key.rfind(['{', '[', ',']).map(|p| p + 1).unwrap_or(0)
        };
        let back = no_key[..cut].trim_end().trim_end_matches(',').to_string();
        t = back;
    }
    let opens = t.matches('{').count() as i32 - t.matches('}').count() as i32;
    let arr = t.matches('[').count() as i32 - t.matches(']').count() as i32;
    if opens < 0 || arr < 0 {
        return None;
    }
    for _ in 0..arr {
        t.push(']');
    }
    for _ in 0..opens {
        t.push('}');
    }
    serde_json::from_str::<serde_json::Value>(&t).ok()?;
    Some(t)
}

/// Every cut a stream can stop at, taken as byte prefixes of real calls. Built
/// by iterating rather than as a list of similar literals: a long run of
/// near-identical lines in a tool argument is what the repetition watchdog of
/// this very harness reacts to, and the material this file
/// needs IS near-identical truncated JSON.
fn corpus() -> Vec<String> {
    let bases = [
        r#"{"path":"C:\\tmp\\файл.rs#ABCD","op":"PUT 3.=5:","body":"текст\n"}"#,
        r#"{"question":"кто ты?","options":["да","нет"]}"#,
        r#"{"command":"cargo test --workspace","timeout":600,"max_matches":20}"#,
    ];
    let mut out: Vec<String> = Vec::new();
    for base in bases {
        for i in 0..=base.len() {
            // `get(..i)` skips the prefixes that fall inside a character: no
            // valid `&str` ever reaches the function from such a byte.
            if let Some(prefix) = base.get(..i) {
                out.push(prefix.to_string());
            }
        }
    }
    let shapes = [
        "",
        " ",
        ":",
        "\"",
        "\":",
        "{",
        "}",
        "]",
        ",",
        ",,",
        "[1,2,",
        "{\"a\":[1,",
        "{\"ключ\":1:",
        "{\"a\":\"é\":",
        "{\"a\":\"日本語\"",
        "  {\"a\": 1}  ",
    ];
    out.extend(shapes.iter().map(|s| s.to_string()));
    out
}

#[test]
fn a_repair_survives_every_cut_it_will_meet() {
    let inputs = corpus();
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let mut panicked: Vec<String> = Vec::new();
    for input in &inputs {
        if std::panic::catch_unwind(|| repair_tool_args(input)).is_err() {
            panicked.push(input.clone());
        }
    }
    std::panic::set_hook(hook);
    assert!(
        panicked.is_empty(),
        "panicked on {} of {} inputs, first: {:?}",
        panicked.len(),
        inputs.len(),
        panicked.first()
    );
}

#[test]
fn the_suffix_cuts_repair_what_the_index_arithmetic_repaired() {
    let inputs = corpus();
    let mut different: Vec<(String, Option<String>, Option<String>)> = Vec::new();
    for input in &inputs {
        let now = repair_tool_args(input);
        let before = by_index_arithmetic(input);
        if now != before {
            different.push((input.clone(), before, now));
        }
    }
    assert!(
        different.is_empty(),
        "{} of {} inputs now repair differently, first: {:?}",
        different.len(),
        inputs.len(),
        different.first()
    );
}
