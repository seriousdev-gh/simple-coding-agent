pub mod ask;
pub mod bash;
pub mod edit;
pub mod glob;
pub mod grep;
pub mod hashline;
pub mod read;
pub mod recall;
pub mod todo;
pub mod web_search;
pub mod write;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Result;
use serde_json::Value;
use uuid::Uuid;

use crate::jobs::JobRegistry;
use crate::provider::ToolSpec;
use crate::store::Store;

/// Per-session execution context handed to every tool.
#[derive(Clone)]
pub struct ToolCtx {
    /// Session working directory; relative tool paths resolve against it.
    pub cwd: PathBuf,
    /// Owning session (nil for context-less runs).
    pub session_id: Uuid,
    /// Daemon store, when running inside a session (stateful tools use it).
    pub store: Option<Arc<Store>>,
    /// The process's background jobs, when this run is a session that may have
    /// them. `None` is not a placeholder: a child session's toolset has no
    /// `jobs` tool, and the `bash` tool REFUSES `background` without this
    /// handle, because a detached command nobody can list, wait for or kill is
    /// an orphan with a hidden log.
    pub jobs: Option<JobRegistry>,
}

impl ToolCtx {
    pub fn new(cwd: impl Into<PathBuf>) -> Self {
        Self {
            cwd: cwd.into(),
            session_id: Uuid::nil(),
            store: None,
            jobs: None,
        }
    }

    /// The toolset of a real session: it can persist state and it can own
    /// background jobs. `jobs` is handed in rather than made here because the
    /// registry is ONE per process — the thing a background job must outlive is
    /// this turn, not this tool context.
    pub fn for_session(
        cwd: impl Into<PathBuf>,
        session_id: Uuid,
        store: Arc<Store>,
        jobs: Option<JobRegistry>,
    ) -> Self {
        Self {
            cwd: cwd.into(),
            session_id,
            store: Some(store),
            jobs,
        }
    }

    /// Resolve a tool-provided path against the session cwd. `.`/`..` are
    /// normalized lexically; the result MAY leave the cwd (absolute paths and
    /// upward traversal pass through by design — the agent edits its host,
    /// and bash already grants arbitrary access).
    pub fn resolve(&self, raw: &str) -> Result<PathBuf> {
        let p = Path::new(raw);
        let joined = if p.is_absolute() {
            p.to_path_buf()
        } else {
            self.cwd.join(p)
        };
        // Normalize without touching the filesystem so non-existent targets
        // still resolve; strip `.`/`..` components lexically.
        let mut stack: Vec<std::path::Component> = Vec::new();
        for c in joined.components() {
            match c {
                std::path::Component::ParentDir => {
                    if matches!(stack.last(), Some(std::path::Component::Normal(_))) {
                        stack.pop();
                    }
                }
                std::path::Component::CurDir => {}
                other => stack.push(other),
            }
        }
        Ok(stack.iter().collect())
    }
}

/// Formats a file-operation failure for the model (`cannot <verb> <path>:
/// <err>`), appending the closest-match hint when the path simply was not
/// there. One session read the SAME mangled path seven times in a row
/// (`C:UsersdevWorkspacemyharness` — backslashes lost in JSON), then
/// truncated variants (`C:\Users\dev\Workspac`): the bare io error gave
/// it nothing to correct itself with.
pub(crate) fn file_err(verb: &str, p: &Path, e: &std::io::Error) -> String {
    let mut msg = format!("cannot {verb} {}: {e}", p.display());
    if e.kind() == std::io::ErrorKind::NotFound {
        msg.push_str(&closest_matches_suffix(p));
    }
    msg
}

/// The suffix form of [`closest_matches`]: `\nclosest matches: ...` when
/// there is something to show, empty otherwise.
pub(crate) fn closest_matches_suffix(p: &Path) -> String {
    match closest_matches(p) {
        Some(s) => format!("\n{s}"),
        None => String::new(),
    }
}

/// When a path does not exist, point at the closest ones that do: walk up to
/// the nearest existing ancestor directory and rank its entries by similarity
/// to the missing component. `None` when nothing is worth showing.
pub(crate) fn closest_matches(p: &Path) -> Option<String> {
    let missing = p.file_name()?.to_string_lossy().to_lowercase();
    if missing.trim().is_empty() {
        return None;
    }
    let mut dir = p.parent()?;
    while !dir.is_dir() {
        dir = dir.parent()?;
    }
    let entries = std::fs::read_dir(dir).ok()?;
    let mut scored: Vec<(i32, String)> = Vec::new();
    for (i, ent) in entries.flatten().enumerate() {
        if i >= 4000 {
            break;
        }
        let name = ent.file_name().to_string_lossy().to_lowercase();
        let s = name_similarity(&missing, &name);
        if s > 0 {
            scored.push((s, name));
        }
    }
    if scored.is_empty() {
        return None;
    }
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    scored.truncate(3);
    Some(format!(
        "closest matches in {}: {}",
        dir.display(),
        scored
            .into_iter()
            .map(|(_, n)| n)
            .collect::<Vec<_>>()
            .join(", ")
    ))
}

/// Crude name similarity (higher = closer): a shared prefix carries the most
/// weight — the observed failures were truncations and mangled tails — and a
/// bounded edit distance the rest. 0 means "not worth showing".
fn name_similarity(a: &str, b: &str) -> i32 {
    let plen = a.chars().zip(b.chars()).take_while(|(x, y)| x == y).count();
    if plen < 3 {
        return 0;
    }
    let maxlen = a.chars().count().max(b.chars().count()) as i32;
    let ed = edit_distance(a, b) as i32;
    plen as i32 * 6 + (maxlen - ed.min(maxlen))
}

/// Levenshtein distance of two short strings (names are short; no cap needed
/// beyond what callers pass).
fn edit_distance(a: &str, b: &str) -> usize {
    if a.is_empty() {
        return b.chars().count();
    }
    if b.is_empty() {
        return a.chars().count();
    }
    let bs: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=bs.len()).collect();
    let mut cur = vec![0usize; bs.len() + 1];
    for (i, ca) in a.chars().enumerate() {
        cur[0] = i + 1;
        for (j, cb) in bs.iter().enumerate() {
            let cost = usize::from(ca != *cb);
            cur[j + 1] = (prev[j + 1] + 1).min(cur[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[bs.len()]
}

/// What a tool returns to the model.
pub struct ToolResult {
    pub ok: bool,
    pub output: String,
    /// Extra images for the model/UI: (mime type, base64 payload).
    pub images: Vec<(String, String)>,
}

impl ToolResult {
    pub fn ok(output: impl Into<String>) -> Self {
        Self {
            ok: true,
            output: output.into(),
            images: Vec::new(),
        }
    }
    pub fn err(output: impl Into<String>) -> Self {
        Self {
            ok: false,
            output: output.into(),
            images: Vec::new(),
        }
    }
    pub fn with_images(mut self, images: Vec<(String, String)>) -> Self {
        self.images = images;
        self
    }
}

pub trait Tool: Send + Sync {
    fn name(&self) -> &'static str;
    /// Model-facing description; String (not &'static) so mode-dependent
    /// tools (edit's replace/hashline duality) can vary it.
    fn description(&self) -> String;
    /// JSON Schema for arguments.
    fn parameters(&self) -> Value;
    fn execute(&self, args: &Value, ctx: &ToolCtx) -> ToolResult;
}

/// Cap for tool output shipped to the model / stored in history. Beyond this
/// the result is trimmed keeping head and tail.
pub const MAX_TOOL_OUTPUT: usize = 48_000;

pub fn clamp_output(mut s: String) -> (String, bool) {
    if s.len() <= MAX_TOOL_OUTPUT {
        return (s, false);
    }
    // Trim on char boundaries.
    let head = MAX_TOOL_OUTPUT / 2;
    let tail = MAX_TOOL_OUTPUT - head - 256;
    let head_end = floor_char_boundary(&s, head);
    let tail_start = floor_char_boundary(&s, s.len() - tail);
    let omitted = tail_start - head_end;
    let out = format!(
        "{}\n\n[... {omitted} characters omitted ...]\n\n{}",
        &s[..head_end],
        &s[tail_start..]
    );
    s.clear();
    (out, true)
}

fn floor_char_boundary(s: &str, mut idx: usize) -> usize {
    if idx >= s.len() {
        return s.len();
    }
    while !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

/// Registry of enabled tools.
pub struct Registry {
    tools: BTreeMap<String, Box<dyn Tool>>,
    edits: Arc<hashline::EditState>,
}

impl Registry {
    /// Default toolset of the harness (replace-mode edit).
    pub fn default_set() -> Self {
        Self::with_edit_state(Arc::new(hashline::EditState::new()))
    }

    /// Default toolset sharing one edit state (mode/tags/registers).
    pub fn with_edit_state(edits: Arc<hashline::EditState>) -> Self {
        let mut r = Self {
            tools: BTreeMap::new(),
            edits: edits.clone(),
        };
        r.register(Box::new(read::ReadTool::new(edits.clone())));
        r.register(Box::new(write::WriteTool));
        r.register(Box::new(edit::EditTool::new(edits.clone())));
        r.register(Box::new(bash::BashTool));
        r.register(Box::new(grep::GrepTool::new(edits.clone())));
        r.register(Box::new(glob::GlobTool));
        // Web search: the one external-knowledge door. DDG's HTML endpoint,
        // no key, no proxy — measured reachable from this machine directly
        // before building; subagents carry it too (WORKER_TOOLS).
        r.register(Box::new(web_search::WebSearchTool));
        r.register(Box::new(todo::TodoTool));
        // Background work: the list of what this session detached, plus the
        // door to waiting on it or stopping it. `bash {background:true}` and
        // `task {background:true}` need it to exist, and a child session is
        // refused both (see `subagent::child_registry`): a detached job whose
        // owner reports to a spawner and never reads a notice is a job whose
        // result goes nowhere.
        r.register(Box::new(crate::jobs::JobsTool));
        r.register(Box::new(ask::AskTool));
        // The way back into a folded history: the rows a compaction took out of
        // the context stay in the store, and this is the tool that reads them.
        // Registered with the rest because a digest's `(#N)` refs promise it.
        r.register(Box::new(recall::RecallTool));
        // The `task` stub carries only the schema. Like `ask`, it is
        // intercepted by the agent loop, because a subagent run is an async
        // agent loop no synchronous `Tool::execute` (run in `spawn_blocking`)
        // could drive.
        r.register(Box::new(crate::subagent::TaskTool));
        r
    }

    /// The shared hashline edit state (mode toggle for settings).
    pub fn edit_state(&self) -> &Arc<hashline::EditState> {
        &self.edits
    }

    /// True when this registry advertises a tool. The loop treats this as the
    /// authority on whether a pseudo-tool call is allowed at all: a subagent's
    /// registry has no `ask` (there is no user to answer it) and no `task`
    /// (no nesting), so a hallucinated call from the model is refused instead
    /// of parking forever or spawning a third generation.
    pub fn has(&self, name: &str) -> bool {
        self.tools.contains_key(name)
    }

    /// Drop every tool whose name is not in `keep`: a subagent's toolset is the
    /// default set narrowed to what its agent definition declares. Unknown
    /// names in `keep` are ignored, so a definition cannot name a tool that
    /// does not exist here.
    pub fn retain(&mut self, keep: &[&str]) {
        self.tools.retain(|name, _| keep.iter().any(|k| *k == name));
    }

    /// A subagent's registry: the default tools narrowed to `keep`, keeping the
    /// session's hashline mode but NOT its edit state. The shown-lines gate
    /// means "lines THIS agent was shown", and a sibling sharing the state
    /// would quietly widen it.
    pub fn child_set(hashline: bool, keep: &[&str]) -> Self {
        let edits = Arc::new(hashline::EditState::new());
        edits.set_hashline(hashline);
        let mut r = Self::with_edit_state(edits);
        r.retain(keep);
        r
    }

    pub fn register(&mut self, t: Box<dyn Tool>) {
        self.tools.insert(t.name().to_string(), t);
    }

    pub fn get(&self, name: &str) -> Option<&dyn Tool> {
        self.tools.get(name).map(|b| &**b)
    }

    pub fn specs(&self) -> Vec<ToolSpec> {
        self.tools
            .values()
            .map(|t| ToolSpec {
                name: t.name().to_string(),
                description: t.description(),
                parameters: t.parameters(),
            })
            .collect()
    }

    /// Run a tool call; never panics — failures become error results.
    /// Returns (output, ok, truncated, images).
    pub fn execute(
        &self,
        name: &str,
        args: &Value,
        ctx: &ToolCtx,
    ) -> (String, bool, bool, Vec<(String, String)>) {
        let Some(tool) = self.get(name) else {
            return (format!("unknown tool: {name}"), false, false, Vec::new());
        };
        let result =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| tool.execute(args, ctx)));
        let result = match result {
            Ok(r) => r,
            Err(_) => ToolResult::err(format!("tool {name} panicked")),
        };
        let (output, truncated) = clamp_output(result.output);
        (output, result.ok, truncated, result.images)
    }
}

/// Small helper for required-string extraction from arguments.
pub(crate) fn arg_str<'a>(args: &'a Value, key: &str) -> Result<&'a str, String> {
    args.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("missing required string argument `{key}`"))
}

pub(crate) fn arg_opt_str<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Value::as_str)
}

/// Optional integer argument. Models routinely pass numbers as strings or
/// floats ("offset": "5", 5.0); strict `as_u64` silently dropped those and
/// the tool read from line 1 while the model believed it had paged.
pub(crate) fn arg_opt_u64(args: &Value, key: &str) -> Option<u64> {
    match args.get(key)? {
        Value::Number(n) => n
            .as_u64()
            .or_else(|| n.as_f64().filter(|f| *f >= 0.0).map(|f| f as u64)),
        Value::String(s) => s.trim().parse::<u64>().ok(),
        _ => None,
    }
}

/// A boolean argument, read the way [`arg_opt_u64`] reads a number: a model
/// writes `"true"` and `1` as often as it writes `true`, and a strict
/// `as_bool` turned those into the default. That is not a cosmetic miss —
/// `background: "true"` ran the command in the foreground while the caller
/// believed a job had started, and `replace_all: "true"` replaced one
/// occurrence and reported success. A value that means nothing here still
/// falls back to the default; a value that means something does not.
pub(crate) fn arg_bool(args: &Value, key: &str, default: bool) -> bool {
    match args.get(key) {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n
            .as_i64()
            .or_else(|| n.as_f64().map(|f| f as i64))
            .map(|v| v != 0)
            .unwrap_or(default),
        Some(Value::String(s)) => match s.trim().to_ascii_lowercase().as_str() {
            "true" | "yes" | "1" => true,
            "false" | "no" | "0" | "" => false,
            _ => default,
        },
        _ => default,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The class of bug [`arg_opt_u64`] was already fixed for: a value that
    /// MEANS yes must not read as the default because it arrived as a string.
    #[test]
    fn arg_bool_reads_the_shapes_a_model_actually_writes() {
        let args = serde_json::json!({
            "a": true,
            "b": false,
            "c": "true",
            "d": "FALSE",
            "e": " yes ",
            "f": 1,
            "g": 0,
            "h": "maybe",
            "i": null,
        });
        assert!(arg_bool(&args, "a", false));
        assert!(!arg_bool(&args, "b", true));
        assert!(arg_bool(&args, "c", false), "\"true\" is a yes");
        assert!(!arg_bool(&args, "d", true), "\"FALSE\" is a no");
        assert!(
            arg_bool(&args, "e", false),
            "surrounding space is not meaning"
        );
        assert!(arg_bool(&args, "f", false), "1 is a yes");
        assert!(!arg_bool(&args, "g", true), "0 is a no");
        assert!(
            !arg_bool(&args, "h", false),
            "a word that means nothing falls back"
        );
        assert!(
            arg_bool(&args, "h", true),
            "…and falls back to the default, not to a guess"
        );
        assert!(!arg_bool(&args, "i", false), "null is absent");
        assert!(!arg_bool(&args, "missing", false));
        assert!(arg_bool(&args, "missing", true));
    }

    #[test]
    fn closest_matches_points_at_similar_names() {
        let d = crate::testing::tmp("closest");
        std::fs::create_dir(d.join("crates")).unwrap();
        std::fs::write(d.join("crates").join("lifecycle.rs"), "x").unwrap();
        std::fs::write(d.join("crates").join("daemon.rs"), "x").unwrap();
        // a typo'd name
        let hint = closest_matches(&d.join("crates").join("lifecyle.rs")).unwrap();
        assert!(hint.contains("lifecycle.rs"), "{hint}");
        assert!(!hint.contains("daemon.rs"), "{hint}");
        // a truncated tail — the observed `C:\Users\dev\Workspac` case
        let hint = closest_matches(&d.join("crates").join("lifecyc")).unwrap();
        assert!(hint.contains("lifecycle.rs"), "{hint}");
        // nothing similar: no hint rather than noise
        assert!(closest_matches(&d.join("crates").join("zzzzzzz.qqq")).is_none());
    }

    #[test]
    fn file_err_appends_hint_only_when_nothing_is_similar() {
        let d = crate::testing::tmp("file-err");
        let missing = d.join("daemon.rs");
        let e = std::fs::read_to_string(&missing).unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::NotFound);
        let msg = file_err("read", &missing, &e);
        assert!(msg.starts_with("cannot read"), "{msg}");
        // empty directory: a bare error, no hint line
        assert!(!msg.contains("closest matches"), "{msg}");
    }
}
