use std::path::Path;

use crate::agents_md;
use crate::memory;
use crate::skills;

/// Assemble the session system prompt: identity + environment + tool notes +
/// the project's instruction files (`AGENTS.md`) + injected memory + available
/// skills.
/// The session id is part of the environment: an agent that wants to hand its
/// own session over to a restart (skill `go-run-yourself`) must be able to
/// name it — `--open <id>` is the only way to reopen a session.
///
/// NOTHING in here may be a function of the clock finer than a day, and nothing
/// per-session-state: this text is the FIRST message, so one changed byte in it
/// discards the inference engine's prefix cache for the whole request. Measured
/// here: a `(last updated 51 min ago)` stamp of the todo list — the
/// one thing in this prompt that used to tick — costed the entire conversation's
/// prefill on every user message (only ~6.2k of 33.5k prompt tokens were then
/// `reused`, `/metrics`). The work list therefore rides on a row appended to the
/// end of the history instead (`tools::todo::PLAN_NOTICE`); the reference moved
/// its own volatile line out for the same reason (oh-my-pi
/// `session/date-cwd-reminder.ts`, #7404: "the system prompt must stay
/// byte-stable … invalidated the whole tool array"), and both todo extensions
/// surveyed keep the list in the tool result and never in the standing prompt.
pub fn build_system_prompt(cwd: &str, session_id: uuid::Uuid) -> String {
    let mut p = String::new();
    // "Unexpected repo changes are the user's; adapt" is oh-my-pi's line taken
    // verbatim (`packages/coding-agent/src/prompts/system/system-prompt.md`). The
    // second half of its bullet — user-reported errors are ground truth, NEVER
    // rerun checks to confirm them — is deliberately NOT copied: this harness'
    // standing rule is the other way round ("verify, then claim", and a green
    // check is what a claim is made of). The clause is worded as an instruction
    // about READING, because that is when the surprise is met: a file that
    // disagrees with the last one read is a file someone else changed, and the
    // failure mode is restoring the expectation instead of the reality.
    p.push_str(
        "You are Simple Coding Agent, a coding agent running in a desktop app. \
         You work directly in the session working directory.\n\n\
         # Working rules\n\
         - Take actions rather than describing them; use tools to make changes.\n\
         - Unexpected repo changes are the user's; adapt: whatever differs from the \
           last thing you read was changed beside you, so re-read it instead of \
           restoring your own expectation of the file.\n\
         - Read before editing; keep edits minimal and consistent with the codebase.\n\
         - When the task is done, state what changed and how it was verified.\n\
         - Ask the user only when a blocking decision truly cannot be inferred.\n\
          - In your answers, a mention of a file that exists (e.g. \
            `crates/gui/src/app.rs:120`) becomes a clickable link in the app \
            that opens the file — at that line when the mention carries one. \
            Plain mentions are picked up automatically; no special formatting \
            is needed, and a file that does not exist stays plain text.\n\
         - Rows this harness writes arrive with the `system` role, never as user \
           messages: they are instructions from this app. Follow them, and never \
           attribute them to the user.\n\n",
    );
    p.push_str("# Environment\n");
    p.push_str(&format!("- Working directory: {cwd}\n"));
    p.push_str(&format!("- Session id: {session_id}\n"));
    p.push_str(&format!(
        "- Host: {} ({})\n",
        std::env::consts::OS,
        std::env::consts::ARCH
    ));
    p.push_str(&format!(
        "- Date: {}\n\n",
        chrono::Local::now().date_naive()
    ));

    let cwd_path = Path::new(cwd);
    // Repo instructions go in before memory: they are what a person wrote for
    // this project, while memory is what the agent noted — and when the two
    // disagree, the project file is the one that should be read first.
    if let Some(rules) = agents_md::prompt_block(cwd_path) {
        p.push_str(&rules);
        p.push('\n');
    }
    if let Some(mem) = memory::load_memory(cwd_path) {
        p.push_str(&mem);
        p.push('\n');
    }
    if let Some(sk) = skills::skills_section(cwd_path) {
        p.push_str(&sk);
        p.push('\n');
    }
    // The work list is deliberately absent — see the note above and
    // `tools::todo::plan_restatement`, which restates it at the tail only when
    // what remains of the history no longer shows the `todo` call that wrote it.
    p
}

#[cfg(test)]
mod tests;
