//! What the pump promises: a command that takes seconds must not be a reason
//! for every other session to stop answering. The measurements in `perf.log`
//! named the commands that used to break this (a probe at 2 379 ms, a provider
//! check at 2 468 ms, `git worktree add` at 869 ms); these tests hold the
//! property, not the numbers.

use crate::queue::*;
use crate::*;
use harness_core::store::Store;
use std::time::{Duration, Instant};

/// A server that accepts the connection and never answers: the probe then
/// costs its whole metadata timeout (3 s in `ProviderClient::new`), which is
/// exactly the case the measurements were about.
fn silent_endpoint() -> (String, std::net::TcpListener) {
    let l = std::net::TcpListener::bind("127.0.0.1:0").expect("loopback");
    let addr = l.local_addr().expect("addr");
    (format!("http://{addr}/v1"), l)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stalled_probe_leaves_the_pump_serving_everything_else() {
    let (url, listener) = silent_endpoint();
    // Hold every connection open and say nothing back.
    std::thread::spawn(move || {
        let _held: Vec<_> = listener.incoming().filter_map(|c| c.ok()).collect();
    });

    let daemon = Daemon::new(Store::open_in_memory().unwrap());
    let (cmd_tx, cmd_rx) = tokio::sync::mpsc::unbounded_channel::<UiCmd>();
    let (msg_tx, msg_rx) = crossbeam_channel::unbounded::<UiMsg>();
    let jh = tokio::spawn(worker(daemon.clone(), cmd_rx, ToUi::new(msg_tx)));
    // Let the startup flush (Sessions / Providers / EditMode) settle first.
    tokio::time::sleep(Duration::from_millis(50)).await;
    while msg_rx.try_recv().is_ok() {}

    cmd_tx
        .send(UiCmd::ProbeModels {
            base_url: url.clone(),
            api_key: None,
        })
        .unwrap();
    // A second probe of the SAME endpoint while the first is out: the button
    // stays on screen, so clicking twice is something people do. The ticket
    // refuses it, which the last assertion of this test is about.
    cmd_tx
        .send(UiCmd::ProbeModels {
            base_url: url.clone(),
            api_key: None,
        })
        .unwrap();
    // Give the tasks time to be inside their requests before asking anything
    // else — the whole test is about a click that lands DURING a stall.
    tokio::time::sleep(Duration::from_millis(150)).await;

    // A click on another session, while the probes are stuck: searching is a
    // store read and must come back now, not after somebody else's timeout.
    let t = Instant::now();
    cmd_tx.send(UiCmd::SearchSessions("q".into())).unwrap();
    loop {
        let m = msg_rx
            .recv_timeout(Duration::from_millis(800))
            .expect("nothing answered while a probe was stalled");
        if matches!(m, UiMsg::SessionHits { .. }) {
            break;
        }
    }
    let waited = t.elapsed();
    assert!(
        waited < Duration::from_millis(800),
        "an unrelated command waited {waited:?} behind a stalled probe"
    );

    // The probe still answers, once, and the answer says it failed: `why` is
    // what lets the form stop showing its spinner instead of waiting forever.
    let answer = loop {
        match msg_rx.recv_timeout(Duration::from_secs(8)) {
            Ok(UiMsg::Probed {
                base_url,
                models,
                why,
            }) => break (base_url, models, why),
            Ok(_) => continue,
            Err(e) => panic!("the probe never answered: {e}"),
        }
    };
    assert_eq!(answer.0, url, "the answer must name its endpoint");
    assert!(answer.1.is_empty(), "a timed out probe has no models");
    assert!(answer.2.is_some(), "a refused probe must say why");

    // One answer to two clicks: the duplicate was refused, not queued. A
    // queued one would answer within milliseconds of this one, so a short
    // drain is enough to catch it.
    let late: Vec<UiMsg> = (0..60)
        .filter_map(|_| msg_rx.recv_timeout(Duration::from_millis(25)).ok())
        .filter(|m| matches!(m, UiMsg::Probed { .. }))
        .collect();
    assert!(
        late.is_empty(),
        "the duplicate probe answered anyway: {late:?}"
    );
    jh.abort();
}

/// The ticket is what lets a heavy command run off the pump without two runs
/// colliding (`git worktree remove` twice over one directory, two probes of one
/// endpoint). The pump keeps the entry and frees it on the `Release` message,
/// which the `Ticket` sends when the task ends — including when the arm answers
/// "no" partway through.
#[test]
fn a_ticket_refuses_its_operation_while_held_and_frees_it_on_drop() {
    let (done_tx, mut done_rx) = tokio::sync::mpsc::unbounded_channel::<Done>();
    let mut busy = std::collections::HashMap::new();

    let held =
        claim(&mut busy, "archive:s1".into(), &done_tx).expect("the first run takes the ticket");
    assert!(
        claim(&mut busy, "archive:s1".into(), &done_tx).is_none(),
        "a second archive of one session ran while the first was still working"
    );
    // Another session is another operation, so its run is not refused.
    let other = claim(&mut busy, "archive:s2".into(), &done_tx);
    assert!(other.is_some(), "a different session was refused");

    // The task ends — any way it ends, an early refusal included.
    drop(held);
    drop(other);
    match done_rx.try_recv() {
        Ok(Done::Release(key)) => assert_eq!(key, "archive:s1"),
        other => panic!("the pump was not told the operation ended: {other:?}"),
    }
    // The pump applying that message is what frees the operation again.
    busy.remove("archive:s1");
    assert!(
        claim(&mut busy, "archive:s1".into(), &done_tx).is_some(),
        "the operation stayed refused after its task ended"
    );
}
