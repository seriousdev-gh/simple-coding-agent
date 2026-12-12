//! Waking an idle session: a job that ends AFTER the turn which delegated it
//! has closed must not wait for a person to type. The notice is written either
//! way — what these tests pin is whether the turn that READS it starts, and
//! when it must not.

use super::*;

/// The job ends while the session sits idle: a second model request follows
/// without anybody typing, and the wake line lands in the history AFTER the
/// notice it refers to — the model reads the result, then the instruction to
/// continue with it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_job_that_ends_while_the_session_is_idle_wakes_it() {
    let mut h = harness();
    let (job_id, _token) = h
        .daemon
        .jobs()
        .start_session(h.sid, "the long survey")
        .unwrap();

    h.daemon
        .spawn_turn(
            h.sid,
            vec![ContentBlock::Text {
                text: "start the work".into(),
            }],
            Uuid::new_v4(),
        )
        .unwrap();
    h.wait_request();
    h.gate
        .send(sse_stop(
            "I have delegated it; I will continue when it is done",
        ))
        .unwrap();
    let _ = h.collect_until_idle().await;
    wait_until("the first turn to end", || !h.daemon.is_running(h.sid)).await;

    // The job ends now, with the session idle: the notice is written, and the
    // wake hook — called on THIS thread — escapes to the test runtime and
    // spawns the turn that reads it.
    assert!(
        h.daemon.jobs().settle(
            &job_id,
            true,
            "exit code 0".into(),
            Some("twelve tests passed")
        ),
        "the job was still running"
    );

    // The wake must produce a second model request nobody typed.
    wait_for_request(&h).await;
    h.gate.send(sse_stop("the build is green")).unwrap();
    let _ = h.collect_until_idle().await;
    wait_until("the wake turn to end", || !h.daemon.is_running(h.sid)).await;

    let texts: Vec<String> = h
        .msgs()
        .iter()
        .map(|m| m.blocks.iter().filter_map(|b| b.text()).collect())
        .collect();
    let still = texts
        .iter()
        .position(|t| t.contains("still running in the background"))
        .expect("the first turn names its open work");
    let result = texts
        .iter()
        .position(|t| t.contains("twelve tests passed"))
        .expect("the result notice is in the history");
    let wake = texts
        .iter()
        .position(|t| t.contains("Continue the task you were doing"))
        .expect("the wake line is in the history");
    assert!(
        still < result && result < wake,
        "delegation, result, wake — in that order: {texts:?}"
    );
}

/// A person who pressed Interrupt stopped the turn: a job ending later still
/// writes its notice — the history stays true — but must not wake them. The
/// rule is oh-my-pi's: fold the delivery into the context until the next
/// deliberate prompt.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_interrupted_session_is_not_woken_by_a_later_result() {
    let mut h = harness();
    let (job_id, _token) = h
        .daemon
        .jobs()
        .start_session(h.sid, "the long survey")
        .unwrap();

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
    // The proven interrupt shape: the turn stands inside a tool call that
    // outlives the test, and the press ends the turn there.
    h.gate
        .send(sse_tool_call("c1", "bash", "{\"command\":\"sleep 5\"}"))
        .unwrap();
    loop {
        match tokio::time::timeout(std::time::Duration::from_secs(10), h.rx.recv()).await {
            Ok(Ok(ev)) if matches!(ev.payload, AgentEvent::ToolCallBegin { .. }) => break,
            Ok(Ok(_)) => {}
            _ => panic!("the tool call never began"),
        }
    }
    assert!(h.daemon.interrupt(h.sid), "the session was mid-turn");
    let _ = tokio::time::timeout(std::time::Duration::from_secs(5), h.collect_until_idle())
        .await
        .expect("Idle must follow the interrupt");
    wait_until("the turn to end", || !h.daemon.is_running(h.sid)).await;

    // The job ends after the interrupt: the notice reaches the history...
    assert!(h.daemon.jobs().settle(
        &job_id,
        true,
        "exit code 0".into(),
        Some("twelve tests passed")
    ));
    let texts: Vec<String> = h
        .msgs()
        .iter()
        .map(|m| m.blocks.iter().filter_map(|b| b.text()).collect())
        .collect();
    assert!(
        texts.iter().any(|t| t.contains("twelve tests passed")),
        "the notice is written even when the wake is suppressed: {texts:?}"
    );
    // ...and no second request follows: the stopped session stays stopped.
    assert!(
        h.seen.try_recv().is_err(),
        "an interrupted session must not be woken by a finished job"
    );
}

/// A killed job reports no result, so it wakes nothing either: whoever stopped
/// the work wants it stopped, not its ashes delivered into a fresh turn.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_killed_job_wakes_nothing() {
    let h = harness();
    let (job_id, _token) = h
        .daemon
        .jobs()
        .start_session(h.sid, "the long survey")
        .unwrap();

    // No turn at all: the session is idle from the start.
    h.daemon.jobs().kill(h.sid, &job_id).unwrap();
    assert!(
        !h.daemon
            .jobs()
            .settle(&job_id, true, "exit code 0".into(), Some("late output")),
        "a cancelled row announces nothing"
    );

    assert!(
        h.seen.try_recv().is_err(),
        "a killed job must not start a turn"
    );
    assert!(
        !h.msgs().iter().any(|m| m
            .blocks
            .iter()
            .any(|b| b.text().is_some_and(|t| t.contains("late output")))),
        "and its output must not reach the history"
    );
}
