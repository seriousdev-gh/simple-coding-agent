use super::drain::quiet_frame;
use super::*;
use crate::worker;
use harness_core::daemon::Daemon;
use harness_core::store::Store;

/// Read the UI channel until `yes` matches, with a generous deadline.
/// Messages arrive interleaved, and the fixed 500 ms windows below were the
/// real flake in this test - not the "unreachable provider" (nothing here
/// sends a request at all): on a loaded machine the first replies are the
/// startup priming and the one you wait for lands after them.
fn waits_for(rx: &crossbeam_channel::Receiver<UiMsg>, mut yes: impl FnMut(&UiMsg) -> bool) -> bool {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while std::time::Instant::now() < deadline {
        if let Ok(m) = rx.recv_timeout(std::time::Duration::from_millis(100))
            && yes(&m)
        {
            return true;
        }
    }
    false
}

/// git on the test's own terms: identity fixed, no signing, no line-ending
/// surprises — the developer's own config must not decide the outcome.
fn git(dir: &std::path::Path, args: &[&str]) {
    let out = std::process::Command::new("git")
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.com",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.autocrlf=false",
        ])
        .args(args)
        .current_dir(dir)
        .output()
        .expect("git on PATH");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// One worker round trip against a real repository: the worktree appears
/// NEXT TO the project on the branch the user typed, the session follows it,
/// and the Changes panel sees the committed, the uncommitted and the untracked —
/// plus one commit with the message that made it.
#[test]
fn a_worktree_and_the_changes_panel_run_against_a_real_repository() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let store = Store::open_in_memory().unwrap();
    store
        .add_provider(&Provider {
            context_window: 128_000,
            id: Uuid::new_v4(),
            name: "p".into(),
            base_url: "http://127.0.0.1:1/v1".into(),
            api_key: None,
            model: "m".into(),
            is_default: true,
            created_at: chrono::Utc::now(),
        })
        .unwrap();
    let daemon = Daemon::new(store);
    // A handle on the same store, to check what reached the ROW and not just
    // the message the click was answered with.
    let row_check = daemon.clone();
    let (cmd_tx, cmd_rx) = tokio::sync::mpsc::unbounded_channel::<UiCmd>();
    let (msg_tx, msg_rx) = crossbeam_channel::unbounded::<UiMsg>();
    let jh = rt.spawn(worker(daemon, cmd_rx, crate::ToUi::new(msg_tx)));

    let root = std::env::temp_dir().join(format!("sca-wt-worker-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    git(&root, &["init", "-b", "main", "."]);
    std::fs::write(root.join("a.txt"), "one\n").unwrap();
    git(&root, &["add", "a.txt"]);
    git(&root, &["commit", "-m", "first"]);
    std::fs::write(root.join("a.txt"), "one\nchanged\n").unwrap();
    std::fs::write(root.join("fresh.txt"), "new\n").unwrap();
    let cwd = root.to_string_lossy().to_string();

    cmd_tx
        .send(UiCmd::CreateSession {
            cwd: cwd.clone(),
            title: "repo".into(),
            pair_id: None,
            branch: String::new(),
            carry: false,
        })
        .unwrap();
    let sid = loop {
        match msg_rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap()
        {
            UiMsg::SessionOpened(init) => {
                assert_eq!(init.session.cwd, cwd);
                break init.session.id;
            }
            UiMsg::Sessions(_)
            | UiMsg::Providers(_)
            | UiMsg::EditMode(_)
            | UiMsg::FoldAlgo(_)
            | UiMsg::Proxy(_)
            | UiMsg::Files { .. } => {
                continue;
            }
            other => panic!("expected SessionOpened, got {other:?}"),
        }
    };

    cmd_tx
        .send(UiCmd::CreateWorktree {
            sid,
            branch: "review/one".into(),
            carry: true,
            relocate: true,
        })
        .unwrap();
    let moved = loop {
        match msg_rx
            .recv_timeout(std::time::Duration::from_secs(20))
            .unwrap()
        {
            UiMsg::SessionOpened(init) if init.session.cwd != cwd => break init.session.cwd,
            // An Error here means the worktree command itself refused —
            // waiting past it would hang the test on a message that never
            // comes.
            UiMsg::Error(e) => panic!("the worktree command reported: {e}"),
            _ => continue,
        }
    };
    // The row, not only the reply: the toast, the sidebar and the reopened
    // session all spoke from the moved object in memory, so the new directory
    // used to vanish with the process — after a restart the session pointed at
    // the source checkout again, worktree and branch already made.
    let row = row_check
        .store()
        .get_session(sid)
        .unwrap()
        .expect("the session is still there");
    assert_eq!(
        row.cwd, moved,
        "the move is in the database, not only in this run"
    );
    let wt = std::path::PathBuf::from(&moved);
    assert!(
        wt.file_name()
            .unwrap()
            .to_string_lossy()
            .ends_with("-worktree-review-one"),
        "a sibling named after the project and the branch: {moved}"
    );
    assert_eq!(
        wt.parent(),
        root.parent(),
        "next to the project, not inside it"
    );
    assert_eq!(
        std::fs::read_to_string(wt.join("a.txt"))
            .unwrap()
            .replace("\r\n", "\n"),
        "one\nchanged\n",
        "the uncommitted edit came along"
    );
    assert!(
        wt.join("fresh.txt").exists(),
        "the untracked file came along"
    );
    assert!(
        root.join("fresh.txt").exists(),
        "the source keeps its own copy"
    );

    // The working tree, with no base named: the uncommitted edit and the
    // untracked file, and nothing that is already committed.
    cmd_tx
        .send(UiCmd::Changes {
            sid,
            target: harness_core::git::ChangesTarget::Uncommitted,
        })
        .unwrap();
    let cmp = loop {
        match msg_rx
            .recv_timeout(std::time::Duration::from_secs(20))
            .unwrap()
        {
            UiMsg::Changes {
                pick,
                cmp,
                files,
                detail,
                ..
            } => {
                assert_eq!(
                    pick,
                    harness_core::git::ChangesTarget::Uncommitted,
                    "the answer echoes the choice it answers"
                );
                assert!(
                    detail.is_none(),
                    "a working-tree comparison names no commit"
                );
                let paths: Vec<&str> = files.iter().map(|f| f.path.as_str()).collect();
                assert_eq!(paths, ["a.txt", "fresh.txt"], "{files:?}");
                let fresh = files.iter().find(|f| f.path == "fresh.txt").unwrap();
                assert_eq!(
                    (fresh.status, fresh.adds),
                    ('?', 1),
                    "untracked is listed as added"
                );
                break cmp;
            }
            UiMsg::ChangesFailed(why) => panic!("the changes ask failed: {why}"),
            _ => continue,
        }
    };
    // One file of THAT comparison, asked for as a comparison and not as a
    // revision string.
    cmd_tx
        .send(UiCmd::ChangesFile {
            sid,
            cmp: cmp.clone(),
            path: "a.txt".into(),
            dark: false,
        })
        .unwrap();
    loop {
        match msg_rx
            .recv_timeout(std::time::Duration::from_secs(20))
            .unwrap()
        {
            UiMsg::FileSides {
                sid: got,
                path,
                cmp: answered,
                left,
                right,
                rows,
                note,
            } => {
                assert_eq!(got, sid, "the answer names the session it belongs to");
                assert_eq!(path, "a.txt");
                // The reply has to name the comparison it answers, not just the
                // file: two tabs of one path differ by nothing else, and a reply
                // that cannot say which one it is for lands on the wrong tab.
                assert_eq!(
                    answered, cmp,
                    "the answer carries the comparison that was asked for"
                );
                assert_eq!(got, sid, "the answer names the session it belongs to");
                assert_eq!(path, "a.txt");
                assert_eq!(left.map(|l| l.len()), Some(1), "the base copy has one line");
                assert_eq!(right.map(|l| l.len()), Some(2), "the working copy has two");
                assert_eq!(
                    rows.iter()
                        .map(|r| (r.left, r.right, r.changed))
                        .collect::<Vec<_>>(),
                    vec![(Some(0), Some(0), false), (None, Some(1), true)],
                    "the added line gets a row of its own with a void facing it, \
                         and the line both copies have stays on its own row: {rows:?}"
                );
                assert!(note.is_none(), "{note:?}");
                break;
            }
            _ => continue,
        }
    }
    // A commit becomes the comparison the same way, and its message arrives
    // with its files: its parent is the base, so only what IT did is listed.
    let head_hash = |dir: &std::path::Path| -> String {
        let out = std::process::Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(dir)
            .output()
            .expect("git on PATH");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    let first = head_hash(&wt);
    cmd_tx
        .send(UiCmd::Changes {
            sid,
            target: harness_core::git::ChangesTarget::Commit {
                hash: first.clone(),
            },
        })
        .unwrap();
    loop {
        match msg_rx
            .recv_timeout(std::time::Duration::from_secs(20))
            .unwrap()
        {
            UiMsg::Changes {
                pick,
                files,
                detail,
                ..
            } => {
                assert_eq!(
                    pick,
                    harness_core::git::ChangesTarget::Commit {
                        hash: first.clone()
                    }
                );
                let d = detail.expect("a commit comparison carries its message");
                assert_eq!(d.commit.subject, "first", "{d:?}");
                assert_eq!(
                    files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(),
                    ["a.txt"],
                    "the root commit against nothing: {files:?}"
                );
                assert_eq!(files[0].status, 'A');
                break;
            }
            UiMsg::ChangesFailed(why) => panic!("the commit ask failed: {why}"),
            _ => continue,
        }
    }
    // And the bases the panel can be pointed at.
    cmd_tx.send(UiCmd::Branches(sid)).unwrap();
    loop {
        match msg_rx
            .recv_timeout(std::time::Duration::from_secs(20))
            .unwrap()
        {
            UiMsg::Branches { branches, .. } => {
                assert!(branches.contains(&"review/one".to_string()), "{branches:?}");
                break;
            }
            UiMsg::ChangesFailed(why) => panic!("the branch list failed: {why}"),
            _ => continue,
        }
    }
    jh.abort();
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&wt);
}

/// The reverse of the worktree move — and the way back from a checkout that
/// has been removed. `move to` writes the ROW, reopens the session there, and
/// the toast names the branch the header chip will show. A refusal leaves the
/// row where it was: a half-happened move is the outcome this command must not
/// be able to produce.
#[test]
fn moving_a_session_writes_the_row_and_reopens_it_where_it_said() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let store = Store::open_in_memory().unwrap();
    store
        .add_provider(&Provider {
            context_window: 128_000,
            id: Uuid::new_v4(),
            name: "p".into(),
            base_url: "http://127.0.0.1:1/v1".into(),
            api_key: None,
            model: "m".into(),
            is_default: true,
            created_at: chrono::Utc::now(),
        })
        .unwrap();
    let daemon = Daemon::new(store);
    // A handle on the same store: the claim being tested is about the ROW.
    let row_check = daemon.clone();
    let (cmd_tx, cmd_rx) = tokio::sync::mpsc::unbounded_channel::<UiCmd>();
    let (msg_tx, msg_rx) = crossbeam_channel::unbounded::<UiMsg>();
    let jh = rt.spawn(worker(daemon, cmd_rx, crate::ToUi::new(msg_tx)));

    let root = std::env::temp_dir().join(format!("sca-move-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    git(&root, &["init", "-b", "main", "."]);
    let here = root.to_string_lossy().into_owned();
    cmd_tx
        .send(UiCmd::CreateSession {
            cwd: here.clone(),
            title: "move me".into(),
            pair_id: None,
            branch: String::new(),
            carry: false,
        })
        .unwrap();
    let sid = loop {
        match msg_rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap()
        {
            UiMsg::SessionOpened(init) => break init.session.id,
            UiMsg::Sessions(_)
            | UiMsg::Providers(_)
            | UiMsg::EditMode(_)
            | UiMsg::FoldAlgo(_)
            | UiMsg::Proxy(_)
            | UiMsg::Files { .. } => {
                continue;
            }
            other => panic!("expected SessionOpened, got {other:?}"),
        }
    };

    // The target: another checkout of the same repository, on a branch of its
    // own, so the HEAD the chip will read is a name this test chose.
    let name = root.file_name().unwrap().to_string_lossy().into_owned();
    let wt = root.parent().unwrap().join(format!("{name}-move-wt"));
    let _ = std::fs::remove_dir_all(&wt);
    let there = wt.to_string_lossy().into_owned();
    git(&root, &["worktree", "add", "-b", "moved-here", &there]);

    cmd_tx
        .send(UiCmd::MoveSession {
            sid,
            cwd: there.clone(),
        })
        .unwrap();
    let mut toast = String::new();
    let moved = loop {
        match msg_rx
            .recv_timeout(std::time::Duration::from_secs(20))
            .unwrap()
        {
            UiMsg::Toast(t) if t.contains("moved to") => toast = t,
            UiMsg::SessionOpened(init) if init.session.cwd != here => break init.session,
            // An Error here means the move refused — waiting past it would
            // hang the test on a SessionOpened that never comes.
            UiMsg::Error(e) => panic!("the move reported: {e}"),
            _ => continue,
        }
    };
    assert_eq!(moved.cwd, there, "the reopened session works in the target");
    let row = row_check
        .store()
        .get_session(sid)
        .unwrap()
        .expect("the session is there");
    assert_eq!(
        row.cwd, there,
        "the ROW says so too, so a restart keeps the move"
    );
    assert!(
        toast.contains("branch moved-here"),
        "the toast names the branch the chip will show: {toast}"
    );

    // Refusals: a path that is not a directory, and a path that is not
    // absolute. Both leave the row exactly where it is.
    let missing = root.join("no-such-place");
    cmd_tx
        .send(UiCmd::MoveSession {
            sid,
            cwd: missing.to_string_lossy().into_owned(),
        })
        .unwrap();
    let refused = loop {
        // Anything the reopened session is still sending is skipped: a
        // refused move answers with an Error and nothing else, so the wait is
        // for that one message and the timeout is what says it never came.
        match msg_rx.recv_timeout(std::time::Duration::from_secs(20)) {
            Ok(UiMsg::Error(e)) if e.contains("cannot open") => break e,
            Ok(_) => continue,
            Err(_) => panic!("the refusal for a missing directory never arrived"),
        }
    };
    assert!(
        refused.contains("no-such-place"),
        "it names the path it refused: {refused}"
    );
    assert_eq!(
        row_check.store().get_session(sid).unwrap().unwrap().cwd,
        there,
        "a refused move moved nothing"
    );

    cmd_tx
        .send(UiCmd::MoveSession {
            sid,
            cwd: "relative/place".into(),
        })
        .unwrap();
    let refused = loop {
        match msg_rx.recv_timeout(std::time::Duration::from_secs(20)) {
            Ok(UiMsg::Error(e)) if e.contains("not a directory") => break e,
            Ok(_) => continue,
            Err(_) => panic!("the refusal for a relative path never arrived"),
        }
    };
    assert!(
        refused.contains("relative/place"),
        "it names what it refused: {refused}"
    );
    assert_eq!(
        row_check.store().get_session(sid).unwrap().unwrap().cwd,
        there,
        "and this one moved nothing either"
    );

    jh.abort();
    git(&root, &["worktree", "remove", "--force", &there]);
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&wt);
}

/// The line the move dialog paints is the answer to "what changes if this is
/// pressed", and a branch is part of the answer — so the line names it, and the
/// refusals come in words rather than as a button that does nothing.
#[test]
fn the_move_line_names_the_branch_a_move_would_take() {
    let root = std::env::temp_dir().join(format!("sca-movelinedlg-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    git(&root, &["init", "-b", "main", "."]);
    let here = root.to_string_lossy().into_owned();

    let (line, can) = describe_move("", &here);
    assert!(can, "a real checkout can be moved to: {line}");
    assert!(line.contains("branch there: main"), "{line}");

    // A linked worktree says whose it is: that is the question a move into it
    // raises, and the answer is not on the path.
    let name = root.file_name().unwrap().to_string_lossy().into_owned();
    let wt = root.parent().unwrap().join(format!("{name}-dlg-wt"));
    let _ = std::fs::remove_dir_all(&wt);
    git(
        &root,
        &["worktree", "add", "-b", "dlg", &wt.to_string_lossy()],
    );
    let (line, can) = describe_move(&here, &wt.to_string_lossy());
    assert!(can, "a worktree can be moved to: {line}");
    assert!(
        line.contains("branch there: dlg") && line.contains("a worktree of"),
        "the branch AND whose worktree: {line}"
    );
    git(
        &root,
        &["worktree", "remove", "--force", &wt.to_string_lossy()],
    );

    // The refusals, each in words.
    let (line, can) = describe_move(&here, &here);
    assert!(
        !can && line.contains("already works"),
        "moving nowhere is not offered: {line}"
    );
    let (line, can) = describe_move(&here, "relative/place");
    assert!(
        !can && line.contains("absolute"),
        "a relative path is refused: {line}"
    );
    let missing = root.join("no-such-place");
    let (line, can) = describe_move(&here, &missing.to_string_lossy());
    assert!(
        !can && line.contains("no such directory"),
        "a missing one too: {line}"
    );

    // A plain directory is a legal target — and the line says what it costs.
    let plain = std::env::temp_dir().join(format!("sca-movelinenogit-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&plain).unwrap();
    let (line, can) = describe_move(&here, &plain.to_string_lossy());
    assert!(can, "a plain directory can still be worked in: {line}");
    assert!(
        line.contains("not a git checkout"),
        "and its cost is said: {line}"
    );

    let _ = std::fs::remove_dir_all(&plain);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn worker_handles_session_and_panel_commands() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let store = Store::open_in_memory().unwrap();

    let provider = Provider {
        context_window: 128_000,
        id: Uuid::new_v4(),
        name: "p".into(),
        base_url: "http://127.0.0.1:1/v1".into(), // unreachable on purpose
        api_key: None,
        model: "m".into(),
        is_default: true,
        created_at: chrono::Utc::now(),
    };
    store.add_provider(&provider).unwrap();
    let daemon = Daemon::new(store);

    let (cmd_tx, cmd_rx) = tokio::sync::mpsc::unbounded_channel::<UiCmd>();
    let (msg_tx, msg_rx) = crossbeam_channel::unbounded::<UiMsg>();
    let jh = rt.spawn(worker(daemon, cmd_rx, crate::ToUi::new(msg_tx.clone())));

    // A private empty dir: listing the shared temp root makes the Files
    // assertion depend on whatever else happens to live there.
    let cwd_dir = std::env::temp_dir().join(format!("sca-worker-test-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&cwd_dir).unwrap();
    let cwd = cwd_dir.to_string_lossy().to_string();

    // create session -> SessionOpened + Files list; the modal's name
    // must reach the created session verbatim
    cmd_tx
        .send(UiCmd::CreateSession {
            cwd: cwd.clone(),
            title: "named from modal".into(),
            pair_id: None,
            branch: String::new(),
            carry: false,
        })
        .unwrap();
    let sid = loop {
        match msg_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap()
        {
            UiMsg::SessionOpened(init) => {
                assert_eq!(init.session.title, "named from modal");
                break init.session.id;
            }
            UiMsg::Sessions(_)
            | UiMsg::Providers(_)
            | UiMsg::EditMode(_)
            | UiMsg::FoldAlgo(_)
            | UiMsg::Proxy(_) => {
                continue; // startup primes
            }
            other => panic!("expected SessionOpened, got {other:?}"),
        }
    };
    // file listing for the cwd
    cmd_tx
        .send(UiCmd::Files {
            sid,
            path: String::new(),
        })
        .unwrap();
    assert!(
        waits_for(&msg_rx, |m| matches!(m, UiMsg::Files { .. })),
        "Files command must produce a Files listing"
    );

    // open it again
    cmd_tx
        .send(UiCmd::OpenSession { sid, clicked: None })
        .unwrap();
    assert!(
        waits_for(&msg_rx, |m| matches!(m, UiMsg::SessionOpened(_))),
        "opening must re-prime the session"
    );

    // session list includes it
    cmd_tx.send(UiCmd::RefreshSessions).unwrap();
    assert!(
        waits_for(&msg_rx, |m| matches!(
            m,
            UiMsg::Sessions(rows) if rows.iter().any(|r| r.session.id == sid)
        )),
        "sessions list must carry the row"
    );

    // git log on a temp dir (likely not a repo) must answer GitLog anyway
    cmd_tx.send(UiCmd::GitLog(sid)).unwrap();
    assert!(
        waits_for(&msg_rx, |m| {
            matches!(m, UiMsg::GitLog { .. } | UiMsg::GitLogFailed { .. })
        }),
        "git log must answer one way or the other (a temp dir is no repo)"
    );

    // The head probe answers for a non-repository too: the chip has to
    // disappear quietly, and the worker must not swallow the reply.
    cmd_tx.send(UiCmd::GitHead(sid)).unwrap();
    assert!(
        waits_for(&msg_rx, |m| matches!(m, UiMsg::GitHead { .. })),
        "GitHead must answer with the head state, repo or not"
    );

    // rename persists into the sessions listing
    cmd_tx
        .send(UiCmd::RenameSession {
            sid,
            title: "renamed".into(),
        })
        .unwrap();
    assert!(
        waits_for(&msg_rx, |m| matches!(
            m,
            UiMsg::Sessions(rows)
                if rows.iter().any(|r| r.session.id == sid && r.session.title == "renamed")
        )),
        "rename must persist and reach the sessions list"
    );

    // Deleting marks the row deleted and keeps it: what a delete gives back is
    // the list it left, not the row's history. Restoring takes the mark off, so
    // the pair is the whole of what the worker owes this action.
    cmd_tx
        .send(UiCmd::SetArchived {
            sid,
            archived: true,
        })
        .unwrap();
    assert!(
        waits_for(&msg_rx, |m| matches!(
            m,
            UiMsg::Sessions(rows)
                if rows.iter().any(|r| r.session.id == sid && r.session.archived)
        )),
        "delete must mark the row and re-read the list"
    );
    cmd_tx
        .send(UiCmd::SetArchived {
            sid,
            archived: false,
        })
        .unwrap();
    assert!(
        waits_for(&msg_rx, |m| matches!(
            m,
            UiMsg::Sessions(rows)
                if rows.iter().any(|r| r.session.id == sid && !r.session.archived)
        )),
        "restore must clear the mark"
    );

    jh.abort();
}

/// The manual fold runs in its own task, so the worker's contract is only
/// to forward what it reports: the result row and the `Idle` that
/// unlocks the session the UI locked optimistically on click — including
/// when the request is refused before any task starts.
#[test]
fn worker_forwards_a_manual_fold_and_unlocks_the_session() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let store = Store::open_in_memory().unwrap();
    let provider = Provider {
        context_window: 128_000,
        id: Uuid::new_v4(),
        name: "p".into(),
        base_url: "http://127.0.0.1:1/v1".into(), // unreachable on purpose
        api_key: None,
        model: "m".into(),
        is_default: true,
        created_at: chrono::Utc::now(),
    };
    store.add_provider(&provider).unwrap();
    let s = Session {
        id: Uuid::new_v4(),
        title: "t".into(),
        cwd: ".".into(),
        provider_id: provider.id,
        model: "m".into(),
        created_at: chrono::Utc::now(),
        updated_at: chrono::Utc::now(),
        last_activity_at: chrono::Utc::now(),
        baseline_commit: None,
        archived: false,
        total_usage: Usage::default(),
    };
    store.create_session(&s).unwrap();
    // Below the keep-tail floor: nothing to fold, so the pass answers 0
    // without ever reaching the (dead) endpoint.
    for i in 0..3 {
        store
            .append_message(&Message::note(s.id, Role::User, format!("m{i}")))
            .unwrap();
    }
    let daemon = Daemon::new(store);

    let (cmd_tx, cmd_rx) = tokio::sync::mpsc::unbounded_channel::<UiCmd>();
    let (msg_tx, msg_rx) = crossbeam_channel::unbounded::<UiMsg>();
    let jh = rt.spawn(worker(daemon, cmd_rx, crate::ToUi::new(msg_tx.clone())));

    cmd_tx.send(UiCmd::CompactNow(s.id)).unwrap();
    let (mut saw_fold, mut saw_idle) = (false, false);
    for _ in 0..16 {
        if let Ok(UiMsg::Event(ev)) = msg_rx.recv_timeout(std::time::Duration::from_secs(5)) {
            if ev.session_id != s.id {
                continue;
            }
            if matches!(
                &ev.payload,
                AgentEvent::CompactionEnd {
                    replaced_messages: 0,
                    ..
                }
            ) {
                saw_fold = true;
            }
            if matches!(&ev.payload, AgentEvent::Idle) {
                saw_idle = true;
            }
        }
        if saw_fold && saw_idle {
            break;
        }
    }
    assert!(saw_fold, "the 0-fold result must reach the chat");
    assert!(saw_idle, "Idle must unlock the locked session");

    // A fold the daemon refuses (no such session) must unlock too, or the
    // composer stays locked behind a button that reported an error.
    let ghost = Uuid::new_v4();
    cmd_tx.send(UiCmd::CompactNow(ghost)).unwrap();
    let mut unlocked = false;
    for _ in 0..8 {
        if let Ok(UiMsg::Event(ev)) = msg_rx.recv_timeout(std::time::Duration::from_secs(5))
            && ev.session_id == ghost
            && matches!(&ev.payload, AgentEvent::Idle)
        {
            unlocked = true;
            break;
        }
    }
    assert!(unlocked, "a refused fold must clear the busy lock");
    jh.abort();
}

/// What the button promises, through the worker: the worktree directory is
/// gone, the branch and its commits are not, the session reads archived. A
/// session in an ordinary checkout is refused and keeps its directory.
#[test]
fn finishing_a_worktree_session_removes_the_directory_and_keeps_the_branch() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let handle = rt.handle().clone();
    let store = Store::open_in_memory().unwrap();
    // The provider row is a foreign key of every session, so the two sessions
    // this test creates have to point at it.
    let provider = Provider {
        context_window: 128_000,
        id: Uuid::new_v4(),
        name: "p".into(),
        base_url: "http://127.0.0.1:1/v1".into(),
        api_key: None,
        model: "m".into(),
        is_default: true,
        created_at: chrono::Utc::now(),
    };
    let pid = provider.id;
    store.add_provider(&provider).unwrap();
    let daemon = Daemon::new(store);

    // A repository with one commit on `main`, then a worktree on a branch.
    let main = std::env::temp_dir().join(format!("sca-arch-repo-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&main).unwrap();
    let git = |args: &[&str]| -> String {
        let out = std::process::Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(args)
            .current_dir(&main)
            .output()
            .expect("git on PATH");
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    git(&["init", "-b", "main", "."]);
    std::fs::write(main.join("a.txt"), "one\n").unwrap();
    git(&["add", "a.txt"]);
    git(&["commit", "-m", "first"]);
    let made = handle
        .block_on(harness_core::git::create_worktree(
            main.to_str().unwrap(),
            "done/work",
            false,
        ))
        .expect("a worktree of the temp repo");

    let put = |daemon: &Daemon, cwd: &str, title: &str| {
        // `mod worker_tests` has no `session()` fixture of its own: the whole
        // row is spelled out, because the archived flag is what is asserted.
        let s = Session {
            id: Uuid::new_v4(),
            title: title.into(),
            cwd: cwd.into(),
            provider_id: pid,
            model: "m".into(),
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
            last_activity_at: chrono::Utc::now(),
            baseline_commit: None,
            archived: false,
            total_usage: Default::default(),
        };
        daemon.store().create_session(&s).unwrap();
        s.id
    };
    // One session born inside the worktree (which is what the button is about)
    // and one in the main checkout. The cwd is written once here rather than
    // moved afterwards: `update_session` does not persist a changed cwd, so
    // moving a session is not a thing this test may fake.
    let sid_wt = put(&daemon, &made.path.to_string_lossy(), "in the worktree");
    let sid_plain = put(&daemon, &main.to_string_lossy(), "in the main checkout");

    let (cmd_tx, cmd_rx) = tokio::sync::mpsc::unbounded_channel::<UiCmd>();
    let (msg_tx, msg_rx) = crossbeam_channel::unbounded::<UiMsg>();
    let jh = rt.spawn(worker(daemon.clone(), cmd_rx, crate::ToUi::new(msg_tx)));

    // First the refusal: a session with no worktree of its own.
    cmd_tx
        .send(UiCmd::ArchiveWorktree { sid: sid_plain })
        .unwrap();
    // Not just ANY error: "something failed" would also be what a missing
    // guard answers with, after git refused to remove the main worktree.
    assert!(
        waits_for(&msg_rx, |m| matches!(
            m,
            UiMsg::Error(e) if e.contains("is not a git worktree")
        )),
        "a session that is not in a worktree gets that refusal, by name"
    );
    assert!(main.exists(), "and nothing of it was deleted");

    cmd_tx.send(UiCmd::ArchiveWorktree { sid: sid_wt }).unwrap();
    let toast = loop {
        match msg_rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap()
        {
            UiMsg::Toast(t) => break t,
            UiMsg::Error(e) => panic!("the worktree was not removed: {e}"),
            UiMsg::Sessions(_) | UiMsg::Providers(_) | UiMsg::EditMode(_) | UiMsg::Proxy(_) => {
                continue;
            }
            other => panic!("unexpected {other:?}"),
        }
    };
    assert!(toast.contains("removed"), "{toast}");
    assert!(
        toast.contains("branch done/work kept"),
        "the toast says what survived: {toast}"
    );
    assert!(!made.path.exists(), "the worktree directory is gone");
    assert!(main.exists(), "the main checkout is untouched");
    // The branch is the reason this cleanup is allowed to delete anything.
    assert!(
        !git(&["rev-parse", "--verify", "done/work"]).is_empty(),
        "the branch and its commits survive"
    );
    assert_eq!(
        handle
            .block_on(harness_core::git::worktree_list(main.to_str().unwrap()))
            .unwrap()
            .len(),
        1,
        "git registers only the main checkout now"
    );
    // And the session is archived, reported as such to the list.
    assert!(
        waits_for(&msg_rx, |m| matches!(
            m,
            UiMsg::Sessions(rows)
                if rows.iter().any(|r| r.session.id == sid_wt && r.session.archived)
        )),
        "the list must show the session archived"
    );
    assert!(
        !daemon
            .store()
            .get_session(sid_plain)
            .unwrap()
            .unwrap()
            .archived,
        "the refused session was not archived either"
    );
    jh.abort();
    let _ = std::fs::remove_dir_all(&main);
}

/// The seam itself: a message the worker put on the channel has to bring a
/// registered window around for a frame, and only it. Nothing else asks for
/// that frame — while no turn runs, the app's own cadence is one repaint per
/// 1500 ms, and that is the 1500 ms `perf.log` measured on a click that cost
/// 26 ms to serve.
///
/// Two windows treated identically, one of them registered: the other is the
/// control, so the assert says "the wake did this" rather than "egui asks
/// for a frame of its own accord sometimes".
#[test]
fn a_worker_answer_asks_a_registered_window_for_a_frame() {
    let (asked, other) = (Context::default(), Context::default());
    // egui's own start-of-life frames go first, for both of them.
    for ctx in [&asked, &other] {
        for _ in 0..3 {
            quiet_frame(ctx);
        }
    }
    assert!(
        !asked.has_requested_repaint() && !other.has_requested_repaint(),
        "a window that has settled asks for nothing on its own"
    );

    install_wake(&asked);
    wake_ui();
    assert!(
        asked.has_requested_repaint(),
        "an answer brings the registered window back for a frame"
    );
    assert!(
        !other.has_requested_repaint(),
        "a window the worker does not know is left alone"
    );
}

/// The half the previous fix missed, and the reason it missed it: the
/// worker's replies are not written by its loop alone — `open_session`,
/// `refresh_sessions`, `measure_changes` and the bus forwarding hold the
/// sender themselves. Only the loop's own closure nudged the window, so
/// `SessionOpened` — the answer to a click on a row — arrived un-nudged and
/// the click waited for the idle repaint tick. `ToUi` makes the nudge part
/// of the channel, so a bypass cannot be written.
#[test]
fn the_channel_to_the_window_wakes_it() {
    let ctx = Context::default();
    for _ in 0..3 {
        quiet_frame(&ctx);
    }
    assert!(
        !ctx.has_requested_repaint(),
        "a settled window asks for nothing"
    );
    install_wake(&ctx);
    let (tx, rx) = crossbeam_channel::unbounded::<UiMsg>();
    crate::ToUi::new(tx).send(UiMsg::NotRunning(Uuid::new_v4()));
    assert!(rx.try_recv().is_ok(), "the message itself still travels");
    assert!(
        ctx.has_requested_repaint(),
        "and the window is asked to look at it"
    );
}

/// The pump answers a second command WHILE a file tab is still being
/// highlighted. That used to be impossible: the `UiCmd::FileContent` branch
/// awaited its own blocking task inline, and syntect takes ~654 ms on a
/// 10 601-line file, so a click on some other session waited that long
/// behind a tab nobody had asked to open. Order of arrival is the whole
/// test: put the inline await back and `GitHead` lands after the highlight.
#[test]
fn a_highlighting_file_tab_does_not_hold_the_pump() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let store = Store::open_in_memory().unwrap();
    store
        .add_provider(&Provider {
            context_window: 128_000,
            id: Uuid::new_v4(),
            name: "p".into(),
            base_url: "http://127.0.0.1:1/v1".into(),
            api_key: None,
            model: "m".into(),
            is_default: true,
            created_at: chrono::Utc::now(),
        })
        .unwrap();
    let daemon = Daemon::new(store);
    let (cmd_tx, cmd_rx) = tokio::sync::mpsc::unbounded_channel::<UiCmd>();
    let (msg_tx, msg_rx) = crossbeam_channel::unbounded::<UiMsg>();
    let jh = rt.spawn(worker(daemon.clone(), cmd_rx, crate::ToUi::new(msg_tx)));

    // A real file in a real directory: 8000 lines of plain Rust are hundreds
    // of milliseconds of syntect, which is what makes the order observable.
    let root = std::env::temp_dir().join(format!("sca-pump-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let body: String = (0..8000)
        .map(|i| format!("pub fn f{i}() -> u32 {{ {i} }}\n"))
        .collect();
    std::fs::write(root.join("big.rs"), &body).unwrap();
    let session = rt
        .block_on(daemon.create_session(
            Some(root.to_string_lossy().into_owned()),
            Some("t".into()),
            None,
        ))
        .unwrap();

    cmd_tx
        .send(UiCmd::FileContent {
            sid: session.id,
            path: "big.rs".into(),
            dark: true,
        })
        .unwrap();
    cmd_tx.send(UiCmd::GitHead(session.id)).unwrap();

    let mut head_first = false;
    let mut filled = false;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while std::time::Instant::now() < deadline && !(head_first && filled) {
        if let Ok(m) = msg_rx.recv_timeout(std::time::Duration::from_millis(100)) {
            match m {
                UiMsg::GitHead { sid, .. } if sid == session.id && !filled => {
                    head_first = true;
                }
                UiMsg::FileContent { lines: Some(l), .. } if !l.is_empty() => {
                    filled = true;
                }
                _ => continue,
            }
        }
    }
    assert!(filled, "the file tab was never filled");
    assert!(
        head_first,
        "GitHead waited for the highlight: a file tab holds the pump again"
    );
    jh.abort();
    let _ = std::fs::remove_dir_all(&root);
}

/// One `git status` answers the tree's gray: the ROOT listing carries the
/// untracked and ignored paths with it — an ignored directory as ONE record,
/// never the files inside it — so every re-read of the tree repaints whatever
/// git now says. Against a real repository, because the parsing is of what git
/// actually writes.
#[test]
fn the_root_listing_carries_the_git_status_the_tree_paints_gray_with() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let store = Store::open_in_memory().unwrap();
    store
        .add_provider(&Provider {
            context_window: 128_000,
            id: Uuid::new_v4(),
            name: "p".into(),
            base_url: "http://127.0.0.1:1/v1".into(),
            api_key: None,
            model: "m".into(),
            is_default: true,
            created_at: chrono::Utc::now(),
        })
        .unwrap();
    let daemon = Daemon::new(store);
    let (cmd_tx, cmd_rx) = tokio::sync::mpsc::unbounded_channel::<UiCmd>();
    let (msg_tx, msg_rx) = crossbeam_channel::unbounded::<UiMsg>();
    let jh = rt.spawn(worker(daemon, cmd_rx, crate::ToUi::new(msg_tx)));

    let root = std::env::temp_dir().join(format!("sca-gray-worker-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    git(&root, &["init", "-b", "main", "."]);
    std::fs::write(root.join("a.txt"), "one\n").unwrap();
    git(&root, &["add", "a.txt"]);
    git(&root, &["commit", "-m", "first"]);
    // Outside git in both shapes: a fresh untracked file, an ignored directory
    // with files inside it, an ignored file — and the ignore rules themselves,
    // untracked until committed.
    std::fs::write(root.join("fresh.txt"), "new\n").unwrap();
    std::fs::create_dir_all(root.join("build")).unwrap();
    std::fs::write(root.join("build").join("f.o"), "x").unwrap();
    std::fs::write(root.join("skip.log"), "x").unwrap();
    std::fs::write(root.join(".gitignore"), "build/\n*.log\n").unwrap();
    let cwd = root.to_string_lossy().to_string();

    cmd_tx
        .send(UiCmd::CreateSession {
            cwd,
            title: "gray".into(),
            pair_id: None,
            branch: String::new(),
            carry: false,
        })
        .unwrap();
    let sid = loop {
        match msg_rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap()
        {
            UiMsg::SessionOpened(init) => break init.session.id,
            UiMsg::Sessions(_)
            | UiMsg::Providers(_)
            | UiMsg::EditMode(_)
            | UiMsg::FoldAlgo(_)
            | UiMsg::Proxy(_) => {
                continue; // startup primes
            }
            other => panic!("expected SessionOpened, got {other:?}"),
        }
    };

    cmd_tx
        .send(UiCmd::Files {
            sid,
            path: String::new(),
        })
        .unwrap();
    assert!(
        waits_for(
            &msg_rx,
            |m| matches!(m, UiMsg::Files { path, .. } if path.is_empty())
        ),
        "the listing itself still comes"
    );
    assert!(
        waits_for(&msg_rx, |m| match m {
            UiMsg::GitOutside {
                sid: s,
                untracked,
                ignored,
            } => {
                *s == sid
                    && untracked.iter().any(|p| p == "fresh.txt")
                    && untracked.iter().any(|p| p == ".gitignore")
                    && !untracked.iter().any(|p| p.starts_with("build/"))
                    && {
                        let mut ig = ignored.clone();
                        ig.sort();
                        ig == vec!["build".to_string(), "skip.log".to_string()]
                    }
            }
            _ => false,
        }),
        "the root listing must carry the untracked and ignored paths — the \
         ignored directory as ONE record, never the files inside it"
    );

    jh.abort();
    let _ = std::fs::remove_dir_all(&root);
}
