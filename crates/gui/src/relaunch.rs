//! The handover from one instance of this app to the next: who wanted the
//! restart, which session to reopen, and what the successor tells the reader
//! about what happened.
//!
//! The file is read AND deleted (`RelaunchPlan::consume`) because a notice that
//! survives the start it describes would reopen the same session on every later
//! launch. There is deliberately no free-text note from the dying instance: a
//! note the successor cannot check either gets trusted blind or gets audited for
//! a turn, and the transcript already holds everything it saw.

use uuid::Uuid;

use harness_core::daemon::Daemon;

/// Text the relaunched instance sends as its own first turn — and it is sent
/// only when the previous agent instance is the one that asked for the restart.
/// Nothing here orders the successor to audit the repo: the predecessor's tool
/// results are already in this transcript, and re-running them costs a turn for
/// the sake of doubting a fact the script printed.
pub(crate) const RELAUNCH_CONTINUE: &str = "[harness] GO_RUN_URSELF: the app was rebuilt and relaunched \
because the previous instance asked for it, and this session was reopened. Continue the task \
you were doing.";

/// Who wanted the restart — the field that decides whether a turn starts at
/// all. `User` is the default: a hand-written request (or an older handover
/// file with no such field) came from a person, and a person who restarts the
/// app is not asking the agent to do anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RelaunchActor {
    #[default]
    User,
    Agent,
}

/// Handover written by the `go_run_yourself` helper into the data dir
/// (`relaunch.json`) before it closes this app: build facts plus which session
/// to reopen, and who asked. There is deliberately no free-text note from the
/// dying instance: a note the successor cannot check either gets trusted blind
/// or gets audited for a turn, and the transcript of the session already holds
/// everything the predecessor saw.
/// Parsed from plain `serde_json::Value` on purpose: this crate has no
/// `serde` derive dependency, and the reader wants to be tolerant field by
/// field anyway (a hand-edited or half-written file must not eat the restart).
#[derive(Debug, Clone)]
pub struct RelaunchPlan {
    pub session_id: Uuid,
    pub prev_pid: Option<u32>,
    /// The binary the helper BUILT and copied into place — not the file this
    /// process is running from (that is `current_exe`, and the two differ: the
    /// build lands in `target/release`, the window starts from `run/`). The
    /// notice prints it under its own label; the mtime is what says which build.
    pub exe: Option<String>,
    pub exe_mtime: Option<String>,
    pub actor: RelaunchActor,
}

impl RelaunchPlan {
    pub fn path(dir: &std::path::Path) -> std::path::PathBuf {
        dir.join("relaunch.json")
    }

    /// Read and delete: the notice must appear exactly once, and a leftover
    /// file would keep reopening that session on every later start.
    pub fn consume(dir: &std::path::Path) -> Option<Self> {
        let path = Self::path(dir);
        let raw = std::fs::read_to_string(&path).ok()?;
        if let Err(e) = std::fs::remove_file(&path) {
            eprintln!("relaunch: could not remove {}: {e}", path.display());
        }
        Self::parse(&raw)
    }

    fn parse(raw: &str) -> Option<Self> {
        let v: serde_json::Value = serde_json::from_str(raw).ok()?;
        let session_id = Uuid::parse_str(v.get("session_id")?.as_str()?).ok()?;
        Some(Self {
            session_id,
            prev_pid: v.get("prev_pid").and_then(|s| s.as_u64()).map(|p| p as u32),
            exe: v.get("exe").and_then(|s| s.as_str()).map(str::to_string),
            exe_mtime: v
                .get("exe_mtime")
                .and_then(|s| s.as_str())
                .map(str::to_string),
            actor: match v.get("actor").and_then(|s| s.as_str()) {
                Some("agent") => RelaunchActor::Agent,
                _ => RelaunchActor::User,
            },
        })
    }

    /// The System message: durable (it lives in the transcript, so every later
    /// turn of this session can see it) and visible in the chat as a system row.
    /// It states what happened and stops there — no instructions, because there
    /// is nothing the successor has to establish that it does not already know.
    pub fn notice_text(&self) -> String {
        let mut s = String::from("harness relaunch (GO_RUN_URSELF).\n");
        if let Some(pid) = self.prev_pid {
            s.push_str(&format!(
                "- previous instance: pid {pid} (closed by the relauncher)\n"
            ));
        }
        let mut line = format!("- this instance: pid {}", std::process::id());
        // The path of THIS process, not the one the handover was written with:
        // the helper builds into `target/release` and starts the copy in `run/`,
        // so the plan's `exe` names a file this very line calls running.
        // Measured on a live relaunch: the row printed
        // `…\target\release\simple-coding-agent.exe`, while `Win32_Process` for
        // the same pid gave `…\run\simple-coding-agent.exe`.
        match std::env::current_exe() {
            Ok(cur) => line.push_str(&format!(", {}", cur.display())),
            Err(_) => line.push_str(", (path unknown)"),
        }
        if let Some(mt) = self.exe_mtime.as_deref() {
            line.push_str(&format!(", build {mt}"));
        }
        s.push_str(&line);
        s.push('\n');
        // What was BUILT stays in the notice, under its own label: the running
        // copy's mtime is the build's, because the install is a copy.
        if let Some(exe) = self.exe.as_deref() {
            s.push_str(&format!("- built at {exe}\n"));
        }
        s.push_str(&format!("- session {} was reopened\n", self.session_id));
        match self.actor {
            // Say what the automatic turn asked for, verbatim: it was queued
            // BEFORE the chat was opened, so (unlike a message typed in the
            // composer) it has no optimistic echo and would otherwise look like
            // the agent answering out of thin air.
            RelaunchActor::Agent => s.push_str(&format!(
                "- the previous instance asked for this restart itself; a turn was started with this prompt (not echoed as a user bubble):\n  {RELAUNCH_CONTINUE}\n"
            )),
            RelaunchActor::User => s.push_str(
                "- the restart was asked for by the user. Nothing was started and nothing needs checking; the agent waits for the next message.\n",
            ),
        }
        s
    }
}

#[cfg(test)]
mod tests;

/// The body of `<data>/running.json`: which sessions have a turn in flight, and
/// which session the window is showing. The helper reads the first to refuse a
/// restart that would abort somebody else's turn, and the second because a
/// double-click on the helper itself comes with no request file — the live window
/// is the only thing that knows what it has open.
fn running_body(pid: u32, turns: Vec<serde_json::Value>, open: Option<Uuid>) -> serde_json::Value {
    serde_json::json!({
        "pid": pid,
        "updated": chrono::Utc::now().to_rfc3339(),
        "turns": turns,
        "open": open.map(|s| s.to_string()),
    })
}

/// Publish which sessions have a turn in flight, for the restart helper.
///
/// `go_run_yourself` closes the whole window, so a turn running in ANOTHER
/// session dies with it — its work in progress is gone and its history ends with
/// an abort note. Only this process knows which sessions those are, so it says so
/// in `<data>/running.json`, and the helper refuses to restart when the file names
/// a busy session other than the one that asked: the author decides, instead of
/// finding out from a successor's transcript. Written at turn boundaries (the same
/// cadence as the lifecycle rows) and stamped with this process's pid, so a file
/// left by an instance that was killed is not read as the live one's state.
pub(crate) fn publish_running(daemon: &Daemon, open: Option<Uuid>) {
    if cfg!(test) {
        // A test binary must not speak for a live window. Measured the day this
        // was written: a `cargo test` run of this binary published an EMPTY busy
        // state into the real data dir while an instance was running — which reads
        // as "nothing is busy" and silences the refusal by a test run.
        return;
    }
    let turns: Vec<serde_json::Value> = daemon
        .running_sessions()
        .into_iter()
        .map(|sid| {
            let title = daemon
                .store()
                .get_session(sid)
                .ok()
                .flatten()
                .map(|s| s.title)
                .unwrap_or_else(|| "(unknown session)".into());
            serde_json::json!({ "id": sid.to_string(), "title": title })
        })
        .collect();
    let body = running_body(std::process::id(), turns, open).to_string();
    let path = harness_core::paths::data_dir().join("running.json");
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    // Best effort on purpose: if the write fails, the helper reads the previous
    // state, which is either still true or older — and refusing a restart on an
    // honest-but-old "busy" is the direction that cannot destroy work.
    let _ = std::fs::write(&path, body);
}
