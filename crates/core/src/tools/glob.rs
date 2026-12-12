use serde_json::{Value, json};

use super::grep::{glob_match, pathdiff};
use super::{Tool, ToolCtx, ToolResult, arg_opt_str, arg_opt_u64, arg_str};

const DEFAULT_LIMIT: u64 = 200;

pub struct GlobTool;

impl Tool for GlobTool {
    fn name(&self) -> &'static str {
        "glob"
    }
    fn description(&self) -> String {
        "List files in the session directory whose path matches a glob pattern \
         (supports *, **, ?, {a,b}), honoring .gitignore. Results are relative \
         paths sorted by newest modification first."
            .to_string()
    }
    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "pattern": { "type": "string", "description": "Glob pattern, e.g. **/*.rs or src/**/*.{ts,tsx}" },
                "path": { "type": "string", "description": "Subdirectory to search (default: session cwd)" },
                "limit": { "type": "integer", "description": "Max results (default 200)" }
            },
            "required": ["pattern"]
        })
    }
    fn execute(&self, args: &Value, ctx: &ToolCtx) -> ToolResult {
        let pattern = match arg_str(args, "pattern") {
            Ok(p) => p.to_string(),
            Err(e) => return ToolResult::err(e),
        };
        let root = match arg_opt_str(args, "path") {
            Some(p) => match ctx.resolve(p) {
                Ok(p) => p,
                Err(e) => return ToolResult::err(format!("{e:#}")),
            },
            None => ctx.cwd.clone(),
        };
        let limit = arg_opt_u64(args, "limit").unwrap_or(DEFAULT_LIMIT) as usize;

        let mut walker = ignore::WalkBuilder::new(&root);
        walker.hidden(true).git_ignore(true).ignore(true);

        let mut hits: Vec<(std::time::SystemTime, String)> = Vec::new();
        for entry in walker.build() {
            let Ok(entry) = entry else { continue };
            if !entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
                continue;
            }
            let path = entry.path();
            if !glob_match(&pattern, path, &pathdiff(path, &root)) {
                continue;
            }
            let mtime = entry
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
            hits.push((mtime, pathdiff(path, &ctx.cwd)));
        }
        if hits.is_empty() {
            return ToolResult::ok("no files matched");
        }
        hits.sort_by_key(|h| std::cmp::Reverse(h.0));
        let total = hits.len();
        let mut out = String::new();
        for (_, rel) in hits.into_iter().take(limit) {
            out.push_str(&rel);
            out.push('\n');
        }
        if total > limit {
            out.push_str(&format!("\n[{total} matches, showing newest {limit}]"));
        }
        ToolResult::ok(out)
    }
}
