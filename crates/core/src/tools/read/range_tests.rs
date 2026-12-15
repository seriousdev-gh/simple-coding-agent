use super::*;
use std::sync::Arc;

/// A file whose lines say their own number, so a window can be checked
/// against what it claims to be.
fn write_lines(dir: &std::path::Path, name: &str, n: usize) {
    let body: Vec<String> = (1..=n).map(|i| format!("line {i}")).collect();
    std::fs::write(dir.join(name), body.join("\n") + "\n").unwrap();
}

fn read(dir: &std::path::Path, args: Value) -> String {
    let tool = ReadTool::new(Arc::new(super::super::hashline::EditState::new()));
    let ctx = ToolCtx::new(dir);
    let r = tool.execute(&args, &ctx);
    assert!(r.ok, "{}", r.output);
    r.output
}

fn dir_for(case: &str) -> std::path::PathBuf {
    // Shared by name alone until now: two test binaries running at once wrote
    // the same files in the same directory.
    crate::testing::tmp(&format!("read-range-{case}"))
}

/// The defect: a complete window was announced as truncated, and the number in
/// that sentence sent readers after a tail of the window that does not exist.
#[test]
fn a_complete_window_does_not_claim_to_be_truncated() {
    let d = dir_for("window");
    write_lines(&d, "f.txt", 500);
    let out = read(&d, json!({"path": "f.txt", "offset": 120, "limit": 3}));
    assert!(out.contains("120: line 120"), "{out}");
    assert!(out.contains("122: line 122"), "{out}");
    assert!(
        !out.contains("123: line 123"),
        "the limit was crossed:\n{out}"
    );
    assert!(
        !out.contains("truncated"),
        "a window the caller asked for is not a truncation:\n{out}"
    );
    let notice = out.lines().last().unwrap();
    assert!(
        notice.starts_with("[harness notice:"),
        "whose words are these? {notice}"
    );
    assert!(notice.contains("window complete"), "{notice}");
    // and the continuation it names is really the line after the window
    assert!(notice.contains("next offset 123"), "{notice}");
}

/// The other case, which IS the harness cutting: no range was asked for, so
/// the read limit ended it, and the reader has to be told where to continue.
#[test]
fn a_read_cut_by_the_line_limit_says_which_limit_cut_it() {
    let d = dir_for("budget");
    write_lines(&d, "g.txt", MAX_LINES + 20);
    let out = read(&d, json!({"path": "g.txt"}));
    assert!(out.contains("1: line 1"), "{out}");
    assert!(out.contains(&format!("{}: line {}", MAX_LINES, MAX_LINES)));
    let notice = out.lines().last().unwrap();
    assert!(
        notice.contains(&format!("{MAX_LINES}-line read limit")),
        "the limit that ended the output must be named: {notice}"
    );
    assert!(notice.contains("continue with offset 301"), "{notice}");
}

/// A short file read whole gets no notice at all: nothing was left out.
#[test]
fn a_whole_short_file_prints_no_notice() {
    let d = dir_for("whole");
    write_lines(&d, "s.txt", 4);
    let out = read(&d, json!({"path": "s.txt"}));
    assert!(!out.contains("harness notice"), "{out}");
    assert!(!out.contains("truncated"), "{out}");
    assert!(out.contains("4: line 4"), "{out}");
}

/// The notices belong to the harness, not to the file: a file may quote a
/// previous read (an issue report in this repository did, and the quoted "offset
/// 3552" was read as a bug in the tool), so the two must not look alike.
#[test]
fn a_notice_in_the_file_is_not_mistaken_for_one_from_the_tool() {
    let d = dir_for("quoted");
    std::fs::write(
        d.join("q.txt"),
        "before\n[output truncated at 300 lines / 51200 bytes; continue with offset 3552]\nafter\n",
    )
    .unwrap();
    let out = read(&d, json!({"path": "q.txt"}));
    // the file's own copy arrives as a numbered line, the tool's as a notice
    assert!(
        out.contains("2: [output truncated"),
        "file text lost:\n{out}"
    );
    assert!(
        !out.contains("\n[harness notice"),
        "nothing was left out here, so the tool must add no notice:\n{out}"
    );
}

/// The schema change born from the done-mark incident: offset/limit are
/// REQUIRED, and 0 means the default window. A 0/0 call must behave exactly
/// like the old arguments-free read — same window, same "cut at the limit"
/// notice — and a small file read with 0/0 still counts as a whole view.
#[test]
fn explicit_default_arguments_behave_like_the_old_implicit_ones() {
    let d = dir_for("zero-defaults");
    write_lines(&d, "z.txt", MAX_LINES + 20);
    let out = read(&d, json!({"path": "z.txt", "offset": 0, "limit": 0}));
    assert!(out.contains("1: line 1"), "{out}");
    assert!(out.contains(&format!("{}: line {}", MAX_LINES, MAX_LINES)));
    let notice = out.lines().last().unwrap();
    assert!(
        notice.contains(&format!("{MAX_LINES}-line read limit")),
        "0/0 is the default window — a cut, not a complete range: {notice}"
    );
    assert!(!notice.contains("window complete"), "{notice}");
    assert!(
        !notice.contains("carried no offset/limit"),
        "the call DID carry the arguments, at their defaults: {notice}"
    );

    let d2 = dir_for("zero-whole");
    write_lines(&d2, "s.txt", 4);
    let out2 = read(&d2, json!({"path": "s.txt", "offset": 0, "limit": 0}));
    assert!(out2.contains("4: line 4"), "{out2}");
    assert!(!out2.contains("harness notice"), "{out2}");
}

/// The confabulation-breaker: when a truncated read's call carried no range
/// at all, the notice states that fact back — the self-knowledge the done-mark
/// session's model lacked when it concluded the tool "ignored" an offset it
/// had never emitted.
#[test]
fn a_truncated_read_without_arguments_says_the_call_carried_none() {
    let d = dir_for("no-args-fact");
    write_lines(&d, "n.txt", MAX_LINES + 5);
    let out = read(&d, json!({"path": "n.txt"}));
    let notice = out.lines().last().unwrap();
    assert!(
        notice.contains("this call carried no offset/limit"),
        "{notice}"
    );
    assert!(notice.contains("continue with offset 301"), "{notice}");
}

/// And the schema itself: every argument the window depends on is required,
/// so a call can no longer omit the fields its own plan named.
#[test]
fn the_schema_requires_the_window_arguments() {
    let tool = ReadTool::new(Arc::new(super::super::hashline::EditState::new()));
    let p = tool.parameters();
    let required = p["required"].as_array().expect("a required list");
    for key in ["path", "offset", "limit"] {
        assert!(
            required.iter().any(|r| r == key),
            "{key} missing from the schema: {p}"
        );
    }
}
