//! GO_RUN_URSELF — restart this app onto a freshly built binary.
//!
//! The agent lives INSIDE the app, so it cannot restart itself: closing the
//! window kills the process that would run the restart. This helper is fired
//! detached (project skill `go-run-yourself`) and does the rest: refuse a stale
//! build, write the handover the new instance reads, close the running
//! instance, put the new binary in its place, start it, then consume the
//! request that asked for all this.
//!
//! Ported from `scripts/go_run_yourself.ps1`. The semantics that each cost
//! someone a turn are kept exactly: the handover is written BEFORE anything is
//! destroyed; `prev_pid` is measured before the close, so the notice names the
//! app and not the helper; the request is consumed on success, so a leftover
//! can never drive the next restart. What was DROPPED on 2026-11-27 is the
//! free-text note: the successor could only trust it blind or spend a turn
//! auditing it, and the session transcript already holds what the predecessor saw.
//!
//! Request file (UTF-8 JSON):
//!   { "session_id": "uuid",              // required: session to reopen
//!     "actor": "agent" | "user",         // who wanted it; default "user"
//!     "release_exe": "target/release/simple-coding-agent.exe",
//!     "run_exe":     "run/simple-coding-agent.exe",
//!     "skip_build": false,               // trust a build you ran by hand
//!     "force": false }                   // restart over a busy session / other windows
//!
//! Exit codes: 0 relaunched | 2 bad request | 3 the build refused (nothing
//!             touched) | 4 no handover file (nothing touched) | 5 copy/start failed
//!             | 6 refused: something else in the window was mid-turn, or several
//!              instances run from this binary (nothing touched)
//!
//! The freshness gate is cargo itself (`build --release -p simple-coding-agent`),
//! not a comparison of mtimes: cargo leaves an unchanged binary alone, so a
//! timestamp rule can demand a rebuild that changes nothing - measured
//! 2026-11-27, right after this file replaced the PowerShell script, when adding
//! a workspace member made every later restart report a stale build that no
//! rebuild could clear.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

#[cfg(windows)]
mod win;

const EXIT_OK: i32 = 0;
const EXIT_BAD_REQUEST: i32 = 2;
const EXIT_STALE_BUILD: i32 = 3;
const EXIT_NO_HANDOVER: i32 = 4;
const EXIT_FAILED: i32 = 5;
/// A restart would take down work that is not the asking session's, so a person
/// has to ask for it. Nothing was built, closed or copied when this is returned.
const EXIT_BUSY: i32 = 6;

const DEFAULT_RELEASE: &str = "target/release/simple-coding-agent.exe";
const DEFAULT_RUN: &str = "run/simple-coding-agent.exe";
/// What the running window must be rebuilt from before it is replaced.
const APP_PACKAGE: &str = "simple-coding-agent";

/// How long the running instance gets to close its window itself. It is worth
/// waiting: `WM_CLOSE` lets the app checkpoint the WAL and write its lifecycle
/// row, a hard stop leaves both to crash recovery.
const SOFT_CLOSE: Duration = Duration::from_secs(10);
const HARD_STOP: Duration = Duration::from_secs(5);
/// How long the helper waits for the asking session's turn to finish before
/// closing the window anyway. The agent that asked for a restart is usually
/// still streaming its closing message when the build finishes; closing then
/// cuts that message mid-word (observed 2026-12-08). Bounded, because a stuck
/// turn must not hold a restart forever.
const WAIT_FOR_TURN: Duration = Duration::from_secs(90);
/// The new instance must survive this long before the handover counts as done.
const START_GRACE: Duration = Duration::from_secs(4);

const HELP: &str = "usage: go_run_yourself [--repo PATH] [--request PATH] [--log PATH] [--running PATH] [--check]\n\
 default repo: current dir, else the repo this exe stands in (<repo>/target/release);\n\
 request: <repo>/target/go_run_request.json; log: <repo>/target/go_run_yourself.log.\n\
 Running it with no request file (double-click) rebuilds and restarts the agent on\n\
 whatever session the window has open; --check reports the verdict and kills nothing.";

fn main() {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    if argv.iter().any(|a| a == "--help" || a == "-h") {
        println!("{HELP}");
        std::process::exit(EXIT_OK);
    }
    let args = match Args::parse(argv.into_iter()) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("go_run_yourself: {e}\n{HELP}");
            std::process::exit(EXIT_BAD_REQUEST);
        }
    };
    // Started by double-click, this process owns a console window that closes
    // when it exits. A success closes on its own: the restarted window is the
    // real feedback, so the console only lingers a moment to say "done". A
    // failure waits for Enter — the reason is why that window opened. Spawns
    // from the app own no console, so they never wait on a keyboard.
    let pressed = owns_console();
    match run(&args) {
        Ok(code) => {
            if pressed {
                show_verdict("done");
                std::thread::sleep(Duration::from_secs(2));
            }
            std::process::exit(code);
        }
        Err(fail) => {
            log(&args.log, &format!("FAILED: {}", fail.message()));
            if pressed {
                wait_for_enter(&format!("FAILED ({}): {}", fail.code(), fail.message()));
            }
            std::process::exit(fail.code());
        }
    }
}

/// True when this helper owns its console alone: a double-click in Explorer.
fn owns_console() -> bool {
    #[cfg(windows)]
    {
        win::owns_console()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Print the verdict and flush it; the caller decides what happens next — linger
/// a moment (a success) or wait for Enter (a failure).
fn show_verdict(verdict: &str) {
    use std::io::Write as _;
    print!("{verdict}");
    std::io::stdout().flush().ok();
}

/// Hold a console that a person opened by hand until they have read it — only a
/// failure gets here. An empty stdin (no console at all, or a redirected one)
/// ends the read at once, so this cannot hang a scripted run.
fn wait_for_enter(verdict: &str) {
    use std::io::Write as _;
    print!("{verdict} — press Enter to close this window: ");
    std::io::stdout().flush().ok();
    let mut line = String::new();
    let _ = std::io::stdin().read_line(&mut line);
}

/// Everything that can make this helper stop, with the exit code the skill
/// documents. Distinguished because "nothing was destroyed" (2, 3, 4) and
/// "the app is already closed" (5) are different problems to act on.
#[derive(Debug)]
enum Fail {
    BadRequest(String),
    Stale(String),
    NoHandover(String),
    Failed(String),
    Busy(String),
}

impl Fail {
    fn code(&self) -> i32 {
        match self {
            Fail::BadRequest(_) => EXIT_BAD_REQUEST,
            Fail::Stale(_) => EXIT_STALE_BUILD,
            Fail::NoHandover(_) => EXIT_NO_HANDOVER,
            Fail::Failed(_) => EXIT_FAILED,
            Fail::Busy(_) => EXIT_BUSY,
        }
    }

    fn message(&self) -> &str {
        match self {
            Fail::BadRequest(m)
            | Fail::Stale(m)
            | Fail::NoHandover(m)
            | Fail::Failed(m)
            | Fail::Busy(m) => m,
        }
    }
}

struct Args {
    repo: PathBuf,
    request: PathBuf,
    log: PathBuf,
    check: bool,
    /// The app's published state — `~/.simple-coding-agent/running.json` unless a
    /// run names another. It answers two questions nothing else can: is a session
    /// mid-turn, and which session does the window show.
    running: Option<PathBuf>,
}

fn next_path<I: Iterator<Item = String>>(it: &mut I, flag: &str) -> Result<PathBuf, String> {
    it.next()
        .map(PathBuf::from)
        .ok_or_else(|| format!("{flag} needs a path"))
}

impl Args {
    fn parse<I: Iterator<Item = String>>(mut it: I) -> Result<Args, String> {
        let mut repo: Option<PathBuf> = None;
        let mut request: Option<PathBuf> = None;
        let mut log: Option<PathBuf> = None;
        let mut running: Option<PathBuf> = None;
        let mut check = false;
        while let Some(arg) = it.next() {
            // A free function rather than a closure: a closure would hold `it`
            // mutably for the whole loop, and the loop's own `next` could not run.
            match arg.as_str() {
                "--check" => check = true,
                "--repo" => repo = Some(next_path(&mut it, "--repo")?),
                "--request" => request = Some(next_path(&mut it, "--request")?),
                "--log" => log = Some(next_path(&mut it, "--log")?),
                "--running" => running = Some(next_path(&mut it, "--running")?),
                other => return Err(format!("unknown argument {other}")),
            }
        }
        let repo = repo.unwrap_or_else(|| {
            // A terminal sitting in the repo already says where it is. A
            // double-click does not: Explorer starts a process with the exe's own
            // folder as the working directory, so for that case the repo is read
            // out of where this binary stands — <repo>/target/release/itself.
            // Between that and the bare cwd, the walk up from the cwd: a helper
            // run from a subdirectory with a copied exe still finds the repo it
            // was built in, when that repo has the `run/` the walk looks for.
            match std::env::current_dir() {
                Ok(dir) if looks_like_repo(&dir) => dir,
                _ => std::env::current_exe()
                    .ok()
                    .and_then(|exe| repo_from_exe(&exe))
                    .or_else(|| {
                        std::env::current_dir().ok().and_then(|dir| {
                            dir.ancestors()
                                .find(|a| looks_like_repo(a))
                                .map(|p| p.to_path_buf())
                        })
                    })
                    .unwrap_or_else(|| PathBuf::from(".")),
            }
        });
        Ok(Args {
            request: request.unwrap_or_else(|| repo.join("target/go_run_request.json")),
            log: log.unwrap_or_else(|| repo.join("target/go_run_yourself.log")),
            repo,
            check,
            running,
        })
    }
}

/// The two marks of this layout: a workspace to build and a `run/` to install
/// into. Both are needed — a bare `Cargo.toml` would also be true of any other
/// Rust checkout somebody happens to be sitting in.
fn looks_like_repo(dir: &Path) -> bool {
    dir.join("Cargo.toml").is_file() && dir.join("run").is_dir()
}

/// `<repo>` from `<repo>/target/release/go_run_yourself.exe`, when the three
/// levels up hold a manifest. The manifest is the mark, NOT `run/`: an exe
/// standing in a checkout's own `target/release` claims that checkout, and a
/// checkout that never ran the app has no `run/` yet — declining on its
/// absence left a double-clicked worktree resolving to the exe's own folder
/// and doubling every path (field case 2026-12-15). `run/` is created at
/// install time, so demanding it here would be circular.
fn repo_from_exe(exe: &Path) -> Option<PathBuf> {
    let repo = exe.parent()?.parent()?.parent()?;
    repo.join("Cargo.toml")
        .is_file()
        .then(|| repo.to_path_buf())
}

/// `run/` at the repo root, created when absent: the install target's home,
/// gitignored (`/run`), and the mark `looks_like_repo` looks for on the next
/// run. A checkout that never ran the app has none — the double-click's repo
/// fallback used to decline on its absence (field case 2026-12-15), and the
/// copy at install time runs after the window is closed.
fn ensure_run_dir(repo: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(repo.join("run"))
}

/// A restart asked for by pressing the helper itself — double-clicked in
/// Explorer, which cannot write a request file. What to reopen is read from the
/// live window's own published state, and the restart is built (a double-click
/// asks for the current code, not for the binary that happens to be on disk).
///
/// `actor` is "user": a person pressed it, so the successor gets no turn of its
/// own. `force` stays what a person TYPES into a request file — a double-click is
/// not a decision to interrupt another session's turn, and `refusal` still fires.
fn double_click_request(busy: &Busy) -> Request {
    Request {
        session_id: busy.open.clone(),
        actor: "user".into(),
        release_exe: None,
        run_exe: None,
        skip_build: false,
        force: false,
    }
}

/// The agent's request. Parsed field by field from a `Value`: a hand-edited or
/// half-written file must produce a clear refusal, not a panic.
#[derive(Debug, Clone)]
struct Request {
    session_id: String,
    /// Who asked for this restart. It decides whether the new instance starts a
    /// turn of its own; see `gui::main::RelaunchActor`.
    actor: String,
    release_exe: Option<String>,
    run_exe: Option<String>,
    skip_build: bool,
    /// Restart anyway when the guard below would refuse: a person's decision,
    /// never the agent's own — see `refusal`.
    force: bool,
}

fn parse_request(raw: &str) -> Result<Request, String> {
    let v: serde_json::Value =
        serde_json::from_str(raw).map_err(|e| format!("request is not valid JSON: {e}"))?;
    let text = |key: &str| {
        v.get(key)
            .and_then(|x| x.as_str())
            .unwrap_or_default()
            .to_string()
    };
    let raw_id = text("session_id");
    let session_id = uuid::Uuid::parse_str(&raw_id)
        .map_err(|_| format!("request needs a valid session_id uuid, got {raw_id:?}"))?;
    let opt = |key: &str| v.get(key).and_then(|x| x.as_str()).map(str::to_string);
    let actor = match v.get("actor").and_then(|x| x.as_str()) {
        // Absent means a person ran the helper by hand, or an older request
        // file: nobody asked a successor agent to pick work back up.
        None | Some("") | Some("user") => "user",
        Some("agent") => "agent",
        // A typo here would silently change what the successor does, so it is
        // refused rather than defaulted.
        Some(other) => {
            return Err(format!(
                r#""actor" must be "agent" or "user", got {other:?}"#
            ));
        }
    };
    Ok(Request {
        session_id: session_id.to_string(),
        actor: actor.to_string(),
        release_exe: opt("release_exe"),
        run_exe: opt("run_exe"),
        // `skip_freshness` was the PowerShell request's name; a file written
        // before this rewrite still means "I built it myself".
        skip_build: v
            .get("skip_build")
            .or_else(|| v.get("skip_freshness"))
            .and_then(|b| b.as_bool())
            .unwrap_or(false),
        force: v.get("force").and_then(|b| b.as_bool()).unwrap_or(false),
    })
}

/// A path in the request is relative to the repo, and an empty string means
/// "use the default" rather than "restart nothing".
fn resolve_exe(repo: &Path, given: Option<&str>, default_rel: &str) -> PathBuf {
    match given.map(str::trim) {
        Some(rel) if !rel.is_empty() => repo.join(rel),
        _ => repo.join(default_rel),
    }
}

/// What the live instance publishes about its own window
/// (`<data>/running.json`, written by `gui::main::publish_running`).
///
/// This helper cannot see inside a running app, and the app is the only thing
/// that knows which sessions have a turn in flight. The file is how that reaches
/// the decision made here.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct Busy {
    /// The instance that wrote it: a file outlives its author, so state from a
    /// process that is gone says nothing about the one being restarted.
    pid: u32,
    /// (session id, title) for every turn in flight — the title is what makes the
    /// refusal readable to a person.
    turns: Vec<(String, String)>,
    /// The session the window has open. Empty when the app published no window
    /// content (started with none, or an app older than this field).
    open: String,
}

/// `<data>/running.json`, or nowhere when there is no home directory to read it from.
fn running_file() -> Option<PathBuf> {
    dirs::home_dir().map(|h| h.join(".simple-coding-agent").join("running.json"))
}

/// Read the published state. A missing or unparsable file means "nothing known
/// busy": the writer may be a different build than this helper, and a restart is
/// not refused because a file could not be read. A session KNOWN to be mid-turn
/// is a different matter — see `refusal`.
fn read_busy(path: &Path) -> Busy {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return Busy::default();
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return Busy::default();
    };
    let turns = v
        .get("turns")
        .and_then(|t| t.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|t| {
                    let id = t.get("id")?.as_str()?.to_string();
                    let title = t
                        .get("title")
                        .and_then(|x| x.as_str())
                        .unwrap_or("(untitled)")
                        .to_string();
                    Some((id, title))
                })
                .collect()
        })
        .unwrap_or_default();
    Busy {
        pid: v.get("pid").and_then(|x| x.as_u64()).unwrap_or(0) as u32,
        turns,
        open: v
            .get("open")
            .and_then(|x| x.as_str())
            .unwrap_or_default()
            .to_string(),
    }
}

/// Why this restart must wait for a person. There are two ways it destroys more
/// than the button says, and both are silent from here:
///
/// - another session in the SAME window is mid-turn. Restarting closes the window,
///   which aborts that turn: whatever it had not written is gone and its history
///   ends with an abort note the author reads afterwards, not before.
/// - more than one instance runs from this binary. The close takes every one of
///   them, not the window that asked.
///
/// The session that asked is excluded by id: its own turn is always in flight,
/// because running this helper IS what that session is doing. `"force": true` in
/// the request is the author's answer to this — an agent has no business setting
/// it on its own initiative.
/// Wait until `session` leaves the busy list of `path`, or `timeout` passes.
/// Returns whether it left in time. The list is the app's own view of its turns
/// (`running.json`, rewritten at every boundary), so "the turn is over" is
/// exactly the moment the agent's last message has been written and published.
fn wait_for_turn(path: &Path, session: &str, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        let busy = read_busy(path);
        let asking_busy =
            busy.pid != 0 && alive(busy.pid) && busy.turns.iter().any(|(id, _)| id == session);
        if !asking_busy {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}

fn refusal(req: &Request, busy: &Busy, busy_alive: bool, instances: usize) -> Option<String> {
    if req.force {
        return None;
    }
    let others: Vec<&str> = if busy_alive && busy.pid != 0 {
        busy.turns
            .iter()
            .filter(|(id, _)| id != &req.session_id)
            .map(|(_, title)| title.as_str())
            .collect()
    } else {
        Vec::new()
    };
    if !others.is_empty() {
        let names = others
            .iter()
            .map(|t| format!("\"{t}\""))
            .collect::<Vec<_>>()
            .join(", ");
        return Some(format!(
            "session {names} has a turn running in this window, and a restart closes the \
             window: that turn is aborted, and whatever it had not written yet is lost. \
             Wait for it to finish, or set \"force\": true in the request if the author accepts it."
        ));
    }
    if instances > 1 {
        return Some(format!(
            "{instances} instances run from this binary, and a restart closes every one of \
             them, not only the one that asked; stop the others, or set \"force\": true in \
             the request if the author accepts it."
        ));
    }
    None
}

/// Ask cargo whether the app needs a rebuild, and let it rebuild: this is the
/// freshness gate. Restarting onto an old binary is the classic wasted restart,
/// and only cargo knows which files enter a binary and what it already linked.
fn build_app(repo: &Path, release: &Path, log_path: &Path) -> Result<SystemTime, Fail> {
    let cargo = cargo_path();
    let mut cmd = std::process::Command::new(&cargo);
    let out = no_window(&mut cmd)
        .current_dir(repo)
        .args(["build", "--release", "--offline", "-p", APP_PACKAGE])
        .output();
    let out = match out {
        Ok(out) => out,
        Err(e) => {
            return Err(Fail::Stale(format!(
                "cannot run {cargo} ({e}) - build by hand, then set \"skip_build\": true in the request"
            )));
        }
    };
    if !out.status.success() {
        return Err(Fail::Stale(format!(
            "cargo build refused:\n{}\nnothing was destroyed",
            tail_lines(&out.stderr, 6)
        )));
    }
    let built = std::fs::metadata(release)
        .and_then(|m| m.modified())
        .map_err(|_| {
            Fail::Stale(format!(
                "cargo reported success but {} is missing",
                release.display()
            ))
        })?;
    log(
        log_path,
        &format!("cargo has the app built ({})", stamp(built)),
    );
    Ok(built)
}

/// This helper is usually spawned by WMI, and its children do not always
/// inherit an interactive PATH - while cargo sits in one fixed place on every
/// machine that has it, so look there first.
fn cargo_path() -> String {
    if let Some(home) = dirs::home_dir() {
        let candidate = home.join(".cargo/bin/cargo.exe");
        if candidate.exists() {
            return candidate.display().to_string();
        }
    }
    "cargo".into()
}

/// Last non-empty lines of a build's stderr: the reason, not the whole log.
fn tail_lines(bytes: &[u8], want: usize) -> String {
    String::from_utf8_lossy(bytes)
        .lines()
        .rev()
        .filter(|line| !line.trim().is_empty())
        .take(want)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect::<Vec<_>>()
        .join("\n")
}

fn stamp(t: SystemTime) -> String {
    chrono::DateTime::<chrono::Local>::from(t)
        .format("%Y-%m-%d %H:%M:%S")
        .to_string()
}

/// What the new instance reads at startup (`RelaunchPlan`): every field is a
/// measurement made HERE, so the notice cannot be a list of claims — and there
/// is no note field to argue with. HEAD is measured too, but only for the log:
/// handing it over reads as "go compare it", which is a turn of busywork.
fn plan_json(req: &Request, prev_pid: Option<u32>, exe: &Path, exe_mtime: SystemTime) -> String {
    serde_json::json!({
        "session_id": req.session_id,
        "actor": req.actor,
        "prev_pid": prev_pid,
        "exe": exe.display().to_string(),
        "exe_mtime": stamp(exe_mtime),
    })
    .to_string()
}

/// HEAD at handover time. No repo, no git, no commit: simply no HEAD to say.
fn head(repo: &Path) -> Option<String> {
    let mut cmd = std::process::Command::new("git");
    let out = no_window(&mut cmd)
        .arg("-C")
        .arg(repo)
        .args(["rev-parse", "--short", "HEAD"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!text.is_empty()).then_some(text)
}

/// This helper is usually spawned detached, so it owns no console: a plain
/// child would allocate one and flash a window, which is why the app itself
/// does the same for every child it starts (`core::proc::NoWindow`).
fn no_window(cmd: &mut std::process::Command) -> &mut std::process::Command {
    let cmd = cmd.stdin(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000) // CREATE_NO_WINDOW
    }
    #[cfg(not(windows))]
    {
        cmd
    }
}

fn log(path: &Path, msg: &str) {
    println!("{msg}");
    let line = format!("{}  {msg}\n", stamp(SystemTime::now()));
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    use std::io::Write as _;
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = f.write_all(line.as_bytes());
    }
}

fn run(args: &Args) -> Result<i32, Fail> {
    if cfg!(not(windows)) {
        // There is no `run/` layout and no window to close: on Linux build
        // and run the binary in place, which is what the skill says too.
        return Err(Fail::Failed(
            "go_run_yourself restarts a Windows build; on this OS run the binary directly".into(),
        ));
    }

    // Read before the request: a helper with no request file is a helper that was
    // pressed, and the window's own state is what it restarts.
    let busy = args
        .running
        .clone()
        .or_else(running_file)
        .map(|f| read_busy(&f))
        .unwrap_or_default();
    let (req, pressed) = match std::fs::read_to_string(&args.request) {
        Ok(raw) => (parse_request(&raw).map_err(Fail::BadRequest)?, false),
        Err(_) => (double_click_request(&busy), true),
    };
    let release = resolve_exe(&args.repo, req.release_exe.as_deref(), DEFAULT_RELEASE);
    let run_exe = resolve_exe(&args.repo, req.run_exe.as_deref(), DEFAULT_RUN);
    let written = if pressed {
        "double-clicked, no request file".to_string()
    } else {
        std::fs::metadata(&args.request)
            .and_then(|m| m.modified())
            .map(stamp)
            .unwrap_or_else(|_| "?".into())
    };
    // An empty session says it plainly: nothing is open in the window, so the new
    // one starts at its own session list rather than at a conversation.
    let session = if req.session_id.is_empty() {
        "(none published)"
    } else {
        &req.session_id
    };
    log(
        &args.log,
        &format!(
            "request: session {session} release={} run={} ({written})",
            release.display(),
            run_exe.display()
        ),
    );

    // Which instance is about to die, found BEFORE the close: the handover has
    // to name it, and the helper's own pid is not the application's.
    let pids = instances(&run_exe);
    // What the live instance says is mid-turn in it, and how many windows run
    // from this binary. Both are checked BEFORE the build, before the handover
    // file and before anything is closed: a refusal must leave the machine as it
    // was found.
    let blocked = refusal(&req, &busy, busy.pid != 0 && alive(busy.pid), pids.len());
    if args.check {
        if let Some(why) = &blocked {
            log(
                &args.log,
                &format!("CHECK ONLY: would REFUSE the restart - {why}"),
            );
        }
        log(
            &args.log,
            &format!(
                "CHECK ONLY: request sane, session {session}, would {}build, close [{}], install {} over {} and start it",
                if req.skip_build { "skip the " } else { "" },
                pids.iter()
                    .map(|p| p.to_string())
                    .collect::<Vec<_>>()
                    .join(", "),
                release.display(),
                run_exe.display()
            ),
        );
        return Ok(EXIT_OK);
    }
    if let Some(why) = blocked {
        log(&args.log, &format!("REFUSED: {why}"));
        return Err(Fail::Busy(why));
    }

    // --- 0. the install target's home, created before anything dies --------
    // Past the refusal (a refusal leaves the machine as it was found) and
    // before the build: a press must never reach the close step over a missing
    // directory, and the NEXT run's cwd check finds the repo it is in.
    if let Err(e) = ensure_run_dir(&args.repo) {
        return Err(Fail::Failed(format!(
            "cannot create {}: {e}",
            args.repo.join("run").display()
        )));
    }

    // --- 1. cargo decides what is fresh; past this point something dies -----
    let built = if req.skip_build {
        log(&args.log, "build skipped by request");
        std::fs::metadata(&release)
            .and_then(|m| m.modified())
            .map_err(|_| Fail::Stale(format!("release binary missing: {}", release.display())))?
    } else {
        build_app(&args.repo, &release, &args.log)?
    };

    // --- 1.5. let the asking turn finish its sentence -----------------------
    // The build above takes as long as it takes; the agent that asked for this
    // restart is still writing its closing message while it runs. Closing now
    // cuts that message mid-word. The asking session's own turn is the one the
    // refusal excludes — and the one this wait follows until it ends.
    if !req.force
        && let Some(path) = args.running.clone().or_else(running_file)
    {
        if wait_for_turn(&path, session, WAIT_FOR_TURN) {
            log(
                &args.log,
                &format!("asking session {session} finished its turn"),
            );
        } else {
            log(
                &args.log,
                &format!(
                    "asking session {session} still mid-turn after {WAIT_FOR_TURN:?} - closing anyway"
                ),
            );
        }
    }
    // --- 2. hand over BEFORE destroying anything: if this fails, nothing dies -
    let home =
        dirs::home_dir().ok_or_else(|| Fail::NoHandover("no home directory to write to".into()))?;
    let data_dir = home.join(".simple-coding-agent");
    if let Err(e) = std::fs::create_dir_all(&data_dir) {
        return Err(Fail::NoHandover(format!(
            "cannot create {}: {e}",
            data_dir.display()
        )));
    }
    if pids.len() > 1 {
        log(
            &args.log,
            &format!(
                "more than one run-target instance (forced): [{}] - naming the first",
                pids.iter()
                    .map(|p| p.to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        );
    }
    // The timestamp cargo just produced goes into the plan, so the notice names
    // the build the successor is actually running rather than a hoped-for one.
    // HEAD is measured for the LOG only: handed over, it reads as "go compare".
    let head = head(&args.repo);
    let plan_path = data_dir.join("relaunch.json");
    if let Err(e) = std::fs::write(
        &plan_path,
        plan_json(&req, pids.first().copied(), &release, built),
    ) {
        return Err(Fail::NoHandover(format!(
            "cannot write the handover file: {e}"
        )));
    }
    log(
        &args.log,
        &format!(
            "handover written: {} (HEAD {})",
            plan_path.display(),
            head.as_deref().unwrap_or("unknown")
        ),
    );

    // --- 3. close the running instance (graceful first, then hard) ----------
    // Only the instance running from run_exe: the user may keep other builds
    // open elsewhere, and those are none of our business.
    if pids.is_empty() {
        log(
            &args.log,
            "no running instance of the run target - nothing to close",
        );
    }
    for pid in &pids {
        log(&args.log, &format!("asking pid {pid} to close its window"));
        match close_window(*pid, SOFT_CLOSE, HARD_STOP) {
            Ok(true) => log(
                &args.log,
                &format!("pid {pid} ignored the close request - stopping it hard"),
            ),
            Ok(false) => {}
            Err(e) => log(&args.log, &format!("pid {pid}: {e}")),
        }
        log(&args.log, &format!("pid {pid} is gone"));
    }

    // --- 4. put the new binary in place ------------------------------------
    if let Some(dir) = run_exe.parent() {
        std::fs::create_dir_all(dir)
            .map_err(|e| Fail::Failed(format!("cannot create {}: {e}", dir.display())))?;
    }
    std::fs::copy(&release, &run_exe).map_err(|e| {
        Fail::Failed(format!(
            "cannot copy {} over {}: {e}",
            release.display(),
            run_exe.display()
        ))
    })?;
    let installed = std::fs::metadata(&run_exe)
        .and_then(|m| m.modified())
        .map(stamp)
        .unwrap_or_default();
    log(
        &args.log,
        &format!("installed {installed} build into {}", run_exe.display()),
    );

    // --- 5. start it, and make sure it stayed up ---------------------------
    let new_pid = start_detached(&run_exe)
        .map_err(|e| Fail::Failed(format!("cannot start {}: {e}", run_exe.display())))?;
    log(&args.log, &format!("new instance started as pid {new_pid}"));
    std::thread::sleep(START_GRACE);
    if !alive(new_pid) {
        return Err(Fail::Failed(format!(
            "pid {new_pid} died within {} s (the handover file was already consumed: check stderr of a manual start)",
            START_GRACE.as_secs()
        )));
    }
    log(
        &args.log,
        &format!("pid {new_pid} is alive - handover complete"),
    );
    // The request is as one-shot as the plan it produced. Leaving it behind let
    // the NEXT restart carry THIS restart's note - measured 2026-11-27, when a
    // relaunched agent was handed a note 58 minutes old. Refusing to restart
    // without a freshly written request is the point of consuming it.
    if pressed {
        log(
            &args.log,
            "nothing to consume: this restart was pressed, not requested",
        );
    } else {
        match std::fs::remove_file(&args.request) {
            Ok(()) => log(
                &args.log,
                &format!("request consumed: {}", args.request.display()),
            ),
            Err(e) => log(
                &args.log,
                &format!("could not consume the request file: {e}"),
            ),
        }
    }
    Ok(EXIT_OK)
}

/// The instance(s) started from `run_exe`. An exact-path match, not by image
/// name: a verification instance built elsewhere must never be closed.
fn instances(run_exe: &Path) -> Vec<u32> {
    #[cfg(windows)]
    {
        win::instances(run_exe)
    }
    #[cfg(not(windows))]
    {
        let _ = run_exe;
        Vec::new()
    }
}

/// Ask the window to close, wait, then stop it. `true` when the hard stop was
/// needed. Errors mean the process was already gone.
fn close_window(pid: u32, soft: Duration, hard: Duration) -> Result<bool, String> {
    #[cfg(windows)]
    {
        win::close_window(pid, soft, hard)
    }
    #[cfg(not(windows))]
    {
        let _ = (pid, soft, hard);
        Err("nothing to close here".into())
    }
}

fn alive(pid: u32) -> bool {
    #[cfg(windows)]
    {
        win::alive(pid)
    }
    #[cfg(not(windows))]
    {
        // A /proc entry is the Unix liveness answer — no signal, no exec. A
        // zombie still answers true; the app is reparented to the user's init
        // and reaped promptly, so that window is too small to matter.
        std::path::Path::new(&format!("/proc/{pid}")).exists()
    }
}

/// Start the new instance so it outlives this helper: detached from any console
/// and, when the job allows it, out of the job that would take it down with us.
fn start_detached(exe: &Path) -> Result<u32, String> {
    #[cfg(windows)]
    {
        win::start_detached(exe)
    }
    #[cfg(not(windows))]
    {
        let _ = exe;
        Err("nothing to start here".into())
    }
}

#[cfg(test)]
mod tests;
