use super::*;

fn task_begin(sid: Uuid, call: &str) -> BusEvent {
    ev(
        sid,
        AgentEvent::ToolCallBegin {
            call_id: call.into(),
            name: "task".into(),
            arguments: serde_json::json!({"tasks":[{"agent":"scout","task":"where"}]}),
        },
    )
}

fn progress(
    sid: Uuid,
    call: &str,
    child: Uuid,
    agent: &str,
    status: &str,
    detail: &str,
) -> BusEvent {
    ev(
        sid,
        AgentEvent::SubagentProgress {
            call_id: call.into(),
            child,
            agent: agent.into(),
            status: status.into(),
            detail: detail.into(),
        },
    )
}

/// While a parent waits, its chat must say what each child is doing, and a
/// child must be OPENABLE from there: the sidebar hides subagents on
/// purpose, so a child with no affordance is a transcript nobody can read.
#[test]
fn a_task_block_lists_its_children_and_clicking_one_asks_to_open_it() {
    let (mut app, mut cmd_rx, ctx) = harness();
    let sid = Uuid::new_v4();
    let scout = Uuid::new_v4();
    let worker = Uuid::new_v4();
    app.active = Some(active_running(sid, true));
    let a = app.active.as_mut().unwrap();
    a.apply(&task_begin(sid, "t1"), &mut |_| {});
    for e in [
        progress(sid, "t1", scout, "scout", "running", ""),
        progress(sid, "t1", worker, "worker", "running", ""),
        progress(
            sid,
            "t1",
            scout,
            "scout",
            "ok",
            "4 iterations, 40 in / 7 out",
        ),
        progress(
            sid,
            "t1",
            worker,
            "worker",
            "capped",
            "its budget of 40 iterations ran out",
        ),
    ] {
        a.apply(&e, &mut |_| {});
    }
    let row = &a.msgs[0].tools[0];
    assert!(row.open, "the roster stays open while the parent waits");
    assert_eq!(row.kids.len(), 2, "one row per child, updated in place");
    assert_eq!(row.kids[0].status, "ok");
    assert_eq!(
        row.kids[1].status, "capped",
        "a capped child is not shown as ok"
    );

    // Painted, with the short id the report quotes so the two match.
    settle_composer(&mut app, &ctx);
    // The seam accumulates over the frames `settle_composer` pumped: keep
    // the newest rect for each child, which is the layout as it settled.
    let mut latest: HashMap<Uuid, egui::Rect> = HashMap::new();
    for (id, r) in app.active.as_ref().unwrap().subagent_rects.clone() {
        latest.insert(id, r);
    }
    assert_eq!(latest.len(), 2, "both children got a button");
    let out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
    let painted = painted_text(&out);
    let short = scout.to_string()[..8].to_string();
    assert!(
        painted
            .iter()
            .any(|t| t.contains(&format!("> scout {short} ok"))),
        "the child row was never painted; painted:\n{}",
        painted.join(" | ")
    );
    let mut out = out;
    out.textures_delta.clear();

    // The click is what asks the worker for the child's chat.
    let pos = latest[&scout].center();
    frame(
        &mut app,
        &ctx,
        vec![Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed: true,
            modifiers: Modifiers::default(),
        }],
    );
    frame(
        &mut app,
        &ctx,
        vec![Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed: false,
            modifiers: Modifiers::default(),
        }],
    );
    let mut asked = None;
    while let Ok(c) = cmd_rx.try_recv() {
        if let UiCmd::OpenSubagent(child) = c {
            asked = Some(child);
        }
    }
    assert_eq!(
        asked,
        Some(scout),
        "clicking a child must ask to open THAT child"
    );
}

/// The Subagents panel: every child a session ever made, newest first, each
/// one saying in a word whether it works now or how it stopped. The roster
/// on a `task` block cannot be this list — it holds one call's children and
/// folds away when the report lands.
#[test]
fn the_subagents_panel_lists_children_newest_first_and_opens_one() {
    let (mut app, mut cmd_rx, ctx) = harness();
    let sid = Uuid::new_v4();
    app.active = Some(active_running(sid, false));
    let a = app.active.as_mut().unwrap();
    a.tab = SideTab::Subagents;
    a.subagents_loading = true;
    // One frame with nothing to show yet: the panel must name the state it
    // is in rather than render an empty box.
    let mut out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
    let painted = painted_text(&out);
    out.textures_delta.clear();
    assert!(
        painted.iter().any(|t| t.contains("reading…")),
        "an unread panel did not say so; painted:\n{}",
        painted.join(" | ")
    );

    let entry = |id: Uuid, agent: &str, minutes_ago: i64, turns: usize, ended: &str| {
        SubagentEntry {
            info: harness_core::store::SubagentInfo {
                id,
                title: format!("{agent}: the assignment it was given"),
                created_at: chrono::Utc::now() - chrono::Duration::minutes(minutes_ago),
                turns,
                usage: Usage {
                    input_tokens: 1200 * turns as u64,
                    output_tokens: 30,
                    cached_tokens: 0,
                },
                agent: agent.to_string(),
                ended: if ended.is_empty() {
                    None
                } else {
                    Some(ended.to_string())
                },
            },
            // The child nobody recorded an end for is the one still working.
            running: ended.is_empty(),
        }
    };
    let older = Uuid::new_v4();
    let younger = Uuid::new_v4();
    let (mtx, mrx) = crossbeam_channel::unbounded::<UiMsg>();
    app.msg_rx_replace(&mrx);
    mtx.send(UiMsg::Subagents {
        sid,
        rows: vec![
            entry(older, "scout", 60, 4, "timeout"),
            entry(younger, "worker", 1, 2, ""),
        ],
    })
    .unwrap();

    settle_composer(&mut app, &ctx);
    let mut out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
    let painted = painted_text(&out);
    out.textures_delta.clear();
    let short = |id: Uuid| id.to_string()[..8].to_string();
    let at = |id: Uuid| {
        painted
            .iter()
            .position(|t| t.contains(&short(id)))
            .unwrap_or_else(|| panic!("{} never painted", short(id)))
    };
    assert!(
        at(younger) < at(older),
        "the newest delegation must be the first row read"
    );
    assert!(
        painted.iter().any(|t| t.contains("running")),
        "the live child was not marked as working; painted:\n{}",
        painted.join(" | ")
    );
    assert!(
        painted.iter().any(|t| t.contains("timed out")),
        "the child that ran out of deadline was not marked; painted:\n{}",
        painted.join(" | ")
    );
    assert!(
        !painted.iter().any(|t| t.contains("no subagents")),
        "the empty-state line survived the answer"
    );
    let rows = &app.active.as_ref().unwrap().subagents;
    assert_eq!(rows.len(), 2, "both children listed, however they ended");

    // The row is the way in: the sidebar hides children on purpose.
    let mut latest: HashMap<Uuid, egui::Rect> = HashMap::new();
    for (id, r) in app.active.as_ref().unwrap().subagent_panel_rects.clone() {
        latest.insert(id, r);
    }
    let pos = latest[&younger].center();
    for pressed in [true, false] {
        frame(
            &mut app,
            &ctx,
            vec![Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::default(),
            }],
        );
    }
    let mut asked = None;
    while let Ok(c) = cmd_rx.try_recv() {
        if let UiCmd::OpenSubagent(child) = c {
            asked = Some(child);
        }
    }
    assert_eq!(
        asked,
        Some(younger),
        "clicking a row must open THAT child beside the chat"
    );
}

/// The panel re-reads where the parent's turn ends, and the rows it already
/// has survive a failed read: yesterday's children are still there even if
/// the store refuses a re-read today.
#[test]
fn the_subagents_panel_rereads_at_the_turn_boundary_and_keeps_rows_on_failure() {
    let sid = Uuid::new_v4();
    let mut a = active_running(sid, false);
    a.tab = SideTab::Subagents;
    let mut cmds = Vec::new();
    a.apply(&ev(sid, AgentEvent::Idle), &mut |c| cmds.push(c));
    if !cmds
        .iter()
        .any(|c| matches!(c, UiCmd::Subagents(g) if *g == sid))
    {
        panic!("the turn ended and the panel kept its old list: {cmds:?}");
    }

    let (mut app, _cmd_rx, ctx) = harness();
    app.active = Some(active_running(sid, false));
    let a = app.active.as_mut().unwrap();
    a.tab = SideTab::Subagents;
    a.subagents = vec![SubagentEntry {
        info: harness_core::store::SubagentInfo {
            id: Uuid::new_v4(),
            title: "worker: yesterday's survey".into(),
            created_at: chrono::Utc::now() - chrono::Duration::days(1),
            turns: 9,
            usage: Usage::default(),
            agent: "worker".into(),
            ended: Some("ok".into()),
        },
        running: false,
    }];
    let (mtx, mrx) = crossbeam_channel::unbounded::<UiMsg>();
    app.msg_rx_replace(&mrx);
    mtx.send(UiMsg::SubagentsFailed {
        sid,
        note: "subagents: database is locked".into(),
    })
    .unwrap();
    settle_composer(&mut app, &ctx);
    let mut out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
    let painted = painted_text(&out);
    out.textures_delta.clear();
    assert!(
        painted.iter().any(|t| t.contains("database is locked")),
        "the failed read said nothing; painted:\n{}",
        painted.join(" | ")
    );
    assert_eq!(
        app.active.as_ref().unwrap().subagents.len(),
        1,
        "a failed re-read erased what the panel already knew"
    );
}

/// Count the spinners a frame painted. A spinner is drawn, not written, so no
/// assertion over painted text can see one; what it leaves is one open path
/// stroked 3 px wide, which is what `egui::Spinner::paint` puts out.
fn painted_spinners(out: &egui::FullOutput) -> usize {
    out.shapes
        .iter()
        .filter(|cs| {
            matches!(&cs.shape, egui::Shape::Path(p)
                    if !p.closed && (p.stroke.width - 3.0).abs() < 0.01)
        })
        .count()
}

/// The panel lists the children; a working one also turns. Its state word is
/// painted like every other state word here, and the list a person sits
/// watching during a delegation is read by movement: the row they are waiting
/// on has to look alive, and a row that stopped has to stop turning with it.
#[test]
fn the_subagents_panel_turns_for_a_child_that_is_working() {
    let (mut app, _cmd_rx, ctx) = harness();
    let sid = Uuid::new_v4();
    app.active = Some(active_running(sid, false));
    {
        let a = app.active.as_mut().unwrap();
        a.tab = SideTab::Subagents;
        a.subagents = vec![SubagentEntry {
            info: harness_core::store::SubagentInfo {
                id: Uuid::new_v4(),
                title: "worker: read the tool loop".into(),
                created_at: chrono::Utc::now(),
                turns: 3,
                usage: Usage::default(),
                agent: "worker".into(),
                ended: Some("ok".into()),
            },
            running: false,
        }];
    }
    let mut out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
    let stopped = painted_spinners(&out);
    out.textures_delta.clear();
    assert_eq!(
        stopped, 0,
        "a child that answered a while ago was shown as still working"
    );

    app.active.as_mut().unwrap().subagents[0].running = true;
    let mut out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
    let live = painted_spinners(&out);
    out.textures_delta.clear();
    assert_eq!(live, 1, "the row of the working child turned nothing");
}

/// A child tab used to be wrong in both directions, from one cause: a child's
/// turn holds no running slot and emits no `Idle` of its own. So a tab opened
/// onto a WORKING child painted a finished-looking transcript (and stayed that
/// way until the child's next step happened to arrive), and a tab open when the
/// child STOPPED kept a spinner that nothing would ever stop.
#[test]
fn a_child_tab_turns_while_its_child_works_and_stops_on_the_childs_idle() {
    let (mut app, _cmd_rx, ctx) = harness();
    let sid = Uuid::new_v4();
    let child = Uuid::new_v4();
    app.active = Some(active_running(sid, false));
    let (mtx, mrx) = crossbeam_channel::unbounded::<UiMsg>();
    app.msg_rx_replace(&mrx);
    // Known as a child first: that is what keeps the child's `Idle` from
    // ringing a "turn finished" notification for a run nobody is waiting on.
    mtx.send(UiMsg::Event(ev(
        sid,
        AgentEvent::SubagentProgress {
            call_id: "c1".into(),
            child,
            agent: "worker".into(),
            status: "running".into(),
            detail: "reading".into(),
        },
    )))
    .unwrap();
    // The tab is built from what `is_running` answered: this child is working.
    mtx.send(UiMsg::SubagentOpened(
        Box::new(ActiveInit {
            session: Session {
                id: child,
                ..session()
            },
            msgs: vec![],
            running: true,
            retry: false,
        }),
        "worker".into(),
    ))
    .unwrap();
    settle_tabs(&mut app, &ctx);
    let mut out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
    let live = painted_spinners(&out);
    out.textures_delta.clear();
    assert_eq!(
        live, 1,
        "a tab reading a working child painted no spinner: the transcript reads \
             as finished work in progress"
    );

    mtx.send(UiMsg::Event(ev(child, AgentEvent::Idle))).unwrap();
    settle_tabs(&mut app, &ctx);
    let mut out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
    let stopped = painted_spinners(&out);
    out.textures_delta.clear();
    assert_eq!(
        stopped, 0,
        "the child answered and its tab went on promising work"
    );
    let CenterTab::Subagent(sub) = &app.active.as_ref().unwrap().tabs[1] else {
        panic!("the child's tab disappeared on its own Idle");
    };
    assert!(
        !sub.chat.running,
        "the tab still believes the child is working"
    );
}

/// A child's tab is the transcript of its OWN session: its events ride the
/// child's id. It sits right after the chat whatever else is open, and the
/// parent's chat keeps none of it.
#[test]
fn a_subagent_tab_sits_beside_the_chat_and_folds_its_own_events() {
    let (mut app, _cmd_rx, ctx) = harness();
    let sid = Uuid::new_v4();
    let child = Uuid::new_v4();
    app.active = Some(active_running(sid, false));
    // A file tab is open: the child's tab must still land next to the chat.
    app.active
        .as_mut()
        .unwrap()
        .tabs
        .push(CenterTab::File(FileTab {
            path: "src/main.rs".into(),
            loading: false,
            lines: vec![],
            status: None,
            goto: None,
            flash: None,
            dark: true,
        }));

    let (mtx, mrx) = crossbeam_channel::unbounded::<UiMsg>();
    let init = ActiveInit {
        session: Session {
            title: "scout: where is the tool loop".into(),
            id: child,
            ..session()
        },
        msgs: vec![],
        running: false,
        retry: false,
    };
    mtx.send(UiMsg::SubagentOpened(Box::new(init), "scout".into()))
        .unwrap();
    for e in [
        ev(
            child,
            AgentEvent::TurnStart {
                message_id: Uuid::new_v4(),
            },
        ),
        ev(
            child,
            AgentEvent::TextDelta {
                text: "agent.rs:396".into(),
            },
        ),
        ev(
            child,
            AgentEvent::TurnEnd {
                stop_reason: StopReason::Stop,
                usage: Usage::default(),
            },
        ),
        ev(child, AgentEvent::Idle),
    ] {
        mtx.send(UiMsg::Event(e)).unwrap();
    }
    app.msg_rx_replace(&mrx);
    frame(&mut app, &ctx, vec![]);

    let a = app.active.as_ref().unwrap();
    assert_eq!(a.tab_ix, 1, "the child tab is the one shown");
    let CenterTab::Subagent(sub) = &a.tabs[1] else {
        panic!(
            "the tab beside the chat must be the child: {:?}",
            a.tabs[1..]
                .iter()
                .map(|t| matches!(t, CenterTab::File(_)))
                .collect::<Vec<_>>()
        );
    };
    assert_eq!(sub.chat.session.id, child);
    assert_eq!(sub.chat.msgs.last().unwrap().text, "agent.rs:396");
    assert!(
        !sub.chat.running,
        "the child's own Idle, not the parent's, ends its turn in the tab"
    );
    assert!(
        a.msgs.iter().all(|m| !m.text.contains("agent.rs:396")),
        "the child's text must not leak into the parent's chat"
    );
    assert!(
        matches!(a.tabs[2], CenterTab::File(_)),
        "the file tab moves right, not away"
    );

    // The tab is painted — the assignment title and the child's answer.
    let out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
    let painted = painted_text(&out);
    assert!(
        painted.iter().any(|t| t.contains("agent.rs:396")),
        "the child's transcript was never painted; painted:\n{}",
        painted.join(" | ")
    );
    let mut out = out;
    out.textures_delta.clear();

    // Opening the same child again never duplicates the tab: the reply
    // re-reads it from the store, which is also how a lagged bus is healed.
    let (mtx2, mrx2) = crossbeam_channel::unbounded::<UiMsg>();
    let mut reread = RenderMsg::new(Who::Assistant, "agent.rs:396 (from the store)");
    reread.msg_id = Some(Uuid::new_v4());
    let again = ActiveInit {
        session: Session {
            title: "scout: where is the tool loop".into(),
            id: child,
            ..session()
        },
        msgs: vec![reread],
        running: false,
        retry: false,
    };
    mtx2.send(UiMsg::SubagentOpened(Box::new(again), "scout".into()))
        .unwrap();
    app.msg_rx_replace(&mrx2);
    frame(&mut app, &ctx, vec![]);
    let a = app.active.as_ref().unwrap();
    assert_eq!(
        a.tabs
            .iter()
            .filter(|t| matches!(t, CenterTab::Subagent(_)))
            .count(),
        1,
        "one child, one tab"
    );
    assert_eq!(a.tab_ix, 1);
    let CenterTab::Subagent(sub) = &a.tabs[1] else {
        unreachable!()
    };
    assert_eq!(sub.chat.msgs[0].text, "agent.rs:396 (from the store)");
}

/// A session reopened from disk has no bus history: the stored roster puts
/// its children back on the `task` block that made them, and remembers them
/// as subagents so each child's own `Idle` cannot ring a "turn finished"
/// notification for a turn nobody is waiting on.
#[test]
fn a_restored_roster_puts_children_back_on_their_task_block() {
    let (mut app, _cmd_rx, ctx) = harness();
    let sid = Uuid::new_v4();
    let first = Uuid::new_v4();
    let second = Uuid::new_v4();
    app.active = Some(active_running(sid, false));
    let a = app.active.as_mut().unwrap();
    a.apply(&task_begin(sid, "t1"), &mut |_| {});
    a.apply(
        &ev(
            sid,
            AgentEvent::ToolCallEnd {
                call_id: "t1".into(),
                ok: true,
                output: "2 subagent(s): scout ok; worker ok".into(),
                truncated: false,
                images: vec![],
            },
        ),
        &mut |_| {},
    );
    a.apply(&task_begin(sid, "t2"), &mut |_| {});

    let (mtx, mrx) = crossbeam_channel::unbounded::<UiMsg>();
    mtx.send(UiMsg::SubagentRoster {
        sid,
        kids: vec![
            (first, "scout".into(), "t1".into()),
            (second, "worker".into(), "t1".into()),
        ],
    })
    .unwrap();
    app.msg_rx_replace(&mrx);
    frame(&mut app, &ctx, vec![]);

    let a = app.active.as_ref().unwrap();
    assert_eq!(
        a.msgs[0].tools[0].kids.len(),
        2,
        "both children on their own call"
    );
    assert_eq!(a.msgs[0].tools[0].kids[0].sid, first);
    assert!(
        a.msgs[0].tools[0].kids[0].status.is_empty(),
        "how it ended was streamed, not stored — say nothing rather than invent it"
    );
    assert!(
        a.msgs[0].tools[1].kids.is_empty(),
        "the other call keeps its own roster"
    );
    assert_eq!(
        a.msgs[0].tools[0].out.as_deref().unwrap(),
        "2 subagent(s): scout ok; worker ok"
    );

    // A second delivery (a re-open of the same session) must not double them.
    let (mtx2, mrx2) = crossbeam_channel::unbounded::<UiMsg>();
    mtx2.send(UiMsg::SubagentRoster {
        sid,
        kids: vec![(first, "scout".into(), "t1".into())],
    })
    .unwrap();
    app.msg_rx_replace(&mrx2);
    frame(&mut app, &ctx, vec![]);
    assert_eq!(app.active.as_ref().unwrap().msgs[0].tools[0].kids.len(), 2);

    // And the child is remembered as a subagent, which is what the
    // notification gate reads.
    let (mtx3, mrx3) = crossbeam_channel::unbounded::<UiMsg>();
    let other = Uuid::new_v4();
    mtx3.send(UiMsg::Event(progress(
        other, "t9", second, "worker", "running", "",
    )))
    .unwrap();
    app.msg_rx_replace(&mrx3);
    frame(&mut app, &ctx, vec![]);
    assert!(
        app.subagent_sids.contains(&second),
        "a child named on the bus is known as a child"
    );
}
