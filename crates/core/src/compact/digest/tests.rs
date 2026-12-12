//! What the deterministic fold knows about a history — and, just as much, what
//! it refuses to read.

use super::*;
use crate::types::{ContentBlock, ToolCall};
use uuid::Uuid;

const CWD: &str = "/repo";

fn row(role: Role, seq: i64, text: &str) -> Message {
    let mut m = Message::note(Uuid::new_v4(), role, text);
    m.seq = seq;
    m
}

/// An assistant row that made these tool calls.
fn did(seq: i64, text: &str, calls: &[(&str, serde_json::Value)]) -> Message {
    let mut m = row(Role::Assistant, seq, text);
    for (i, (name, args)) in calls.iter().enumerate() {
        m.blocks.push(ContentBlock::ToolCall {
            call: ToolCall {
                id: format!("c{seq}_{i}"),
                name: (*name).to_string(),
                arguments: args.clone(),
                repaired: false,
                args_cut: None,
            },
        });
    }
    m
}

fn path(p: &str) -> serde_json::Value {
    serde_json::json!({ "path": p })
}

fn result(seq: i64, body: &str) -> Message {
    let mut m = row(Role::Tool, seq, body);
    m.tool_call_id = Some("c1_0".into());
    m
}

/// A fold reads the session the way it is stored: absolute paths of the window
/// it ran in, tools by their names, results as their own rows.
#[test]
fn the_digest_names_what_was_touched_read_and_asked_for() {
    let rows = vec![
        row(
            Role::User,
            1,
            "Исправь баг с авторизацией после сброса пароля",
        ),
        did(
            2,
            "Правлю сессию",
            &[("edit", path("/repo/src/auth/session.rs"))],
        ),
        did(
            3,
            "Добавляю тест",
            &[("write", path("/repo/tests/auth.rs"))],
        ),
        did(4, "Смотрю, что там", &[("read", path("/repo/src/lib.rs"))]),
        result(5, "ok"),
    ];
    let text = DigestState::build(&rows, None, CWD, &[]).render();
    assert!(text.contains("[Files And Changes]"), "{text}");
    assert!(text.contains("- Modified: src/auth/session.rs"), "{text}");
    assert!(text.contains("- Created: tests/auth.rs"), "{text}");
    assert!(
        text.contains("- Read: src/lib.rs"),
        "a file that was only read is still a fact worth keeping: {text}"
    );
    assert!(
        text.contains("- Исправь баг с авторизацией после сброса пароля"),
        "the person's own words, verbatim: {text}"
    );
}

/// A file that was modified cannot also be new — it existed before the session.
#[test]
fn an_edited_file_is_not_listed_as_created() {
    let rows = vec![
        did(1, "", &[("write", path("/repo/a.rs"))]),
        did(2, "", &[("edit", path("/repo/a.rs"))]),
    ];
    let text = DigestState::build(&rows, None, CWD, &[]).render();
    assert!(text.contains("- Modified: a.rs"), "{text}");
    assert!(
        !text.contains("Created"),
        "a.rs existed before it was edited: {text}"
    );
}

/// The reason repeated folds are safe: the second one unions with the first
/// instead of replacing it.
#[test]
fn a_second_fold_merges_instead_of_rewriting() {
    let first = vec![
        row(Role::User, 1, "начинаем править авторизацию"),
        did(2, "", &[("edit", path("/repo/src/auth.rs"))]),
    ];
    let state = DigestState::build(&first, None, CWD, &[]);
    let second = vec![
        row(Role::User, 9, "а теперь ещё и тесты"),
        did(10, "", &[("edit", path("/repo/src/token.rs"))]),
    ];
    let merged = DigestState::build(&second, Some(&state), CWD, &[]);
    let text = merged.render();
    assert!(
        text.contains("src/auth.rs"),
        "the first fold's file: {text}"
    );
    assert!(
        text.contains("src/token.rs"),
        "the second fold's file: {text}"
    );
    assert!(
        text.contains("начинаем править авторизацию") && text.contains("а теперь ещё и тесты"),
        "both asks survive the merge: {text}"
    );
}

/// The brief is the transcript without the bulk: a result's body is what a fold
/// exists to take out, and a call keeps the number its row can be found by.
#[test]
fn the_brief_keeps_the_refs_and_drops_the_bodies() {
    let rows = vec![
        row(Role::User, 7, "запусти тесты и покажи, что упало"),
        did(
            8,
            "Сейчас",
            &[(
                "bash",
                serde_json::json!({ "command": "cargo test -p core" }),
            )],
        ),
        result(
            9,
            "SECRET-BODY: 400 lines of test output nobody needs twice",
        ),
    ];
    let text = DigestState::build(&rows, None, CWD, &[]).render();
    assert!(
        !text.contains("SECRET-BODY"),
        "a tool result is the one thing the brief never carries: {text}"
    );
    assert!(
        text.contains(r#"* bash "cargo test -p core" (#8)"#),
        "{text}"
    );
}

/// The cap is honest about what it dropped, and a file worked on again moves to
/// the end instead of freezing on the first entries.
#[test]
fn the_cap_counts_what_it_dropped_and_follows_the_work() {
    let rows: Vec<Message> = (0..12)
        .map(|i| did(i, "", &[("edit", path(&format!("/repo/f{i}.rs")))]))
        .collect();
    let text = DigestState::build(&rows, None, CWD, &[]).render();
    assert!(text.contains("(+2 earlier)"), "the cap says so: {text}");
    assert!(text.contains("f11.rs"), "{text}");
    assert!(!text.contains("f0.rs,"), "the oldest is out: {text}");

    // Working on an old file again puts it back at the newest end.
    let again = vec![did(20, "", &[("edit", path("/repo/f3.rs"))])];
    let merged = DigestState::build(
        &again,
        Some(&DigestState::build(&rows, None, CWD, &[])),
        CWD,
        &[],
    );
    let line = merged
        .render()
        .lines()
        .find(|l| l.starts_with("- Modified:"))
        .unwrap()
        .to_string();
    assert!(
        line.ends_with("f3.rs"),
        "the re-touched file is last: {line}"
    );
}

/// Commits are read from the command a tool ran, never from prose that happens
/// to mention `git commit`.
#[test]
fn a_commit_is_read_from_the_command_not_from_the_text() {
    let rows = vec![
        row(
            Role::User,
            1,
            "сделай коммит, но не пиши в сообщение git commit -m \"подделка\"",
        ),
        did(
            2,
            "",
            &[(
                "bash",
                serde_json::json!({ "command": "git commit -m \"fix(auth): refresh token\"" }),
            )],
        ),
    ];
    let text = DigestState::build(&rows, None, CWD, &[]).render();
    assert!(text.contains("- fix(auth): refresh token"), "{text}");
    // The person's own sentence is kept as what it is — a request, in
    // [User Messages] — but it must not become a SECOND commit.
    let commits: Vec<&str> = text
        .split("[Commits]")
        .nth(1)
        .map(|rest| {
            rest.lines()
                .map(str::trim)
                .skip_while(|l| l.is_empty())
                .take_while(|l| l.starts_with("- "))
                .collect()
        })
        .unwrap_or_default();
    assert_eq!(commits, vec!["- fix(auth): refresh token"], "{text}");
}

/// A `[harness note]` and an older marker are rows the person did not write and
/// a summary of a summary is not a fact: neither is read.
#[test]
fn notes_and_older_markers_are_not_read() {
    let mut note = row(Role::User, 1, "PRIVATE-NOTE the turn stopped here");
    note.break_kind = BreakKind::Note;
    let mut marker = row(Role::User, 2, "OLDER-MARKER summary of an older fold");
    marker.is_compaction = true;
    let state = DigestState::build(&[note, marker], None, CWD, &[]);
    assert!(
        state.is_empty(),
        "nothing a fold may read is in it: {}",
        state.render()
    );
}

/// Same history, same summary. This is the whole point of not asking a model:
/// a fold that ran twice cannot have said two things.
#[test]
fn the_same_history_gives_the_same_summary() {
    let rows = vec![
        row(Role::User, 1, "поправь парсер и добавь тест"),
        did(2, "Готово", &[("edit", path("/repo/src/parse.rs"))]),
        did(
            3,
            "",
            &[(
                "bash",
                serde_json::json!({ "command": "git commit -m \"feat: parser\"" }),
            )],
        ),
    ];
    let once = DigestState::build(&rows, None, CWD, &[]).render();
    let twice = DigestState::build(&rows, None, CWD, &[]).render();
    assert_eq!(once, twice);
    assert!(!once.is_empty());
}

/// The state a marker carries has to survive the round trip through the column.
#[test]
fn the_state_round_trips_through_json() {
    let rows = vec![
        row(Role::User, 1, "первое сообщение от человека"),
        did(2, "", &[("read", path("/repo/a.rs"))]),
    ];
    let state = DigestState::build(&rows, None, CWD, &[]);
    let back = DigestState::from_json(&state.to_json()).expect("the state round-trips");
    assert_eq!(back, state);
    assert_eq!(back.render(), state.render());
    assert!(
        DigestState::from_json("not json").is_none(),
        "an unreadable state is no state"
    );
}

/// A very long answer keeps its opening and its ending, and says how much went.
#[test]
fn a_long_answer_keeps_its_ends() {
    let long: Vec<String> = (0..400).map(|i| format!("word{i}")).collect();
    let text = head_tail(&long.join(" "));
    assert!(text.starts_with("word0 word1"), "{text}");
    assert!(text.ends_with("word399"), "{text}");
    assert!(
        text.contains("words omitted"),
        "and it does not hide the cut: {text}"
    );
    assert!(
        head_tail("короткий ответ").contains("короткий ответ"),
        "a short answer is kept whole"
    );
}

/// The shape a fold leaves in the marker: sections of facts, then the
/// transcript. Pinned because a reader — the model, and the next fold — reads it
/// as text, and a heading that moves is a heading nothing finds.
#[test]
fn the_marker_body_reads_as_sections_then_the_transcript() {
    let rows = vec![
        row(Role::User, 1, "поправь парсер и добавь тест"),
        did(2, "Смотрю парсер", &[("read", path("/repo/src/parse.rs"))]),
        did(3, "Поправил", &[("edit", path("/repo/src/parse.rs"))]),
        result(4, "ok"),
    ];
    let text = DigestState::build(&rows, None, CWD, &[]).render();
    assert_eq!(
        text,
        [
            "[Files And Changes]",
            "- Modified: src/parse.rs",
            "- Read: src/parse.rs",
            "",
            "[User Messages]",
            "- поправь парсер и добавь тест",
            "",
            "[user]",
            "поправь парсер и добавь тест (#1)",
            "[assistant]",
            "Смотрю парсер (#2)",
            "* read \"src/parse.rs\" (#2)",
            "Поправил (#3)",
            "* edit \"src/parse.rs\" (#3)",
            "",
            "Every #N above is an entry of this session: `recall` reads one back in full (entries, range, query, touched), tool results included.",
        ]
        .join("\n")
    );
}

/// The harness commits through stdin, so a message that arrives as a heredoc is
/// the normal case here, not an edge one: reading only `-m` left `[Commits]`
/// empty in almost every session.
#[test]
fn a_commit_written_through_stdin_is_read_too() {
    let cmd = "git commit -q -F - <<'MSGEOF'\nfix(core): the digest reads a heredoc\n\nA long body\nexplaining why.\nMSGEOF\n";
    let rows = vec![did(
        1,
        "",
        &[("bash", serde_json::json!({ "command": cmd }))],
    )];
    let text = DigestState::build(&rows, None, CWD, &[]).render();
    assert!(
        text.contains("- fix(core): the digest reads a heredoc"),
        "the first line of the body is the subject: {text}"
    );
    assert!(
        !text.contains("A long body"),
        "the body is not the subject: {text}"
    );
}

/// A cut message says how much went, and keeps the number its row is found by:
/// the whole text is still in the database, and the ref is how anybody gets to
/// it — a bare ellipsis reads as the message's own end.
#[test]
fn a_cut_message_says_what_went_and_points_at_its_row() {
    let long = "слово ".repeat(200);
    let rows = vec![row(Role::User, 5, long.trim_end())];
    let text = DigestState::build(&rows, None, CWD, &[]).render();
    assert!(
        text.contains("omitted]"),
        "the count is written down: {text}"
    );
    assert!(text.contains("(#5)"), "and the row is named: {text}");
}

/// The working copy's commits merge with the ones the commands showed: one
/// commit is one line, and the hashed form is the one kept.
#[test]
fn a_commit_seen_twice_is_one_line_with_its_hash() {
    let rows = vec![did(
        1,
        "",
        &[(
            "bash",
            serde_json::json!({ "command": "git commit -m \"fix: the thing\"" }),
        )],
    )];
    let git = vec!["a1b2c3d: fix: the thing".to_string()];
    let text = DigestState::build(&rows, None, CWD, &git).render();
    assert!(text.contains("- a1b2c3d: fix: the thing"), "{text}");
    // One LINE in the section: the brief still shows the command that ran, and
    // that is a different fact about the same commit.
    let section: Vec<&str> = text
        .split("[Commits]")
        .nth(1)
        .map(|rest| {
            rest.lines()
                .map(str::trim)
                .skip_while(|l| l.is_empty())
                .take_while(|l| l.starts_with("- "))
                .collect()
        })
        .unwrap_or_default();
    assert_eq!(section, vec!["- a1b2c3d: fix: the thing"], "{text}");
}

/// A message written to a file is invisible to the transcript — the command
/// shows `-F msg.txt` and nothing else. This is the case that left `[Commits]`
/// empty in almost every session, and git answers it.
#[test]
fn a_commit_whose_message_is_a_file_still_appears() {
    let rows = vec![did(
        1,
        "",
        &[(
            "bash",
            serde_json::json!({ "command": "git commit -q -F msg.txt" }),
        )],
    )];
    let git = vec!["9f8e7d6: feat: from a file".to_string()];
    let text = DigestState::build(&rows, None, CWD, &git).render();
    assert!(text.contains("[Commits]"), "{text}");
    assert!(text.contains("- 9f8e7d6: feat: from a file"), "{text}");
}

/// The argument a tool line shows is chosen by the tool, not by the order of a
/// key list: a `grep` that searched `crates/core` for `fold_algo` must say what
/// it looked FOR. pi-vcc and pi-blackhole map Glob/Grep to `pattern` for the
/// same reason.
#[test]
fn a_search_line_says_what_it_searched_for() {
    let rows = vec![did(
        1,
        "",
        &[(
            "grep",
            serde_json::json!({ "pattern": "fold_algo", "path": "crates/core" }),
        )],
    )];
    let text = DigestState::build(&rows, None, CWD, &[]).render();
    assert!(text.contains(r#"* grep "fold_algo" (#1)"#), "{text}");
    assert!(
        !text.contains("crates/core"),
        "the root is not the fact: {text}"
    );
}
