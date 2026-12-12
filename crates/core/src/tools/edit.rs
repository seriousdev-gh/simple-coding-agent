use serde_json::{Value, json};

use super::hashline::{self, EditState};
use super::{Tool, ToolCtx, ToolResult, arg_bool, arg_str};
use std::sync::Arc;

pub struct EditTool {
    edits: Arc<EditState>,
}

impl EditTool {
    pub fn new(edits: Arc<EditState>) -> Self {
        Self { edits }
    }
}

const REPLACE_DESC: &str = "Replace an exact string in an existing file. `old_string` must match the \
         file content exactly and be unique, otherwise the edit fails; set \
         `replace_all` to replace every occurrence. Read the file first.";

const HASHLINE_DESC: &str = "Apply a line-addressed patch to existing files. Each section starts with the \
file's `[path#TAG]` header copied verbatim from the latest `read` or from a `grep` group \
header (TAG binds the patch to \
that exact snapshot; edits against a since-changed file are rejected, never misapplied). \
Ops address the snapshot's ORIGINAL line numbers: `PUT N.=M:` replaces lines N..M with the \
following `+body` rows; `PUT <N:` inserts before line N; `PUT >N:` inserts after line N; \
`PUT >$:` appends at end of file. `CUT N.=M` deletes the range into the anonymous register, \
`CUT N.=M @name` into a named one; `PUT N.=M @name` / `PUT <N @name` / `PUT >N @name` / \
`PUT >$ @name` (no colon) pastes a register. Body rows begin with `+`; a literal leading \
`+` or `-` is written `++` / `+-`. `REM` deletes the file; `MV \"dest\"` renames it. \
Both need a tag over a file you have seen IN FULL: the header an `edit` result prints is \
only that result's preview window, so read the file again before removing or renaming it, \
and `MV` refuses a destination that already exists. \
Never invent a TAG or line numbers - copy the header. A patch may only replace or cut \
lines that view actually SHOWED you: grep prints matched lines, a ranged read prints its \
window, an edit result prints its preview, so read the rest before touching it. After a \
patch the line numbers renumber: re-read before patching the same file again.";

impl Tool for EditTool {
    fn name(&self) -> &'static str {
        "edit"
    }
    fn description(&self) -> String {
        if self.edits.hashline_on() {
            HASHLINE_DESC.to_string()
        } else {
            REPLACE_DESC.to_string()
        }
    }
    fn parameters(&self) -> Value {
        if self.edits.hashline_on() {
            json!({
                "type": "object",
                "properties": {
                    "input": { "type": "string", "description": "Patch text: [path#TAG] sections with PUT/CUT/REM/MV ops" }
                },
                "required": ["input"]
            })
        } else {
            json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "File path (absolute or relative to session cwd)" },
                    "old_string": { "type": "string", "description": "Exact text to replace" },
                    "new_string": { "type": "string", "description": "Replacement text" },
                    "replace_all": { "type": "boolean", "description": "Replace all occurrences (default false)" }
                },
                "required": ["path", "old_string", "new_string"]
            })
        }
    }
    fn execute(&self, args: &Value, ctx: &ToolCtx) -> ToolResult {
        if self.edits.hashline_on() {
            let input = match arg_str(args, "input") {
                Ok(s) => s,
                Err(e) => return ToolResult::err(e),
            };
            return match hashline::parse_patch(input) {
                Ok(sections) => match hashline::apply_patch(&sections, &ctx.cwd, &self.edits) {
                    Ok(report) => ToolResult::ok(report),
                    Err(e) => ToolResult::err(e),
                },
                Err(e) => ToolResult::err(e),
            };
        }
        let raw = match arg_str(args, "path") {
            Ok(s) => s,
            Err(e) => return ToolResult::err(e),
        };
        if raw.trim().is_empty() {
            return ToolResult::err(
                "path is empty: pass the file's path (absolute or relative to the session cwd)",
            );
        }
        let old = match arg_str(args, "old_string") {
            Ok(s) => s,
            Err(e) => return ToolResult::err(e),
        };
        let new = match arg_str(args, "new_string") {
            Ok(s) => s,
            Err(e) => return ToolResult::err(e),
        };
        let replace_all = arg_bool(args, "replace_all", false);
        if old.is_empty() {
            // `content.replace("", new)` would interleave `new` between every
            // character; hallucinated empty args must never reach that path.
            return ToolResult::err("old_string must not be empty");
        }
        if old == new {
            return ToolResult::err("old_string and new_string are identical");
        }
        let path = match ctx.resolve(raw) {
            Ok(p) => p,
            Err(e) => return ToolResult::err(format!("{e:#}")),
        };
        let content = match std::fs::read_to_string(&path) {
            Ok(c) => c,
            Err(e) => return ToolResult::err(super::file_err("read", &path, &e)),
        };
        // Windows files carry CRLF while the read tool (and therefore the
        // model) shows LF; retry the match with newlines normalized to the
        // file's convention before giving up.
        let (old_eff, new_eff, count) = match content.matches(old).count() {
            0 if content.contains("\r\n") => {
                let o = old.replace("\r\n", "\n").replace('\n', "\r\n");
                let n = new.replace("\r\n", "\n").replace('\n', "\r\n");
                let c = content.matches(o.as_str()).count();
                (o, n, c)
            }
            c => (old.to_string(), new.to_string(), c),
        };
        if count == 0 {
            return ToolResult::err(format!("old_string not found in {}", path.display()));
        }
        if count > 1 && !replace_all {
            return ToolResult::err(format!(
                "old_string matches {count} places in {}; add context to make it unique or set replace_all",
                path.display()
            ));
        }
        let updated = if replace_all {
            content.replace(&old_eff, &new_eff)
        } else {
            content.replacen(&old_eff, &new_eff, 1)
        };
        match std::fs::write(&path, &updated) {
            Ok(()) => {
                self.edits.remember(&path, &hashline::file_hash(&updated));
                ToolResult::ok(format!(
                    "edited {} ({} replacement{})",
                    path.display(),
                    if replace_all { count } else { 1 },
                    if replace_all && count != 1 { "s" } else { "" }
                ))
            }
            Err(e) => ToolResult::err(super::file_err("write", &path, &e)),
        }
    }
}

#[cfg(test)]
mod tests;
