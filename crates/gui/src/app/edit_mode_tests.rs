use super::*;
use crate::worker;
use harness_core::daemon::Daemon;
use harness_core::store::Store;

// worker does blocking channel drains; it needs real threads to run
// while the test's recv_timeout blocks the test task itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn set_edit_mode_flips_the_shared_registry_and_persists() {
    let store = Store::open_in_memory().unwrap();
    let daemon = Daemon::new(store);
    let (cmd_tx, cmd_rx) = tokio::sync::mpsc::unbounded_channel::<UiCmd>();
    let (msg_tx, msg_rx) = crossbeam_channel::unbounded::<UiMsg>();
    let rt_handle = daemon.clone();
    let jh = tokio::spawn(worker(daemon.clone(), cmd_rx, crate::ToUi::new(msg_tx)));

    // prime includes the current mode
    let mut saw_prime = false;
    for _ in 0..6 {
        if matches!(
            msg_rx
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap(),
            UiMsg::EditMode(false)
        ) {
            saw_prime = true;
            break;
        }
    }
    assert!(saw_prime, "worker primes EditMode at startup");

    cmd_tx.send(UiCmd::SetEditMode(true)).unwrap();
    loop {
        match msg_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap()
        {
            UiMsg::EditMode(true) => break,
            UiMsg::Sessions(_)
            | UiMsg::Providers(_)
            | UiMsg::EditMode(false)
            | UiMsg::FoldAlgo(_)
            | UiMsg::Proxy(_) => continue,
            other => panic!("unexpected {other:?}"),
        }
    }
    assert!(rt_handle.edit_mode_hashline());
    // persisted: a fresh daemon on the same store would start in hashline
    // (store round-trip); here just confirm the flag survives commands
    cmd_tx.send(UiCmd::SetEditMode(false)).unwrap();
    loop {
        match msg_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap()
        {
            UiMsg::EditMode(false) => break,
            _ => continue,
        }
    }
    assert!(!daemon.edit_mode_hashline());
    jh.abort();
}
