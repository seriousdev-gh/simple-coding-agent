//! Reading a repository the way the panels need it: no git library, one spawned
//! `git` per question, every answer shaped for the reader who asked.
//!
//! The three subjects that lived here are in their own files, re-exported below so
//! callers keep saying `crate::git::log`:
//!   history.rs   commits, the comparison of two revisions, what a branch grew from
//!   changes.rs   the working copy: which files differ, and the two sides of one
//!   worktree.rs  branches, worktrees, and moving a session into one
//!
//! What stays is the one thing all three share: `git` runs the process, and
//! `ok_text` turns a failed exit into a message that names the question that was
//! asked. A git call with a console of its own would flash a terminal on the
//! desktop mid-refresh, so the no-window rule lives here where no subject can
//! forget it.

use anyhow::{Result, anyhow};
use tokio::process::Command;

use crate::proc::NoWindow;

/// Commits, revisions and what a branch grew from.
mod history;
pub use history::*;

/// The working copy: which files differ, and the two sides of one file.
mod changes;
pub use changes::*;

/// Branches, worktrees, and moving a session into one.
mod worktree;
pub use worktree::*;

async fn git(cwd: &str, args: &[&str]) -> Result<std::process::Output> {
    // `no_window()` comes first: it is the only step that needs the owned
    // command, and a git call with a console of its own would flash a terminal
    // on the desktop while the history panel refreshes.
    let out = Command::new("git")
        .no_window()
        .args(args)
        .current_dir(cwd)
        .output()
        .await
        .map_err(|e| anyhow!("git not available: {e}"))?;
    Ok(out)
}

fn ok_text(out: &std::process::Output, ctx: &str) -> Result<String> {
    if !out.status.success() {
        return Err(anyhow!(
            "{ctx} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

/// A revision becomes one git argument, so it must not look like an option and
/// must not smuggle a range: a leading `-` (option injection) and `..` are
/// refused, and only characters a real ref name can hold are allowed at all.
/// Every revision the Changes panel names passes through this on its way to git —
/// branch names, hashes the log printed, and the strings typed into its entries.
fn guard_ref(r: &str) -> Result<()> {
    let ok = !r.is_empty()
        && !r.starts_with('-')
        && !r.contains("..")
        && r.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '/' | '-' | '@' | '~' | '^')
        });
    if ok {
        Ok(())
    } else {
        Err(anyhow!("bad revision: {r:?}"))
    }
}

#[cfg(test)]
mod tests;
