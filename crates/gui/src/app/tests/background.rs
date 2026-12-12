//! The Background tab and the two rows a background job writes: what the panel
//! asks, what it paints, and when a notice is allowed to re-read a chat.
//!
//! The claim under test is that this panel is a window onto LIVE state and not a
//! report the harness once handed it. It asks when it is opened and again whenever
//! a row changes on the bus — the event says only THAT something changed, never
//! what the row says now — and it pays nothing when nobody is looking at it.
use super::*;
use harness_core::jobs::{JobKind, JobView};

fn job(
    id: &str,
    kind: JobKind,
    label: &str,
    running: bool,
    ok: bool,
    cancelled: bool,
    detail: &str,
) -> JobView {
    let started = std::time::SystemTime::now() - std::time::Duration::from_secs(95);
    JobView {
        id: id.to_string(),
        owner: Uuid::new_v4(),
        kind,
        label: label.to_string(),
        running,
        cancelled,
        ok,
        detail: detail.to_string(),
        child: None,
        started,
        ended: if running {
            None
        } else {
            Some(started + std::time::Duration::from_secs(95))
        },
        kept: 128,
        dropped: 0,
    }
}

fn row_changed(sid: Uuid) -> BusEvent {
    ev(
        sid,
        AgentEvent::BgJob {
            id: "bg_1".into(),
            kind: "bash".into(),
            label: "cargo build --release".into(),
            status: "running".into(),
            detail: String::new(),
            child: None,
        },
    )
}

fn notice_landed(sid: Uuid) -> BusEvent {
    ev(
        sid,
        AgentEvent::BgNotice {
            message_id: Uuid::new_v4(),
            text: "[harness notice: background job bg_1 finished]".into(),
        },
    )
}

/// Reading the registry costs a lock and nothing else, but a panel that re-reads
/// itself every frame — or every turn, for a tab nobody opened — is a panel that
/// decides what is running by when it last happened to look.
#[test]
fn the_background_tab_asks_on_open_and_again_when_a_row_changes() {
    let (mut app, mut cmd_rx, ctx) = harness();
    let sid = Uuid::new_v4();
    app.active = Some(active_running(sid, false));
    let (mtx, mrx) = crossbeam_channel::unbounded::<UiMsg>();
    app.msg_rx_replace(&mrx);

    // Closed: a job starting is not this window's business.
    mtx.send(UiMsg::Event(row_changed(sid))).unwrap();
    frame(&mut app, &ctx, vec![]);
    while let Ok(c) = cmd_rx.try_recv() {
        assert!(
            !matches!(c, UiCmd::Background(_)),
            "a tab nobody opened must not be re-read on every event"
        );
    }

    // Opening it asks once, and says out loud that an answer is owed.
    let a = app.active.as_mut().unwrap();
    a.tab = SideTab::Background;
    let mut cmds = vec![];
    a.panel_asks(&mut |c| cmds.push(c));
    assert!(
        matches!(cmds.as_slice(), [UiCmd::Background(s)] if *s == sid),
        "the tab asks the registry for its own session: {cmds:?}"
    );
    assert!(
        a.bg_loading,
        "asking must be marked as asking, or an empty list cannot say why it is empty"
    );

    // Open: the same event now re-reads it, because a row that changed silently is
    // a panel that lies about what is running.
    mtx.send(UiMsg::Event(row_changed(sid))).unwrap();
    frame(&mut app, &ctx, vec![]);
    let mut asked = 0;
    while let Ok(c) = cmd_rx.try_recv() {
        if matches!(c, UiCmd::Background(_)) {
            asked += 1;
        }
    }
    assert_eq!(asked, 1, "one event, one re-read of the registry");
}

/// A notice is a row in the history with no stream around it, so a chat that does
/// not re-read it never shows a job's result at all. WHEN it may re-read is the
/// point: mid-turn the rows on screen are being assembled from deltas and
/// `turn_row` indexes into them, so the re-read has to wait for the turn.
#[test]
fn a_notice_re_reads_an_idle_chat_and_waits_for_a_running_one() {
    let (mut app, mut cmd_rx, ctx) = harness();
    let sid = Uuid::new_v4();
    app.active = Some(active_running(sid, true));
    let (mtx, mrx) = crossbeam_channel::unbounded::<UiMsg>();
    app.msg_rx_replace(&mrx);

    mtx.send(UiMsg::Event(notice_landed(sid))).unwrap();
    frame(&mut app, &ctx, vec![]);
    while let Ok(c) = cmd_rx.try_recv() {
        assert!(
            !matches!(c, UiCmd::RefreshChat(_)),
            "re-reading a chat mid-turn would move the rows its stream is filling"
        );
    }

    // The turn ends; the debt is paid then, once.
    mtx.send(UiMsg::Event(ev(sid, AgentEvent::Idle))).unwrap();
    frame(&mut app, &ctx, vec![]);
    let mut refreshed = 0;
    while let Ok(c) = cmd_rx.try_recv() {
        if let UiCmd::RefreshChat(s) = c {
            assert_eq!(s, sid);
            refreshed += 1;
        }
    }
    assert_eq!(
        refreshed, 1,
        "the idle session catches up on the row it missed"
    );

    // Idle when it lands: the chat is re-read at once, with no turn to wait for.
    app.active.as_mut().unwrap().running = false;
    mtx.send(UiMsg::Event(notice_landed(sid))).unwrap();
    frame(&mut app, &ctx, vec![]);
    let mut now = 0;
    while let Ok(c) = cmd_rx.try_recv() {
        if matches!(c, UiCmd::RefreshChat(_)) {
            now += 1;
        }
    }
    assert_eq!(
        now, 1,
        "nothing was in flight, so nothing is being waited for"
    );
}

/// What the tab shows before anyone answers, and what it shows afterwards: both
/// job ids, each in its own state, and a `stop` that belongs to the live row only.
#[test]
fn the_background_tab_lists_the_jobs_and_stops_the_one_it_names() {
    let (mut app, mut cmd_rx, ctx) = harness();
    let sid = Uuid::new_v4();
    app.active = Some(active_running(sid, false));
    app.active.as_mut().unwrap().tab = SideTab::Background;

    let mut out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
    let painted = painted_text(&out);
    // egui 0.37 aborts a process that drops a FullOutput with unapplied texture
    // deltas, and a test that panics never gets to the end of its own frame.
    out.textures_delta.clear();
    assert!(
        painted.iter().any(|t| t.contains("nothing is running")),
        "an unanswered panel must say so; painted:\n{}",
        painted.join(" | ")
    );

    let (mtx, mrx) = crossbeam_channel::unbounded::<UiMsg>();
    app.msg_rx_replace(&mrx);
    mtx.send(UiMsg::Background {
        sid,
        rows: vec![
            job(
                "bg_1",
                JobKind::Bash,
                "cargo build --release",
                true,
                false,
                false,
                "",
            ),
            job(
                "bg_2",
                JobKind::Subagent,
                "survey the tool loop",
                false,
                true,
                false,
                "exit code 0",
            ),
            // A stopped job keeps its row and says so: the person who pressed
            // `stop` must find the panel agreeing, not the row gone missing.
            job(
                "bg_3",
                JobKind::Bash,
                "cargo test --workspace",
                false,
                false,
                true,
                "the app is closing",
            ),
        ],
    })
    .unwrap();

    settle_composer(&mut app, &ctx);
    let mut out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
    let painted = painted_text(&out);
    out.textures_delta.clear();
    let has = |needle: &str| painted.iter().any(|t| t.contains(needle));
    for needle in [
        "bg_1",
        "cargo build --release",
        "bg_2",
        "survey the tool loop",
        "bg_3",
    ] {
        assert!(
            has(needle),
            "`{needle}` never reached the screen; painted:\n{}",
            painted.join(" | ")
        );
    }
    assert!(has("running"), "the live job is marked live");
    assert!(has("done"), "the finished job is marked finished");
    assert!(has("cancelled"), "the stopped job is marked stopped");
    assert!(
        has("bash") && has("subagent"),
        "and each row says what kind of work it is"
    );
    assert!(
        !has("nothing is running"),
        "the empty-state line survived the answer"
    );
    // `stop` belongs to a live row only: a row that ended has nothing left to
    // stop, and a button that cannot do anything is a lie about what is running.
    // One entry per FRAME that painted the panel, so the ids are read as a set
    // and the rect as the latest one.
    let mut latest: HashMap<String, egui::Rect> = HashMap::new();
    for (id, r) in app.active.as_ref().unwrap().bg_stop_rects.clone() {
        latest.insert(id, r);
    }
    let mut ids: Vec<&str> = latest.keys().map(|k| k.as_str()).collect();
    ids.sort_unstable();
    assert_eq!(ids, vec!["bg_1"], "exactly the running row offers a stop");

    let pos = latest["bg_1"].center();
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
    let mut asked = vec![];
    while let Ok(c) = cmd_rx.try_recv() {
        if let UiCmd::KillJob { sid: s, id } = c {
            assert_eq!(s, sid, "a stop asked about another session's job");
            asked.push(id);
        }
    }
    assert_eq!(
        asked,
        vec!["bg_1"],
        "the button stops the job its row names"
    );
}

/// The turn's end re-reads its own chat: whatever the bus dropped mid-turn —
/// deltas, boundaries, a lagged pump — the screen shows the store's rows when
/// the turn ends. Switching away and back was the manual version of this; the
/// boundary does it by itself now.
#[test]
fn a_finished_turn_re_reads_its_own_chat() {
    let (mut app, mut cmd_rx, ctx) = harness();
    let sid = Uuid::new_v4();
    app.active = Some(active_running(sid, true));
    let (mtx, mrx) = crossbeam_channel::unbounded::<UiMsg>();
    app.msg_rx_replace(&mrx);

    mtx.send(UiMsg::Event(ev(sid, AgentEvent::Idle))).unwrap();
    frame(&mut app, &ctx, vec![]);
    let mut refreshed = 0;
    while let Ok(c) = cmd_rx.try_recv() {
        if let UiCmd::RefreshChat(s) = c {
            assert_eq!(s, sid);
            refreshed += 1;
        }
    }
    assert_eq!(refreshed, 1, "the boundary re-reads the chat once");
}
