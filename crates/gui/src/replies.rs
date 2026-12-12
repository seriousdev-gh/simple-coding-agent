//! The answers the window asks for, written outside the command loop.
//!
//! Each of these is what a click or a turn boundary owes the screen: the session
//! list, the provider list, the work list, a comparison of two revisions, and the
//! "nothing is running" that unlocks a composer left spinning. They live apart
//! from the pump because they may run in their own task — git and the daemon
//! decide how long one takes, and the pump has every other session's events
//! waiting behind it.

use std::sync::Arc;

use harness_core::agent::MIN_USABLE_WINDOW;
use harness_core::daemon::Daemon;
use harness_core::git;
use uuid::Uuid;

use crate::app::{self, UiMsg};
use crate::lifecycle;
use crate::queue::ToUi;
/// Tell the client when the daemon holds no turn for a session. The composer's
/// "busy" is optimistic - Send, and the steer that becomes a turn, lock it
/// before the worker has a turn to show - and the only thing that ever unlocks
/// it is `Idle`, which arrives exactly once per turn the daemon actually ran. So
/// a command that finds or leaves nothing running has to say so, or the spinner
/// of that session spins until the session is reopened.
pub(crate) fn unlock_if_idle(daemon: &Daemon, out: &ToUi, sid: uuid::Uuid) {
    if !daemon.is_running(sid) {
        out.send(UiMsg::NotRunning(sid));
    }
}

/// The context window a saved model entry may carry. Below the believable floor
/// the number is refused rather than fixed: it is what every session on that
/// entry budgets and folds against, so a field holding `1000` means a mistake in
/// the form - and a silently clamped window is a limit nobody typed.
pub(crate) fn believable_window(w: u64) -> Result<u64, String> {
    if w >= MIN_USABLE_WINDOW {
        Ok(w)
    } else {
        Err(format!(
            "context window must be at least {MIN_USABLE_WINDOW} tokens (a smaller number means the field, not the model)"
        ))
    }
}

/// The agent's work list as stored (`session_kv["todo"]`), parsed for the side
/// panel. A broken value reads as "no list", which is what the tool itself does.
/// What a finished worktree creation tells the user: the directory that was
/// really made, and how much uncommitted work came along — so "carry" is never
/// a checkbox whose effect has to be guessed at. A worktree that already was
/// there says so: nothing was made and nothing was carried.
pub(crate) fn worktree_toast(w: &harness_core::git::WorktreeCreated, moved: bool) -> String {
    if w.existing {
        return format!(
            "worktree {} already existed{}",
            w.path.display(),
            if moved { " · session moved in" } else { "" }
        );
    }
    format!(
        "worktree {} · carried {} tracked + {} untracked{}",
        w.path.display(),
        w.tracked,
        w.untracked,
        if moved { " · session moved in" } else { "" }
    )
}

pub(crate) fn todo_items(daemon: &Daemon, sid: Uuid) -> Vec<serde_json::Value> {
    daemon
        .store()
        .kv_get(sid, "todo")
        .ok()
        .flatten()
        .and_then(|s| serde_json::from_str::<Vec<serde_json::Value>>(&s).ok())
        .unwrap_or_default()
}

/// Answer one Changes ask: the choice become revisions, then the files of that
/// comparison. Both halves go out together, because a file list whose comparison
/// the panel cannot name is a list whose files cannot be opened honestly.
///
/// Runs in its own task (`UiCmd::Changes`), because git decides how long that
/// takes and the pump has every other session's events waiting behind it.
pub(crate) async fn measure_changes(
    daemon: &Daemon,
    out: &ToUi,
    sid: Uuid,
    target: harness_core::git::ChangesTarget,
) {
    // A git measurement that outlives a couple of seconds IS what a spinning panel
    // looks like from the chair. This runs in its own task, so the pump is not the
    // culprit; the fact goes to perf.log, which is what this app has instead of a
    // log subscriber.
    let t = std::time::Instant::now();
    let named = format!("{target:?}");
    let Some(s) = daemon.store().get_session(sid).ok().flatten() else {
        return;
    };
    let (cmp, detail) = match git::resolve_changes(&s.cwd, &target).await {
        Ok(v) => v,
        Err(e) => {
            note_slow(t, &named);
            out.send(UiMsg::ChangesFailed(format!("{e:#}")));
            return;
        }
    };
    match git::changes_files(&s.cwd, &cmp).await {
        // `pick` goes back with the answer: the panel tells an answer to its
        // current question from an answer to the one it asked a moment ago.
        Ok(files) => {
            out.send(UiMsg::Changes {
                sid,
                pick: target,
                cmp,
                files,
                detail,
            });
            note_slow(t, &named);
        }
        Err(e) => {
            note_slow(t, &named);
            out.send(UiMsg::ChangesFailed(format!("{e:#}")));
        }
    }
}

/// One line in perf.log when a Changes measurement ran long enough to be mistaken
/// for a hang, naming the comparison git was asked about.
fn note_slow(t: std::time::Instant, named: &str) {
    let ms = t.elapsed().as_millis();
    if ms > 2000 {
        lifecycle::perf(&format!("measure_changes {named} took {ms} ms"));
    }
}

pub(crate) fn refresh_sessions(daemon: &Daemon, out: &ToUi) {
    if let Ok(sessions) = daemon.store().list_sessions() {
        let rows: Vec<app::SessionRow> = sessions
            .into_iter()
            .map(|s| app::SessionRow {
                running: daemon.is_running(s.id),
                paused: daemon.is_paused(s.id),
                session: s,
            })
            .collect();
        out.send(UiMsg::Sessions(Arc::new(rows)));
    }
}

pub(crate) fn refresh_providers(daemon: &Daemon, out: &ToUi) {
    if let Ok(ps) = daemon.store().list_providers() {
        out.send(UiMsg::Providers(ps));
    }
}
