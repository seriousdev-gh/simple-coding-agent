use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

use super::{Tool, ToolCtx, ToolResult, arg_bool, arg_opt_u64, arg_str};
use crate::jobs::{JobRegistry, NEVER_POLL, Ring};
use crate::proc::NoWindow;

const DEFAULT_TIMEOUT_SECS: u64 = 300;
const MAX_TIMEOUT_SECS: u64 = 3600;
/// The ceiling on a DETACHED command's own deadline. Higher than the
/// foreground one on purpose: a command nobody is watching is exactly the kind
/// that legitimately runs for an hour (`cargo build` on a cold target dir),
/// and the harness is not the place to decide that its author meant 3600s.
const MAX_BACKGROUND_SECS: u64 = 4 * 3600;

/// How long a foreground call is waited for before it is handed to the job
/// registry instead of being waited out to its deadline. oh-my-pi's number and
/// its reasoning (`packages/coding-agent/src/async/auto-background.ts`,
/// `DEFAULT_AUTO_BACKGROUND_THRESHOLD_MS = 60_000`): the call the agent sits
/// behind is the call where other work could have happened.
const AUTO_BACKGROUND_SECS: u64 = 60;

/// When a foreground call stops being waited on and becomes a job, or `None`
/// for "wait it out and kill it at its deadline, as always".
///
/// Only a call whose own deadline is PAST the threshold is promoted. A command
/// asked for ten seconds of patience is a command expected to fail fast, and
/// turning its overrun into a job nobody kills is worse than the kill this call
/// would have done. oh-my-pi bounds the wait by `timeout - 1s` for the opposite
/// reason — its job owns the deadline, so resolving inline beats backgrounding
/// a second before the job dies — and here the promotion happens while budget
/// is still left, so that question does not arise.
fn auto_background_after(timeout_secs: u64) -> Option<u64> {
    (timeout_secs > AUTO_BACKGROUND_SECS).then_some(AUTO_BACKGROUND_SECS)
}

/// Resolve the shell command line, mirroring oh-my-pi's `resolveWindowsShell`
/// (packages/utils/src/procmgr.ts): on Windows, Git-for-Windows install roots
/// first, then PATH bash/sh skipping the WSL launchers, then ComSpec; on unix,
/// bash then sh.
fn shell_command(command: &str) -> (String, Vec<String>) {
    #[cfg(windows)]
    {
        if let Some(prog) = windows_shell() {
            return shell_args(&prog, command);
        }
    }
    if let Some(p) = which("bash") {
        return shell_args(&p, command);
    }
    if let Some(p) = which("sh") {
        return shell_args(&p, command);
    }
    #[cfg(windows)]
    return (
        "cmd".to_string(),
        vec!["/C".to_string(), command.to_string()],
    );
    #[cfg(not(windows))]
    return (
        "sh".to_string(),
        vec!["-lc".to_string(), command.to_string()],
    );
}

/// The program and argv that run `command`: cmd.exe takes `/C`, everything
/// else a login-less `-lc`.
fn shell_args(prog: &std::path::Path, command: &str) -> (String, Vec<String>) {
    let is_cmd = prog
        .file_name()
        .map(|n| n.to_string_lossy().eq_ignore_ascii_case("cmd.exe"))
        .unwrap_or(false);
    (
        prog.display().to_string(),
        vec![
            if is_cmd {
                "/C".to_string()
            } else {
                "-lc".to_string()
            },
            command.to_string(),
        ],
    )
}

/// Windows shell discovery, in oh-my-pi's order: explicit Git-for-Windows
/// install roots (PATH lookup alone misses scoop, which shims sh.exe but never
/// bash.exe), then PATH bash.exe, then PATH sh.exe preferring a sibling
/// bash.exe, then ComSpec.
#[cfg(windows)]
fn windows_shell() -> Option<std::path::PathBuf> {
    let root = |key: &str| std::env::var_os(key).map(std::path::PathBuf::from);
    let git_roots = [
        root("ProgramFiles").map(|r| r.join("Git")),
        root("ProgramFiles(x86)").map(|r| r.join("Git")),
        root("LOCALAPPDATA").map(|r| r.join("Programs").join("Git")),
        root("GIT_INSTALL_ROOT"),
        root("SCOOP").map(|r| r.join("apps").join("git").join("current")),
        root("USERPROFILE").map(|r| r.join("scoop").join("apps").join("git").join("current")),
    ];
    for git in git_roots.into_iter().flatten() {
        let candidate = git.join("bin").join("bash.exe");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    if let Some(bash) = which("bash") {
        return Some(bash);
    }
    if let Some(sh) = which("sh") {
        let sibling = sh.parent()?.join("bash.exe");
        return Some(if sibling.is_file() { sibling } else { sh });
    }
    root("ComSpec").filter(|p| p.is_file())
}

fn which(bin: &str) -> Option<std::path::PathBuf> {
    std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths).find_map(|dir| {
            let full = dir.join(if cfg!(windows) {
                format!("{bin}.exe")
            } else {
                bin.to_string()
            });
            (full.is_file() && !is_wsl_launcher(&full)).then_some(full)
        })
    })
}

/// The two System32-era WSL launchers: the app-execution alias is a stub
/// launcher, not a binary, and `System32\bash.exe` starts WSL2 outright.
/// `/mnt/c` paths while every other tool (read/write/edit/git) uses native
/// `C:\` paths and cargo/rustc are Windows builds (oh-my-pi skips these for
/// the same reason, procmgr.ts). Windows-only — hence the `#[cfg]`, whose loss
/// broke the Linux build (E0428 against the unix stub below).
#[cfg(windows)]
fn is_wsl_launcher(path: &std::path::Path) -> bool {
    let lower = path.display().to_string().to_lowercase();
    lower.contains("\\windowsapps\\") || lower.contains("\\system32\\")
}

#[cfg(not(windows))]
fn is_wsl_launcher(_path: &std::path::Path) -> bool {
    false
}

pub struct BashTool;

impl Tool for BashTool {
    fn name(&self) -> &'static str {
        "bash"
    }
    fn description(&self) -> String {
        "Run a shell command in the session working directory and return combined \
         stdout+stderr plus the exit code. Long-running commands are killed on \
         timeout (default 300s, max 3600s).\n\n\
         A command still running after 60s is NOT killed: it is handed to the job \
         registry that `background: true` uses, this call answers with everything \
         it printed so far, and its ending is announced here when it exits. Do not \
         run it again — read `jobs` for the list, the wait and the kill.\n\n\
         `background: true` starts the same command detached and answers at once \
         with a job id (`bg_1`): the command keeps running while you work on \
         something else, and its ending is delivered here as a notice when it \
         exits — and if your turn has already ended by then, the notice wakes \
         you with it, so you can continue. Use it for the command you would \
         otherwise wait on while other work is possible — a build, a test \
         suite, a long install — and read `jobs` for the list, the wait and the kill."
            .to_string()
    }
    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "command": { "type": "string", "description": "Shell command line to execute" },
                "timeout": { "type": "integer", "description": "Timeout in seconds (default 300, max 3600). For a background job it is instead an optional deadline: absent or 0 means it is never killed by the clock, and the max there is 14400" },
                "background": { "type": "boolean", "description": "Start it as a background job and answer immediately with the job id instead of waiting for it" }
            },
            "required": ["command"]
        })
    }
    fn execute(&self, args: &Value, ctx: &ToolCtx) -> ToolResult {
        let command = match arg_str(args, "command") {
            Ok(s) => s,
            Err(e) => return ToolResult::err(e),
        };
        // `background` is decided BEFORE the timeout is resolved, because the word
        // means two different things either side of it: a foreground call always
        // has a deadline, while a detached one has none unless it is given one.
        // `timeout: 0` is how the model says "no limit" — and no limit is the
        // sane default for a command nobody is watching.
        if arg_bool(args, "background", false) {
            let deadline = match arg_opt_u64(args, "timeout") {
                Some(0) | None => None,
                Some(secs) => Some(Duration::from_secs(secs.clamp(1, MAX_BACKGROUND_SECS))),
            };
            return start_background(command, deadline, ctx);
        }
        let timeout = arg_opt_u64(args, "timeout")
            .unwrap_or(DEFAULT_TIMEOUT_SECS)
            .clamp(1, MAX_TIMEOUT_SECS);
        // Only a call whose own deadline is PAST the threshold is promoted, and
        // only when there is a registry to hand the command to. Without one it
        // is waited out, as every call was before this existed.
        let promote_at = ctx
            .jobs
            .as_ref()
            .and_then(|_| auto_background_after(timeout))
            .map(Duration::from_secs);
        run(command, timeout, promote_at, ctx)
    }
}

/// The foreground call: spawn, wait, answer with what the command printed.
///
/// `promote_at` is when the call stops waiting and hands the process to the job
/// registry instead ([`auto_background_after`]); `None` waits it out and kills
/// it at `timeout_secs`.
fn run(
    command: &str,
    timeout_secs: u64,
    promote_at: Option<Duration>,
    ctx: &ToolCtx,
) -> ToolResult {
    let (mut spawn, prog) = shell_spawn(command, &ctx.cwd);
    let mut child = match spawn.spawn() {
        Ok(c) => c,
        Err(e) => return ToolResult::err(format!("cannot spawn {prog}: {e}")),
    };

    // Bounded reader threads, writing into buffers that a promotion can hand to
    // the job as they are (see `Sink`).
    let out_sink = Arc::new(Sink::default());
    let err_sink = Arc::new(Sink::default());
    let out_handle = drain(child.stdout.take(), out_sink.clone());
    let err_handle = drain(child.stderr.take(), err_sink.clone());

    let start = std::time::Instant::now();
    let mut promote_at = promote_at;
    // The process lives in an `Option` only so that a promotion can move it into
    // the thread that ends its job; every other path finds it here.
    let mut child = Some(child);
    let status = loop {
        let tried = child
            .as_mut()
            .expect("a promotion returns from this call; nothing else empties it")
            .try_wait();
        match tried {
            Ok(Some(status)) => break status,
            Ok(None) => {
                let elapsed = start.elapsed();
                if promote_at.is_some_and(|at| elapsed > at) {
                    // The registry is asked BEFORE the process is taken out of
                    // the loop: a refusal must leave the call exactly as it was.
                    let pid = child.as_ref().expect("as above").id();
                    if let Some(job) = accept_job(ctx, command, pid) {
                        let process = child.take().expect("a promotion takes the process once");
                        return promote(
                            job,
                            process,
                            &out_sink,
                            &err_sink,
                            command,
                            elapsed,
                            timeout_secs,
                        );
                    }
                    // It refused (its set of running jobs is full): the command
                    // is a minute old, and killing it now is worse than waiting
                    // it out, so this call goes back to being the plain wait.
                    promote_at = None;
                }
                if elapsed > Duration::from_secs(timeout_secs) {
                    let mut child = child.take().expect("as above");
                    kill_tree(&mut child);
                    let _ = child.wait();
                    let out = collect(out_handle, KILL_GRACE);
                    let err = collect(err_handle, KILL_GRACE);
                    return ToolResult::err(format!(
                        "command timed out after {timeout_secs}s (process tree killed)\n{}\n{}",
                        out, err
                    ));
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => return ToolResult::err(format!("wait failed: {e}")),
        }
    };

    // The command finished, but backgrounded grandchildren may still hold
    // the pipes open — collect with a grace period, never hang on join.
    let out = collect(out_handle, DRAIN_GRACE);
    let err = collect(err_handle, DRAIN_GRACE);
    let code = status.code().unwrap_or(-1);
    let mut body = String::new();
    if !out.trim().is_empty() {
        body.push_str(out.trim_end());
        body.push('\n');
    }
    if !err.trim().is_empty() {
        if !body.is_empty() {
            body.push_str("--- stderr ---\n");
        }
        body.push_str(err.trim_end());
        body.push('\n');
    }
    if body.trim().is_empty() {
        body = if code == 0 {
            "(no output)".to_string()
        } else {
            format!("(no output, exit code {code})")
        };
    } else {
        body.push_str(&format!("[exit code: {code}]"));
    }
    if status.success() {
        ToolResult::ok(body)
    } else {
        ToolResult::err(body)
    }
}

/// Ask the registry for a job for a command that is ALREADY running. `None`
/// means it refused — its set of running jobs is full — and the caller goes on
/// waiting: a command a minute old is not killed because the registry was busy.
fn accept_job(
    ctx: &ToolCtx,
    command: &str,
    pid: u32,
) -> Option<(JobRegistry, String, Arc<Mutex<Ring>>)> {
    let reg = ctx.jobs.clone()?;
    let id = reg.start_process(ctx.session_id, command, pid).ok()?;
    // The row was created a moment ago, so the ring is there. If it ever were
    // not, the row would be a job nothing can read or stop: drop it, and let
    // the caller wait the command out to its deadline instead.
    match reg.buffer(&id) {
        Some(ring) => Some((reg, id, ring)),
        None => {
            reg.abandon(&id);
            None
        }
    }
}

/// The command is a job now: hand its output over, start the thread that ends
/// it, and answer the call with everything printed so far.
fn promote(
    job: (JobRegistry, String, Arc<Mutex<Ring>>),
    child: Child,
    out: &Sink,
    err: &Sink,
    command: &str,
    waited: Duration,
    timeout_secs: u64,
) -> ToolResult {
    let (reg, id, ring) = job;
    // Everything the command printed while this call waited for it belongs to the
    // job's log now, in the order it printed it — and from here every byte goes
    // to that ring directly, which is what `jobs output` reads.
    out.hand_over(ring.clone());
    err.hand_over(ring.clone());
    let so_far = ring.lock().unwrap_or_else(|e| e.into_inner()).text();
    let so_far = if so_far.trim().is_empty() {
        "(nothing yet)".to_string()
    } else {
        so_far
    };
    // The caller's own deadline follows the command into the job: it asked for
    // `timeout_secs` of patience in total, and a promotion must not turn the rest
    // of it into a process nobody is willing to wait for.
    let deadline = Some(
        Duration::from_secs(timeout_secs)
            .saturating_sub(waited)
            .max(Duration::from_secs(1)),
    );
    let label = crate::jobs::label_for(crate::jobs::JobKind::Bash, command);
    spawn_monitor(
        reg,
        id.clone(),
        child,
        deadline,
        format!("killed at its {timeout_secs}s deadline"),
    );
    ToolResult::ok(format!(
        "Still running after {}s — handed to the background as job {id} (`{label}`), \
         and it keeps running.\n\
         \n\
         What it printed so far:\n\
         --- output so far ---\n\
         {so_far}\n\
         \n\
         Do NOT run it again. Its ending is announced here when it exits; until then \
         jobs {{\"op\":\"output\",\"id\":\"{id}\"}} reads whatever it prints next and \
         jobs {{\"op\":\"wait\",\"ids\":[\"{id}\"]}} waits for it. It is killed once \
         it has run {timeout_secs}s in total.",
        waited.as_secs()
    ))
}

/// The thread that ends a job: wait on the process, kill it at the deadline if
/// there is one, and settle the row with what its ring holds. Both ways a
/// command becomes a job go through here, so the two cannot disagree about what
/// "it ended" means.
fn spawn_monitor(
    reg: JobRegistry,
    id: String,
    mut child: Child,
    deadline: Option<Duration>,
    killed_detail: String,
) {
    std::thread::spawn(move || {
        let start = std::time::Instant::now();
        let (code, killed) = loop {
            match child.try_wait() {
                Ok(Some(status)) => break (status.code().unwrap_or(-1), false),
                Ok(None) => {
                    if deadline.is_some_and(|d| start.elapsed() >= d) {
                        kill_tree(&mut child);
                        let _ = child.wait();
                        break (-1, true);
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
                // No wait possible: settle as a failure rather than leave a row
                // running that nobody can see or stop.
                Err(_) => break (-1, false),
            }
        };
        let detail = if killed {
            killed_detail
        } else if code == 0 {
            "exit code 0".to_string()
        } else {
            format!("exit code {code}")
        };
        // The row is settled with whatever the ring holds. Bytes arriving after
        // this instant still land in the SAME ring, so `jobs output` reads them
        // even though the notice could not wait.
        reg.settle(&id, code == 0 && !killed, detail, None);
    });
}

/// The command line BOTH paths run: the resolved shell, the user's shell
/// environment, no console window, stdin at EOF, both pipes captured. Split out
/// because a detached command has to be built exactly like a waited one — the
/// first place the two differed would be a background job running a different
/// `cargo` than the foreground one.
fn shell_spawn(command: &str, cwd: &std::path::Path) -> (Command, String) {
    let (prog, argv) = shell_command(command);
    // `no_window()`: this process owns no console (the release GUI is built
    // as a subsystem app), so without the flag every command here was given a
    // console of its own — and a console comes with a window: a terminal on
    // the desktop for the whole run of every tool call.
    let mut spawn = Command::new(&prog).no_window();
    spawn
        .args(&argv)
        // The environment the user's own shell would have handed this
        // command, `~/.bashrc` included — a login shell never reads that
        // file, and a launch from a file manager runs no shell at all. Empty
        // when there is nothing to add (off unix, or no shell to ask): the
        // child is then left exactly as this process was launched.
        .envs(crate::shellenv::overlay())
        .current_dir(cwd)
        // There is no terminal to type into, so a command that reads stdin
        // gets EOF now rather than waiting on an invisible console until the
        // timeout kills it.
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // Own process group so timeout can kill the whole tree, not just the shell.
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        spawn.process_group(0);
    }
    (spawn, prog)
}

/// `background: true`: spawn, hand the process to the registry, answer at once.
///
/// The command is left running when this returns, which is the whole point, and
/// the calling thread is never the one that learns how it ended — a monitor
/// thread waits on the process and settles the job. That thread is a plain
/// `std::thread` rather than a tokio task because the tool layer runs in
/// `spawn_blocking` and must keep working if the async runtime is busy: a job
/// whose completion depended on a runtime slot could settle never.
fn start_background(command: &str, deadline: Option<Duration>, ctx: &ToolCtx) -> ToolResult {
    let Some(reg) = ctx.jobs.clone() else {
        return ToolResult::err(
            "this session's toolset has no `jobs` tool, so a command started in the background \
             could never be listed, waited for or stopped — run it in the foreground",
        );
    };
    let (mut spawn, prog) = shell_spawn(command, &ctx.cwd);
    let mut child = match spawn.spawn() {
        Ok(c) => c,
        Err(e) => return ToolResult::err(format!("cannot spawn {prog}: {e}")),
    };
    let pid = child.id();
    let label = crate::jobs::label_for(crate::jobs::JobKind::Bash, command);
    let id = match reg.start_process(ctx.session_id, command, pid) {
        Ok(id) => id,
        Err(e) => {
            // The command IS running and has no row to report to. Killing it
            // beats letting an unmanaged process outlive a refused call: nobody
            // would ever be able to stop it.
            kill_tree(&mut child);
            let _ = child.wait();
            return ToolResult::err(format!("{e} (this command was started and then killed)"));
        }
    };
    // Both streams into the JOB's ring, so `jobs` can answer "what has it printed
    // so far" while it runs.
    let ring = reg.buffer(&id).unwrap_or_default();
    ring_drain(child.stdout.take(), ring.clone());
    ring_drain(child.stderr.take(), ring);
    spawn_monitor(
        reg,
        id.clone(),
        child,
        deadline,
        format!(
            "killed at its {}s deadline",
            deadline.map(|d| d.as_secs()).unwrap_or(0)
        ),
    );
    let deadline_note = match deadline {
        Some(d) => format!("It is killed once it has run {}s in total.", d.as_secs()),
        None => "It has no time limit.".to_string(),
    };
    ToolResult::ok(format!(
        "Started in the background as job {id}: `{label}` ({prog}). It runs while you do \
         anything else, and this session's `jobs` list is where it lives.\n\
         {NEVER_POLL}\n\
         Block on it with jobs {{\"op\":\"wait\",\"ids\":[\"{id}\"]}}; stop it with jobs \
         {{\"op\":\"kill\",\"id\":\"{id}\"}}. {deadline_note}"
    ))
}

/// Copy one pipe into a job's ring until EOF, on its own thread. Kept separate
/// from [`drain`] because the two buffers answer different questions: this one
/// outlives the call that started the command.
fn ring_drain<R: std::io::Read + Send + 'static>(stream: Option<R>, sink: Arc<Mutex<Ring>>) {
    let Some(mut s) = stream else { return };
    std::thread::spawn(move || {
        let mut chunk = [0u8; 8192];
        while let Ok(n) = std::io::Read::read(&mut s, &mut chunk) {
            if n == 0 {
                break;
            }
            sink.lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(&chunk[..n]);
        }
    });
}

const CAP: usize = 2 * 1024 * 1024;
/// How long to wait for pipe EOF after the command finished. A command that
/// backgrounds a process inheriting stdout (`server &`) never closes the
/// pipe, so an unbounded `join` would hang the session forever.
const DRAIN_GRACE: Duration = Duration::from_secs(5);
/// Grace after the whole process tree has been force-killed (pipes are
/// guaranteed closed then; the wait is just scheduling slack).
const KILL_GRACE: Duration = Duration::from_secs(2);

/// Where one pipe's bytes go: the call's own buffer until the call is handed to
/// a job, the job's ring afterwards. One type so the hand-over is a single
/// assignment — the reader threads never learn which one they are filling, and
/// nothing printed before the promotion is lost from the job's log.
#[derive(Default)]
struct Sink(Mutex<SinkState>);

enum SinkState {
    /// The call's own buffer: capped at [`CAP`], read once when the call answers.
    Call(Vec<u8>),
    /// A job's ring: read by `jobs {op:"output"}` for as long as the job lives.
    Job(Arc<Mutex<Ring>>),
}

impl Default for SinkState {
    /// Every sink starts as the call's own buffer; a job's ring arrives by
    /// hand-over, never by construction.
    fn default() -> Self {
        SinkState::Call(Vec::new())
    }
}

impl Sink {
    fn push(&self, chunk: &[u8]) {
        let mut st = self.0.lock().unwrap_or_else(|e| e.into_inner());
        match &mut *st {
            SinkState::Call(buf) => {
                if buf.len() < CAP {
                    buf.extend_from_slice(chunk);
                }
            }
            SinkState::Job(ring) => ring.lock().unwrap_or_else(|e| e.into_inner()).push(chunk),
        }
    }

    /// Move everything captured so far into `ring`, and fill that ring from now
    /// on. Both locks are held across the hand-over so no chunk can land in the
    /// old buffer after it has been copied out; the registry never takes a sink
    /// lock, so there is no order to violate.
    fn hand_over(&self, ring: Arc<Mutex<Ring>>) {
        let mut st = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let taken = match &mut *st {
            SinkState::Call(buf) => std::mem::take(buf),
            // Already handed over: a second call would duplicate bytes.
            SinkState::Job(_) => return,
        };
        *st = SinkState::Job(ring.clone());
        ring.lock().unwrap_or_else(|e| e.into_inner()).push(&taken);
    }

    /// What the call answers with: everything read so far.
    fn snapshot(&self) -> String {
        let st = self.0.lock().unwrap_or_else(|e| e.into_inner());
        match &*st {
            SinkState::Call(buf) => String::from_utf8_lossy(buf).to_string(),
            SinkState::Job(ring) => ring.lock().unwrap_or_else(|e| e.into_inner()).text(),
        }
    }
}

/// Bounded stdout/stderr reader: accumulates into a shared snapshot that the
/// caller can read even if the source never reaches EOF.
struct Drain {
    sink: Arc<Sink>,
    done: mpsc::Receiver<()>,
}

fn drain<R: std::io::Read + Send + 'static>(stream: Option<R>, sink: Arc<Sink>) -> Drain {
    let (tx, done) = mpsc::channel();
    let filling = sink.clone();
    std::thread::spawn(move || {
        let Some(mut s) = stream else {
            let _ = tx.send(());
            return;
        };
        let mut chunk = [0u8; 8192];
        loop {
            match std::io::Read::read(&mut s, &mut chunk) {
                Ok(0) => break,
                Ok(n) => filling.push(&chunk[..n]),
                Err(_) => break,
            }
        }
        let _ = tx.send(());
    });
    Drain { sink, done }
}

/// Wait up to `budget` for EOF, then return whatever was captured. Output is
/// never lost to the timeout: the snapshot holds every byte read so far.
fn collect(d: Drain, budget: Duration) -> String {
    let _ = d.done.recv_timeout(budget);
    d.sink.snapshot()
}

/// Kill a process and everything it spawned, by pid. Public because the job
/// registry needs it: a detached command's cancel path holds no `Child` handle
/// (the process is waited on by a monitor thread), and the pid is the one handle
/// that crosses that boundary.
pub fn kill_pid(pid: u32) {
    // `kill -9 0` (and `-0`) means the CALLER's process group — the agent's
    // own — and `taskkill /PID 0` is the system idle process. A pid of 0 is
    // never a job, whatever produced it: refuse before any command runs.
    if pid == 0 {
        return;
    }
    #[cfg(windows)]
    {
        let pid = pid.to_string();
        let _ = Command::new("taskkill")
            .no_window()
            .args(["/T", "/F", "/PID", &pid])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(unix)]
    {
        // The group check stays: the negative form must only ever name the
        // child's OWN group — a setpgid that never landed leaves the child in
        // OUR group, and a recycled pid can sit on the group id we carry
        // ourselves; either way the agent would die with the job. What changed
        // is the DELIVERY (observed 2026-12-09, corporate laptops): exec'ing
        // `kill -9 -<pgid>` makes the machine's EDR (KESL) kill the exec'er's
        // process group — an app launched from the file manager shares its
        // group with nautilus, so both died at every `jobs kill` while the
        // job's target lived. Direct killpg(2)/kill(2) is not what that rule
        // watches (control test: victim dies, caller's group untouched), so
        // the signal goes straight, no /bin/kill in between.
        let self_pgrp = proc_pgrp("/proc/self/stat");
        let child_pgrp = proc_pgrp(&format!("/proc/{pid}/stat"));
        let group_kill = child_pgrp == Some(pid) && self_pgrp != Some(pid);
        if !group_kill {
            eprintln!(
                "kill_pid: pid {pid} is not verifiably its own group leader \
                 (child_pgrp {child_pgrp:?}, self_pgrp {self_pgrp:?}); killing the child alone"
            );
        }
        let rc = if group_kill {
            unsafe { libc::killpg(pid as libc::pid_t, libc::SIGKILL) }
        } else {
            unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) }
        };
        if rc != 0 {
            eprintln!(
                "kill_pid: {}({pid}) failed: {}",
                if group_kill { "killpg" } else { "kill" },
                std::io::Error::last_os_error()
            );
        }
    }
}

/// The process group id from a `/proc/<pid>/stat` read, or None when the file
/// is unreadable — the process is gone, or there is no procfs to ask.
#[cfg(unix)]
fn proc_pgrp(path: &str) -> Option<u32> {
    pgrp_from_stat(&std::fs::read_to_string(path).ok()?)
}

/// The group field of a `/proc/<pid>/stat` line. Everything after the LAST
/// `") "` is `state ppid pgrp ...`, so a program name carrying spaces or
/// parentheses cannot shift the fields onto the wrong number.
#[cfg(any(unix, test))]
fn pgrp_from_stat(stat: &str) -> Option<u32> {
    let rest = stat.rsplit_once(") ").map(|(_, r)| r)?;
    rest.split_whitespace().nth(2)?.parse().ok()
}

/// Kill the child *and its descendants*: `child.kill()` alone leaves
/// grandchildren alive with the output pipes still open.
fn kill_tree(child: &mut Child) {
    kill_pid(child.id());
    let _ = child.kill();
}

#[cfg(test)]
mod tests;
