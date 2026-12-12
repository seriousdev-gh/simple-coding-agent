//! //! The work list a turn maintains, reaching the request as an appended row.

use super::*;

/// The plan has to reach the REQUEST — and it now does so as a row appended
/// to the END of the history, never inside the system prompt. The first
/// message is the inference engine's cache prefix: a list rewritten on every
/// turn (with a `(last updated …)` stamp that re-derived itself each minute)
/// re-prefilled the whole conversation on every user message. So the list is
/// restated only while nothing in the sent history carries it, and once per
/// lost trace. See `todo::PLAN_NOTICE`.
#[tokio::test]
async fn the_work_list_reaches_the_request_as_an_appended_row() {
    let mut h = harness();
    let items = serde_json::json!([{
        "content": "ship the todo prompt",
        "status": "in_progress",
        "updated_at": chrono::Utc::now().to_rfc3339(),
    }]);
    h.daemon
        .store()
        .kv_set(h.sid, "todo", &items.to_string())
        .unwrap();

    h.daemon
        .spawn_turn(
            h.sid,
            vec![ContentBlock::Text { text: "go".into() }],
            Uuid::new_v4(),
        )
        .unwrap();
    h.gate.send(sse_stop("first answer")).unwrap();
    h.collect_until_idle().await;

    let rows = h.msgs();
    let transcript = serde_json::to_string(&rows).unwrap();
    assert!(
        transcript.contains("ship the todo prompt"),
        "plan never reached the history:\n{transcript}"
    );
    // The marker is the ROLE, not a `<system-reminder>` wrapper: a row the
    // harness writes must not read as something the person typed.
    assert!(
        rows.iter()
            .any(|m| m.role == Role::System && m.text().contains("ship the todo prompt")),
        "a restatement must be written in harness voice:\n{transcript}"
    );
    assert!(
        transcript.contains("[harness note] This turn ended with 1 todo item"),
        "an item left in progress must be said out loud:\n{transcript}"
    );
    // the last row is the one appended after the answer: the plan rides at
    // the END, where a cached prefix survives it
    assert!(
        rows.iter()
            .rev()
            .any(|m| m.role == Role::System && m.text().contains("ship the todo prompt")),
        "the restatement must be a harness-voice row of this session"
    );
    // and the standing prompt holds no copy of it any more
    let dump = h.daemon.dump_session(h.sid).unwrap();
    assert!(
        !dump.contains("# Current todo"),
        "the plan must not sit in the system prompt"
    );

    // A second turn must NOT restate it: the first row is in the history the
    // model reads, and a row per turn is exactly the noise this path avoids.
    h.daemon
        .spawn_turn(
            h.sid,
            vec![ContentBlock::Text {
                text: "again".into(),
            }],
            Uuid::new_v4(),
        )
        .unwrap();
    h.gate.send(sse_stop("second answer")).unwrap();
    h.collect_until_idle().await;
    let rows = h.msgs();
    let restatements = rows
        .iter()
        .filter(|m| m.text().starts_with(crate::tools::todo::PLAN_NOTICE))
        .count();
    let notes = rows
        .iter()
        .filter(|m| m.text().starts_with("[harness note] This turn ended with"))
        .count();
    assert_eq!(
        restatements, 1,
        "one restatement per lost trace, not one per turn"
    );
    assert_eq!(
        notes, 1,
        "the same open set is announced once, not per turn"
    );
}
