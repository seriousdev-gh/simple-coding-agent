use super::*;

#[test]
fn ask_event_drives_the_card_lifecycle() {
    let sid = Uuid::new_v4();
    let mut a = active_running(sid, true);
    a.apply(
        &ev(
            sid,
            AgentEvent::AskRequested {
                call_id: "a1".into(),
                question: "which color?".into(),
                options: vec!["red".into(), "blue".into()],
            },
        ),
        &mut |_| {},
    );
    let q = a.ask.as_ref().expect("AskRequested must open the card");
    assert_eq!(q.call_id, "a1");
    assert_eq!(q.question, "which color?");
    assert_eq!(q.options, vec!["red".to_string(), "blue".to_string()]);

    // the answered call closing folds the card away again
    a.apply(
        &ev(
            sid,
            AgentEvent::ToolCallEnd {
                call_id: "a1".into(),
                ok: true,
                output: "blue".into(),
                truncated: false,
                images: vec![],
            },
        ),
        &mut |_| {},
    );
    assert!(a.ask.is_none(), "matching ToolCallEnd must clear the card");

    // an unrelated tool end must not clear a still-open card
    a.apply(
        &ev(
            sid,
            AgentEvent::AskRequested {
                call_id: "a2".into(),
                question: "q".into(),
                options: vec![],
            },
        ),
        &mut |_| {},
    );
    a.apply(
        &ev(
            sid,
            AgentEvent::ToolCallEnd {
                call_id: "zz".into(),
                ok: true,
                output: "x".into(),
                truncated: false,
                images: vec![],
            },
        ),
        &mut |_| {},
    );
    assert!(
        a.ask.is_some(),
        "a foreign call_id must leave the card open"
    );

    // the turn dying releases it unconditionally
    a.apply(&ev(sid, AgentEvent::Idle), &mut |_| {});
    assert!(a.ask.is_none(), "Idle must clear a stale card");
}

fn push_event(app: &mut App, ctx: &Context, sid: Uuid, payload: AgentEvent) {
    let (mtx, mrx) = crossbeam_channel::unbounded::<UiMsg>();
    mtx.send(UiMsg::Event(ev(sid, payload))).unwrap();
    drop(mtx);
    app.msg_rx_replace(&mrx);
    frame(app, ctx, vec![]);
}

/// A stored assistant row whose `ask` call has no answer yet: the shape the
/// database holds while a turn is parked on a question.
fn parked_ask_row(call_id: &str) -> RenderMsg {
    let mut m = RenderMsg::new(Who::Assistant, "");
    m.tools.push(ToolRow {
        call_id: call_id.into(),
        name: "ask".into(),
        args: serde_json::json!({"question": "which path?", "options": ["a", "b"]}).to_string(),
        out: None,
        ok: true,
        open: false,
        images: vec![],
        kids: vec![],
    });
    m
}

#[test]
fn a_parked_question_returns_when_the_session_is_reopened() {
    let (mut app, _cmd_rx, ctx) = harness();
    let (a_sid, b_sid) = (Uuid::new_v4(), Uuid::new_v4());
    let parked = || vec![parked_ask_row("call-1")];
    let ask_ev = |call_id: &str| AgentEvent::AskRequested {
        call_id: call_id.into(),
        question: "which path?".into(),
        options: vec!["a".into(), "b".into()],
    };

    open_session(&mut app, &ctx, a_sid, parked(), true);
    push_event(&mut app, &ctx, a_sid, ask_ev("call-1"));
    assert!(
        app.ask_waiting.contains_key(&a_sid),
        "a parked turn lights the badge"
    );

    // the reader looks at another session and comes back: the question, not
    // a spinner with nothing to answer, is what has to be waiting there
    open_session(&mut app, &ctx, b_sid, vec![], false);
    assert!(
        app.active.as_ref().unwrap().ask.is_none(),
        "B has no question of its own"
    );
    open_session(&mut app, &ctx, a_sid, parked(), true);
    let q = app
        .active
        .as_ref()
        .unwrap()
        .ask
        .as_ref()
        .expect("reopening a parked session must restore its question");
    assert_eq!(
        q.call_id, "call-1",
        "answering must reach the call still parked"
    );
    assert_eq!(
        q.question, "which path?",
        "text recovered from the stored tool call"
    );
    assert_eq!(q.options, vec!["a".to_string(), "b".to_string()]);

    // another tool closing is not an answer
    push_event(
        &mut app,
        &ctx,
        a_sid,
        AgentEvent::ToolCallEnd {
            call_id: "other".into(),
            ok: true,
            output: "x".into(),
            truncated: false,
            images: vec![],
        },
    );
    assert!(
        app.ask_waiting.contains_key(&a_sid),
        "a foreign call must leave the badge lit"
    );

    // the answer IS the tool result: the badge stops the moment it lands,
    // even though the turn keeps running for a while after it
    push_event(
        &mut app,
        &ctx,
        a_sid,
        AgentEvent::ToolCallEnd {
            call_id: "call-1".into(),
            ok: true,
            output: "a".into(),
            truncated: false,
            images: vec![],
        },
    );
    assert!(
        !app.ask_waiting.contains_key(&a_sid),
        "an answered question must stop lighting the badge"
    );
    assert!(
        app.active.as_ref().unwrap().ask.is_none(),
        "and the card goes with it"
    );
    open_session(&mut app, &ctx, a_sid, vec![], true);
    assert!(
        app.active.as_ref().unwrap().ask.is_none(),
        "nothing parked means no card"
    );
}

#[test]
fn an_unsent_message_survives_switching_sessions() {
    let (mut app, mut cmd_rx, ctx) = harness();
    let (a_sid, b_sid) = (Uuid::new_v4(), Uuid::new_v4());
    open_session(&mut app, &ctx, a_sid, vec![], false);
    focus_composer(&mut app, &ctx);
    type_into(&mut app, &ctx, "half-typed plan");
    app.active
        .as_mut()
        .unwrap()
        .pending_images
        .push("data:image/png;base64,AA".into());

    open_session(&mut app, &ctx, b_sid, vec![], false);
    assert_eq!(
        app.active.as_ref().unwrap().input,
        "",
        "another session opens with an empty composer"
    );

    open_session(&mut app, &ctx, a_sid, vec![], false);
    let a = app.active.as_ref().unwrap();
    assert_eq!(
        a.input, "half-typed plan",
        "a half-typed message belongs to its session and must come back"
    );
    assert_eq!(
        a.pending_images.len(),
        1,
        "as must the picture pasted into it"
    );
    assert!(
        app.drafts.is_empty(),
        "the stash is taken back, not left duplicated"
    );

    // a SENT message is not a draft: switching away must not hand it back
    focus_composer(&mut app, &ctx);
    send_key(&mut app, &ctx, Modifiers::COMMAND);
    for _ in 0..300 {
        match cmd_rx.try_recv() {
            Ok(UiCmd::Prompt { .. }) => break,
            Ok(UiCmd::Files { .. }) => continue,
            Ok(_) | Err(_) => continue,
        }
    }
    open_session(&mut app, &ctx, b_sid, vec![], false);
    open_session(&mut app, &ctx, a_sid, vec![], false);
    let a = app.active.as_ref().unwrap();
    assert_eq!(a.input, "", "what was sent must not return as a draft");
    assert!(
        a.pending_images.is_empty(),
        "nor may the sent picture be re-attached"
    );
}
