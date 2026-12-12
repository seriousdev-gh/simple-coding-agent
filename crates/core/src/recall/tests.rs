//! What a folded session can still be asked, and the numbers it answers by.

use super::*;
use uuid::Uuid;

fn row(role: Role, seq: i64, text: &str) -> Message {
    let mut m = Message::note(Uuid::new_v4(), role, text);
    // The store assigns `seq`; a fold's marker and a recall's `#N` are both
    // addressed by it, so the tests set it the way the store would.
    m.seq = seq;
    m
}

fn call(id: &str, name: &str, args: serde_json::Value, seq: i64) -> Message {
    let mut m = row(Role::Assistant, seq, "");
    m.blocks.push(ContentBlock::ToolCall {
        call: crate::types::ToolCall {
            id: id.to_string(),
            name: name.to_string(),
            arguments: args,
            repaired: false,
            args_cut: None,
        },
    });
    m
}

fn answered(call_id: &str, seq: i64, body: &str) -> Message {
    let mut m = row(Role::Tool, seq, body);
    m.tool_call_id = Some(call_id.to_string());
    m
}

/// The whole point of ranking: the row that discusses the rare thing wins over
/// the rows that only repeat the common word.
#[test]
fn a_rare_term_outranks_a_common_one() {
    let rows = vec![
        row(
            Role::User,
            1,
            "tokens tokens tokens — how do tokens work here?",
        ),
        row(
            Role::Assistant,
            2,
            "tokens are cheap; the refresh token is the expensive part",
        ),
        row(Role::User, 3, "once more about tokens"),
    ];
    let found = Index::build(&rows).search("refresh token", 1);
    // OR, not AND: a row carrying either term is a candidate, and the ranking
    // is what puts the one that has both on top. Dropping the weaker matches
    // would hide the turn that says "tokens" once and nothing else.
    assert_eq!(found.total, 3, "{found:?}");
    let order: Vec<i64> = found.hits.iter().map(|h| h.seq).collect();
    assert_eq!(
        order,
        vec![2, 1, 3],
        "the rare term decides the order: {found:?}"
    );
}

/// A digest's `(#N)` and a recall's `#N` are the same number — and an expanded
/// entry carries the tool result its own call got, which is exactly the body a
/// fold dropped.
#[test]
fn an_expanded_entry_brings_the_result_its_call_got() {
    let rows = vec![
        row(Role::User, 1, "проверь, что тесты проходят"),
        call(
            "c1",
            "bash",
            serde_json::json!({ "command": "cargo test" }),
            2,
        ),
        answered("c1", 3, "test result: ok. 152 passed"),
    ];
    let index = Index::build(&rows);
    let text = index.expand(&[2]);
    assert!(text.contains("#2 assistant"), "{text}");
    assert!(text.contains("cargo test"), "{text}");
    assert!(text.contains("152 passed"), "the body is back: {text}");
    assert!(index.expand(&[99]).contains("no such entry"));
}

/// A stretch of the transcript, in the order it happened.
#[test]
fn a_stretch_comes_back_in_order() {
    let rows = vec![
        row(Role::User, 4, "первое"),
        row(Role::Assistant, 5, "второе"),
        row(Role::User, 6, "третье"),
    ];
    let text = Index::build(&rows).stretch(6, 4);
    let order: Vec<&str> = text.lines().filter(|l| l.starts_with('#')).collect();
    assert_eq!(order, vec!["#4 user", "#5 assistant", "#6 user"], "{text}");
    assert!(Index::build(&rows).stretch(20, 30).contains("no entries"));
}

/// "What did we actually change", after the fold took the edits out.
#[test]
fn the_files_this_session_touched_are_listed_with_their_entries() {
    let rows = vec![
        call("c1", "edit", serde_json::json!({ "path": "src/a.rs" }), 2),
        call("c2", "read", serde_json::json!({ "path": "src/b.rs" }), 3),
        call("c3", "edit", serde_json::json!({ "path": "src/a.rs" }), 4),
    ];
    let text = Index::build(&rows).touched();
    assert!(
        text.contains("- src/a.rs  (#2, #4)"),
        "one line per file: {text}"
    );
    assert!(!text.contains("src/b.rs"), "a read is not a change: {text}");
    assert!(
        Index::build(&[row(Role::User, 1, "ничего не меняли")])
            .touched()
            .contains("no files")
    );
}

/// A word is a word. A pattern is a pattern. A pattern that does not compile is
/// read as a word, because a query is more often a filename than a regex.
#[test]
fn a_pattern_matches_and_a_broken_one_is_read_as_words() {
    let rows = vec![
        row(Role::User, 1, "the config lives in conf/app.yaml"),
        row(Role::User, 2, "and the backup is elsewhere"),
    ];
    let index = Index::build(&rows);
    assert_eq!(index.search(r"conf/.*\.ya?ml", 1).total, 1);
    // `[` alone is not a pattern a caller meant; it must not swallow the query.
    assert_eq!(index.search("[unclosed", 1).total, 0);
}

/// A fold's marker is a summary; a summary of a summary is not a fact, and it is
/// already in the context beside the tail.
#[test]
fn a_compaction_marker_is_not_indexed() {
    let mut marker = row(Role::User, 1, "сводка всего, что было раньше");
    marker.is_compaction = true;
    let rows = vec![marker, row(Role::User, 2, "а это живая реплика")];
    let index = Index::build(&rows);
    assert_eq!(index.len(), 1);
    assert_eq!(index.search("сводка", 1).total, 0);
}

/// A break note is a row the person did not write: searchable, and marked as
/// what it is, so an answer cannot pass it off as something they said.
#[test]
fn a_break_note_is_searchable_and_says_what_it_is() {
    let mut note = row(Role::User, 1, "the turn stopped here: stream error");
    note.break_kind = BreakKind::Note;
    let index = Index::build(&[note]);
    let found = index.search("stream error", 1);
    assert_eq!(found.total, 1);
    assert!(found.hits[0].note);
    assert!(index.expand(&[1]).contains("[note]"));
}

/// An answer that had to be cut says so, and how much — a silent truncation
/// reads as the whole session.
#[test]
fn a_cut_answer_says_what_was_left_out() {
    let rows: Vec<Message> = (0..40)
        .map(|i| row(Role::User, i, &"длинная реплика про токены. ".repeat(200)))
        .collect();
    let text = Index::build(&rows).stretch(0, 39);
    assert!(text.contains("[cut:"), "{}, …", &text[..text.len().min(80)]);
    assert!(text.chars().count() < MAX_ANSWER + 400);
}

/// A digest line carries one argument because it has to stay small. An entry
/// asked for BY NUMBER carries all of them: the range a `read` covered is the
/// difference between "the file was read" and "lines 30-60 were read".
#[test]
fn an_expanded_call_shows_every_argument_it_carried() {
    let rows = vec![call(
        "c1",
        "read",
        serde_json::json!({ "path": "src/lib.rs", "offset": 30, "limit": 60 }),
        7,
    )];
    let text = Index::build(&rows).expand(&[7]);
    assert!(text.contains(r#"path="src/lib.rs""#), "{text}");
    assert!(text.contains("offset=30"), "the range is the point: {text}");
    assert!(text.contains("limit=60"), "{text}");
}
