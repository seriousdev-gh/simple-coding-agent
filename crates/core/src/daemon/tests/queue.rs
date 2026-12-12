//! //! Steering and the queue: what reaches a running turn, and what waits for it.

use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn steering_is_delivered_at_yield_and_forces_another_turn() {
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

    let steer_id = Uuid::new_v4();
    h.daemon
        .steer(
            h.sid,
            QueuedInput {
                id: steer_id,
                follow_up: false,
                blocks: vec![ContentBlock::Text {
                    text: "use rgb please".into(),
                }],
            },
        )
        .unwrap();

    // release request 1 with a plain stop: the steering was queued while
    // the model answered -> yield boundary must deliver it and re-enter
    h.gate.send(sse_stop("working")).unwrap();
    h.gate.send(sse_stop("final with rgb")).unwrap();
    let events = h.collect_until_idle().await;
    wait_until("the turn to end", || !h.daemon.is_running(h.sid)).await;

    let evs: Vec<&AgentEvent> = events.iter().collect();
    assert!(
        evs.iter()
            .any(|e| matches!(e, AgentEvent::QueueUpdate { steering, .. }
                if steering.iter().any(|c| c.id == steer_id))),
        "QueueUpdate must announce the chip"
    );
    assert!(evs.iter().any(
        |e| matches!(e, AgentEvent::SteerDelivered { message_id, follow_up: false }
            if *message_id == steer_id)
    ));

    let msgs = h.msgs();
    let steer_row = msgs
        .iter()
        .find(|m| m.id == steer_id)
        .expect("steering persisted");
    assert!(steer_row.steering, "steering flag persisted");
    assert_eq!(steer_row.role, Role::User);
    // transcript order: user, asst(working), user(steer), asst(final)
    let roles: Vec<(Role, bool)> = msgs.iter().map(|m| (m.role, m.steering)).collect();
    assert_eq!(
        roles,
        vec![
            (Role::User, false),
            (Role::Assistant, false),
            (Role::User, true),
            (Role::Assistant, false),
        ],
        "steering must land after the first answer, before the second"
    );
}

/// The recorded rule: when the stream dies, the break has to be a FACT in the
/// history, not only a red line in a UI that may already be closed. The
/// next turn must find a note saying where the previous one stopped.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_dropped_stream_leaves_a_note_where_it_stopped() {
    let mut h = harness();
    h.daemon
        .spawn_turn(
            h.sid,
            vec![ContentBlock::Text {
                text: "do the thing".into(),
            }],
            Uuid::new_v4(),
        )
        .unwrap();
    h.wait_request();
    h.gate
        .send(sse_dropped("half an answer, then the wire went away"))
        .unwrap();
    let events = h.collect_until_idle().await;
    wait_until("the turn to end", || !h.daemon.is_running(h.sid)).await;

    assert!(
        events.iter().any(|e| matches!(
            e,
            AgentEvent::Error { message } if message.contains("[harness note]")
        )),
        "the UI must see the break: {events:?}"
    );
    let msgs = h.msgs();
    let note = msgs
        .iter()
        .rposition(|m| m.role == Role::User && m.text().contains("[harness note]"))
        .expect("history carries where the turn stopped");
    let answer = msgs
        .iter()
        .rposition(|m| m.role == Role::Assistant)
        .expect("the partial answer is kept");
    assert!(note > answer, "the note comes after what survived");
    assert!(
        msgs[note].text().contains("git status"),
        "the note tells the model to re-derive state: {}",
        msgs[note].text()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn follow_up_waits_for_yield_past_a_tool_call() {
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
    wait_until("the turn to be running", || h.daemon.is_running(h.sid)).await;

    let fu_id = Uuid::new_v4();
    // req1 answers with a tool call; queue the follow-up while it runs,
    // after the tool result is visible on the bus (mid-run for sure)
    h.gate
        .send(sse_tool_call("c1", "bash", "{\"command\":\"echo hi\"}"))
        .unwrap();
    loop {
        match tokio::time::timeout(std::time::Duration::from_secs(10), h.rx.recv()).await {
            Ok(Ok(ev)) => {
                if matches!(ev.payload, AgentEvent::ToolCallEnd { .. }) {
                    break;
                }
            }
            _ => panic!("no tool end"),
        }
    }
    h.daemon
        .steer(
            h.sid,
            QueuedInput {
                id: fu_id,
                follow_up: true,
                blocks: vec![ContentBlock::Text {
                    text: "and now summarize".into(),
                }],
            },
        )
        .unwrap();
    // req2: plain stop -> yield boundary takes the follow-up, another turn
    h.gate.send(sse_stop("tool done")).unwrap();
    h.gate.send(sse_stop("summary")).unwrap();
    // req2 delivered follow-up; the loop re-enters (req3 above is the
    // follow-up turn's answer) and ends clean.
    let events = h.collect_until_idle().await;
    assert!(events.iter().any(|e| matches!(e,
            AgentEvent::SteerDelivered { message_id, follow_up: true } if *message_id == fu_id)));
    let msgs = h.msgs();
    let idx_asst_tool_done = msgs
        .iter()
        .rposition(|m| m.role == Role::Assistant && m.text() == "tool done")
        .unwrap();
    let idx_fu = msgs.iter().position(|m| m.id == fu_id).unwrap();
    let idx_summary = msgs.iter().rposition(|m| m.text() == "summary").unwrap();
    assert!(
        idx_asst_tool_done < idx_fu && idx_fu < idx_summary,
        "follow-up must be injected at the yield, after the last assistant answer"
    );
    assert!(
        !msgs[idx_fu].steering,
        "follow-up reads as a plain later user message"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unqueue_removes_chip_and_never_delivers() {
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
    wait_until("the turn to be running", || h.daemon.is_running(h.sid)).await;
    let id = Uuid::new_v4();
    h.daemon
        .steer(
            h.sid,
            QueuedInput {
                id,
                follow_up: false,
                blocks: vec![ContentBlock::Text {
                    text: "scratch that".into(),
                }],
            },
        )
        .unwrap();
    assert!(h.daemon.unqueue(h.sid, id));
    h.gate.send(sse_stop("done")).unwrap();
    let events = h.collect_until_idle().await;
    assert!(events.iter().any(
        |e| matches!(e, AgentEvent::QueueUpdate { steering, follow_ups }
            if steering.is_empty() && follow_ups.is_empty())
    ));
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, AgentEvent::SteerDelivered { .. }))
    );
    let msgs = h.msgs();
    assert_eq!(
        msgs.len(),
        2,
        "only user+assistant, the removed steer never lands"
    );
}

#[test]
fn steer_on_idle_session_reports_not_running() {
    let store = Store::open_in_memory().unwrap();
    let daemon = Daemon::new(store);
    let r = daemon.steer(
        Uuid::new_v4(),
        QueuedInput {
            id: Uuid::new_v4(),
            follow_up: false,
            blocks: vec![ContentBlock::Text { text: "x".into() }],
        },
    );
    assert!(matches!(r, Err(DaemonError::NotRunning)));
}
