use super::*;
use serde_json::json;

fn xml_loop(n: usize) -> String {
    let unit = "<parameter=offset>\n1988\n</parameter\n";
    let mut s = "Now the composer function itself.\n\n<tool_call>\n<function=read>\n<parameter=path>\ncrates/gui/src/app.rs\n</parameter\n<parameter=limit>\n50\n</parameter\n".to_string();
    for _ in 0..n {
        s.push_str(unit);
    }
    s
}

#[test]
fn tail_cycle_detects_the_live_loop() {
    let s = xml_loop(40);
    let (u, reps) = find_tail_cycle(&s, 8).expect("loop must be found");
    assert_eq!(u, "<parameter=offset>\n1988\n</parameter\n".len());
    assert_eq!(reps, 40);
    // five copies self-recovered live — must NOT trigger at 8
    assert!(find_tail_cycle(&xml_loop(5), 8).is_none());
}

#[test]
fn trim_keeps_one_copy_and_a_marker() {
    let mut s = xml_loop(60);
    assert!(trim_repetition_tail(&mut s).is_some());
    assert!(s.len() < 400, "60*36 chars collapsed, got {}", s.len());
    assert_eq!(s.matches("<parameter=offset>").count(), 1);
    assert!(s.ends_with("[repetition x60 cut by harness]"));
}

#[test]
fn value_stuffed_loop_is_cut_to_the_intended_number() {
    // Real case: JSON stayed valid, the loop ran INSIDE the offset value.
    let mut v = "820".to_string();
    for _ in 0..30 {
        v.push_str("\n</parameter\n<parameter=offset\n820");
    }
    let args = json!({"limit": 110, "offset": v, "path": "crates/gui/src/app.rs"});
    let clean = sanitize_args_value(&args);
    assert_eq!(clean["offset"], json!("820"));
    assert_eq!(clean["path"], "crates/gui/src/app.rs");
    assert_eq!(clean["limit"], 110);
}

#[test]
fn dangling_json_repairs_to_the_completed_prefix() {
    // Real case: the stream was aborted right after `"offset":`.
    let raw = "{\"path\":\"crates/gui/src/app.rs\",\"limit\":50,\"offset\":";
    let fixed = repair_tool_args(raw).expect("must repair");
    let v: serde_json::Value = serde_json::from_str(&fixed).unwrap();
    assert_eq!(v["path"], "crates/gui/src/app.rs");
    assert_eq!(v["limit"], 50);
    assert!(v.get("offset").is_none());
}

#[test]
fn dangling_inside_string_repairs() {
    let raw = "{\"input\":\"[app.rs]\\nPUT 1.=2:\\n+ line\\n+ another";
    let fixed = repair_tool_args(raw).expect("must repair closed string");
    let v: serde_json::Value = serde_json::from_str(&fixed).unwrap();
    assert!(v["input"].as_str().unwrap().starts_with("[app.rs]"));
}

#[test]
fn whole_blob_compression_collapses_old_poison() {
    // A broken call already persisted in a session: replay must not carry
    // tens of KB of the cycle back to the model.
    let blob = xml_loop(500);
    let c = compress_repetitions(&blob);
    assert!(c.len() < 600, "collapsed to {}", c.len());
    assert_eq!(c.matches("<parameter=offset>").count(), 1);
    assert!(c.contains("[x500 repeated unit compressed]"));
}

#[test]
fn legit_content_passes_through_untouched() {
    // 120 distinct-but-similar lines (numbered reads, code) are not a cycle.
    let s: String = (0..120)
        .map(|i| format!("line {i:03}: let x = compute(i);\n"))
        .collect();
    assert_eq!(compress_repetitions(&s), s);
    // short strings never fire
    assert_eq!(compress_repetitions("aaaaaaaa"), "aaaaaaaa");
    assert!(repair_tool_args("").is_none());
}

#[test]
fn indentation_is_not_a_loop() {
    // The false positive that ended a live turn: an `edit` argument
    // carrying deeply indented code. JSON-escaped, a blank indented line
    // is `\n` + 24 spaces — a 26-byte "unit"; nine of those used to read
    // as a cycle, so the call was cut and then refused as repaired.
    let gap = format!("\\n{}", " ".repeat(24));
    let json_arg = format!("{{\"input\":\"[app.rs]\\nPUT 1:{}", gap.repeat(12));
    assert!(
        find_tail_cycle(&json_arg, 8).is_none(),
        "escaped blank lines are layout"
    );
    let mut s = json_arg.clone();
    assert!(trim_repetition_tail(&mut s).is_none());
    assert_eq!(compress_repetitions(&json_arg), json_arg);
    // raw source: 24 spaces are 8 copies of a 3-byte unit, 96 are 32
    let raw = format!("fn f() {{\n{}\n}}\n", " ".repeat(24).repeat(4));
    assert_eq!(
        compress_repetitions(&raw),
        raw,
        "indentation must survive verbatim"
    );
}

#[test]
fn runaway_whitespace_is_still_cut() {
    // The other half of the rule: a model that really runs away into
    // layout-only output is still stopped.
    let mut s = format!("done|{}", " ".repeat(64 * 8));
    assert!(
        trim_repetition_tail(&mut s).is_some(),
        "a space runaway must be cut"
    );
    assert!(s.starts_with("done|"), "the prefix is kept: {s}");
}

#[test]
fn brace_cascade_is_not_a_loop() {
    // Closing nested closures in one breath: 20 identical `}\n` lines
    // used to read as `}\n}\n` x10 — a "cycle" — and end a live turn.
    let cascade = "}\n".repeat(20);
    assert!(
        find_tail_cycle(&cascade, 8).is_none(),
        "closing braces are layout"
    );
    let mut s = format!("fn end() {cascade}");
    assert!(trim_repetition_tail(&mut s).is_none());
    assert_eq!(compress_repetitions(&cascade), cascade);
    // The same shape JSON-escaped inside an `edit` argument.
    let esc = "\\n    }".repeat(10);
    let arg = format!("{{\"input\":\"[a.rs]\\nPUT 1:{esc}");
    assert!(
        find_tail_cycle(&arg, 8).is_none(),
        "escaped closers are layout"
    );
}

#[test]
fn content_in_the_unit_defeats_the_layout_class() {
    // Indentation wrapped around a token is still the loop signature:
    // threshold stays 8, not LAYOUT_MIN_REPS.
    let unit = "  x\n";
    assert_eq!(find_tail_cycle(&unit.repeat(9), 8), Some((unit.len(), 9)));
}

#[test]
fn runaway_punctuation_is_still_cut() {
    let mut s = format!("ok|{}", "},".repeat(64 * 8));
    assert!(
        trim_repetition_tail(&mut s).is_some(),
        "a brace runaway must be cut"
    );
    assert!(s.starts_with("ok|"), "the prefix is kept: {s}");
}

/// The false positive that stopped a session writing a .ps1: an ASCII
/// separator is one small unit tiled many times, and the watchdog cut it
/// out of the `write` arguments - the mutation was then refused as
/// "repaired" and the file never landed.
#[test]
fn ascii_rules_are_not_a_loop() {
    for ch in ['-', '=', '#', '*', '|', '~', '.', '>'] {
        let body = format!("@echo off\r\n{} rem\r\n", ch.to_string().repeat(70));
        assert!(
            find_tail_cycle(&body, 8).is_none(),
            "{ch:?} rule read as a cycle"
        );
        let mut s = body.clone();
        assert!(
            trim_repetition_tail(&mut s).is_none(),
            "{ch:?} rule was cut"
        );
        assert_eq!(compress_repetitions(&body), body, "{ch:?} rule was folded");
    }
    // Non-ASCII bytes are content, not punctuation: the same tiled shape
    // spelled with letters stays cuttable at the prose threshold.
    let ru = "и так далее ".repeat(12);
    assert!(
        find_tail_cycle(&ru, 8).is_some(),
        "a Cyrillic loop must still be caught"
    );
}

/// The second, independent guard: content that does carry letters is still
/// cut - later, without a marker inside the JSON, and with a position the
/// refusal can name.
#[test]
fn args_cut_is_later_markerless_and_positioned() {
    let unit = "use std::fmt;\n";
    let args = format!("{{\"path\":\"a.rs\",\"content\":\"{}", unit.repeat(40));
    // the prose threshold would already cut here, losing 32 real lines
    assert!(find_tail_cycle(&args, 8).is_some());
    let mut s = args.clone();
    let cut = trim_args_repetition_tail(&mut s).expect("40 identical lines are a runaway");
    assert_eq!(cut.reps, 40);
    assert!(!s.contains("repetition"), "no marker inside the JSON: {s}");
    assert!(s.ends_with(unit), "one copy is kept: {s}");
    assert_eq!(
        cut.offset + unit.len(),
        s.len(),
        "the note points at the kept copy"
    );
    assert!(cut.describe().starts_with("at byte "), "{}", cut.describe());
    // ordinary code under the args threshold survives whole
    let body = format!("{{\"content\":\"{}\"}}", unit.repeat(10));
    let mut keep = body.clone();
    assert!(
        trim_args_repetition_tail(&mut keep).is_none(),
        "10 lines of Rust is not a loop"
    );
    assert_eq!(keep, body);
}

/// The call-grammar markers, spelled so that this file's own source does not
/// contain them: a payload that is ABOUT the cut has to survive the cut. That
/// is not hypothetical — the file carrying the marker list cannot be edited
/// while the rule cuts at any occurrence, and the probe written to investigate
/// this very item came back REFUSED for the same reason (2026-11-28
/// and 2026-12-05).
const CLOSE_TAG: &str = concat!("</", "parameter");
const OPEN_TAG: &str = concat!("<", "parameter=");

/// Residue is grammar: after the marker comes more of it, or nothing at all
/// because the stream died inside it. Content is a marker inside a comment, a
/// string literal or prose, and what follows it is whatever the content had.
#[test]
fn only_grammar_that_continues_counts_as_residue() {
    // content: the marker, then whatever the content had
    let content = format!("let x = \"{CLOSE_TAG}\"; // and {OPEN_TAG} too\n");
    assert_eq!(
        loop_marker_cut(&content),
        content.len(),
        "a marker inside a string literal is content"
    );
    // residue in the middle: the grammar continues
    let leak = format!("820\n{CLOSE_TAG}\n{OPEN_TAG}offset\n820");
    assert_eq!(
        loop_marker_cut(&leak),
        leak.find('\n').unwrap(),
        "grammar that continues is residue"
    );
    // residue at the end: the stream stopped inside it
    let trailing = format!("{{\"offset\": 820}}\n{CLOSE_TAG}");
    assert_eq!(
        loop_marker_cut(&trailing),
        trailing.find('\n').unwrap(),
        "a payload ending in grammar is cut too"
    );
}

/// The observed refusal: a Rust file about the watchdog, its marker list
/// verbatim in an array. Everything after the first marker used to disappear,
/// and the call came back REFUSED instead of written.
#[test]
fn a_marker_list_in_content_survives_whole() {
    let content = format!("const MARKERS: [&str; 2] = [\"{CLOSE_TAG}\", \"{OPEN_TAG}\"];\n");
    let v = json!({ "path": "crates/core/src/repetition.rs", "content": content });
    assert_eq!(
        sanitize_args_value(&v),
        v,
        "a payload about the cut must not be cut by it"
    );
}

/// The same shape one level down, as a command: the probe that counted the
/// markers in the source was itself truncated at the first of them.
#[test]
fn a_command_quoting_the_marker_is_not_truncated() {
    let cmd = format!("grep -rn \"{CLOSE_TAG}\" crates/ | wc -l");
    let v = json!({ "command": cmd.clone() });
    assert_eq!(sanitize_args_value(&v), v);
    assert!(loop_marker_cut(&cmd) == cmd.len());
}

/// A leak is still cut, and the cut is still where the grammar starts.
#[test]
fn the_real_leak_is_still_cut_at_the_first_marker() {
    let v = json!({
        "offset": format!("820\n{CLOSE_TAG}\n{OPEN_TAG}offset\n820"),
        "path": "crates/gui/src/app.rs",
    });
    let clean = sanitize_args_value(&v);
    assert_eq!(clean["offset"], json!("820"));
    assert_eq!(clean["path"], "crates/gui/src/app.rs");
}

/// The other open item: a screenful of similar short literals was believed to
/// read as a loop. Similar lines are not a cycle, and not even identical ones
/// up to the args threshold are — this pins the boundary that IS established.
#[test]
fn a_screenful_of_similar_literals_is_not_a_loop() {
    let shapes = [
        "{\"a\":\"",
        "{\"a\":1",
        "{\"a\":{",
        "{\"a\":}}",
        "[1,2,",
        "},",
        "]",
        ",",
        ",,",
    ];
    let similar: String = shapes
        .iter()
        .map(|s| format!("        \"{s}\",\n"))
        .collect();
    let args = format!("{{\"path\":\"probe.rs\",\"content\":\"{similar}\"}}");
    let mut s = args.clone();
    assert!(
        trim_args_repetition_tail(&mut s).is_none(),
        "25 similar lines are not a cycle"
    );
    // and 25 IDENTICAL short lines: under the args threshold, and not a leak
    let identical = "        \"a\",\n".repeat(25);
    let mut s = json!({ "content": identical.clone() }).to_string();
    assert!(
        trim_args_repetition_tail(&mut s).is_none(),
        "25 identical lines are below the args threshold"
    );
    let v = json!({ "content": identical });
    assert_eq!(sanitize_args_value(&v), v, "no marker, nothing to cut");
}
