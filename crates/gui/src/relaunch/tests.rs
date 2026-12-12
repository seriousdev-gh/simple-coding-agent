use super::{RelaunchActor, RelaunchPlan, running_body};
use uuid::Uuid;

/// A restart handover must survive being half-written or hand-edited: the
/// session id is the only required field, everything else is decoration.
#[test]
fn plan_parses_tolerantly_and_is_consumed_once() {
    let sid = Uuid::new_v4();
    let dir = std::env::temp_dir().join(format!("sca-relaunch-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = RelaunchPlan::path(&dir);

    std::fs::write(
            &path,
            format!(r#"{{"session_id":"{sid}","prev_pid":4242,"actor":"agent","exe":"run/a.exe","exe_mtime":"2026-11-26 11:00"}}"#),
        )
        .unwrap();
    let plan = RelaunchPlan::consume(&dir).expect("a valid plan must parse");
    assert_eq!(plan.session_id, sid);
    assert_eq!(plan.prev_pid, Some(4242));
    assert_eq!(
        plan.actor,
        RelaunchActor::Agent,
        "the request can say who asked"
    );
    assert!(
        !std::fs::File::open(&path).is_ok(),
        "consume must delete the file"
    );
    assert!(
        RelaunchPlan::consume(&dir).is_none(),
        "the notice must fire exactly once"
    );

    let notice = plan.notice_text();
    assert!(
        notice.contains(&sid.to_string()),
        "the notice names the session: {notice}"
    );
    assert!(
        notice.contains("4242"),
        "the notice names the dead instance: {notice}"
    );
    assert!(
        notice.contains("2026-11-26 11:00") && notice.contains("run/a.exe"),
        "and names the build it is running: {notice}"
    );
    assert!(
        notice.contains("GO_RUN_URSELF") && notice.contains("Continue the task"),
        "an agent-driven restart says the work carries on: {notice}"
    );
    assert!(
        !notice.contains("verify the state yourself"),
        "the notice must not send the successor to re-check facts the script measured: {notice}"
    );

    // A restart the user asked for reopens the session and starts NOTHING.
    std::fs::write(
        &path,
        format!(r#"{{"session_id":"{sid}","actor":"user","head":"abc1234"}}"#),
    )
    .unwrap();
    let by_user = RelaunchPlan::consume(&dir).expect("an unknown-or-known actor parses");
    assert_eq!(by_user.actor, RelaunchActor::User);
    let notice = by_user.notice_text();
    assert!(
        notice.contains("asked for by the user") && !notice.contains("Continue the task"),
        "a user-driven restart must not read as work to resume: {notice}"
    );
    assert!(
        !notice.contains("repo HEAD"),
        "the HEAD the helper measured for its log is not the successor's business: {notice}"
    );

    // An older handover file (no actor at all) must still parse, and must
    // default to the quiet behaviour rather than inventing a turn.
    std::fs::write(&path, format!(r#"{{"session_id":"{sid}"}}"#)).unwrap();
    let old = RelaunchPlan::consume(&dir).expect("an old handover still reopens the session");
    assert_eq!(
        old.actor,
        RelaunchActor::User,
        "no actor means nobody asked for work"
    );

    std::fs::write(&path, "{ not json").unwrap();
    assert!(
        RelaunchPlan::consume(&dir).is_none(),
        "junk must not invent a restart"
    );
    std::fs::write(&path, r#"{"note":"no session id"}"#).unwrap();
    assert!(
        RelaunchPlan::consume(&dir).is_none(),
        "without a session there is nothing to reopen"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_published_state_names_the_session_the_window_shows() {
    let sid = Uuid::new_v4();
    let turns = vec![serde_json::json!({ "id": sid.to_string(), "title": "work in flight" })];
    let with = running_body(4242, turns.clone(), Some(sid));
    assert_eq!(with["pid"], serde_json::json!(4242));
    assert_eq!(
        with["open"],
        serde_json::json!(sid.to_string()),
        "a double-click has to know what to reopen"
    );
    assert_eq!(
        with["turns"].as_array().unwrap().len(),
        1,
        "the busy list is still what the refusal reads"
    );

    // Closed window, no session: the key says so rather than naming a stale one.
    let without = running_body(1, vec![], None);
    assert!(
        without["open"].is_null(),
        "a window that shows nothing must publish nothing"
    );
}

/// The row about THIS instance names the binary this process runs from, not the
/// build output the handover was written with: the helper builds into
/// `target/release` and starts the copy in `run/`. Observed on a live relaunch
/// — the row printed the build path, so it read as if
/// the `run/` layout had been undone.
#[test]
fn the_notice_names_the_running_binary_not_the_build_output() {
    let plan = RelaunchPlan {
        session_id: Uuid::new_v4(),
        prev_pid: Some(7816),
        exe: Some("C:\\build\\target\\release\\simple-coding-agent.exe".into()),
        exe_mtime: Some("2026-12-04 19:02:01".into()),
        actor: RelaunchActor::User,
    };
    let notice = plan.notice_text();
    let running = std::env::current_exe().expect("a running test has a path");
    let row = notice
        .lines()
        .find(|l| l.starts_with("- this instance:"))
        .expect("the notice says which instance this is");
    assert!(
        row.contains(&running.display().to_string()),
        "the row names the process that is actually running: {row}"
    );
    assert!(
        !row.contains("target\\release\\simple-coding-agent.exe"),
        "the build output is not what runs: {row}"
    );
    assert!(
        notice.contains("built at C:\\build\\target\\release\\simple-coding-agent.exe"),
        "what was built is still named, under its own label: {notice}"
    );
    assert!(
        notice.contains("2026-12-04 19:02:01"),
        "and which build that was: {notice}"
    );
}
