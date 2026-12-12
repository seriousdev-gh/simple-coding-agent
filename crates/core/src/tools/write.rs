use serde_json::{Value, json};

use super::{Tool, ToolCtx, ToolResult, arg_str};

pub struct WriteTool;

impl Tool for WriteTool {
    fn name(&self) -> &'static str {
        "write"
    }
    fn description(&self) -> String {
        "Create a new file or completely overwrite an existing one with the given \
         content. Parent directories are created automatically. Prefer `edit` for \
         changing existing files."
            .to_string()
    }
    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "File path (absolute or relative to session cwd)" },
                "content": { "type": "string", "description": "Full file content to write" }
            },
            "required": ["path", "content"]
        })
    }
    fn execute(&self, args: &Value, ctx: &ToolCtx) -> ToolResult {
        let raw = match arg_str(args, "path") {
            Ok(s) => s,
            Err(e) => return ToolResult::err(e),
        };
        if raw.trim().is_empty() {
            return ToolResult::err(
                "path is empty: pass the file's path (absolute or relative to the session cwd)",
            );
        }
        let content = match arg_str(args, "content") {
            Ok(s) => s,
            Err(e) => return ToolResult::err(e),
        };
        let path = match ctx.resolve(raw) {
            Ok(p) => p,
            Err(e) => return ToolResult::err(format!("{e:#}")),
        };
        if let Some(parent) = path.parent()
            && let Err(e) = std::fs::create_dir_all(parent)
        {
            return ToolResult::err(format!("cannot create {}: {e}", parent.display()));
        }
        let existed = path.exists();
        match std::fs::write(&path, content) {
            Ok(()) => ToolResult::ok(format!(
                "{} {}",
                if existed { "overwrote" } else { "created" },
                path.display()
            )),
            Err(e) => ToolResult::err(super::file_err("write", &path, &e)),
        }
    }
}
