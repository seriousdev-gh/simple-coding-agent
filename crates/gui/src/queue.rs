//! The channel to the window, and the tickets that keep heavy work off the pump.
//!
//! `ToUi` exists because a bare `Sender` was the bug: answers are written from
//! several places, and the closure that remembered to wake the window covered
//! only some of them — waking is the channel's business now, so a reply cannot
//! be sent without it. `Ticket` is the same lesson pointing the other way: an
//! operation that answers "no" partway through must still free what it guarded,
//! and `Drop` is the one place that cannot be skipped by an early return.

use uuid::Uuid;

use crate::app::UiMsg;

/// The channel to the window, with the nudge that comes with every message.
///
/// This type exists because a bare `Sender` was the bug. The worker's replies
/// are not written by its loop: `open_session`, `refresh_sessions`,
/// `measure_changes` and the forwarded bus events each hold the sender, and the
/// closure that remembered to wake the window covered only the branches that
/// used it. `SessionOpened` — the answer to a click on a session row — went out
/// un-nudged, so the person waited for the idle repaint tick (1500 ms) instead
/// of the ~26 ms the open costs. Waking is the channel's business now: a reply
/// cannot be written without it.
#[derive(Clone)]
pub struct ToUi(crossbeam_channel::Sender<UiMsg>);

impl ToUi {
    pub fn new(tx: crossbeam_channel::Sender<UiMsg>) -> Self {
        Self(tx)
    }

    /// Deliver one message, then ask the window to look at it. Both parts are
    /// best effort on purpose: a closed channel means the window is gone, and a
    /// nudge before the first frame has nothing to wake (`app::wake_ui`).
    pub fn send(&self, m: UiMsg) {
        let _ = self.0.send(m);
        crate::app::wake_ui();
    }
}

/// What a heavy operation hands back to the pump when it finishes off-loop.
///
/// The loop owns two things a task cannot reach: `active_sid` (a lagged bus
/// re-primes the session the window is showing) and the in-flight tickets. Both
/// used to be updated by the arm itself, which is one reason those arms ran
/// inline; the channel is what lets them move without losing the state.
#[derive(Debug)]
pub(crate) enum Done {
    /// A session was created off the pump and the window now shows this one.
    Active(Uuid),
    /// The operation key is free again: the same click may run.
    Release(String),
}

/// One heavy operation's ticket, held while it runs.
///
/// Several arms answer "no" partway through (`session not found`, `is not a git
/// worktree`), and a release written at the end of the body would then never
/// run: the operation would stay refused for the age of a stale ticket. Drop
/// cannot be skipped, so an early `return` cannot leak it either.
pub(crate) struct Ticket {
    key: String,
    done: tokio::sync::mpsc::UnboundedSender<Done>,
}

impl Drop for Ticket {
    fn drop(&mut self) {
        let _ = self.done.send(Done::Release(self.key.clone()));
    }
}

/// Run a heavy operation off the pump, holding its ticket until it ends.
///
/// The ticket is a required argument on purpose. An `async move` block captures
/// only the names it mentions, so a body that never spoke its ticket let it drop
/// the moment the command arm ended — the guard then protected nothing, and
/// nothing said so: two probes of one endpoint simply ran together (the pump test
/// is what caught it). A value that has to be passed cannot be left behind.
pub(crate) fn run_off_pump<F>(ticket: Ticket, fut: F)
where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    tokio::spawn(async move {
        let _ticket = ticket;
        fut.await;
    });
}

/// A ticket that was never registered. An operation that needs no guard (a
/// session created with no branch, so with no worktree) still runs by the same
/// road, and the road wants a ticket.
pub(crate) fn free_ticket(done: &tokio::sync::mpsc::UnboundedSender<Done>) -> Ticket {
    Ticket {
        key: String::new(),
        done: done.clone(),
    }
}

/// Take a ticket for `key`, or refuse while one is held.
///
/// The age test is the escape hatch, and it is deliberately a clock rather than a
/// lock: a task killed mid operation (the window closing, a panic in git) cannot
/// release, and a ticket nobody releases would put creating a worktree out of
/// reach for the rest of the process's life. Fifteen minutes is longer than any
/// `git worktree add` on a real repository and short enough that a lost ticket is
/// a bad quarter hour rather than a permanent refusal.
pub(crate) fn claim(
    busy: &mut std::collections::HashMap<String, std::time::Instant>,
    key: String,
    done: &tokio::sync::mpsc::UnboundedSender<Done>,
) -> Option<Ticket> {
    const STALE: std::time::Duration = std::time::Duration::from_secs(900);
    if let Some(t) = busy.get(&key)
        && t.elapsed() < STALE
    {
        return None;
    }
    busy.insert(key.clone(), std::time::Instant::now());
    Some(Ticket {
        key,
        done: done.clone(),
    })
}

#[cfg(test)]
mod tests;
