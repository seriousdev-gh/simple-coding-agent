//! The agent types a `task` item can name: the two that ship in the binary and
//! the `.md` files a project adds.
//!
//! A file defines a TYPE, never a model: the file says what the child is for and
//! which tools it may hold, and the model stays on the spawner's session, where the
//! person who pays for it can see it. A definition that could switch a model would
//! be a config file with a budget of its own.

use super::*;

/// The agent types that ship with the harness. Two is enough for a harness
/// this size: one that can change files, one that can only look. Anything else
/// is a file in `.simple-coding-agent/agents/`.
///
/// Neither type names `ask` or `task` — and a definition that did would not
/// get them either: [`child_registry`] strips both names from any toolset, and
/// the loop refuses either pseudo-tool for a registry that lacks it.
fn bundled_defs() -> Vec<AgentDef> {
    vec![
        AgentDef {
            name: "worker".to_string(),
            description: "General-purpose worker: full toolset, edits files and runs commands."
                .to_string(),
            tools: None,
            scope: "bundled",
            body: WORKER_BODY.to_string(),
        },
        AgentDef {
            name: "scout".to_string(),
            description: "Read-only investigator: search and read only, never writes. \
                          Use for codebase research whose result the caller re-derives itself."
                .to_string(),
            tools: Some(vec!["read".into(), "grep".into(), "glob".into()]),
            scope: "bundled",
            body: SCOUT_BODY.to_string(),
        },
    ]
}

const WORKER_BODY: &str = "Do the assignment you are given, with tools, in the working \
directory you were put in.\n\
- Finish exactly this assignment and nothing else. Do not fix unrelated things you notice, \
and do not create documentation files unless the assignment asks for one.\n\
- Read before editing; keep edits minimal and consistent with the surrounding code.\n\
- Prefer editing existing files over creating new ones. Do not commit, push or restart the \
app unless the assignment explicitly says to.\n\
- If the assignment is ambiguous, choose the boring reading and say in your report what you \
assumed.";

/// Discover agent types: bundled first, then global, then project files, with
/// later scopes overriding an earlier definition of the same name (the same
/// precedence [`crate::skills`] uses). Re-read per call, so a definition added
/// during a session is live on the next spawn.
pub fn discover_agents(cwd: &Path) -> Vec<AgentDef> {
    let mut by_name: std::collections::BTreeMap<String, AgentDef> = Default::default();
    for def in bundled_defs() {
        by_name.insert(def.name.clone(), def);
    }
    for (dir, scope) in agents_dirs(cwd) {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        paths.sort();
        for path in paths {
            if path.extension().and_then(|e| e.to_str()) != Some("md") {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            let stem = path
                .file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default();
            if let Some(def) = parse_agent_file(&text, &stem, scope) {
                by_name.insert(def.name.clone(), def);
            }
        }
    }
    by_name.into_values().collect()
}

/// Parse `<dir>/<name>.md`: an optional `---` frontmatter block with
/// `name:`/`description:`/`tools:` (CSV), then the role body. A file with no
/// description still works — the fallbacks are the filename and the first
/// non-empty body line, so a one-file agent type costs two lines.
pub fn parse_agent_file(text: &str, stem: &str, scope: &'static str) -> Option<AgentDef> {
    let mut name = String::new();
    let mut description = String::new();
    let mut tools: Option<Vec<String>> = None;
    let mut body = text;
    if let Some(rest) = text.strip_prefix("---")
        && let Some(end) = rest.find("\n---")
    {
        for line in rest[..end].lines() {
            if let Some(v) = line.strip_prefix("name:") {
                name = v.trim().trim_matches('"').to_string();
            } else if let Some(v) = line.strip_prefix("description:") {
                description = v.trim().trim_matches('"').to_string();
            } else if let Some(v) = line.strip_prefix("tools:") {
                let list: Vec<String> = v
                    .trim()
                    .trim_matches(['[', ']', '"', ' '])
                    .split(',')
                    .map(|t| t.trim().trim_matches('"').to_string())
                    .filter(|t| !t.is_empty())
                    .collect();
                tools = Some(list);
            }
        }
        body = &rest[end + 4..];
    }
    if name.is_empty() {
        name = stem.to_string();
    }
    // `main`/`sub` would read as instructions about the harness itself, and an
    // empty body is not an agent. (oh-my-pi reserves these two names too.)
    if name.is_empty() || matches!(name.to_lowercase().as_str(), "main" | "sub") {
        return None;
    }
    if description.is_empty() {
        description = body
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty() && !l.starts_with('#'))
            .unwrap_or("no description")
            .chars()
            .take(160)
            .collect();
    }
    // `tools:` with nothing in it means "the default toolset", not "no tools":
    // a child with no tools cannot do anything, and an empty frontmatter key is
    // a typo, not a policy.
    let tools = tools.filter(|l| !l.is_empty());
    Some(AgentDef {
        name,
        description,
        tools,
        body: body.trim().to_string(),
        scope,
    })
}

// ---------------------------------------------------------------------------
// Agent definitions
// ---------------------------------------------------------------------------

/// One agent type: what it is called, when to pick it, which tools it gets,
/// and the role text that opens its system prompt.
#[derive(Debug, Clone)]
pub struct AgentDef {
    pub name: String,
    pub description: String,
    /// `None` = the default worker toolset; `Some` = exactly these names.
    pub tools: Option<Vec<String>>,
    pub body: String,
    /// "bundled" | "global" | "project" — for the error text that lists types.
    pub scope: &'static str,
}
const SCOUT_BODY: &str = "Investigate, read-only, and hand back what another agent can use \
without re-reading everything.\n\
- Open with a broad search (grep/glob), then read only the sections that matter. Avoid \
full-file reads unless the file is small.\n\
- If a search comes back empty, try at least one other strategy (different pattern, broader \
path, sibling naming) before concluding the target is absent.\n\
- Report: the answer first, then each relevant location as `path:line` with what is there, \
then how the pieces connect. Include the complete deliverable when the assignment asks for a \
table, list or audit — the caller will not open the files again.";
fn agents_dirs(cwd: &Path) -> Vec<(PathBuf, &'static str)> {
    vec![
        (crate::paths::data_dir().join("agents"), "global"),
        (crate::paths::project_dir(cwd).join("agents"), "project"),
    ]
}
