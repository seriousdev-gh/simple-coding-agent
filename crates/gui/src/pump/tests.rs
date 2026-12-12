//! The remembered view has to survive the one thing that matters: written by
//! a command, read back out of the database as the session is opened. The
//! window-side behaviour is `app::tests`; this is the round trip through the
//! pump and the store.

use crate::pump::*;
use harness_core::store::Store;
use harness_core::{Provider, Session, Usage};
use std::time::Duration;

fn session_in(daemon: &Daemon) -> Session {
    let now = chrono::Utc::now();
    let p = Provider {
        context_window: 128_000,
        id: Uuid::new_v4(),
        name: "p".into(),
        base_url: "http://127.0.0.1:1/v1".into(),
        api_key: None,
        model: "m".into(),
        is_default: true,
        created_at: now,
    };
    daemon.store().add_provider(&p).unwrap();
    let s = Session {
        id: Uuid::new_v4(),
        title: "t".into(),
        cwd: ".".into(),
        provider_id: p.id,
        model: "m".into(),
        created_at: now,
        updated_at: now,
        last_activity_at: now,
        baseline_commit: None,
        archived: false,
        total_usage: Usage::default(),
    };
    daemon.store().create_session(&s).unwrap();
    s
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_saved_view_comes_back_with_the_session() {
    let daemon = Daemon::new(Store::open_in_memory().unwrap());
    let s = session_in(&daemon);

    let (cmd_tx, cmd_rx) = tokio::sync::mpsc::unbounded_channel::<UiCmd>();
    let (msg_tx, msg_rx) = crossbeam_channel::unbounded::<UiMsg>();
    tokio::spawn(worker(daemon.clone(), cmd_rx, ToUi::new(msg_tx)));
    tokio::time::sleep(Duration::from_millis(50)).await;
    while msg_rx.try_recv().is_ok() {}

    let view = app::ViewState {
        tabs: vec![
            app::TabSpec::Chat,
            app::TabSpec::File {
                path: "ISSUES.md".into(),
            },
            app::TabSpec::Changes {
                path: "crates/core/src/git.rs".into(),
                cmp: harness_core::git::Comparison::Refs {
                    from: "main".into(),
                    to: "HEAD".into(),
                },
            },
        ],
        active: 2,
        side: app::SideTab::Changes,
        expanded: vec!["crates/core".into()],
        pick: harness_core::git::ChangesTarget::Base {
            base: "main".into(),
        },
    };
    cmd_tx
        .send(UiCmd::SaveView {
            sid: s.id,
            view: view.clone(),
        })
        .unwrap();

    // The write is one upsert the pump takes inline; wait for the row rather
    // than for a fixed sleep, then ask for the session the way a click does.
    let mut on_disk = None;
    for _ in 0..100 {
        if let Some(raw) = daemon.store().kv_get(s.id, app::VIEW_KEY).unwrap() {
            on_disk = Some(raw);
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(on_disk.is_some(), "the view never reached the database");

    cmd_tx
        .send(UiCmd::OpenSession {
            sid: s.id,
            clicked: None,
        })
        .unwrap();
    let mut opened = false;
    let mut restored = None;
    for _ in 0..200 {
        match msg_rx.try_recv() {
            Ok(UiMsg::SessionOpened(init)) => opened = init.session.id == s.id,
            Ok(UiMsg::ViewRestore { sid, view }) => restored = Some((sid, view)),
            Ok(_) => {}
            Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
        }
        if opened && restored.is_some() {
            break;
        }
    }
    assert!(opened, "the session never opened");
    let (sid, got) = restored.expect("the remembered view never came back");
    assert_eq!(sid, s.id, "another session's view was handed over");
    assert_eq!(got, view, "the view came back changed");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn opening_a_session_stamps_no_view_of_the_workers_own() {
    // The worker READS this row and never writes it: only a `SaveView` from the
    // window puts one there. A session that was opened and looked at would
    // otherwise grow a row per open, and the store would fill with views of
    // sessions nobody arranged.
    let daemon = Daemon::new(Store::open_in_memory().unwrap());
    let s = session_in(&daemon);
    let (cmd_tx, cmd_rx) = tokio::sync::mpsc::unbounded_channel::<UiCmd>();
    let (msg_tx, msg_rx) = crossbeam_channel::unbounded::<UiMsg>();
    tokio::spawn(worker(daemon.clone(), cmd_rx, ToUi::new(msg_tx)));
    tokio::time::sleep(Duration::from_millis(50)).await;
    while msg_rx.try_recv().is_ok() {}

    cmd_tx
        .send(UiCmd::OpenSession {
            sid: s.id,
            clicked: None,
        })
        .unwrap();
    for _ in 0..100 {
        if msg_rx
            .try_recv()
            .map(|m| matches!(m, UiMsg::SessionOpened(_)))
            .unwrap_or(false)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    cmd_tx.send(UiCmd::RefreshSessions).unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        daemon
            .store()
            .kv_get(s.id, app::VIEW_KEY)
            .unwrap()
            .is_none(),
        "opening a session wrote a view nobody changed"
    );
}

#[test]
fn each_theme_gets_its_own_highlighter() {
    // One highlighter for the process was the "variables are invisible" bug of
    // 2026-12-04: the first theme seen won, and the light palette's own
    // foreground is `#333` — 1.4:1 on this app's dark page (measured in a
    // screenshot of the live window). A slot per theme means the palette a reply
    // was painted with is the palette the request asked for.
    let hl: Highlighters = std::sync::Arc::new(std::sync::Mutex::new([None, None]));
    let dark = highlighter(&hl, true);
    let light = highlighter(&hl, false);
    assert!(
        !std::sync::Arc::ptr_eq(&dark, &light),
        "both themes came back from one load, so one of them is the wrong palette"
    );
    assert!(
        std::sync::Arc::ptr_eq(&dark, &highlighter(&hl, true)),
        "a theme was loaded twice — a cold syntect load per file open"
    );
    assert!(
        std::sync::Arc::ptr_eq(&light, &highlighter(&hl, false)),
        "and the same for the light one"
    );
    // Asking the other way round must not have disturbed either slot.
    assert!(std::sync::Arc::ptr_eq(&dark, &highlighter(&hl, true)));
}
