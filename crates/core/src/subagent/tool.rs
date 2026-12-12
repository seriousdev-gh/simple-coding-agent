//! The `task` tool: its schema, and the arguments of one call.
//!
//! The schema advertises NO model and no session id — an agent that could pick its
//! own model or name a session to write into would be spending money nobody chose.
//! Parsing is deliberately strict (`agent` is an existing type, `task` non-empty,
//! at most `MAX_BATCH` items), because a typo in a child's assignment is a child
//! that does the wrong work somewhere the person is not looking.

use super::*;

// ---------------------------------------------------------------------------
// The `task` tool: schema only — the agent loop intercepts its calls
// ---------------------------------------------------------------------------

pub struct TaskTool;

impl Tool for TaskTool {
    fn name(&self) -> &'static str {
        "task"
    }

    fn description(&self) -> String {
        "Run subagents: separate sessions that each do one delegated assignment and report \
back. A child starts with NO knowledge of this conversation, so every `task` must be \
self-contained (which files, which constraints, what \"done\" means) and `context` carries \
what the batch shares. Children run concurrently; they cannot ask the user and cannot spawn \
children of their own.\n\n\
Results: each child's final message, inline, with its session id — opening that session shows \
its full transcript. Budget: a child runs unattended with real tools, so delegate work that \
is genuinely parallel or benefits from a second context (broad read-only research, an \
independent review, two unrelated modules). Do NOT delegate a step you can take yourself in \
a couple of tool calls, and never put two children on the same files.\n\n\
Agent types per item: omit `agent` for `worker` (full toolset), or pick `scout` (read-only \
investigation) — any other name is a file in `.simple-coding-agent/agents/` or \
`~/.simple-coding-agent/agents/`; an unknown name fails the call and lists what exists.

`background: true` starts the same children and answers AT ONCE with one job id per child (`bg_1`) instead of their reports: they keep working while you do something else, and each report is delivered to this session as a notice when its child ends, so there is nothing to poll. Use it for the delegation you would otherwise sit and wait on; `jobs` is where the batch gets listed, waited for or stopped."
            .to_string()
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "context": {
                    "type": "string",
                    "description": "background every child of this call needs: the goal, the \
                                    interfaces they must agree on, constraints. Write it once \
                                    here, not once per task."
                },
                "tasks": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "agent": {
                                "type": "string",
                                "description": "agent type for this item (default: worker)"
                            },
                            "task": {
                                "type": "string",
                                "description": "the complete self-contained assignment for \
                                                this child"
                            }
                        },
                        "required": ["task"]
                    },
                    "description": "one item per subagent, run concurrently"
                },
                "agent": {
                    "type": "string",
                    "description": "agent type, single-spawn form"
                },
                "task": {
                    "type": "string",
                    "description": "the assignment, single-spawn form"
                },
                "background": {
                    "type": "boolean",
                    "description": "start the batch detached and answer immediately with one job id per child instead of their reports (default false)"
                }
            }
        })
    }

    fn execute(&self, _args: &Value, _ctx: &ToolCtx) -> ToolResult {
        // Unreachable in the session loop (it intercepts `task` before the
        // registry runs), exactly like `ask`.
        ToolResult::err("task is handled by the agent loop")
    }
}

/// One unit of work as the model asked for it.
#[derive(Debug, Clone, PartialEq)]
pub struct Spawn {
    pub agent: String,
    pub task: String,
}

/// Accept both wire shapes (batch `{context, tasks[]}` and flat
/// `{agent, task}`) and reject what cannot be run: an empty batch, an empty
/// task text, a batch over [`MAX_BATCH`]. Errors are the text the model reads.
pub fn parse_spawns(args: &Value) -> Result<Vec<Spawn>, String> {
    let mut out: Vec<Spawn> = Vec::new();
    match args.get("tasks").and_then(Value::as_array) {
        Some(items) => {
            for (i, item) in items.iter().enumerate() {
                let task = item
                    .get("task")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|t| !t.is_empty())
                    .ok_or_else(|| format!("tasks[{i}] has no non-empty `task` string"))?;
                out.push(Spawn {
                    agent: item
                        .get("agent")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|a| !a.is_empty())
                        .unwrap_or(DEFAULT_AGENT)
                        .to_string(),
                    task: task.to_string(),
                });
            }
        }
        None => {
            let task = args
                .get("task")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .ok_or_else(|| {
                    "`task` needs either a non-empty `task` string or a `tasks[]` array".to_string()
                })?;
            out.push(Spawn {
                agent: args
                    .get("agent")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|a| !a.is_empty())
                    .unwrap_or(DEFAULT_AGENT)
                    .to_string(),
                task: task.to_string(),
            });
        }
    }
    if out.is_empty() {
        return Err("`tasks[]` is empty: name at least one assignment".to_string());
    }
    if out.len() > MAX_BATCH {
        return Err(format!(
            "{} items in one call exceeds the limit of {MAX_BATCH}; split it into separate \
             `task` calls",
            out.len()
        ));
    }
    Ok(out)
}

/// The shared background of a batch call, for the child's system prompt.
pub(super) fn shared_context(args: &Value) -> Option<&str> {
    args.get("context")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|c| !c.is_empty())
}
