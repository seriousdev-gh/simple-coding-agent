//! Crash forensics for an app that restarts itself.
//!
//! A Rust panic leaves nothing in the Windows event log — only hard faults get
//! an "Application Error" entry there. Two instances of this app have already
//! ended without one: one died while `dwm.exe` was taking the GPU with it (the
//! wgpu device goes with the compositor), one was stopped hard by the
//! relauncher. So the process brackets itself in its own data dir:
//!
//! ```text
//! 2026-11-26 12:38:48  pid=9088  start    build=2026-11-26 12:27:45
//! 2026-11-26 12:39:34  pid=9088  panic    thread=main at ...: Device lost
//!     <backtrace, indented>
//! ```
//!
//! A `start` with no `exit`/`abort` after it means the last instance did not
//! end on its own — the first thing to look at next time the window vanishes.

use std::io::Write;
use std::path::{Path, PathBuf};

/// File name inside the data dir.
pub const FILE: &str = "lifecycle.log";

/// Crash detail file, next to the log.
///
/// The backtrace lives in `lifecycle.log`, which is append-only and full of
/// routine `start`/`exit` lines: a one-file artifact for a single crash is
/// worth more while the window is gone and someone wants to read the cause on
/// the spot. It is deleted by the next instance that starts cleanly — a stale
/// backtrace of a long-fixed crash is worse than none, because it gets read as
/// the cause of whatever happened last.
pub const CRASH_FILE: &str = "SCA_CRASH_LOG.md";

/// File name of the perf record inside the data dir.
pub const PERF_FILE: &str = "perf.log";

/// One measured slowness, appended to `perf.log`.
///
/// A click that took the eye's while cannot be reproduced on demand, and a
/// feeling about it is not evidence — so the app writes the number it actually
/// observed, with what it knew at the time. Kept separate from `Lifecycle::line`
/// because these lines accumulate and would bury the starts and panics that
/// file is read for. Best effort: a failed log must never cost a frame.
pub fn perf(detail: &str) {
    // Two threads measure and write (the UI thread and the drain), and an
    // unsynchronized append interleaved them mid-line — a garbled line is a
    // line nobody can forensicate later. One lock around the whole write.
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let path = harness_core::paths::data_dir().join(PERF_FILE);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let at = chrono::Local::now().format("%Y-%m-%d %H:%M:%S");
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        let _ = writeln!(f, "{at}  pid={}  {detail}", std::process::id());
    }
}

#[derive(Debug, Clone)]
pub struct Lifecycle {
    path: PathBuf,
    crash_path: PathBuf,
}

/// How a process ended, as the next instance reads it back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ending {
    /// The event loop returned: the window was closed by hand.
    Clean,
    /// A panic was logged for it, or the hook itself is what fired.
    Panic,
    /// No verdict was recorded: killed by `Stop-Process`, a power loss, or a
    /// host that died (the driver reset of 2026-11-26 looked just like this
    /// from the other side).
    Abrupt,
}

/// A dead instance, reconstructed from the log's last open entry.
#[derive(Debug, Clone)]
pub struct Dead {
    pub pid: u32,
    pub at: String,
    pub how: Ending,
    /// The panic message, when the log holds one.
    pub detail: String,
}

impl Dead {
    fn summarize(&self) -> String {
        let at = if self.at.is_empty() {
            "?".to_string()
        } else {
            self.at.clone()
        };
        match self.how {
            Ending::Panic if !self.detail.is_empty() => {
                format!("pid {} panicked at {at}: {}", self.pid, self.detail)
            }
            Ending::Panic => format!("pid {} panicked at {at}", self.pid),
            Ending::Abrupt if self.at.is_empty() => {
                format!("pid {} left no entry at all: killed from outside", self.pid)
            }
            Ending::Abrupt => {
                // An `abort` line carries the reason the process could name
                // (the relauncher's forced exit); an open bracket names
                // nothing, and that difference is worth showing.
                let why = if self.detail.is_empty() {
                    "killed from outside".to_string()
                } else {
                    format!("it reported: {}", self.detail)
                };
                format!(
                    "pid {pid} was running at {at} and never reported a clean exit: {why}",
                    pid = self.pid,
                    at = self.at
                )
            }
            Ending::Clean => format!("pid {} exited cleanly at {at}", self.pid),
        }
    }
}

impl Lifecycle {
    pub fn open(data_dir: &Path) -> Self {
        let path = data_dir.join(FILE);
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        Self {
            path,
            crash_path: data_dir.join(CRASH_FILE),
        }
    }

    /// Path of the crash detail file.
    pub fn crash_path(&self) -> &Path {
        &self.crash_path
    }

    /// Write the crash artifact: headline first, then the raw payload.
    ///
    /// Best effort, and deliberately a *separate* write from `line()`: during a
    /// panic the process may die between the two, and a standalone file is the
    /// one that gets read.
    pub fn write_crash_log(&self, headline: &str, body: &str) {
        let at = chrono::Local::now().format("%Y-%m-%d %H:%M:%S");
        let text = format!(
            "# SCA crash report\n\n{headline}\n\nTime: {at}\nPID: {}\n\n```\n{body}\n```\n",
            std::process::id()
        );
        let _ = std::fs::write(&self.crash_path, text);
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// One tab-separated event line; `detail` may be multi-line (backtraces are
    /// indented so the log stays greppable by its first field).
    pub fn line(&self, kind: &str, detail: &str) {
        let at = chrono::Local::now().format("%Y-%m-%d %H:%M:%S");
        let body = detail.replace('\n', "\n    ");
        let mut text = format!("{at}  pid={}  {kind}\t{body}\n", std::process::id());
        if !text.ends_with('\n') {
            text.push('\n');
        }
        // Append-only, best effort: a logging failure must never take the app
        // down, and during a panic the disk may genuinely be gone.
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
        {
            let _ = f.write_all(text.as_bytes());
        }
    }

    pub fn start(&self, build: &str) {
        self.line("start", &format!("build={build}"));
    }

    /// The event loop returned: the user closed the window (or `--open` ended).
    pub fn exit(&self) {
        self.line("exit", "clean");
    }

    /// A death the process could describe but not prevent: the relauncher's
    /// forced exit ends here (see `main.rs`).
    pub fn abort(&self, why: &str) {
        self.line("abort", why);
        self.write_crash_log(&format!("forced exit: {why}"), why);
    }

    /// Route panics (any thread) into the log, keeping the default stderr hook.
    ///
    /// This is the only trace a lost GPU device leaves: the panic happens inside
    /// the wgpu/winit callbacks, the window is already gone, and stderr of a
    /// GUI-started process is read by nobody.
    pub fn install_panic_hook(&self) {
        let log = self.clone();
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let payload = info.payload();
            let msg = payload
                .downcast_ref::<&str>()
                .map(|s| (*s).to_string())
                .or_else(|| payload.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "<non-string panic payload>".to_string());
            let loc = info
                .location()
                .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
                .unwrap_or_else(|| "?".to_string());
            let thread = std::thread::current()
                .name()
                .unwrap_or("<anonymous>")
                .to_string();
            log.line("panic", &format!("thread={thread} at {loc}: {msg}"));
            // Forced: RUST_BACKTRACE is unset for a process started by WMI.
            let bt = format!("{}", std::backtrace::Backtrace::force_capture());
            log.line("backtrace", &bt);
            // The same detail where someone can open it without grepping.
            log.write_crash_log(
                &format!("panic in thread `{thread}` at {loc}: {msg}"),
                &format!("{msg}\n\n{bt}"),
            );
            prev(info);
        }));
    }

    /// The previous instance, seen from this one: the newest entry that never
    /// reported a clean exit. `None` when the log is clean (or absent, e.g. a
    /// first run).
    ///
    /// Read at startup, before this instance writes its own `start`.
    pub fn dead(&self) -> Option<Dead> {
        let last = self.last_entry()?;
        (last.how != Ending::Clean).then_some(last)
    }

    /// The last event the log holds, and the process it belongs to — clean or
    /// not. `start` opens a bracket, `panic`/`abort`/`exit` describe the end;
    /// a bracket left open reads as an outside kill (a hard `Stop-Process`, a
    /// reboot, a host that died: the driver reset of 2026-11-26 looked exactly
    /// like this from the other side).
    pub fn last_entry(&self) -> Option<Dead> {
        let text = std::fs::read_to_string(&self.path).ok()?;
        let mut cur: Option<Dead> = None;
        for line in text.lines() {
            // one event per head line: 2026-11-26 12:38:48  pid=9088  start<TAB>detail
            let at = line.split("  pid=").next().unwrap_or("").trim().to_string();
            let kind = line
                .split('\t')
                .next()
                .unwrap_or("")
                .split("  ")
                .nth(2)
                .unwrap_or("")
                .trim()
                .to_string();
            let pid = line
                .split("pid=")
                .nth(1)
                .and_then(|s| s.split(|c: char| !c.is_ascii_digit()).next())
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
            match kind.as_str() {
                "start" => {
                    cur = Some(Dead {
                        pid,
                        at,
                        how: Ending::Abrupt,
                        detail: String::new(),
                    })
                }
                "panic" => {
                    if let Some(c) = cur.as_mut() {
                        c.how = Ending::Panic;
                        // everything after the pid field: thread=.. at file:line: msg
                        c.detail = line
                            .split("pid=")
                            .nth(1)
                            .and_then(|s| s.split("  ").nth(1))
                            .unwrap_or("")
                            .trim()
                            .to_string();
                    }
                }
                "abort" => {
                    if let Some(c) = cur.as_mut() {
                        c.how = Ending::Abrupt;
                        c.at = at;
                        c.detail = line.split('\t').nth(1).unwrap_or("").trim().to_string();
                    }
                }
                "exit" => {
                    if let Some(c) = cur.as_mut() {
                        c.how = Ending::Clean;
                        c.at = at;
                    }
                }
                _ => {}
            }
        }
        cur
    }

    /// One-line summary of the previous instance's death, for a toast at
    /// startup: `None` when there is nothing to report.
    pub fn crash_notice(&self) -> Option<String> {
        self.dead().map(|d| d.summarize())
    }

    /// Keep the log honest about how this instance ends, and decide what
    /// happens to the crash artifact.
    ///
    /// A clean exit deletes `SCA_CRASH_LOG.md`: a backtrace of a long-fixed
    /// crash gets read as the cause of whatever happened last. An abnormal end
    /// keeps the file for whoever looks next, and writes the verdict so the
    /// next start can tell "closed by hand" from "killed".
    pub fn finish(&self, how: Option<Ending>) {
        match how {
            Some(Ending::Clean) => {
                self.exit();
                let _ = std::fs::remove_file(&self.crash_path);
            }
            Some(other) => self.line("abort", &format!("end of process: {other:?}")),
            // Still running: a later drop means the loop was left unannounced.
            None => self.line("abort", "event loop left without a verdict"),
        }
    }
}

#[cfg(test)]
mod tests;
