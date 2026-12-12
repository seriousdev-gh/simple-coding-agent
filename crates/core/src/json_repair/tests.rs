use super::*;
use serde_json::Value;

// --- what the two failure modes actually do (facts, not claims) ---------

#[test]
fn a_backslash_json_refuses_kills_the_whole_call() {
    let raw = r#"{"path":"C:\Users\me"}"#;
    assert!(
        serde_json::from_str::<Value>(raw).is_err(),
        r"\U is no escape: serde fails the entire payload"
    );
}

#[test]
fn a_backslash_json_swallows_parses_into_a_tab_and_stays_that_way() {
    let raw = r#"{"question":"install to C:\tools?"}"#;
    let v: Value = serde_json::from_str(raw).unwrap();
    assert_eq!(v["question"].as_str().unwrap(), "install to C:\u{9}ools?");
    // And the harness leaves it: the payload is valid JSON, so no later
    // reader sees anything to fix. Undoing this was tried as a prose
    // heuristic and removed — a wrong guess rewrites what a human is about
    // to choose, and the tool description carries the escaping rule instead.
    assert_eq!(repair_escapes(raw), None, "valid JSON is not touched");
}

// --- pass 0: the strict-parse fallback ----------------------------------

#[test]
fn an_invalid_escape_keeps_its_backslash_and_the_path() {
    let fixed = repair_escapes(r#"{"path":"C:\Users\me"}"#).expect("repaired");
    let v: Value = serde_json::from_str(&fixed).unwrap();
    assert_eq!(v["path"], r"C:\Users\me");
}

#[test]
fn a_regex_or_flag_body_survives_the_backslashes_it_could_not_escape() {
    let fixed = repair_escapes(r#"{"pattern":"\d+\s*","cmd":"echo \a"}"#).expect("repaired");
    let v: Value = serde_json::from_str(&fixed).unwrap();
    assert_eq!(v["pattern"], r"\d+\s*");
    assert_eq!(v["cmd"], r"echo \a");
}

#[test]
fn a_raw_control_char_inside_a_string_is_escaped_not_losing_its_char() {
    // A model that typed a real line break where JSON wants `\n`.
    let raw = "{\"q\":\"one\ntwo\"}";
    assert!(serde_json::from_str::<Value>(raw).is_err());
    let fixed = repair_escapes(raw).expect("repaired");
    assert_eq!(
        serde_json::from_str::<Value>(&fixed).unwrap()["q"],
        "one\ntwo"
    );
}

#[test]
fn valid_json_needs_no_repair_and_a_real_escape_stays_real() {
    let raw = r#"{"a":"tab\there","b":"back\\slash"}"#;
    assert_eq!(repair_escapes(raw), None, "nothing to repair");
    let v: Value = serde_json::from_str(raw).unwrap();
    assert_eq!(v["a"], "tab\there", "a genuine \\t stays a tab");
    assert_eq!(v["b"], "back\\slash");
}

#[test]
fn a_truncated_or_real_escape_is_kept_as_a_literal() {
    // A lone backslash at the cut: doubled first, then the existing tail
    // repair closes the string — the character the model typed survives.
    let fixed = repair_escapes("{\"a\":\"x\\").expect("doubled");
    let closed = crate::repetition::repair_tool_args(&fixed).expect("closed");
    assert_eq!(serde_json::from_str::<Value>(&closed).unwrap()["a"], "x\\");
    // A \u without its four hex digits stays literal text.
    let fixed = repair_escapes(r#"{"a":"C:\uZZZZ"}"#).expect("repaired");
    assert_eq!(
        serde_json::from_str::<Value>(&fixed).unwrap()["a"],
        r"C:\uZZZZ"
    );
}

#[test]
fn repairing_an_already_valid_payload_changes_nothing() {
    for raw in [
        r#"{"path":"crates/core/src/agent.rs","limit":40}"#,
        r#"{"input":"[app.rs#AB12]\nPUT 1.=2:\n+ let x = 1;\n"}"#,
        r#"{"question":"which?","options":["a","b"]}"#,
    ] {
        assert_eq!(repair_escapes(raw), None, "{raw}");
    }
}
