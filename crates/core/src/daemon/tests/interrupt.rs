//! //! Stopping a turn: an interrupt, an idle that must follow the freed slot, shutdown.

use super::*;

/// Interrupt stops a turn that is standing INSIDE a tool call. The wait for
/// the tool used to be unconditional, so a command with minutes left could
/// not be stopped at all: the press did nothing, the spinner kept spinning,
/// and nothing explained it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_interrupt_stops_a_turn_that_is_waiting_on_a_tool() {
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
    // A command that will not finish while this test runs.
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
    // The command itself would take five seconds; two is the margin that
    // says the turn ended because it was interrupted, not because the tool
    // finally answered.
    let events = tokio::time::timeout(std::time::Duration::from_secs(2), h.collect_until_idle())
        .await
        .expect("Idle must follow the interrupt, not the end of the command");
    assert!(
        events.iter().any(|e| matches!(e,
                AgentEvent::ToolCallEnd { call_id, ok: false, .. } if call_id == "c1")),
        "the abandoned call still gets a result, or history holds a call with none"
    );
    assert!(
        !h.daemon.is_running(h.sid),
        "Idle means the running slot is gone"
    );
    assert!(
        h.daemon.running_sessions().is_empty(),
        "and the published busy list agrees"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn idle_arrives_only_after_the_running_slot_is_free() {
    // Regression: `Idle` used to be emitted inside `run_turn`, i.e. while
    // the session still occupied its running slot. A client that
    // re-read `is_running` when the turn ended (the GUI refreshes its
    // session rows on turn boundaries) then saw "still running" forever —
    // a spinner that kept spinning after the turn was over.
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
    h.gate.send(sse_stop("done")).unwrap();
    let events = h.collect_until_idle().await;
    assert!(events.iter().any(|e| matches!(e, AgentEvent::Idle)));
    assert!(
        !h.daemon.is_running(h.sid),
        "Idle must follow the slot release"
    );
    // no AlreadyRunning window left between Idle and the next prompt
    h.daemon
        .spawn_turn(
            h.sid,
            vec![ContentBlock::Text {
                text: "again".into(),
            }],
            Uuid::new_v4(),
        )
        .expect("a prompt issued on Idle must be accepted");
    h.daemon.interrupt(h.sid);
}

/// The other half of the same shutdown: the cancel must reach the loop, so
/// a turn parked on an `ask` releases and frees its slot. A turn parked on
/// an endpoint that never sends a first byte cannot be released at all
/// (`.send().await` is not cancellable - a known limit), and at shutdown the
/// process dies with it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_releases_a_parked_ask_and_frees_the_slot() {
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
    h.gate
        .send(sse_tool_call("a1", "ask", "{\"question\":\"wait on me?\"}"))
        .unwrap();
    let (call_id, _, _) = wait_ask(&mut h).await;
    assert_eq!(call_id, "a1");

    assert_eq!(
        h.daemon.abort_running_turns("the window was closed"),
        vec![h.sid]
    );
    let events = h.collect_until_idle().await;
    assert!(
        events.iter().any(|e| matches!(
            e,
            AgentEvent::ToolCallEnd { call_id, ok: false, output, .. }
                if call_id == "a1" && output == "(interrupted)"
        )),
        "shutdown must answer the parked call: {events:?}"
    );
    assert!(!h.daemon.is_running(h.sid), "the slot must be released");
}

/// The recorded bug: closing the window during a turn used to leave no trace - the
/// daemon dies with the process, so nothing could report the break later.
/// The note has to be written on the way out, synchronously, and it has to
/// be the last word the next launch reads.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_writes_a_break_note_for_a_running_turn() {
    let h = harness();
    h.daemon
        .spawn_turn(
            h.sid,
            vec![ContentBlock::Text {
                text: "long work".into(),
            }],
            Uuid::new_v4(),
        )
        .unwrap();
    // the mock holds the answer back: the turn is genuinely mid-flight
    h.wait_request();

    let aborted = h
        .daemon
        .abort_running_turns("the window was closed while the turn was running");
    assert_eq!(aborted, vec![h.sid], "the running turn must be reported");

    let msgs = h.msgs();
    assert!(
        msgs.iter().any(|m| m.role == Role::User
            && m.text()
                .contains("the window was closed while the turn was running")),
        "the break must be in the history: {:?}",
        msgs.iter().map(|m| (m.role, m.text())).collect::<Vec<_>>()
    );
}
