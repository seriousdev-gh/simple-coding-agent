//! //! The fold a person asks for by hand, and what it must not lose.

use super::*;

/// Seed a plain history: `n` alternating user/assistant rows. Everything
/// that still fits the 20k recent-token budget folds at the
/// KEEP_TAIL_MIN floor, so 8 rows → 4 folded.
fn seed_history(h: &Harness, n: usize) {
    for i in 0..n {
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
                format!("message {i}: some work happened here"),
            ))
            .unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn manual_compaction_folds_history_and_frees_the_slot() {
    let mut h = harness();
    seed_history(&h, 8);
    h.daemon.spawn_compaction(h.sid).unwrap();
    // The pass owns the session slot: a turn on top of it would make the
    // summarizer fold a history that already moved.
    assert!(matches!(
        h.daemon.spawn_turn(
            h.sid,
            vec![ContentBlock::Text { text: "now".into() }],
            Uuid::new_v4(),
        ),
        Err(DaemonError::AlreadyRunning)
    ));

    h.wait_request();
    h.gate
        .send(sse_stop("## goal\nsummary of the older turns"))
        .unwrap();
    let events = h.collect_until_idle().await;
    assert!(
        events.iter().any(|e| matches!(e,
                AgentEvent::CompactionStart { reason } if reason.contains("manual"))),
        "the manual pass must announce itself like the automatic one"
    );
    assert!(
        events.iter().any(|e| matches!(e,
                AgentEvent::CompactionEnd { replaced_messages: 4, summary_message_id, .. }
                    if *summary_message_id != Uuid::nil())),
        "CompactionEnd must count the fold and name the marker it wrote"
    );

    let msgs = h.msgs();
    let marker = msgs
        .iter()
        .find(|m| m.is_compaction)
        .expect("summary marker persisted");
    assert!(
        marker.first_kept_seq.is_some(),
        "the marker must record where the verbatim tail starts"
    );
    assert_eq!(
        msgs.last().unwrap().id,
        marker.id,
        "the marker is the newest row"
    );
    assert!(
        !h.daemon.is_running(h.sid),
        "Idle must follow the slot release"
    );
    h.daemon
        .spawn_turn(
            h.sid,
            vec![ContentBlock::Text {
                text: "after the fold".into(),
            }],
            Uuid::new_v4(),
        )
        .expect("the session takes a turn again once the fold is done");
    h.daemon.interrupt(h.sid);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn manual_compaction_with_a_window_too_small_reports_zero() {
    // 4 rows = KEEP_TAIL_MIN: `fold_boundary` refuses (there is nothing
    // left to fold), so the pass must not bill a model call and must
    // report 0 rather than pretending to have compacted.
    let mut h = harness();
    seed_history(&h, 4);
    h.daemon.spawn_compaction(h.sid).unwrap();
    let events = h.collect_until_idle().await;
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::CompactionEnd {
            replaced_messages: 0,
            ..
        }
    )));
    assert!(!events.iter().any(|e| matches!(e, AgentEvent::Error { .. })));
    assert!(
        h.msgs().iter().all(|m| !m.is_compaction),
        "an empty fold writes no marker"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn interrupting_a_manual_compaction_keeps_the_history() {
    let mut h = harness();
    seed_history(&h, 8);
    h.daemon.spawn_compaction(h.sid).unwrap();
    h.wait_request();
    // The summary is mid-flight: the same Interrupt that stops a turn
    // must reach it, and a half summary must never replace the originals.
    assert!(h.daemon.interrupt(h.sid));
    let events = h.collect_until_idle().await;
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, AgentEvent::CompactionEnd { .. })),
        "a cancelled pass must not claim a fold"
    );
    assert!(h.msgs().iter().all(|m| !m.is_compaction));
    assert!(!h.daemon.is_running(h.sid));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn input_steered_during_a_manual_fold_continues_the_session() {
    let mut h = harness();
    seed_history(&h, 8);
    h.daemon.spawn_compaction(h.sid).unwrap();
    h.wait_request();
    h.daemon
        .steer(
            h.sid,
            QueuedInput {
                id: Uuid::new_v4(),
                follow_up: false,
                blocks: vec![ContentBlock::Text {
                    text: "and now the tests".into(),
                }],
            },
        )
        .unwrap();
    h.gate.send(sse_stop("summary")).unwrap();
    let mut events = h.collect_until_idle().await;
    // A compaction has no queue reader of its own, so the drained input
    // has to become a turn once the slot is free — dropping it is not an
    // option (the user already sees it in the composer chips).
    h.wait_request();
    h.gate.send(sse_stop("done")).unwrap();
    events.extend(h.collect_until_idle().await);

    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::CompactionEnd {
            replaced_messages: 4,
            ..
        }
    )));
    let msgs = h.msgs();
    assert!(
        msgs.iter()
            .any(|m| m.role == Role::User && m.text() == "and now the tests"),
        "input queued during the fold must be delivered, not dropped"
    );
}

/// The digest fold is the whole argument for the setting: it writes the marker
/// the LLM fold writes, and asks the model for nothing at all. The mock provider
/// is armed and never called — that is the assertion.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_digest_fold_costs_no_model_call() {
    let mut h = harness();
    h.daemon.set_fold_algo(crate::compact::FoldAlgo::Digest);
    assert_eq!(h.daemon.fold_algo(), crate::compact::FoldAlgo::Digest);
    seed_history(&h, 8);
    h.daemon.spawn_compaction(h.sid).unwrap();
    let events = h.collect_until_idle().await;
    assert!(
        !events.iter().any(|e| matches!(e, AgentEvent::Error { .. })),
        "a fold that needs no model must not fail: {events:?}"
    );
    assert!(
        events.iter().any(|e| matches!(
            e,
            AgentEvent::CompactionEnd {
                replaced_messages: 4,
                ..
            }
        )),
        "the cut is the same one the LLM fold makes: {events:?}"
    );
    assert!(
        h.seen.try_recv().is_err(),
        "the digest must not reach the provider"
    );
    let msgs = h.msgs();
    let marker = msgs
        .iter()
        .find(|m| m.is_compaction)
        .expect("the marker is written");
    assert!(marker.text().contains("· digest"), "{}", marker.text());
    assert!(
        marker.text().contains("[User Messages]"),
        "the marker carries the digest's own sections: {}",
        marker.text()
    );
}

/// Repeated folds must not degrade: the second one merges into what the first
/// knew instead of summarizing the summary.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_digest_fold_merges_into_the_first() {
    let mut h = harness();
    h.daemon.set_fold_algo(crate::compact::FoldAlgo::Digest);
    seed_history(&h, 8);
    h.daemon.spawn_compaction(h.sid).unwrap();
    h.collect_until_idle().await;
    let first = h
        .msgs()
        .iter()
        .find(|m| m.is_compaction)
        .expect("the first marker")
        .text();
    assert!(
        first.contains("message 0"),
        "the first fold's rows: {first}"
    );

    // A new stretch of conversation, worded differently so the two folds cannot
    // be told apart by accident, then the fold again.
    for i in 0..8 {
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
                format!("later {i}: another stretch of work"),
            ))
            .unwrap();
    }
    h.daemon.spawn_compaction(h.sid).unwrap();
    h.collect_until_idle().await;
    let msgs = h.msgs();
    let markers: Vec<_> = msgs.iter().filter(|m| m.is_compaction).collect();
    let second = markers.last().expect("the newest marker").text();
    assert!(
        second.contains("message 0") && second.contains("later 0"),
        "both folds' facts are in the newest marker: {second}"
    );
}

/// The setting is one row both fold paths read, so the automatic pass and the
/// manual one cannot disagree about which algorithm ran.
#[test]
fn the_fold_choice_lives_in_the_settings() {
    let store = Store::open_in_memory().unwrap();
    assert_eq!(
        crate::compact::FoldAlgo::from_store(&store),
        crate::compact::FoldAlgo::Llm,
        "an unset choice is the default, not the new algorithm"
    );
    store
        .set_setting(crate::compact::FoldAlgo::SETTING, "digest")
        .unwrap();
    assert_eq!(
        crate::compact::FoldAlgo::from_store(&store),
        crate::compact::FoldAlgo::Digest
    );
    store
        .set_setting(crate::compact::FoldAlgo::SETTING, "something else")
        .unwrap();
    assert_eq!(
        crate::compact::FoldAlgo::from_store(&store),
        crate::compact::FoldAlgo::Llm,
        "an unknown value falls back rather than guessing"
    );
}
