//! The registry's own behaviour: who gets a finished job's notice, who does not,
//! and what a row looks like from the outside.
//!
//! The routing rule is the thing under test, not the plumbing: a completion must
//! reach its owner's transcript exactly once, must never be written under a live
//! turn (that is what `begin_turn` and the turn boundaries are for), and must
//! never be announced twice — once by `jobs {op:"wait"}` and again as a notice.
//! Both directions of that failure are silent, which is why they are here.

use super::*;
use crate::tools::Tool;
use crate::types::{Provider, Session, Usage};

fn harness() -> (Arc<Store>, Uuid, broadcast::Sender<BusEvent>) {
    let store = Arc::new(Store::open_in_memory().unwrap());
    let now = chrono::Utc::now();
    let sid = Uuid::new_v4();
    // A session row needs a real provider row: `sessions.provider_id` is a
    // foreign key, and a notice written into a session that cannot exist is a
    // test of nothing.
    let provider = Uuid::new_v4();
    store
        .add_provider(&Provider {
            id: provider,
            name: "test".to_string(),
            base_url: "http://127.0.0.1:1/v1".to_string(),
            api_key: None,
            model: "test-model".to_string(),
            context_window: 200_000,
            is_default: true,
            created_at: now,
        })
        .unwrap();
    store
        .create_session(&Session {
            id: sid,
            title: "owner".to_string(),
            cwd: ".".to_string(),
            provider_id: provider,
            model: "test-model".to_string(),
            created_at: now,
            updated_at: now,
            last_activity_at: now,
            baseline_commit: None,
            archived: false,
            total_usage: Usage::default(),
        })
        .unwrap();
    let (bus, _) = broadcast::channel(64);
    (store, sid, bus)
}

/// The notice rows written into a session, oldest first. Harness voice is the
/// ROLE, not a wrapper in the text: a job's notice is written by the harness
/// about work the harness owns.
fn notices(store: &Store, sid: Uuid) -> Vec<String> {
    store
        .list_messages(sid)
        .unwrap()
        .iter()
        .filter(|m| m.role == Role::System)
        .map(|m| m.blocks.iter().filter_map(|b| b.text()).collect::<String>())
        .filter(|t| t.contains("background job"))
        .collect()
}

#[test]
fn one_session_cannot_hold_more_than_the_cap() {
    let reg = JobRegistry::default();
    let owner = Uuid::new_v4();
    for _ in 0..MAX_RUNNING_PER_SESSION {
        reg.start_process(owner, "sleep 1", 999_999).unwrap();
    }
    let e = reg
        .start_process(owner, "sleep 1", 999_999)
        .expect_err("over the per-session cap");
    assert!(
        e.contains(&MAX_RUNNING_PER_SESSION.to_string()),
        "the refusal does not name the cap: {e}"
    );
    // A different session is not held hostage by the first one's jobs.
    reg.start_process(Uuid::new_v4(), "sleep 1", 999_999)
        .expect("another session still has room");
}

#[test]
fn an_idle_owner_gets_the_notice_in_its_transcript_at_once() {
    let (store, sid, bus) = harness();
    let mut rx = bus.subscribe();
    let reg = JobRegistry::with_sink(store.clone(), bus);
    let (id, _) = reg.start_session(sid, "read the tree").unwrap();
    reg.set_child(&id, Uuid::new_v4());
    assert!(
        reg.settle(&id, true, "12 iterations".to_string(), Some("the answer")),
        "a first settle announces"
    );
    let rows = notices(&store, sid);
    assert_eq!(rows.len(), 1, "one row per finished job");
    let body = &rows[0];
    assert!(body.contains(&id), "the row names its job: {body}");
    // The header, not just any word: the verdict has to be the SAME word the
    // Background tab and `jobs {op:"list"}` show, and `state()` below the header
    // would satisfy a loose `contains("done")` on its own.
    assert!(
        body.contains(&format!("background job {id} done]")),
        "the verdict is in the row, in the panel's own word: {body}"
    );
    assert!(
        body.contains("the answer"),
        "the result itself rides along: {body}"
    );
    assert!(
        body.contains("session "),
        "a subagent notice names the transcript to open: {body}"
    );
    // A second settle of the same row is a lie waiting to happen: the killed
    // process reports again when its tree goes down.
    assert!(
        !reg.settle(&id, false, "again".to_string(), None),
        "a settled row does not announce twice"
    );
    assert_eq!(notices(&store, sid).len(), 1);
    // And the window was told, on the bus, both about the row and the notice.
    let mut saw_notice = false;
    while let Ok(ev) = rx.try_recv() {
        if matches!(ev.payload, AgentEvent::BgNotice { .. }) {
            saw_notice = true;
        }
        assert_eq!(
            ev.session_id, sid,
            "a job's events ride its owner's session"
        );
    }
    assert!(saw_notice, "no BgNotice reached the bus");
}

#[test]
fn a_live_turn_queues_the_notice_and_its_guard_hands_back_the_leftover() {
    let (store, sid, bus) = harness();
    let reg = JobRegistry::with_sink(store.clone(), bus);
    let guard = reg.begin_turn(sid);
    let (id, _) = reg.start_session(sid, "first").unwrap();
    reg.settle(&id, true, "ok".to_string(), Some("one"));
    // Under a live turn nothing is written: the row would land in the middle of
    // the history the turn is still building.
    assert_eq!(notices(&store, sid).len(), 0, "queued, not written");
    let body = reg.take_notice(sid).expect("the loop gets the body");
    assert!(body.contains(&id));
    assert!(reg.take_notice(sid).is_none(), "taken is taken");

    // A completion the turn never reached is delivered by the guard instead: a
    // turn that ends early must not strand a job's result in the registry.
    let (id2, _) = reg.start_session(sid, "second").unwrap();
    reg.settle(&id2, true, "ok".to_string(), Some("two"));
    assert_eq!(notices(&store, sid).len(), 0, "still under the turn");
    drop(guard);
    let rows = notices(&store, sid);
    assert_eq!(rows.len(), 1, "the leftover was delivered on the way out");
    assert!(rows[0].contains(&id2), "{}", rows[0]);
    // The turn is no longer live, so the next one writes straight through.
    let (id3, _) = reg.start_session(sid, "third").unwrap();
    reg.settle(&id3, false, "provider died".to_string(), None);
    assert_eq!(notices(&store, sid).len(), 2);
}

#[test]
fn waiting_for_a_job_takes_its_notice_with_it() {
    let (store, sid, bus) = harness();
    let reg = JobRegistry::with_sink(store.clone(), bus);
    let guard = reg.begin_turn(sid);
    let id = reg.start_process(sid, "cargo build", 999_999).unwrap();
    reg.settle(&id, true, "exit code 0".to_string(), None);
    // The wait runs inside a tool call, i.e. while the turn is live: the notice
    // had already been queued, and the caller now holds the result.
    let rep = reg.wait(sid, std::slice::from_ref(&id), Duration::from_millis(50));
    assert_eq!(rep.settled.len(), 1, "the job is finished");
    assert_eq!(rep.settled[0].detail, "exit code 0");
    assert!(
        reg.take_notice(sid).is_none(),
        "the queued notice was taken back with the result"
    );
    assert_eq!(notices(&store, sid).len(), 0, "nothing to announce twice");
    drop(guard);
    assert_eq!(notices(&store, sid).len(), 0, "not even on the way out");
}

#[test]
fn a_wait_with_nothing_to_wait_for_says_so() {
    let reg = JobRegistry::default();
    let owner = Uuid::new_v4();
    let rep = reg.wait(owner, &[], Duration::from_millis(20));
    assert!(rep.nothing, "this session has no running job");
    // An id from another session is not this session's to wait on: a typo would
    // otherwise block for the whole timeout and read as a hang.
    let other = Uuid::new_v4();
    let id = reg.start_process(other, "sleep 1", 999_999).unwrap();
    let rep = reg.wait(owner, &[id], Duration::from_millis(20));
    assert_eq!(rep.unknown.len(), 1, "named a job it does not own");
    assert!(rep.nothing);
}

/// A wait that SUCCEEDS must not report the iterations it went through.
/// `pending` and `timed_out` are written on every pass, and the pass that
/// finds the answer returns early — so left alone, a job that finished DURING
/// the wait comes back as "still running, `wait` gave up", next to the result
/// the same report carries. The `jobs` tool prints both.
#[test]
fn a_wait_that_succeeds_does_not_report_a_timeout() {
    let reg = JobRegistry::default();
    let owner = Uuid::new_v4();
    let id = reg.start_process(owner, "sleep 1", 999_999).unwrap();
    // Settled from another thread a moment after the wait began: the first
    // pass sees a running job, the second sees the answer.
    let setter = {
        let reg = reg.clone();
        let id = id.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(120));
            reg.settle(&id, true, "exit code 0".to_string(), None);
        })
    };
    let rep = reg.wait(owner, std::slice::from_ref(&id), Duration::from_secs(10));
    setter.join().unwrap();
    assert_eq!(rep.settled.len(), 1, "the job finished while we waited");
    assert!(
        !rep.timed_out,
        "a wait that got its answer did not time out"
    );
    assert!(
        rep.pending.is_empty(),
        "a finished job is not 'still running': {:?}",
        rep.pending
    );
}

#[test]
fn a_cancelled_job_reports_no_result() {
    let (store, sid, bus) = harness();
    let reg = JobRegistry::with_sink(store.clone(), bus);
    let id = reg.start_process(sid, "sleep 600", 999_999).unwrap();
    assert!(reg.kill(sid, &id).unwrap().contains("cancelled"));
    // Cancelled reads as the state even before the driver settles the row: a
    // panel that still said "running" would look like it ignored the stop.
    let row = reg.list(sid).into_iter().find(|j| j.id == id).unwrap();
    assert!(row.cancelled);
    assert_eq!(status_of(&row), "cancelled");
    // Whoever cancelled wants the work stopped, not its ashes delivered.
    assert!(!reg.settle(&id, false, "killed".to_string(), None));
    assert_eq!(notices(&store, sid).len(), 0);
    // And there is nothing left to kill twice.
    assert!(reg.kill(sid, &id).is_err(), "an ended job has no process");
}

#[test]
fn closing_the_app_stops_everything() {
    let reg = JobRegistry::default();
    let a = Uuid::new_v4();
    let b = Uuid::new_v4();
    let p = reg.start_process(a, "cargo build", 999_999).unwrap();
    let (s, token) = reg.start_session(b, "review the diff").unwrap();
    assert_eq!(reg.cancel_all("the app is closing"), 2);
    assert!(token.is_cancelled(), "a detached child is stopped too");
    for (owner, id) in [(a, p), (b, s)] {
        let row = reg.list(owner).into_iter().find(|j| j.id == id).unwrap();
        assert!(!row.running && row.cancelled, "row left alive: {row:?}");
        assert_eq!(row.detail, "the app is closing");
    }
    // A job started after a shutdown attempt is not born cancelled: the root
    // token is replaced, so the next child can still run.
    let (_, fresh) = reg.start_session(a, "after").unwrap();
    assert!(!fresh.is_cancelled());
}

#[test]
fn a_long_log_keeps_its_tail() {
    // What a build says LAST is what its author waited to read, so the oldest
    // bytes are what gets dropped — and the row has to say how many.
    let mut ring = Ring::default();
    let chunk = vec![b'x'; OUTPUT_CAP / 4];
    for _ in 0..6 {
        ring.push(&chunk);
    }
    assert!(ring.kept() <= OUTPUT_CAP, "cut back to the cap");
    assert!(ring.dropped() > 0, "and counted what it dropped");
    let text = ring.text();
    assert!(text.starts_with("[... the first "), "{text}");
    assert!(text.contains("bytes were dropped"));
    assert!(ring.dropped() + ring.kept() >= OUTPUT_CAP);
}

#[test]
fn notice_text_cuts_the_middle_not_the_end() {
    let long = "A".repeat(400);
    let (cut, was) = middle_cut(&long, 100);
    assert!(was, "a 400-char body does not fit 100");
    assert!(cut.starts_with('A') && cut.ends_with('A'));
    assert!(cut.contains("omitted"), "it says what it cut: {cut}");
    assert!(cut.chars().count() < long.chars().count() + 40);
    let (kept, was) = middle_cut("short", 100);
    assert_eq!(kept, "short");
    assert!(!was, "under budget nothing is cut");
    assert_eq!(elapsed_text(Duration::from_secs(75)), "1m15s");
    assert_eq!(elapsed_text(Duration::from_secs(3700)), "1h01m");
    // Sub-second is `0s` on purpose: a job that ran faster than a second has
    // nothing to say about its duration, and `0.4s` invites comparing jobs that
    // are both "instant".
    assert_eq!(elapsed_text(Duration::from_millis(400)), "0s");
}

/// The notice's wording is the mechanism: an agent that has to ask whether a job
/// is finished will ask, every turn, forever.
#[test]
fn a_notice_names_what_to_do_next() {
    let mut view = JobView {
        id: "bg_7".to_string(),
        owner: Uuid::new_v4(),
        kind: JobKind::Subagent,
        label: "agent scout: read the tree".to_string(),
        running: false,
        cancelled: false,
        ok: false,
        detail: "cut off at its 1800s deadline".to_string(),
        child: Some(Uuid::new_v4()),
        started: SystemTime::now(),
        ended: Some(SystemTime::now()),
        kept: 0,
        dropped: 0,
    };
    let body = notice_text(&view, "");
    assert!(body.contains("bg_7"));
    assert!(body.contains("failed"), "{}", body);
    assert!(
        body.contains("cut off at its 1800s deadline"),
        "the detail explains the failure: {body}"
    );
    assert!(
        body.contains(&view.child.unwrap().to_string()),
        "names the transcript to open"
    );
    view.ok = true;
    let body = notice_text(&view, "the report");
    assert!(body.contains("background job bg_7 done]"), "{body}");
    assert!(body.contains("the report"));
}

/// The detached `bash` path end to end: a real shell, a real process, and a
/// notice that writes itself into the transcript after the call that started the
/// command has long returned. The registry alone cannot catch a monitor thread
/// that never notices its child exited, which is the failure this covers.
#[test]
fn a_detached_command_reports_itself_when_it_ends() {
    let (store, sid, bus) = harness();
    let reg = JobRegistry::with_sink(store.clone(), bus);
    let ctx = crate::tools::ToolCtx {
        cwd: std::env::temp_dir(),
        session_id: sid,
        store: Some(store.clone()),
        jobs: Some(reg.clone()),
    };
    let r = crate::tools::bash::BashTool.execute(
        &serde_json::json!({"command": "sleep 0.4; echo done-detached", "background": true}),
        &ctx,
    );
    assert!(r.ok, "{}", r.output);
    assert!(
        r.output.contains("bg_1"),
        "the receipt names the job: {}",
        r.output
    );
    assert!(
        r.output.contains("Do NOT poll"),
        "and says so: {}",
        r.output
    );
    let row = reg.list(sid).pop().expect("the row the receipt promised");
    assert!(row.running, "the call returned while the command still ran");
    for _ in 0..200 {
        if !notices(&store, sid).is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let rows = notices(&store, sid);
    assert_eq!(rows.len(), 1, "one notice, written by the job itself");
    assert!(
        rows[0].contains("done-detached"),
        "the log rode along with it: {}",
        rows[0]
    );
    assert!(rows[0].contains("background job bg_1 done]"), "{}", rows[0]);
    let row = reg.list(sid).pop().unwrap();
    assert!(!row.running && !row.cancelled && row.ok, "{row:?}");
    assert!(row.kept > 0, "what it printed is kept for `jobs output`");
}

/// A detached command nobody can list, wait for or kill is an orphan with a
/// hidden log, so a session without the `jobs` tool cannot have one.
#[test]
fn background_is_refused_where_there_is_no_way_to_look_at_it() {
    let ctx = crate::tools::ToolCtx {
        cwd: std::env::temp_dir(),
        session_id: Uuid::new_v4(),
        store: None,
        jobs: None,
    };
    let r = crate::tools::bash::BashTool.execute(
        &serde_json::json!({"command": "echo hi", "background": true}),
        &ctx,
    );
    assert!(!r.ok, "refused: {}", r.output);
    assert!(r.output.contains("foreground"), "{}", r.output);
}

/// A row that is still working is not eviction material, however many rows ended
/// after it. The deque is in start order, so a trim that pops the oldest row
/// regardless of state drops the LONGEST-running job — the one build whose result
/// somebody is waiting on — and does it silently: it vanishes from `jobs` and from
/// the panel, `kill` cannot name it, and its `settle` finds no row, so the notice
/// is never written.
#[test]
fn a_running_job_outlives_every_row_that_ended_after_it() {
    let reg = JobRegistry::default();
    let owner = Uuid::new_v4();
    let live = reg
        .start_process(owner, "cargo build --release", 999_999)
        .unwrap();
    // Enough small jobs ending after it to push the ended count past the cap:
    // each start trims, so the last one arrives with KEEP_ENDED + 1 ended rows.
    for _ in 0..KEEP_ENDED + 1 {
        let id = reg.start_process(owner, "echo quick", 999_999).unwrap();
        reg.settle(&id, true, "exit code 0".to_string(), Some("fine"));
    }
    let last = reg.start_process(owner, "echo one more", 999_999).unwrap();

    // Both survivors, in start order: the long job that was never allowed to be
    // trimmed, and the row whose start triggered the trim (still running, nothing
    // settled it).
    assert_eq!(
        reg.running(owner)
            .iter()
            .map(|j| j.id.clone())
            .collect::<Vec<_>>(),
        vec![live.clone(), last.clone()],
        "the working row survived a trim that had every reason to take it"
    );
    // The trim ran: what is ended now sits at the cap, not over it.
    let ended = reg.list(owner).iter().filter(|j| !j.running).count();
    assert!(
        ended <= KEEP_ENDED,
        "a start trims back to the cap, got {ended}"
    );
    // Its result still has a row to land in: that is what "silently lost" means.
    // A settle does NOT trim — the cap bounds what a new job pays for, it is no
    // promise that the count never sits one over between two starts.
    assert!(
        reg.settle(&live, true, "exit code 0".to_string(), Some("the artifact")),
        "a live row that is still listed must still be settleable"
    );
}
