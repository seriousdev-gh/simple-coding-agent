use super::*;

/// One test case's own empty temp directory. Keyed on more than the pid:
/// Windows recycles PIDs, and a test that inherits a dead run's leftovers
/// inherits its conclusions too (measured elsewhere in this workspace).
fn tmp(name: &str) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "sca-test-relaunch-{name}-{}-{nanos}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::create_dir_all(&dir);
    dir
}

fn busy_with(open: &str, turns: Vec<(String, String)>) -> Busy {
    Busy {
        pid: 4242,
        turns,
        open: open.to_string(),
    }
}

/// A double-click has no request file, so what it restarts is what the window
/// published: the conversation it was showing, rebuilt, and with no turn
/// started on its own — a person pressed it, so a person sends the next message.
#[test]
fn a_pressed_helper_reopens_what_the_window_shows() {
    let busy = busy_with(
        "608ad5f2-51f8-4ec2-bbca-255851173bae",
        vec![("608ad5f2-51f8-4ec2-bbca-255851173bae".into(), "mine".into())],
    );
    let r = double_click_request(&busy);
    assert_eq!(r.session_id, "608ad5f2-51f8-4ec2-bbca-255851173bae");
    assert_eq!(
        r.actor, "user",
        "a press is a person's restart, not the agent's"
    );
    assert!(
        !r.skip_build,
        "a press asks for the current code, not yesterday's binary"
    );
    assert!(
        !r.force,
        "pressing the helper is not a decision to interrupt another session"
    );

    let plan = plan_json(
        &r,
        Some(7),
        std::path::Path::new("x.exe"),
        SystemTime::now(),
    );
    assert!(plan.contains("608ad5f2-51f8-4ec2"), "{plan}");

    // Nothing published stays nothing: the successor opens its own list rather
    // than a conversation somebody stopped looking at.
    let none = plan_json(
        &double_click_request(&Busy::default()),
        None,
        std::path::Path::new("x.exe"),
        SystemTime::now(),
    );
    let v: serde_json::Value = serde_json::from_str(&none).unwrap();
    assert_eq!(
        v["session_id"].as_str(),
        Some(""),
        "an unpublished session must not be invented: {none}"
    );
}

/// A press still restarts when nothing is open, and is refused while ANY
/// session streams: there is no request file to carry `force`, and guessing
/// that aborting a turn is what the person meant is exactly what the guard is
/// for when nobody wrote it down.
#[test]
fn a_pressed_helper_reopens_nothing_and_refuses_while_anything_streams() {
    let idle = double_click_request(&Busy::default());
    assert_eq!(idle.session_id, "");
    assert!(
        refusal(&idle, &Busy::default(), true, 1).is_none(),
        "an idle window restarts freely"
    );

    let streaming = busy_with("", vec![("aaaa1111".into(), "somebody turn".into())]);
    let why = refusal(&idle, &streaming, true, 1).expect("a press must not abort a running turn");
    assert!(why.contains("somebody turn"), "{why}");
}

/// A double-click starts with the exe's own folder as the working directory, so
/// the repo comes from where the binary stands: <repo>/target/release/itself.
#[test]
fn the_repo_is_read_out_of_where_the_helper_stands() {
    let root = tmp("repo");
    std::fs::write(root.join("Cargo.toml"), "[workspace]").unwrap();
    std::fs::create_dir_all(root.join("run")).unwrap();
    let exe = root.join("target/release/go_run_yourself.exe");
    std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
    std::fs::write(&exe, "").unwrap();
    assert_eq!(repo_from_exe(&exe).as_deref(), Some(root.as_path()));

    // A target/release path that is not under this layout answers nothing: the
    // caller keeps the working directory rather than building some other
    // workspace because a directory happened to be named `target`.
    let elsewhere = tmp("notrepo").join("target/release/go_run_yourself.exe");
    std::fs::create_dir_all(elsewhere.parent().unwrap()).unwrap();
    std::fs::write(&elsewhere, "").unwrap();
    assert_eq!(repo_from_exe(&elsewhere), None);
    assert!(
        !looks_like_repo(&root.join("target")),
        "target/ is not the repo"
    );
}

/// The 2026-12-15 field case: a worktree that never ran the app has no `run/`,
/// and the exe-path fallback used to decline on its absence — the repo stayed
/// the exe's own folder and every path doubled. The manifest is the mark now;
/// `run/` is created at install time, so demanding it here was circular.
#[test]
fn a_checkout_without_run_still_claims_its_exe_path() {
    let root = tmp("norepo");
    std::fs::write(root.join("Cargo.toml"), "[workspace]").unwrap();
    let exe = root.join("target/release/go_run_yourself.exe");
    std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
    std::fs::write(&exe, "").unwrap();
    assert_eq!(repo_from_exe(&exe).as_deref(), Some(root.as_path()));
    assert!(
        !looks_like_repo(&root),
        "the cwd check still wants the `run/` the helper creates at install"
    );
}

/// The install target's home is created when absent, and creating it again is
/// not an error: a press in a checkout that never ran the app must not die on
/// a missing directory, and the copy that would have created it runs after the
/// window is closed.
#[test]
fn the_run_dir_is_created_when_absent() {
    let root = tmp("rundir");
    assert!(!root.join("run").exists());
    ensure_run_dir(&root).unwrap();
    assert!(root.join("run").is_dir());
    ensure_run_dir(&root).unwrap();
}

#[test]
fn args_default_to_the_repo_layout_and_take_overrides() {
    let a = Args::parse(vec!["--repo".into(), "/repo".into()].into_iter()).unwrap();
    assert_eq!(a.request, PathBuf::from("/repo/target/go_run_request.json"));
    assert_eq!(a.log, PathBuf::from("/repo/target/go_run_yourself.log"));
    assert!(!a.check);

    let b = Args::parse(
        vec![
            "--check".into(),
            "--request".into(),
            "/r/q.json".into(),
            "--log".into(),
            "/r/l.log".into(),
        ]
        .into_iter(),
    )
    .unwrap();
    assert!(b.check);
    assert_eq!(b.request, PathBuf::from("/r/q.json"));
    assert_eq!(b.log, PathBuf::from("/r/l.log"));

    // A flag without its value and an unknown flag are both refusals: the
    // alternative is restarting the wrong exe because a typo was ignored.
    assert!(Args::parse(vec!["--repo".into()].into_iter()).is_err());
    assert!(Args::parse(vec!["--force".into()].into_iter()).is_err());
}

fn req(sid: &str, force: bool) -> Request {
    Request {
        session_id: sid.to_string(),
        actor: "agent".into(),
        release_exe: None,
        run_exe: None,
        skip_build: false,
        force,
    }
}

/// The whole point of the guard: a second session mid-turn is a reason to
/// stop, and the only thing that overrides it is the author's own `force`.
#[test]
fn a_restart_over_another_sessions_turn_is_refused() {
    let me = "608ad5f2-51f8-4ec2-bbca-255851173bae";
    let other = "b0000000-0000-4000-8000-000000000000";
    let busy = |turns: Vec<(&str, &str)>| Busy {
        pid: 4242,
        open: String::new(),
        turns: turns
            .into_iter()
            .map(|(id, t)| (id.to_string(), t.to_string()))
            .collect(),
    };
    // Running this helper IS the asking session's turn, so it never blocks.
    assert_eq!(
        refusal(&req(me, false), &busy(vec![(me, "this task")]), true, 1),
        None,
        "the asking session's own turn cannot be the reason to refuse"
    );
    let why = refusal(
        &req(me, false),
        &busy(vec![(me, "this task"), (other, "long refactor")]),
        true,
        1,
    )
    .expect("a second busy session is a refusal");
    assert!(
        why.contains("long refactor"),
        "the author must see WHICH: {why}"
    );
    assert!(
        why.contains(r#""force": true"#),
        "and how to override it: {why}"
    );
    // Nothing else busy, one window: the normal case.
    assert_eq!(refusal(&req(me, false), &busy(vec![]), true, 1), None);
    // Two windows of the same binary: the close takes both, so it is refused
    // even with nobody busy — the other window may hold drafts and open tabs.
    let multi = refusal(&req(me, false), &Busy::default(), false, 2).expect("multi refused");
    assert!(multi.contains("2 instances"), "{multi}");
    // A file left by an instance that died is not the live one's state.
    assert_eq!(
        refusal(&req(me, false), &busy(vec![(other, "ghost")]), false, 1),
        None,
        "a dead pid's published turns prove nothing about the running instance"
    );
    // The author can override both, and only by writing it down.
    assert_eq!(
        refusal(&req(me, true), &busy(vec![(other, "x")]), true, 3),
        None,
        "force is the person's answer, recorded in the request file and the log"
    );
}

/// The published file is written by another build of another language of
/// thinking (the app), so anything it fails to say must read as "unknown",
/// never as "busy" and never as a panic.
#[test]
fn the_published_busy_state_is_read_leniently() {
    let dir = tmp("busy");
    let good = dir.join("running.json");
    std::fs::write(
            &good,
            r#"{"pid":4242,"updated":"2026-11-28T21:00:00Z","turns":[{"id":"608ad5f2-51f8-4ec2-bbca-255851173bae","title":"in the worktree"}]}"#,
        )
        .unwrap();
    let b = read_busy(&good);
    assert_eq!(b.pid, 4242);
    assert_eq!(b.turns.len(), 1);
    assert_eq!(b.turns[0].1, "in the worktree");

    std::fs::write(dir.join("broken.json"), "{ not json").unwrap();
    assert_eq!(read_busy(&dir.join("broken.json")), Busy::default());
    assert_eq!(read_busy(&dir.join("missing.json")), Busy::default());
    // Turns without a title still name the session rather than vanishing.
    std::fs::write(dir.join("bare.json"), r#"{"pid":7,"turns":[{"id":"x"}]}"#).unwrap();
    let bare = read_busy(&dir.join("bare.json"));
    assert_eq!(
        bare.turns,
        vec![("x".to_string(), "(untitled)".to_string())]
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_request_needs_a_uuid_and_little_else() {
    let r = parse_request(r#"{"session_id":"608ad5f2-51f8-4ec2-bbca-255851173bae"}"#).unwrap();
    assert_eq!(r.session_id, "608ad5f2-51f8-4ec2-bbca-255851173bae");
    assert_eq!(
        r.actor, "user",
        "no actor means a person ran the helper, not an agent"
    );
    assert!(!r.skip_build);
    assert!(!r.force, "an absent force is never a silent yes");

    let full = parse_request(
            r#"{"session_id":"608ad5f2-51f8-4ec2-bbca-255851173bae","actor":"agent","release_exe":"a.exe","run_exe":"b.exe","skip_freshness":true}"#,
        )
        .unwrap();
    assert_eq!(full.actor, "agent");
    assert_eq!(full.release_exe.as_deref(), Some("a.exe"));
    // The field was renamed with the gate; the old name still arrives here.
    assert!(full.skip_build);

    assert!(parse_request(r#"{"actor":"agent"}"#).is_err());
    assert!(parse_request(r#"{"session_id":"d86235a"}"#).is_err());
    assert!(parse_request("not json at all").is_err());
    assert!(
        parse_request(r#"{"session_id":"608ad5f2-51f8-4ec2-bbca-255851173bae","actor":"agen"}"#)
            .is_err(),
        "a typo in who-asked must be refused, not silently read as the user"
    );
}

#[test]
fn an_empty_exe_path_in_the_request_falls_back_to_the_default() {
    let repo = Path::new("/repo");
    assert_eq!(
        resolve_exe(repo, None, DEFAULT_RUN),
        PathBuf::from("/repo/run/simple-coding-agent.exe")
    );
    assert_eq!(
        resolve_exe(repo, Some("  "), DEFAULT_RELEASE),
        PathBuf::from("/repo/target/release/simple-coding-agent.exe")
    );
    assert_eq!(
        resolve_exe(repo, Some("target\\other\\app.exe"), DEFAULT_RUN),
        PathBuf::from("/repo/target\\other\\app.exe")
    );
}

#[test]
fn by_default_the_helper_builds_before_it_restarts() {
    let modern =
        parse_request(r#"{"session_id":"608ad5f2-51f8-4ec2-bbca-255851173bae","skip_build":true}"#)
            .unwrap();
    assert!(modern.skip_build);
    // A request written from a note older than this rewrite named the flag
    // differently, and "I built it myself" means the same thing either way.
    let legacy = parse_request(
        r#"{"session_id":"608ad5f2-51f8-4ec2-bbca-255851173bae","skip_freshness":true}"#,
    )
    .unwrap();
    assert!(legacy.skip_build);
    let plain = parse_request(r#"{"session_id":"608ad5f2-51f8-4ec2-bbca-255851173bae"}"#).unwrap();
    assert!(
        !plain.skip_build,
        "without the flag the helper builds, so a restart cannot land on an old binary"
    );
}

#[test]
fn the_handover_names_the_dying_instance_not_the_helper() {
    let req =
        parse_request(r#"{"session_id":"608ad5f2-51f8-4ec2-bbca-255851173bae","actor":"agent"}"#)
            .unwrap();
    let json = plan_json(
        &req,
        Some(26136),
        Path::new("C:\\repo\\target\\release\\app.exe"),
        SystemTime::UNIX_EPOCH,
    );
    let v: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(v["session_id"], "608ad5f2-51f8-4ec2-bbca-255851173bae");
    assert_eq!(v["prev_pid"], 26136);
    assert_eq!(v["actor"], "agent");
    assert!(
        v.get("note").is_none(),
        "the handover carries no free-text claim"
    );
    assert!(
        v.get("head").is_none(),
        "HEAD stays in the log, where it is a fact and not a task"
    );
    // Shape, not value: the epoch prints in the local zone, and the app only
    // ever shows this string, it never parses it.
    let stamp = v["exe_mtime"].as_str().unwrap().to_string();
    assert_eq!(stamp.len(), 19, "{stamp} is not 'YYYY-MM-DD HH:MM:SS'");
    assert_eq!(
        (&stamp[4..5], &stamp[7..8], &stamp[10..11], &stamp[13..14]),
        ("-", "-", " ", ":")
    );

    // No running instance to name: the field says "unknown", it never lies.
    let none = plan_json(&req, None, Path::new("x"), SystemTime::UNIX_EPOCH);
    let v: serde_json::Value = serde_json::from_str(&none).unwrap();
    assert!(v["prev_pid"].is_null());
    assert_eq!(
        v["actor"], "agent",
        "who asked travels with the request, not with the pid"
    );
}

/// On the Linux build this helper is the wrong tool: there is no
/// `run/` layout and no window to close, so it refuses instead of
/// copying a binary onto itself. The code compiles and its tests run here,
/// which is what a Linux `cargo build --release` proves.
#[cfg(not(windows))]
#[test]
fn a_non_windows_host_is_refused_before_anything_is_touched() {
    let dir = tmp("non-windows");
    let args = Args {
        repo: dir.clone(),
        request: dir.join("nope.json"),
        log: dir.join("go.log"),
        check: false,
        running: Some(dir.join("nothing-published.json")),
    };
    match run(&args) {
        Err(Fail::Failed(m)) => assert!(m.contains("Windows"), "wrong message: {m}"),
        other => panic!("expected a refusal, got {other:?}"),
    }
}

// A missing request is refused on Windows only: on other hosts the platform
// guard above answers first, and that answer is the honest one there.
#[cfg(windows)]
/// No request file is no longer a refusal — it is the helper having been
/// pressed. `--check` then says what a press would do, and nothing dies. The
/// published state is named explicitly here: a helper must not make its call
/// against whichever app happens to be running on the machine running tests.
#[test]
fn a_missing_request_is_read_as_a_press() {
    let dir = tmp("norequest");
    let args = Args {
        repo: dir.clone(),
        request: dir.join("nope.json"),
        log: dir.join("go.log"),
        check: true,
        running: Some(dir.join("nothing-published.json")),
    };
    let code = run(&args).expect("a press with nothing published still checks");
    assert_eq!(code, 0);
    let log = std::fs::read_to_string(dir.join("go.log")).unwrap();
    assert!(log.contains("double-clicked, no request file"), "{log}");
    assert!(
        log.contains("(none published)"),
        "an empty window says so: {log}"
    );
    assert!(log.contains("would build"), "a press rebuilds: {log}");
    assert!(log.contains("CHECK ONLY"), "{log}");
}

/// The helper waits for the asking session's turn to end before closing the
/// window: the agent is still streaming its closing message while the build
/// runs, and closing mid-sentence cuts it (observed 2026-12-08). A turn in
/// flight with a live writer holds the wait; a list without it, or a writer
/// that is gone, releases it at once.
#[test]
fn the_wait_releases_when_the_asking_turn_ends_or_the_writer_dies() {
    const SID: &str = "sess-under-test";
    let dir = tmp("wait");
    let path = dir.join("running.json");
    let me = std::process::id();

    // A turn in flight, written by a live process: the wait times out.
    std::fs::write(
        &path,
        format!(r#"{{"pid":{me},"turns":[{{"id":"{SID}","title":"t"}}],"open":"{SID}"}}"#),
    )
    .unwrap();
    assert!(
        !wait_for_turn(&path, SID, Duration::from_millis(300)),
        "a live writer with the asking turn in flight holds the wait"
    );

    // The same file without the asking turn: the wait releases at once.
    std::fs::write(&path, format!(r#"{{"pid":{me},"turns":[],"open":""}}"#)).unwrap();
    assert!(wait_for_turn(&path, SID, Duration::from_millis(300)));

    // A writer that is gone says nothing about the window being restarted.
    std::fs::write(
        &path,
        format!(r#"{{"pid":4294967290,"turns":[{{"id":"{SID}","title":"t"}}],"open":"{SID}"}}"#),
    )
    .unwrap();
    assert!(
        wait_for_turn(&path, SID, Duration::from_millis(300)),
        "a dead writer's busy list is not a reason to wait"
    );
}
