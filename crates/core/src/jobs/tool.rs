//! The `jobs` tool: a session's own view of the background work it started.
//!
//! Four operations on one tool, because they are one question — "what is
//! running, and how do I get an answer out of it" — and a model chooses better
//! from one described surface than from four tools it has to sequence itself.
//! `list` and `wait` read the registry; `kill` is the escape hatch; `output`
//! exists because a notice carries a bounded excerpt, and the alternative is an
//! agent re-running a four-minute command to see the last line of it.
//!
//! Nothing here is stored in the database: the list is this process's, which is
//! also why a session cannot reach another session's jobs — every operation is
//! scoped to [`ToolCtx::session_id`], and a child that asked for its parent's
//! list would be handed work it has no claim on.

use serde_json::{Value, json};
use uuid::Uuid;

use super::{
    DEFAULT_WAIT_SECS, JobRegistry, JobView, MAX_WAIT_SECS, NEVER_POLL, NOTICE_OUTPUT_MAX,
    WaitReport, elapsed_text, middle_cut, no_such_job,
};
use crate::tools::{Tool, ToolCtx, ToolResult, arg_opt_str, arg_opt_u64};

/// The tool. Registered in [`crate::tools::Registry::default_set`], and pointed
/// at a registry only for a session that has it (see [`ToolCtx::jobs`]).
pub struct JobsTool;

impl Tool for JobsTool {
    fn name(&self) -> &'static str {
        "jobs"
    }

    fn description(&self) -> String {
        format!(
            "The background jobs this session started: list them, block until one answers, \
             stop one, read a finished one's full output.\n\n\
             A job starts when you call `bash` or `task` with `{{\"background\":true}}`: that \
             call returns at once with an id (`bg_1`) and the work keeps running while you do \
            anything else. When a job ends its result is DELIVERED to you as a notice in this \
            conversation, and a notice that lands after your turn has ended wakes you with it, \
            so you never have to fetch it — and {NEVER_POLL}\n\n\
             `wait` is the one operation here that blocks; reach for it only when you have \
             nothing left to do until a job lands. The list lives in this process, so a \
             restart empties it, while notices already delivered stay in your context."
        )
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "op": {
                    "type": "string",
                    "enum": ["list", "wait", "kill", "output"],
                    "description": "what to do (default `list`)"
                },
                "id": {
                    "type": "string",
                    "description": "which job, for `kill` and `output` (e.g. \"bg_3\")"
                },
                "ids": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "which jobs to block on for `wait`; empty = any job of \
                                    this session that is still running"
                },
                "timeout": {
                    "type": "integer",
                    "description": format!(
                        "`wait` ceiling in seconds (default {DEFAULT_WAIT_SECS}, max \
                         {MAX_WAIT_SECS}). It returns as soon as ANY waited job ends, so a \
                         batch of jobs needs one call, not one per job."
                    )
                }
            }
        })
    }

    fn execute(&self, args: &Value, ctx: &ToolCtx) -> ToolResult {
        let Some(reg) = ctx.jobs.clone() else {
            // Reachable: the tool is registered for sessions that have a
            // registry, and a run without one (a tool call outside any session)
            // has nothing to scope to. Guessing an owner would put one session's
            // jobs into another's list.
            return ToolResult::err(
                "no job registry for this run: background jobs belong to a session",
            );
        };
        let owner = ctx.session_id;
        let op = arg_opt_str(args, "op").unwrap_or("list");
        match op {
            "list" | "" => list_result(reg.list(owner)),
            "wait" => {
                let ids: Vec<String> = args
                    .get("ids")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                let timeout = arg_opt_u64(args, "timeout")
                    .unwrap_or(DEFAULT_WAIT_SECS)
                    .clamp(1, MAX_WAIT_SECS);
                let report = reg.wait(owner, &ids, std::time::Duration::from_secs(timeout));
                wait_result(&reg, owner, &report, timeout)
            }
            "kill" => match arg_opt_str(args, "id") {
                Some(id) => match reg.kill(owner, id) {
                    Ok(text) => ToolResult::ok(text),
                    Err(e) => ToolResult::err(e),
                },
                None => ToolResult::err("kill needs `id`: which job to stop"),
            },
            "output" => match arg_opt_str(args, "id") {
                Some(id) => match reg.output(owner, id) {
                    Some(text) => {
                        let text = text.trim_end();
                        if text.is_empty() {
                            ToolResult::ok(format!("{id} wrote no output"))
                        } else {
                            ToolResult::ok(text.to_string())
                        }
                    }
                    None => ToolResult::err(no_such_job(id)),
                },
                None => ToolResult::err("output needs `id`: which job's output to read"),
            },
            other => ToolResult::err(format!(
                "unknown op `{other}`: use list, wait, kill or output"
            )),
        }
    }
}

/// The list, oldest job first: the order they were started, which is the order
/// an agent reasons about them in.
fn list_result(jobs: Vec<JobView>) -> ToolResult {
    if jobs.is_empty() {
        return ToolResult::ok(
            "No background jobs. `bash` and `task` start one with {\"background\":true}; \
             jobs of a previous process are not listed here, and their notices are already \
             in your context."
                .to_string(),
        );
    }
    let mut out = format!("{} background job(s):\n", jobs.len());
    for j in &jobs {
        out.push_str(&format!(
            "- {} {} `{}` — {}",
            j.id,
            j.kind.label(),
            j.label,
            j.state()
        ));
        if !j.detail.is_empty() {
            out.push_str(&format!(", {}", j.detail));
        }
        if let Some(child) = j.child {
            out.push_str(&format!(", transcript session {child}"));
        }
        if j.kept > 0 {
            out.push_str(&format!(", {} bytes of output kept", j.kept));
            if j.dropped > 0 {
                out.push_str(&format!(" ({} dropped)", j.dropped));
            }
        }
        out.push('\n');
    }
    let running = jobs.iter().filter(|j| j.running).count();
    if running > 0 {
        out.push_str(&format!(
            "\n{running} still running: their results arrive as notices on their own. \
             {NEVER_POLL}"
        ));
    }
    ToolResult::ok(out)
}

/// What a `wait` answered. A settled job's output is inlined the way a notice
/// inlines it: this call is asked for when the answer is needed NOW, so making
/// the model ask twice is the failure the operation exists to avoid.
fn wait_result(reg: &JobRegistry, owner: Uuid, r: &WaitReport, timeout: u64) -> ToolResult {
    let mut out = String::new();
    for id in &r.unknown {
        out.push_str(&format!("{}\n", no_such_job(id)));
    }
    if r.nothing {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(
            "Nothing of this session is running in the background, so there is nothing to \
             wait for — do not call `wait` again until you have started something.",
        );
        return ToolResult::ok(out);
    }
    for j in &r.settled {
        out.push_str(&format!(
            "{} {} `{}` — {}",
            j.id,
            j.kind.label(),
            j.label,
            j.state()
        ));
        if !j.detail.is_empty() {
            out.push_str(&format!(", {}", j.detail));
        }
        if let Some(child) = j.child {
            out.push_str(&format!(", transcript session {child}"));
        }
        out.push('\n');
        let body = reg.output(owner, &j.id).unwrap_or_default();
        let body = body.trim();
        if body.is_empty() {
            out.push_str("(it wrote no output)\n\n");
        } else {
            let (shown, elided) = middle_cut(body, NOTICE_OUTPUT_MAX);
            out.push_str(&format!(
                "--- output{} ---\n{shown}\n--- end output ---\n\n",
                if elided { " (middle elided)" } else { "" }
            ));
        }
    }
    if !r.pending.is_empty() {
        out.push_str("Still running:\n");
        for j in &r.pending {
            out.push_str(&format!(
                "- {} {} `{}` — running, {}\n",
                j.id,
                j.kind.label(),
                j.label,
                elapsed_text(j.elapsed())
            ));
        }
    }
    if r.timed_out {
        out.push_str(&format!(
            "`wait` gave up after {timeout}s with the jobs above still running. Their results \
             arrive as notices on their own: either do other work, or wait again with a longer \
             `timeout`."
        ));
        return ToolResult::ok(out);
    }
    // What this call took is no longer coming as a notice, and the model cannot
    // know that unless it is told — otherwise it sits waiting for a delivery
    // that was deliberately suppressed.
    out.push_str(
        "These results are yours now; no separate notice follows for them. If this call was \
         interrupted before you read it, `jobs {\"op\":\"output\",\"id\":\"…\"}` still holds \
         what each job wrote.",
    );
    ToolResult::ok(out)
}
