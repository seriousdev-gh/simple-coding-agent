//! //! The context measurement: overflow, the floor that keeps room for an answer,//! and the probe that only states a window it believes.

use super::*;

/// The provider's own "this does not fit" is the one refusal with a remedy
/// the harness holds, so it is not a dead turn: the history is folded and the
/// request goes AGAIN. Measured end to end, because the claim is about the
/// second request actually reaching the socket after a real fold.
#[tokio::test]
async fn a_prompt_the_provider_refuses_as_too_large_is_folded_and_sent_again() {
    let mut h = harness();
    // Long enough that a fold has something to fold, small enough that the
    // estimate never crosses the threshold by itself: it has to be the
    // provider's answer that triggers this, not a local number.
    for i in 0..12 {
        let role = if i % 2 == 0 {
            Role::User
        } else {
            Role::Assistant
        };
        h.daemon
            .store()
            .append_message(&Message::note(
                h.sid,
                role,
                format!("earlier work {i}: {}", "detail ".repeat(600)),
            ))
            .unwrap();
    }
    h.daemon
        .spawn_turn(
            h.sid,
            vec![ContentBlock::Text {
                text: "do the thing".into(),
            }],
            Uuid::new_v4(),
        )
        .unwrap();
    // No `wait_until(is_running)` here: it returns without awaiting when the
    // slot is already claimed (it is, synchronously, by `spawn_turn`), and on
    // a current-thread test runtime that means the turn task is never polled
    // and the request never reaches the mock. `wait_request` is the sync point.
    wait_for_request(&h).await;
    h.gate
        .send(
            r#"!400 {"error":{"message":"request exceeds the context window: prompt
                     (262881 tokens) leaves no room to answer in the context (262144)"}}"#
                .to_string(),
        )
        .unwrap();
    wait_for_request(&h).await; // the fold asks the model for the summary
    h.gate
        .send(sse_stop("Summary of the earlier work."))
        .unwrap();
    wait_for_request(&h).await; // and the rebuilt prompt goes out
    h.gate.send(sse_stop("done after the fold")).unwrap();

    let events = h.collect_until_idle().await;
    assert!(
        events.iter().any(|e| matches!(
            e,
            AgentEvent::Notice { text } if text.contains("larger than its window")
        )),
        "the reader sees a refusal being folded, not a turn that simply died"
    );
    let msgs = h.msgs();
    assert!(
        msgs.iter().any(|m| m.is_compaction),
        "the history was folded"
    );
    assert!(
        !msgs.iter().any(|m| m.break_kind != BreakKind::None),
        "no break note: the turn recovered by itself"
    );
    assert_eq!(msgs.last().unwrap().text(), "done after the fold");
}

/// A prompt with no room left for an answer is not sent at all: the 400 that
/// answers it comes with the turn's work unpersisted and the history ending
/// on the user's own message. The turn stops instead and names what is full
/// and what would fix it. A body is scripted for every fold the harness may
/// try, so a harness that DID send the doomed prompt would get an answer for
/// it — and the first assertion below would see an assistant row where the
/// break note belongs.
#[tokio::test]
async fn a_prompt_with_no_room_to_answer_is_not_sent_as_a_400() {
    let mut h = harness();
    for _ in 0..6 {
        h.gate.send(sse_stop("folded summary")).unwrap();
    }
    // The window that leaves no room to answer belongs to the model entry,
    // which is where the loop reads it from.
    let s = h.daemon.store().get_session(h.sid).unwrap().unwrap();
    let mut pair = h
        .daemon
        .store()
        .get_provider(s.provider_id)
        .unwrap()
        .unwrap();
    pair.context_window = 16_384;
    h.daemon.store().update_provider(&pair).unwrap();
    // One row too big for any fold to help with.
    h.daemon
        .store()
        .append_message(&Message::note(h.sid, Role::User, "x".repeat(200_000)))
        .unwrap();

    h.daemon
        .spawn_turn(
            h.sid,
            vec![ContentBlock::Text { text: "go".into() }],
            Uuid::new_v4(),
        )
        .unwrap();
    h.collect_until_idle().await;

    let msgs = h.msgs();
    assert!(
        !msgs
            .iter()
            .any(|m| m.role == Role::Assistant && m.text() == "folded summary"),
        "a prompt that cannot be answered was sent anyway"
    );
    let last = msgs.last().unwrap();
    assert_eq!(
        last.break_kind,
        BreakKind::Note,
        "the stop is a recorded fact"
    );
    assert!(last.text().contains("too large to send"), "{}", last.text());
    assert!(
        last.text().contains("16384"),
        "and it names the window: {}",
        last.text()
    );
}

/// Choosing another entry in the model dropdown moves the session there. The
/// write used to touch only the session's budget hint (the column this field
/// used to live in) and did not carry `provider_id` at all: the header bar
/// went on naming the model the session started with, and the request kept
/// going to the endpoint it started on.
#[tokio::test]
async fn switching_the_model_moves_the_session_to_the_other_entry() {
    let h = harness();
    let other = Provider {
        id: Uuid::new_v4(),
        name: "second entry".into(),
        // No server behind it on purpose, and it no longer matters: switching
        // asks the endpoint nothing, the session only names the entry.
        base_url: "http://127.0.0.1:1/v1".into(),
        api_key: None,
        model: "second-model".into(),
        context_window: 65_536,
        is_default: false,
        created_at: chrono::Utc::now(),
    };
    h.daemon.store().add_provider(&other).unwrap();
    let s = h.daemon.set_model(h.sid, other.id).unwrap();
    assert_eq!(
        s.provider_id, other.id,
        "the session points at the entry that was picked"
    );
    assert_eq!(
        s.model, "second-model",
        "and carries its model, not the one it started with"
    );
    let back = h.daemon.store().get_session(h.sid).unwrap().unwrap();
    assert_eq!(
        back.provider_id, other.id,
        "the store agrees after a re-read"
    );
    assert_eq!(
        back.model, "second-model",
        "both columns, not just the name"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_context_measure_lands_after_idle_so_the_bar_shows_the_new_total() {
    // The header bar is the only view of the context the user gets. The
    // turn loop measures on every iteration, and the last of those measures
    // predates the assistant messages appended at the end — the bar would
    // otherwise keep the fill the turn STARTED with. So the authoritative
    // measure must arrive, and arrive AFTER `Idle`: the GUI refreshes its
    // rows on Idle, and a measure that slips in before it is a value the
    // client has already stopped watching for.
    let mut h = harness();
    h.daemon
        .spawn_turn(
            h.sid,
            vec![ContentBlock::Text {
                text: "hello".into(),
            }],
            Uuid::new_v4(),
        )
        .unwrap();
    h.wait_request();
    h.gate.send(sse_stop("done")).unwrap();
    let events = h.collect_until_idle().await;
    assert!(events.iter().any(|e| matches!(e, AgentEvent::Idle)));

    let next = tokio::time::timeout(std::time::Duration::from_secs(5), h.rx.recv())
        .await
        .expect("the post-Idle context measure must arrive")
        .expect("the bus stays open")
        .payload;
    assert!(
        matches!(next, AgentEvent::ContextBudget { .. }),
        "expected ContextBudget right after Idle, got {next:?}"
    );
}

/// The one rule behind the settings form's autofill: a probe states a window
/// only when the number is a window at all. `0` is what an endpoint answers
/// while it is still loading, and a number under the believable floor is a
/// placeholder rather than a limit - either one written into the entry would
/// make every later budget of that model fold an empty chat.
#[test]
fn a_probe_only_states_a_window_when_the_number_is_believable() {
    use crate::types::ModelInfo;
    let model = |id: &str, context_length: Option<u64>| ModelInfo {
        id: id.into(),
        name: None,
        created: None,
        context_length,
    };
    let models = [
        model("big", Some(262_144)),
        model("booting", Some(0)),
        model("tiny", Some(1024)),
        model("silent", None),
    ];
    assert_eq!(Daemon::probed_window(&models, "big"), Some(262_144));
    for id in ["booting", "tiny", "silent", "absent"] {
        assert_eq!(
            Daemon::probed_window(&models, id),
            None,
            "{id} must not be read as a window"
        );
    }
}
