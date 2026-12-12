//! The fold-algorithm switch, end to end through the worker: what the settings
//! combo sends, what the daemon writes, and what comes back to paint.

use super::*;
use crate::worker;
use harness_core::compact::FoldAlgo;
use harness_core::daemon::Daemon;
use harness_core::store::Store;

/// The next fold-algorithm answer on the bus, whatever else arrives first.
fn next_algo(msg_rx: &crossbeam_channel::Receiver<UiMsg>) -> FoldAlgo {
    loop {
        match msg_rx.recv_timeout(std::time::Duration::from_secs(10)) {
            Ok(UiMsg::FoldAlgo(algo)) => return algo,
            Ok(_) => continue,
            Err(e) => panic!("no fold algorithm came back on the bus: {e}"),
        }
    }
}

// The worker does its blocking channel drains on its own thread, so a test that
// waits on the bus needs real threads to run it while this one waits.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_fold_choice_round_trips_through_the_worker() {
    let daemon = Daemon::new(Store::open_in_memory().unwrap());
    let (cmd_tx, cmd_rx) = tokio::sync::mpsc::unbounded_channel::<UiCmd>();
    let (msg_tx, msg_rx) = crossbeam_channel::unbounded::<UiMsg>();
    let jh = tokio::spawn(worker(daemon.clone(), cmd_rx, crate::ToUi::new(msg_tx)));

    // The pump primes the current choice at startup.
    assert_eq!(
        next_algo(&msg_rx),
        FoldAlgo::Llm,
        "unset means the model writes the summary"
    );

    cmd_tx.send(UiCmd::SetFoldAlgo(FoldAlgo::Digest)).unwrap();
    assert_eq!(next_algo(&msg_rx), FoldAlgo::Digest);
    assert_eq!(daemon.fold_algo(), FoldAlgo::Digest);

    cmd_tx.send(UiCmd::SetFoldAlgo(FoldAlgo::Llm)).unwrap();
    assert_eq!(next_algo(&msg_rx), FoldAlgo::Llm);
    assert_eq!(daemon.fold_algo(), FoldAlgo::Llm);
    jh.abort();
}
