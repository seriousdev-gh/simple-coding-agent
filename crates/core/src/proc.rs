//! One Windows detail every spawn site needs, in one place, because the symptom
//! shows up on the desktop rather than in a test.
//!
//! The release GUI is built as a subsystem app (`windows_subsystem = "windows"`
//! in `crates/gui/src/main.rs`), so the agent process owns no console. Windows
//! then hands every console program it spawns — `bash.exe` on each `bash` tool
//! call, `git.exe` for the history panel — a console of its own, and a new
//! console comes with a window: a terminal that appeared for the length of every
//! tool call and vanished when the command finished. `CREATE_NO_WINDOW` gives the
//! child the console it insists on without the window; the stdio the caller
//! configured (pipes, null) is untouched.
//!
//! A headless test cannot see this. A `cargo test` process HAS a console, so its
//! children inherit that one and never need a window; the check that catches the
//! bug is a live instance asking a child what console window it was given
//! (`GetConsoleWindow` via `Add-Type` in a PowerShell child): a handle before this
//! flag existed, `0x0` after it.

/// `CREATE_NO_WINDOW` (wincon.h) — console allocated, no window.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Spawn without letting the child open a console window. No-op off Windows,
/// where there is no such thing.
///
/// Call it on the owned command, BEFORE the builder chain: the builder methods
/// hand back `&mut Command`, and a method taking `self` cannot be called on them,
/// so a misplaced call is a compile error rather than a silent window.
pub trait NoWindow: Sized {
    fn no_window(self) -> Self;
}

impl NoWindow for std::process::Command {
    fn no_window(self) -> Self {
        let mut cmd = self;
        set_no_window(&mut cmd);
        cmd
    }
}

impl NoWindow for tokio::process::Command {
    fn no_window(self) -> Self {
        let mut cmd = self;
        set_no_window_tokio(&mut cmd);
        cmd
    }
}

#[cfg(windows)]
fn set_no_window(cmd: &mut std::process::Command) {
    use std::os::windows::process::CommandExt;
    cmd.creation_flags(CREATE_NO_WINDOW);
}

/// Off Windows there is no console window to hide.
#[cfg(not(windows))]
fn set_no_window(_cmd: &mut std::process::Command) {}

#[cfg(windows)]
fn set_no_window_tokio(cmd: &mut tokio::process::Command) {
    cmd.creation_flags(CREATE_NO_WINDOW);
}

/// Off Windows there is no console window to hide.
#[cfg(not(windows))]
fn set_no_window_tokio(_cmd: &mut tokio::process::Command) {}

#[cfg(test)]
mod tests;
