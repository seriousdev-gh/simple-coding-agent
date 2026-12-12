use serde_json::{Value, json};

use std::sync::Arc;

use super::{Tool, ToolCtx, ToolResult, arg_opt_str, arg_opt_u64, arg_str, hashline};

const DEFAULT_MAX_MATCHES: u64 = 200;

pub struct GrepTool {
    edits: Arc<hashline::EditState>,
}

impl GrepTool {
    pub fn new(edits: Arc<hashline::EditState>) -> Self {
        Self { edits }
    }
}

impl Tool for GrepTool {
    fn name(&self) -> &'static str {
        "grep"
    }
    fn description(&self) -> String {
        "Search file contents with a regular expression (Rust regex syntax). \
         Walks the session directory recursively, honoring .gitignore and hidden \
         files rules. Plain mode returns `path:line: text`. In hashline edit mode \
         results are grouped per file under a `[path#TAG]` header with `*N: text` \
         rows: that tag addresses this exact content for the `edit` tool, but \
         grep showed only the matched lines, so a patch may touch only those — \
         read the file before replacing anything else. Optional `glob` filters \
         file names; matching is case-sensitive by default, set `case` false for \
         case-insensitive."
            .to_string()
    }
    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "pattern": { "type": "string", "description": "Regular expression" },
                "path": { "type": "string", "description": "Subdirectory or file to search (default: session cwd)" },
                "glob": { "type": "string", "description": "Glob filter for file names, e.g. *.rs" },
                "case": { "type": "boolean", "description": "Case-sensitive matching" },
                "max_matches": { "type": "integer", "description": "Stop after this many matches (default 200)" }
            },
            "required": ["pattern"]
        })
    }
    fn execute(&self, args: &Value, ctx: &ToolCtx) -> ToolResult {
        let pattern = match arg_str(args, "pattern") {
            Ok(s) => s,
            Err(e) => return ToolResult::err(e),
        };
        let root = match arg_opt_str(args, "path") {
            Some(p) => match ctx.resolve(p) {
                Ok(p) => p,
                Err(e) => return ToolResult::err(format!("{e:#}")),
            },
            None => ctx.cwd.clone(),
        };
        let glob = arg_opt_str(args, "glob").map(str::to_string);
        let case_sensitive = args.get("case").and_then(Value::as_bool).unwrap_or(true);
        let max_matches = arg_opt_u64(args, "max_matches").unwrap_or(DEFAULT_MAX_MATCHES);

        let re = match regex::RegexBuilder::new(pattern)
            .case_insensitive(!case_sensitive)
            .build()
        {
            Ok(re) => re,
            Err(e) => return ToolResult::err(format!("bad regex: {e}")),
        };

        let mut walker = ignore::WalkBuilder::new(&root);
        walker.hidden(true).git_ignore(true).ignore(true);

        let hashline_out = self.edits.hashline_on();
        let mut out = String::new();
        let mut found = 0u64;
        let mut capped = false;
        for entry in walker.build() {
            let Ok(entry) = entry else { continue };
            if !entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
                continue;
            }
            let path = entry.path();
            if let Some(g) = &glob
                && !glob_match(g, path, &pathdiff(path, &root))
            {
                continue;
            }
            // Skip huge files cheaply. Files containing NUL are treated as
            // binary and skipped WITHOUT matching: SQLite databases and WALs
            // are mostly-valid UTF-8 (NUL is legal), and reading them as text
            // once streamed stored system prompts straight into tool output,
            // where the model (rightly) read them as prompt injection.
            if entry
                .metadata()
                .map(|m| m.len() > 2_000_000)
                .unwrap_or(true)
            {
                continue;
            }
            let Ok(content) = std::fs::read_to_string(path) else {
                continue;
            };
            if content.contains('\0') {
                continue;
            }
            let rel = pathdiff(path, &ctx.cwd);
            let mut grouped = false;
            let mut tag = String::new();
            let mut shown: Vec<usize> = Vec::new();
            let mut hit_cap = false;
            for (i, line) in content.lines().enumerate() {
                if !re.is_match(line) {
                    continue;
                }
                // Long minified lines would balloon the result before the
                // registry clamp; keep a sane per-line window.
                if hashline_out {
                    if !grouped {
                        tag = hashline::file_hash(&content);
                        if !out.is_empty() {
                            out.push('\n');
                        }
                        out.push_str(&format!("[{rel}#{tag}]\n"));
                        grouped = true;
                    }
                    out.push_str(&format!("*{}: {}\n", i + 1, clip_line(line.trim_end())));
                } else {
                    out.push_str(&format!(
                        "{}:{}: {}\n",
                        rel,
                        i + 1,
                        clip_line(line.trim_end())
                    ));
                }
                shown.push(i + 1);
                found += 1;
                if found >= max_matches {
                    hit_cap = true;
                    break;
                }
            }
            // Registered even when this file tripped the cap: the header was
            // printed, so the model may hold a patch against this tag, and
            // "tag invented" would be a lie about where it came from.
            if grouped {
                self.edits.note_matches(path, &tag, &shown);
            }
            if hit_cap {
                capped = true;
                break;
            }
        }
        if found == 0 {
            return ToolResult::ok("no matches");
        }
        if capped {
            out.push_str(&format!(
                "\n[stopped at {max_matches} matches; narrow the pattern or raise max_matches]"
            ));
        }
        ToolResult::ok(out)
    }
}

/// Glob match supporting *, ?, ** and {a,b}. The pattern is tried against the
/// absolute path, the walk-root-relative path `rel` (so `src/*.rs` matches
/// files under `src/` inside the search root) and the basename.
pub(crate) fn glob_match(pattern: &str, path: &std::path::Path, rel: &str) -> bool {
    let abs = path.to_string_lossy().replace('\\', "/");
    glob_match_one(pattern, &abs)
        || glob_match_one(pattern, rel)
        || path
            .file_name()
            .map(|n| glob_match_one(pattern, &n.to_string_lossy()))
            .unwrap_or(false)
}

fn glob_match_one(pattern: &str, text: &str) -> bool {
    match glob_to_regex(pattern) {
        Some(re) => regex::RegexBuilder::new(&format!("^{re}$"))
            .build()
            .map(|r| r.is_match(text))
            .unwrap_or(false),
        None => false,
    }
}

/// Translate a glob into regex source: `*`/`?` stay within one path segment,
/// `**` crosses segments, `{a,b}` branches are translated recursively so globs
/// inside a branch (`{*.rs,*.md}`) keep working.
fn glob_to_regex(pattern: &str) -> Option<String> {
    let chars: Vec<char> = pattern.chars().collect();
    let mut re = String::new();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '*' => {
                if chars.get(i + 1) == Some(&'*') {
                    i += 1;
                    if chars.get(i + 1) == Some(&'/') {
                        i += 1;
                        re.push_str("(?:.*/)?");
                    } else {
                        re.push_str(".*");
                    }
                } else {
                    re.push_str("[^/]*");
                }
            }
            '?' => re.push_str("[^/]"),
            '{' => {
                let mut depth = 0usize;
                let mut end = None;
                for (j, c) in chars[i..].iter().enumerate() {
                    match c {
                        '{' => depth += 1,
                        '}' => {
                            depth -= 1;
                            if depth == 0 {
                                end = Some(i + j);
                                break;
                            }
                        }
                        _ => {}
                    }
                }
                match end {
                    Some(e) => {
                        let mut branches = Vec::new();
                        let mut depth = 0usize;
                        let mut start = i + 1;
                        for j in i + 1..e {
                            match chars[j] {
                                '{' => depth += 1,
                                '}' => depth -= 1,
                                ',' if depth == 0 => {
                                    branches.push(chars[start..j].iter().collect::<String>());
                                    start = j + 1;
                                }
                                _ => {}
                            }
                        }
                        branches.push(chars[start..e].iter().collect::<String>());
                        let mut parts = String::new();
                        for b in &branches {
                            let r = glob_to_regex(b)?;
                            if !parts.is_empty() {
                                parts.push('|');
                            }
                            parts.push_str(&r);
                        }
                        re.push_str("(?:");
                        re.push_str(&parts);
                        re.push(')');
                        i = e;
                    }
                    None => re.push_str("\\{"),
                }
            }
            c => re.push_str(&regex::escape(&c.to_string())),
        }
        i += 1;
    }
    Some(re)
}

/// Clip a match line to a fixed byte window on a char boundary.
fn clip_line(s: &str) -> &str {
    let mut end = s.len().min(400);
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

pub(crate) fn pathdiff(path: &std::path::Path, base: &std::path::Path) -> String {
    path.strip_prefix(base)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn m(pattern: &str, rel: &str) -> bool {
        glob_match(pattern, Path::new(rel), rel)
    }

    #[test]
    fn directory_prefixed_pattern_matches_under_walk_root() {
        // The pattern example from the glob tool schema: relative form must
        // match, not just absolute paths or basenames.
        assert!(m("src/**/*.{ts,tsx}", "src/components/app.tsx"));
        assert!(!m("src/**/*.{ts,tsx}", "lib/app.tsx"));
        assert!(m("src/*.rs", "src/main.rs"));
        assert!(!m("src/*.rs", "src/deep/main.rs"));
    }

    #[test]
    fn braces_keep_glob_semantics_and_nest() {
        assert!(m("*.{rs,md}", "readme.md"));
        assert!(m("**/*.{ts,tsx}", "a/b/c.tsx"));
        assert!(m("{src,tests}/**/*.{rs,toml}", "tests/one.rs"));
        assert!(m("*.{rs,{md,toml}}", "a.toml")); // nested braces
    }

    #[test]
    fn starstar_crosses_segments_star_does_not() {
        assert!(m("**/*.rs", "a/b/c.rs"));
        assert!(m("**/*.rs", "c.rs"));
        // Documented basename fallback: a bare pattern also matches nested files.
        assert!(m("*.rs", "a/c.rs"));
        assert!(m("a/?/c.rs", "a/b/c.rs"));
        assert!(!m("a/?/c.rs", "a/b/d/c.rs"));
    }

    /// Hashline mode gives grep the same anchor `read` prints, so a search can
    /// lead straight into a patch — over the lines the search showed, which is
    /// the part `hashline::tests` pins from the other side.
    #[test]
    fn hashline_mode_prints_editable_anchors_and_plain_mode_stays_plain() {
        let dir = crate::testing::tmp("grep-anchors");
        let body = "one\nneedle\nthree\nneedle\n";
        std::fs::write(dir.join("a.txt"), body).unwrap();
        let edits = std::sync::Arc::new(hashline::EditState::new());
        let tool = GrepTool::new(edits.clone());
        let ctx = ToolCtx::new(&dir);
        let args = json!({"pattern": "needle"});

        assert_eq!(
            tool.execute(&args, &ctx).output,
            "a.txt:2: needle\na.txt:4: needle\n"
        );

        edits.set_hashline(true);
        let tag = hashline::file_hash(body);
        assert_eq!(
            tool.execute(&args, &ctx).output,
            format!("[a.txt#{tag}]\n*2: needle\n*4: needle\n")
        );
        // the header is a real anchor: a patch on a shown line applies
        let patch = format!("[a.txt#{tag}]\nPUT 2.=2:\n+NEEDLE\n");
        hashline::apply_patch(&hashline::parse_patch(&patch).unwrap(), &dir, &edits).unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join("a.txt")).unwrap(),
            "one\nNEEDLE\nthree\nneedle\n"
        );
    }
}
