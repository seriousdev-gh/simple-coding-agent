//! The environment a command would have had in the user's own terminal.
//!
//! Two separate facts add up to the bug this module exists for. A person who
//! starts the app from a file manager or a dock icon gets the environment of the
//! desktop session (`systemd --user` / logind), never the environment of their
//! shell — `~/.bashrc` is read by an *interactive* shell, and no shell runs at
//! all when a launcher `exec`s the binary. And the `bash` tool runs its command
//! through `bash -lc` (see `tools/bash.rs`), which is a *login* shell but **not**
//! an interactive one: it reads `/etc/profile` and `~/.profile`, and never
//! `~/.bashrc`, where nvm/pyenv/conda and most hand-written `export`s live. So a
//! variable exported in `~/.bashrc` reaches a command typed in a terminal and
//! reaches nothing here, however the app was started.
//!
//! The fix is two questions asked once per process, in the shape borrowed from
//! hermes-agent's Electron shell (`apps/desktop/electron/shell-path.ts`, which
//! credits VS Code's shell-environment resolution): run the user's shell, have it
//! dump its environment between two sentinel markers, and hand the result to the
//! children the `bash` tool spawns. Two shells, because hermes' single `-ilc` does
//! not do the job it looks like it does: measured here with a real bash and no
//! tty, `bash -ilc` reads `~/.bashrc` **only** when `~/.profile` happens to source
//! it — bash gives `.bashrc` to an interactive *non-login* shell and the profile
//! files to a login one. So the interactive shell is asked for the rc exports, the
//! login shell for the profile ones, and the dumps are merged with the interactive
//! answer winning.
//!
//! Asking once is what makes it affordable. Running every tool command through an
//! interactive shell instead would pay for the rc file per call and mix its
//! banner into the output, and a shell with no tty can even refuse `-i` outright —
//! which is why the combined `-ilc` is kept as a fallback for when neither form
//! answers.
//!
//! Two decisions worth having written down:
//!
//! - **The process env is not rewritten.** `std::env::set_var` races a
//!   concurrent `getenv`, which is why it is `unsafe` in edition 2024, and the
//!   variables are wanted by the *tool's* children rather than by the app. So the
//!   overlay is applied per child in `tools/bash.rs`, and the app keeps the
//!   desktop session's env for what it resolves itself (`Command::new("git")`,
//!   reqwest's proxy lookup).
//! - **Nothing is scrubbed.** The snapshot goes to the child whole, `*_API_KEY`
//!   included, because that is what "as if I had typed it in a terminal" means
//!   here. Both reference agents do the opposite — hermes strips credentials and
//!   forwards by allowlist (`terminal_backends/env_passthrough.py`), Empryo
//!   filters `*_API_KEY|*_SECRET|*_TOKEN|…` (`src/core/spawn.ts`) — so this is a
//!   deliberate difference, not an oversight.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Instant;

#[cfg(unix)]
use std::process::Command;
#[cfg(unix)]
use std::time::Duration;

#[cfg(unix)]
use crate::proc::NoWindow;
#[cfg(unix)]
use std::io::Read;
#[cfg(unix)]
use std::process::Stdio;
#[cfg(unix)]
use std::sync::mpsc;

/// Marks around the dump. The shell's rc file may print a banner, a `tput`
/// sequence or a job-control complaint first, so the payload is taken strictly
/// from between the marks — and from the LAST start mark, because an rc that
/// echoes its own command line would otherwise look like the dump.
pub const SENTINEL_START: &[u8] = b"__SCA_ENV_START__";
pub const SENTINEL_END: &[u8] = b"__SCA_ENV_END__";

/// One attempt gets this long, then its process group is killed. A profile that
/// hangs (a `read`, a `tmux new-session`, an askpass prompt) must not turn into
/// a first tool call that hangs instead.
#[cfg(unix)]
const ATTEMPT_TIMEOUT: Duration = Duration::from_secs(5);
/// How long to keep reading the pipe after the shell is gone: a backgrounded
/// grandchild can hold it open, and waiting on it forever is a hang.
#[cfg(unix)]
const DRAIN_GRACE: Duration = Duration::from_millis(200);

/// The shells to ask, and the order in which their answers win. Measured with a
/// real Linux bash and no tty: `bash -ilc` does **not** read `~/.bashrc` unless
/// `~/.profile` happens to source it — bash reserves `.bashrc` for an interactive
/// *non-login* shell, and a login shell takes the profile files instead. So the
/// interactive shell is asked on its own (it is the one that reads `~/.bashrc`,
/// where nvm/pyenv/conda and the hand-written exports live) and the login shell
/// separately (it is the one that reads `/etc/profile` and `~/.profile`). One
/// dump each, merged with the interactive answer winning.
#[cfg(unix)]
const SOURCES: [(&str, &[&str]); 2] = [("interactive", &["-ic"]), ("login", &["-lc"])];
/// Only when neither answered: a shell that refuses `-i` outright with no tty
/// (hermes hits that with macOS' system bash 3.2) may still answer the combined
/// form, which at least reads the profile files.
#[cfg(unix)]
const FALLBACK: [(&str, &[&str]); 1] = [("interactive-login", &["-ilc"])];

/// `env -0` where it exists (GNU coreutils: NUL-delimited, so a value holding a
/// newline survives intact), plain `env` where it does not (the BSD/macOS one has
/// no `-0`). stderr of the attempt is dropped by the caller: an rc banner is not
/// part of the answer.
pub fn dump_command() -> String {
    format!(
        "printf '%s\\n' {}; {{ env -0 || env; }} 2>/dev/null; printf '%s\\n' {}",
        String::from_utf8_lossy(SENTINEL_START),
        String::from_utf8_lossy(SENTINEL_END)
    )
}

/// The separator of `PATH` on this platform. A parameter of [`merge_path`]
/// rather than read there, so the merge can be tested for either shape on any
/// host.
pub fn path_sep() -> u8 {
    if cfg!(windows) { b';' } else { b':' }
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// The bytes between the LAST start mark and the end mark that follows it, or
/// `None` when the dump is not there at all (a profile that died before printing,
/// or that `exec`'d something else, answers with nothing). The byte right after
/// the start mark is the newline `dump_command` printed: [`parse_entries`] drops
/// it.
pub fn extract_payload(raw: &[u8]) -> Option<&[u8]> {
    let start = raw
        .windows(SENTINEL_START.len())
        .rposition(|w| w == SENTINEL_START)?;
    let from = start + SENTINEL_START.len();
    let end = find(&raw[from..], SENTINEL_END)?;
    Some(&raw[from..from + end])
}

/// Split the dump into `KEY`/`VALUE` pairs. NUL-delimited when the payload holds
/// NULs (`env -0`), line-delimited otherwise (plain `env`, where a value with an
/// embedded newline splits — tolerated, and rarer than the shells with no
/// `env -0`). A chunk with no `=` is not an assignment: it is a banner line or a
/// continuation, and it goes.
pub fn parse_entries(payload: &[u8]) -> Vec<(Vec<u8>, Vec<u8>)> {
    let sep = if payload.contains(&0) { b'\0' } else { b'\n' };
    let mut out = Vec::new();
    for chunk in payload.split(|b| *b == sep) {
        let chunk = match chunk.split_first() {
            Some((b'\n', rest)) => rest,
            _ => chunk,
        };
        if chunk.is_empty() {
            continue;
        }
        let Some(eq) = find(chunk, b"=") else {
            continue;
        };
        if eq == 0 {
            continue;
        }
        out.push((chunk[..eq].to_vec(), chunk[eq + 1..].to_vec()));
    }
    out
}

/// Names a shell sets for itself. These are not the user's variables, and two of
/// them actively hurt: `COLUMNS`/`LINES` as an interactive probe reports them
/// make child programs wrap their output at 80 columns, which is the opposite of
/// what a tool wants, and `BASH_FUNC_*` (shell functions exported into the env,
/// the shellshock shape) carries newlines and a `%` that is not even a legal key
/// off unix.
pub fn is_noise(key: &[u8]) -> bool {
    const NOISE: [&[u8]; 34] = [
        b"_".as_slice(),
        b"SHLVL",
        b"PWD",
        b"OLDPWD",
        b"DIRSTACK",
        b"IFS",
        b"OPTIND",
        b"OPTERR",
        b"PIPESTATUS",
        b"FUNCNAME",
        b"RANDOM",
        b"SECONDS",
        b"SRANDOM",
        b"LINENO",
        b"COLUMNS",
        b"LINES",
        b"PS0",
        b"PS1",
        b"PS2",
        b"PS3",
        b"PS4",
        b"PROMPT_COMMAND",
        b"BASHOPTS",
        b"SHELLOPTS",
        b"BASH",
        b"BASH_VERSION",
        b"BASH_VERSINFO",
        b"BASH_ARGC",
        b"BASH_ARGV",
        b"BASH_LINENO",
        b"BASH_SOURCE",
        b"GROUPS",
        b"EUID",
        b"PPID",
    ];
    NOISE.contains(&key) || key.starts_with(b"BASH_FUNC_") || key.starts_with(SENTINEL_START)
}

/// Merge several `PATH` lists: the ones asked first, then whatever only the
/// launching environment had. That order is what makes `~/.cargo/bin`-style
/// directories win, while a directory injected by the session (a snap or flatpak
/// path no profile mentions) is not lost. Empty items are dropped, and a
/// directory kept once, at its highest-priority position.
pub fn merge_paths(lists: &[&[u8]], current: &[u8], sep: u8) -> Vec<u8> {
    let mut seen: Vec<&[u8]> = Vec::new();
    for list in lists.iter().chain(std::iter::once(&current)) {
        for part in list.split(|b| *b == sep) {
            if part.is_empty() || seen.contains(&part) {
                continue;
            }
            seen.push(part);
        }
    }
    seen.join(&sep)
}

/// One dump against the process' own `PATH` — the case worth naming in a test.
pub fn merge_path(snapshot: &[u8], current: &[u8], sep: u8) -> Vec<u8> {
    merge_paths(&[snapshot], current, sep)
}

/// What to hand a child on top of what it already inherits: every variable the
/// shells exported that is not shell noise, plus one merged `PATH`.
///
/// `sources` is in priority order: the interactive shell first (it read
/// `~/.bashrc`), then the login shell (it read `/etc/profile` and `~/.profile`),
/// then — implicitly, through inheritance — the desktop session. A variable two
/// of them set takes the first answer, because the interactive rc file is the one
/// that has the last word in a terminal.
pub fn overlay_pairs(
    sources: &[&[(&[u8], &[u8])]],
    current_path: &[u8],
    sep: u8,
) -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut out: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
    let mut paths: Vec<&[u8]> = Vec::with_capacity(sources.len());
    for source in sources {
        for (key, value) in *source {
            if is_noise(key) {
                continue;
            }
            if *key == b"PATH" {
                paths.push(*value);
                continue;
            }
            // An earlier shell already answered for this name.
            if out.iter().any(|(k, _)| k.as_slice() == *key) {
                continue;
            }
            out.push((key.to_vec(), value.to_vec()));
        }
    }
    let path = merge_paths(&paths, current_path, sep);
    if !path.is_empty() && path != current_path {
        out.push((b"PATH".to_vec(), path));
    }
    out
}

/// Ordered shells to ask: the user's own (`$SHELL` — where `.bashrc` lives, and
/// what a terminal would have run), then the two system locations.
pub fn shell_candidates(env_shell: Option<&OsStr>) -> Vec<PathBuf> {
    let mut out = Vec::with_capacity(3);
    if let Some(sh) = env_shell {
        let p = PathBuf::from(sh);
        // A bare name in $SHELL is not a path to a shell: resolving it would be a
        // PATH lookup, and the PATH is the very thing that cannot be trusted
        // here. The rule is "names a directory", not `is_absolute` — on Windows
        // `/usr/bin/zsh` is not absolute, and this must read the same on any host
        // for the rule to be testable off unix.
        let names_a_directory = p.parent().is_some_and(|d| !d.as_os_str().is_empty());
        if names_a_directory {
            out.push(p);
        }
    }
    out.push(PathBuf::from("/bin/bash"));
    out.push(PathBuf::from("/bin/sh"));
    out
}

/// The first candidate that is there and executable. `is_executable` is a
/// parameter so the rule can be tested without a `/bin` to agree with.
pub fn pick_shell<F>(env_shell: Option<&OsStr>, is_executable: F) -> Option<PathBuf>
where
    F: Fn(&Path) -> bool,
{
    shell_candidates(env_shell)
        .into_iter()
        .find(|p| is_executable(p.as_path()))
}

/// What the question cost and what answered it. `mode` names the shells whose
/// dumps are in the answer — `interactive+login`, `interactive`, `login`, or the
/// `interactive-login` fallback — and `none` when nothing answered, in which case
/// the tool runs on the desktop env alone, exactly as before this module existed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verdict {
    pub shell: String,
    pub mode: String,
    /// Variables the overlay adds.
    pub added: usize,
    /// Directories `PATH` gains over the process' own.
    pub path_added: usize,
    pub millis: u128,
}

impl Verdict {
    /// The measurements as one line of text. `lifecycle.log` is where a start
    /// records what it knew, and "the tool env did not load" has to be readable
    /// after the fact rather than guessed from a command that failed for a
    /// missing binary. The caller names the event (`lifecycle.line("shellenv",
    /// …)`), so this text carries the numbers only.
    pub fn measurements(&self) -> String {
        format!(
            "shell={} mode={} vars={} path+{} ({} ms)",
            if self.shell.is_empty() {
                "(none)"
            } else {
                &self.shell
            },
            self.mode,
            self.added,
            self.path_added,
            self.millis
        )
    }

    fn none(shell: String, mode: &str, started: Instant) -> Verdict {
        Verdict {
            shell,
            mode: mode.into(),
            added: 0,
            path_added: 0,
            millis: started.elapsed().as_millis(),
        }
    }
}

struct Primed {
    pairs: Vec<(Vec<u8>, Vec<u8>)>,
    verdict: Verdict,
}

static PRIMED: OnceLock<Primed> = OnceLock::new();

/// Ask once; every caller afterwards reads the same answer. `OnceLock` blocks a
/// concurrent second caller instead of letting it start a second probe, so the
/// warm-up thread and a first tool call that beats it share one shell.
fn primed() -> &'static Primed {
    PRIMED.get_or_init(|| {
        let started = Instant::now();
        #[cfg(unix)]
        return prime(started);
        #[cfg(not(unix))]
        {
            // Off unix there is no thin launch env to repair: a GUI process
            // inherits the user environment block the registry holds, and the
            // shells here are found by the rules in `tools/bash.rs`.
            let _ = started;
            Primed {
                pairs: Vec::new(),
                verdict: Verdict::none(String::new(), "skipped", started),
            }
        }
    })
}

#[cfg(unix)]
fn prime(started: Instant) -> Primed {
    let shell = match pick_shell(std::env::var_os("SHELL").as_deref(), is_usable_shell) {
        Some(s) => s,
        None => {
            return Primed {
                pairs: Vec::new(),
                verdict: Verdict::none(String::new(), "none", started),
            };
        }
    };
    let shown = shell.display().to_string();
    let current_path = current_path_bytes();
    // Both shells are asked, each once, and a shell that answers nothing is
    // simply absent from the merge rather than a reason to give up.
    let mut dumps: Vec<(String, EnvPairs)> = Vec::with_capacity(2);
    for (label, flags) in SOURCES {
        if let Some(entries) = ask(&shell, flags) {
            dumps.push(((*label).to_string(), entries));
        }
    }
    if dumps.is_empty() {
        // Neither form was understood by this shell; the combined one at least
        // reads the profile files.
        for (label, flags) in FALLBACK {
            if let Some(entries) = ask(&shell, flags) {
                dumps.push(((*label).to_string(), entries));
            }
        }
    }
    if dumps.is_empty() {
        return Primed {
            pairs: Vec::new(),
            verdict: Verdict::none(shown, "none", started),
        };
    }
    let refs: Vec<Vec<(&[u8], &[u8])>> = dumps
        .iter()
        .map(|(_, dump)| {
            dump.iter()
                .map(|(k, v)| (k.as_slice(), v.as_slice()))
                .collect()
        })
        .collect();
    let sources: Vec<&[(&[u8], &[u8])]> = refs.iter().map(|r| r.as_slice()).collect();
    let pairs = overlay_pairs(&sources, &current_path, path_sep());
    // The numbers are read here, before `pairs` moves into the answer.
    let added = pairs.len();
    let path_added = pairs
        .iter()
        .find(|(k, _)| k == b"PATH")
        .map(|(_, v)| path_count(v).saturating_sub(path_count(&current_path)))
        .unwrap_or(0);
    let mode = dumps
        .iter()
        .map(|(label, _)| label.as_str())
        .collect::<Vec<_>>()
        .join("+");
    Primed {
        verdict: Verdict {
            shell: shown,
            mode,
            added,
            path_added,
            millis: started.elapsed().as_millis(),
        },
        pairs,
    }
}

/// The variables to add to a child's environment, on top of what it inherits.
/// Empty when the probe found nothing (or off unix, where there is nothing to
/// find) — an empty overlay leaves the child exactly as this app's launcher made
/// it, which is the honest fallback.
pub fn overlay() -> Vec<(OsString, OsString)> {
    primed()
        .pairs
        .iter()
        .map(|(k, v)| (os_from_bytes(k), os_from_bytes(v)))
        .collect()
}

/// The verdict of the one question, asking it if nobody has yet.
pub fn verdict() -> Verdict {
    primed().verdict.clone()
}

/// Ask at a moment of your choosing, so the first tool call does not pay for the
/// shell's rc file. The same answer as [`verdict`], named for the call site.
pub fn warm() -> Verdict {
    verdict()
}

fn os_from_bytes(bytes: &[u8]) -> OsString {
    #[cfg(unix)]
    {
        std::os::unix::ffi::OsStringExt::from_vec(bytes.to_vec())
    }
    #[cfg(not(unix))]
    {
        String::from_utf8_lossy(bytes).into_owned().into()
    }
}

#[cfg(unix)]
fn bytes_of(s: &OsStr) -> Vec<u8> {
    std::os::unix::ffi::OsStrExt::as_bytes(s).to_vec()
}

#[cfg(unix)]
fn path_count(path: &[u8]) -> usize {
    path.split(|b| *b == b':').filter(|p| !p.is_empty()).count()
}

#[cfg(unix)]
fn current_path_bytes() -> Vec<u8> {
    std::env::var_os("PATH")
        .map(|p| bytes_of(&p))
        .unwrap_or_default()
}

#[cfg(unix)]
fn is_usable_shell(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

/// One shell's environment as (key, value) byte pairs — `ask`'s answer.
#[cfg(unix)]
type EnvPairs = Vec<(Vec<u8>, Vec<u8>)>;

/// One attempt: `shell <flags> '<dump>'` with nowhere to read from and nothing on
/// stderr, its stdout read in a thread so a large environment cannot fill the
/// pipe and deadlock the shell before it prints the end mark.
#[cfg(unix)]
fn ask(shell: &Path, flags: &[&str]) -> Option<EnvPairs> {
    let mut cmd = Command::new(shell).no_window();
    cmd.args(flags)
        .arg(dump_command())
        // Nothing to type into: a profile that reads stdin gets EOF now rather
        // than an invisible terminal until the timeout kills it.
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    // Own process group, so the timeout kills the profile's whole tree: a profile
    // that backgrounded something leaves nothing holding the shell open.
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd.spawn().ok()?;
    let reader = child.stdout.take().map(spawn_reader)?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if started.elapsed() > ATTEMPT_TIMEOUT => {
                kill_group(&mut child);
                let _ = child.wait();
                // A profile that printed the dump and then wedged still answers:
                // what was read is the evidence, not how the child ended.
                break;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let raw = reader.collect();
    let payload = extract_payload(&raw)?;
    let entries = parse_entries(payload);
    (!entries.is_empty()).then_some(entries)
}

/// A thread that copies a pipe into a channel in chunks, so the caller can
/// collect with a deadline instead of blocking on a pipe a grandchild holds.
#[cfg(unix)]
fn spawn_reader(mut pipe: std::process::ChildStdout) -> Reader {
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    std::thread::spawn(move || {
        let mut buf = [0u8; 8192];
        loop {
            match pipe.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if tx.send(buf[..n].to_vec()).is_err() {
                        break;
                    }
                }
            }
        }
    });
    Reader { rx }
}

#[cfg(unix)]
struct Reader {
    rx: mpsc::Receiver<Vec<u8>>,
}

#[cfg(unix)]
impl Reader {
    /// Everything that arrived, waiting at most [`DRAIN_GRACE`] for each next
    /// chunk. The child is gone by the time this runs; a grandchild that keeps
    /// the pipe open costs 200 ms here and nothing afterwards.
    fn collect(self) -> Vec<u8> {
        let mut out = Vec::new();
        while let Ok(chunk) = self.rx.recv_timeout(DRAIN_GRACE) {
            out.extend_from_slice(&chunk);
        }
        out
    }
}

#[cfg(unix)]
fn kill_group(child: &mut std::process::Child) {
    // The probe was spawned with process_group(0), so its group is its own —
    // but the delivery goes through `kill_pid`, which re-verifies that from
    // /proc and uses direct killpg(2)/kill(2) syscalls: exec'ing
    // `kill -9 -<pid>` is what the corporate EDR on these laptops kills the
    // exec'er's process group over (2026-12-09). Same shape as
    // `kill_tree` in `tools/bash.rs`.
    crate::tools::bash::kill_pid(child.id());
    let _ = child.kill();
}

#[cfg(test)]
mod tests;
