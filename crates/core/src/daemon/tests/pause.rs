//! The hold: a paused turn finishes what is in flight, sends no NEW request,
//! and is released by `resume_session` — or by a queued steer, which is the
//! "keep going" gesture (see `Daemon::steer`).

use super::*;

/// Assert the mock gets NO request for `window_ms`. A turn whose hold failed
/// to park would send the next request at once, so the ping lands inside the
/// window and the assert fires; a correctly parked turn stays silent.
async fn assert_no_request(h: &Harness, window_ms: u64) {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(window_ms);
    loop {
        assert!(
            h.seen.try_recv().is_err(),
            "a held turn must not send a new request"
        );
        if tokio::time::Instant::now() >= deadline {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

/// Queue a steer so the yield boundary forces a SECOND model call — the request
/// the hold has to stop. Then pause, release the first answer, and check the
/// second request never leaves while held; `resume_session` lets it through.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_turn_sends_no_new_request_until_released() {
    let mut h = harness();
    h.daemon
        .spawn_turn(
            h.sid,
            vec![ContentBlock::Text {
                text: "start".into(),
            }],
            Uuid::new_v4(),
        )
        .unwrap();
    h.wait_request();

    // A queued steer: when the first answer lands (a plain stop), the yield
    // boundary must continue the turn — so there IS a second request to hold.
    h.daemon
        .steer(
            h.sid,
            QueuedInput {
                id: Uuid::new_v4(),
                follow_up: false,
                blocks: vec![ContentBlock::Text {
                    text: "keep going".into(),
                }],
            },
        )
        .unwrap();
    assert!(
        h.daemon.pause_session(h.sid),
        "the turn is running, so it holds"
    );
    assert!(h.daemon.is_paused(h.sid));

    // Release request 1. The loop reaches the next boundary and parks there.
    h.gate.send(sse_stop("working")).unwrap();
    assert_no_request(&h, 500).await;
    assert!(
        h.daemon.is_running(h.sid),
        "a held turn is parked, not finished"
    );

    // Release the hold: the parked loop wakes and sends the second request.
    assert!(h.daemon.resume_session(h.sid));
    assert!(!h.daemon.is_paused(h.sid));
    wait_for_request(&h).await;
    h.gate.send(sse_stop("done")).unwrap();

    let _events = h.collect_until_idle().await;
    wait_until("the turn to end", || !h.daemon.is_running(h.sid)).await;
    let all_text: String = h
        .msgs()
        .iter()
        .flat_map(|m| m.blocks.iter().filter_map(|b| b.text()))
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        all_text.contains("done"),
        "the turn must finish after the release: {all_text:?}"
    );
}

/// The author's requirement: sending a steer while held CONTINUES the session.
/// Same setup, but the hold is released by a steer rather than the button.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn steering_a_held_turn_releases_it() {
    let mut h = harness();
    h.daemon
        .spawn_turn(
            h.sid,
            vec![ContentBlock::Text {
                text: "start".into(),
            }],
            Uuid::new_v4(),
        )
        .unwrap();
    h.wait_request();
    h.daemon
        .steer(
            h.sid,
            QueuedInput {
                id: Uuid::new_v4(),
                follow_up: false,
                blocks: vec![ContentBlock::Text {
                    text: "keep going".into(),
                }],
            },
        )
        .unwrap();
    assert!(h.daemon.pause_session(h.sid));
    h.gate.send(sse_stop("working")).unwrap();
    assert_no_request(&h, 500).await;

    // A steer while held is the "keep going" gesture: it releases the hold.
    h.daemon
        .steer(
            h.sid,
            QueuedInput {
                id: Uuid::new_v4(),
                follow_up: false,
                blocks: vec![ContentBlock::Text {
                    text: "onward".into(),
                }],
            },
        )
        .unwrap();
    assert!(
        !h.daemon.is_paused(h.sid),
        "steering through a hold releases it"
    );
    wait_for_request(&h).await;
    h.gate.send(sse_stop("done")).unwrap();
    let _events = h.collect_until_idle().await;
    wait_until("the turn to end", || !h.daemon.is_running(h.sid)).await;
}

/// Pausing a session that is not running is a no-op, not an error: there is no
/// turn to hold. The caller (the UI) only offers the button while one runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pausing_an_idle_session_does_nothing() {
    let h = harness();
    assert!(!h.daemon.is_running(h.sid));
    assert!(
        !h.daemon.pause_session(h.sid),
        "nothing is running, so there is no turn to hold"
    );
    assert!(!h.daemon.is_paused(h.sid));
}
