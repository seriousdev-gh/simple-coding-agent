//! //! More than one turn in flight, and the children a session is waiting on.

use super::*;

#[tokio::test]
async fn two_sessions_run_in_parallel() {
    let port = blackhole();
    let store = Store::open_in_memory().unwrap();
    let provider = Provider {
        context_window: 128_000,
        id: Uuid::new_v4(),
        name: "p".into(),
        base_url: format!("http://127.0.0.1:{port}/v1"),
        api_key: None,
        model: "m".into(),
        is_default: true,
        created_at: chrono::Utc::now(),
    };
    store.add_provider(&provider).unwrap();
    let mk = |title: &str| {
        let s = Session {
            id: Uuid::new_v4(),
            title: title.into(),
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
        s.id
    };
    let s1 = mk("a");
    let s2 = mk("b");

    let daemon = Daemon::new(store);
    let text = || vec![ContentBlock::Text { text: "hi".into() }];
    daemon.spawn_turn(s1, text(), Uuid::new_v4()).unwrap();
    daemon.spawn_turn(s2, text(), Uuid::new_v4()).unwrap();
    wait_until("both turns to be running", || {
        daemon.is_running(s1) && daemon.is_running(s2)
    })
    .await;

    // same session: refused while its own turn streams
    assert!(matches!(
        daemon.spawn_turn(s1, text(), Uuid::new_v4()),
        Err(DaemonError::AlreadyRunning)
    ));

    // interrupting one leaves the other streaming
    assert!(daemon.interrupt(s1));
    wait_until("the first turn to end", || !daemon.is_running(s1)).await;
    assert!(daemon.is_running(s2), "s2 must survive s1's interrupt");

    // and the interrupted session can take a fresh turn again
    let again = {
        let d = daemon.clone();
        tokio::spawn(async move {
            d.spawn_turn(
                s1,
                vec![ContentBlock::Text {
                    text: "again".into(),
                }],
                Uuid::new_v4(),
            )
        })
    };
    wait_until("the second turn to finish", || again.is_finished()).await;
    assert!(
        matches!(again.await.unwrap(), Ok(())),
        "re-spawn of an interrupted session must be accepted"
    );
    daemon.interrupt(s1);
    daemon.interrupt(s2);
}

/// A delegated child holds no `running` slot of its own — its turn is spawned
/// inside the turn that waits for it, not by `run_turn` — so `is_running`
/// answered `false` about a child three minutes into real work, and every
/// window that opened that child through the answer (the tab beside the chat,
/// the Subagents panel) painted a finished-looking transcript for a child
/// still writing. The slot has to make `is_running` true, hand over an `Idle`
/// on the CHILD's id, and release strictly before that `Idle`: the rule
/// `RunningGuard` states for the same reason — a window that re-reads on the
/// end signal must not catch the child it was just told about still working.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_running_child_is_known_and_released_before_its_idle() {
    let daemon = Daemon::new(Store::open_in_memory().unwrap());
    let (tx, rx) = mpsc::unbounded_channel::<BusEvent>();
    let mut rx = rx;
    let child = Uuid::new_v4();
    let runs = daemon.inner.lock().unwrap().child_runs.clone();
    let slot = runs.begin(child, &tx);
    assert!(
        daemon.is_running(child),
        "a child whose turn is in flight is running, slot or no slot"
    );
    assert!(
        rx.try_recv().is_err(),
        "a child that is still working announced an end"
    );

    // The ordering, measured from the receiving side instead of asserted about
    // the code: the first thing a window does on `Idle` is ask again.
    let watcher = {
        let d = daemon.clone();
        tokio::spawn(async move {
            let mut rx = rx;
            while let Some(ev) = rx.recv().await {
                if matches!(ev.payload, AgentEvent::Idle) {
                    assert_eq!(
                        ev.session_id, child,
                        "a child's Idle must ride the child's own id"
                    );
                    return d.is_running(child);
                }
            }
            panic!("the slot released without an Idle on the child's id");
        })
    };
    drop(slot);
    assert!(
        !watcher.await.unwrap(),
        "a window that re-read on Idle caught the child it had been told about still working"
    );
    assert!(!daemon.is_running(child), "nothing may be left claimed");
}
