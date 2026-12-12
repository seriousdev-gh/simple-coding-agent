//! The `ask` tool: pause the agent and put a question to the human.
//!
//! The tool itself carries only the schema — the agent loop intercepts calls
//! by name, emits `AgentEvent::AskRequested`, and parks the turn on a
//! oneshot until the UI answers through `Daemon::answer_ask`. The answer
//! text (or "(no answer)" / "(interrupted)") comes back as the tool result.

use serde_json::{Value, json};

use super::{Tool, ToolCtx, ToolResult};

pub struct AskTool;

impl Tool for AskTool {
    fn name(&self) -> &'static str {
        "ask"
    }

    fn description(&self) -> String {
        concat!(
            "Ask the user a question and wait for the answer. Use only for \
             decisions you genuinely cannot make from the environment: ambiguous \
             requirements, destructive or irreversible actions, a choice with \
             materially different outcomes. Do NOT use it for anything you can \
             inspect yourself (files, code, git state, running a check). \
             Phrase the question so a one-line answer suffices; offer `options` \
             when the answer is a pick from a small set (the user may still type \
             free text). The tool result is the user's answer verbatim; \
             '(no answer)' means they dismissed it — proceed with your best \
             judgment and say what you assumed. ",
            // No examples of a path or a separator: what a model must TYPE
            // depends on the call grammar the server's chat template teaches,
            // and an example that is right for JSON is wrong for the
            // XML-parameter grammar (there a typed double backslash arrives as
            // two). The rule below holds under both.
            "Arguments are JSON values: `question` is a string, `options` an \
             array of strings. Escape what JSON escapes — backslashes, quotes, \
             control characters — or the text the user reads is not the text \
             you wrote.",
        )
        .to_string()
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "question": {
                    "type": "string",
                    "description": "the question to show the user"
                },
                "options": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "optional short choices to present as buttons (max ~6)"
                }
            },
            "required": ["question"]
        })
    }

    fn execute(&self, _args: &Value, _ctx: &ToolCtx) -> ToolResult {
        // Unreachable in the session loop (it intercepts `ask` before the
        // registry runs); anything else calling this is a wiring bug.
        ToolResult::err("ask is handled by the agent loop")
    }
}

#[cfg(test)]
mod tests;
