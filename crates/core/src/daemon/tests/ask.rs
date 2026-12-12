//! //! The parked question: `ask` stops the turn, the answer becomes the tool result.

use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ask_parks_the_turn_and_the_answer_becomes_the_tool_result() {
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
    // req1: the model asks instead of acting
    h.gate
        .send(sse_tool_call(
            "a1",
            "ask",
            "{\"question\":\"which color?\",\"options\":[\"red\",\"blue\"]}",
        ))
        .unwrap();

    let (call_id, question, options) = wait_ask(&mut h).await;
    assert_eq!(call_id, "a1");
    assert_eq!(question, "which color?");
    assert_eq!(options, vec!["red".to_string(), "blue".to_string()]);
    assert!(
        h.daemon.is_running(h.sid),
        "the turn must stay alive while parked"
    );

    assert!(
        h.daemon.answer_ask(h.sid, "a1", "blue".into()),
        "the parked call must accept the answer"
    );
    assert!(
        !h.daemon.answer_ask(h.sid, "a1", "twice".into()),
        "a second answer has nothing to deliver"
    );

    // req2: the model sees the answer and finishes
    h.gate.send(sse_stop("blue it is")).unwrap();
    let events = h.collect_until_idle().await;
    assert!(
        events.iter().any(
            |e| matches!(e, AgentEvent::ToolCallEnd { call_id, ok: true, output, .. }
                if call_id == "a1" && output == "blue")
        ),
        "ToolCallEnd must carry the answer"
    );
    let msgs = h.msgs();
    let tool = msgs
        .iter()
        .find(|m| m.tool_call_id.as_deref() == Some("a1"))
        .expect("tool result persisted");
    assert_eq!(tool.text(), "blue");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_ask_about_windows_paths_arrives_with_its_backslashes() {
    // A model types one backslash for a Windows path, and JSON has two ways
    // to lose it. Only the half JSON REFUSES is repaired: `C:\Users` is no
    // valid escape, so the whole payload would fail and the human would
    // never be asked — `repair_escapes` doubles it and the path arrives
    // whole. `C:\tools` decodes to `C:` + TAB inside a payload that parses
    // cleanly, and nothing downstream can see a mistake to undo; the `ask`
    // description carries the escaping rule for that half instead of the
    // harness guessing at prose. Both halves are asserted, so the split is
    // recorded as behaviour and not as a claim in a note.
    // One path carries both halves: JSON refuses `\U` (kept whole after the
    // repair) and eats `\t` and `\b` (they arrive as the control codes).
    let eaten = "install to C:\u{9}ools or C:\\Users\u{8}ob?";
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
            .send(sse_tool_call(
                "a1",
                "ask",
                r#"{"question":"install to C:\tools or C:\Users\bob?","options":["C:\tools","C:\Users\bob"]}"#,
            ))
            .unwrap();

    let (_, question, options) = wait_ask(&mut h).await;
    assert_eq!(
        question, eaten,
        "the parked card keeps the path JSON refused"
    );
    assert_eq!(
        options,
        vec!["C:\u{9}ools".to_string(), "C:\\Users\u{8}ob".to_string()]
    );

    h.daemon.answer_ask(h.sid, "a1", r"C:\tools".into());
    h.gate.send(sse_stop(r"installed to C:\tools")).unwrap();
    h.collect_until_idle().await;

    // The card the GUI rebuilds when the session is reopened reads these
    // stored arguments, so what was shown and what is stored stay one value.
    let stored = h
        .msgs()
        .iter()
        .find_map(|m| {
            m.blocks.iter().find_map(|b| match b {
                ContentBlock::ToolCall { call, .. } if call.name == "ask" => {
                    Some(call.arguments.clone())
                }
                _ => None,
            })
        })
        .expect("the ask call is stored");
    assert_eq!(stored["question"], eaten);
    assert_eq!(stored["options"][1], "C:\\Users\u{8}ob");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn interrupt_releases_a_parked_ask() {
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
    let (call_id, _, options) = wait_ask(&mut h).await;
    assert_eq!(call_id, "a1");
    assert!(options.is_empty(), "no options offered → free text only");

    h.daemon.interrupt(h.sid);
    // history must stay valid: the parked call still gets a (failed) result
    let events = h.collect_until_idle().await;
    assert!(
        events.iter().any(
            |e| matches!(e, AgentEvent::ToolCallEnd { call_id, ok: false, output, .. }
                if call_id == "a1" && output == "(interrupted)")
        ),
        "interrupt must answer the parked call with (interrupted)"
    );
}
