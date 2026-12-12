use std::path::{Path, PathBuf};

use crate::paths::data_dir;
use crate::text::ellipsize;

/// Global memory file: `~/.simple-coding-agent/MEMORY.md`.
pub fn global_memory_path() -> PathBuf {
    data_dir().join("MEMORY.md")
}

/// Project memory file: `<cwd>/MEMORY.md`.
pub fn project_memory_path(cwd: &Path) -> PathBuf {
    cwd.join("MEMORY.md")
}

/// A topic file the index points at: its body is never injected, only its name
/// and one line of description. That is where the growth of a memory goes — the
/// index is paid for on every turn, a note is paid for when it is read.
#[derive(Debug, Clone)]
pub struct MemoryNote {
    pub name: String,
    pub description: String,
    /// Shown path; the file itself is opened with the `read` tool.
    pub path: String,
}

/// Where topic files live, scanned in order so a later one wins on a name
/// collision: the global `~/.simple-coding-agent/memories`, then the
/// checkout's own `.simple-coding-agent/memories`, then the PROJECT store
/// under `~/.simple-coding-agent/projects/<key>/memories`. The project store
/// is keyed by the git repository the cwd belongs to (a worktree and its main
/// checkout share one key), so notes written from any checkout of the same
/// repository are the same notes — and they live beside the settings, not in
/// the repository. A cwd outside any repository gets no project store.
fn notes_dirs(cwd: &Path) -> Vec<PathBuf> {
    let mut dirs = vec![
        data_dir().join("memories"),
        crate::paths::project_dir(cwd).join("memories"),
    ];
    if let Some(root) = crate::git::project_root(&cwd.to_string_lossy()) {
        dirs.push(crate::paths::project_data_dir(&root).join("memories"));
    }
    dirs
}

/// How many notes the prompt names before folding the rest into a count. A list
/// longer than this would cost more than the notes it points away from.
const NOTES_LIST_CAP: usize = 40;

/// One directory of `<topic>.md` files into the map (a later scan overrides).
fn scan_notes(dir: &Path, into: &mut std::collections::BTreeMap<String, MemoryNote>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let path = e.path();
        if path.extension().and_then(|s| s.to_str()) != Some("md") {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let stem = path
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        let (name, description) = crate::skills::parse_frontmatter(&text, &stem);
        into.insert(
            name.clone(),
            MemoryNote {
                name,
                description,
                path: path.display().to_string(),
            },
        );
    }
}

/// The topic files available to this cwd, sorted by name.
pub fn discover_notes(cwd: &Path) -> Vec<MemoryNote> {
    let mut by_name: std::collections::BTreeMap<String, MemoryNote> = Default::default();
    for dir in notes_dirs(cwd) {
        scan_notes(&dir, &mut by_name);
    }
    by_name.into_values().collect()
}

/// The list the prompt shows of what is on disk but not loaded.
fn notes_block(notes: &[MemoryNote]) -> String {
    if notes.is_empty() {
        return String::new();
    }
    let mut s = String::from(
        "\n## Memory notes on disk (not loaded)\n\
         These topic files exist and their bodies are not in this prompt. Reading\n\
         one costs a tool call, not the rest of the session — when the fact you\n\
         need is not in the text above, look for its topic here before deciding it\n\
         was never written.\n\n",
    );
    for n in notes.iter().take(NOTES_LIST_CAP) {
        s.push_str(&format!(
            "- **{}** — {} `{}`\n",
            n.name,
            ellipsize(&n.description, 140),
            n.path
        ));
    }
    if notes.len() > NOTES_LIST_CAP {
        s.push_str(&format!(
            "- …and {} more in the memories directory\n",
            notes.len() - NOTES_LIST_CAP
        ));
    }
    s
}

/// What the `# Memory` section may cost one request, in tokens — the reference's
/// own default (`memories.summaryInjectionTokenLimit` = 5000, oh-my-pi
/// `memories/settings.ts:89-93`), counted the way it counts it: ~4 chars/token.
///
/// The ceiling is on the INJECTION, never on the file. Memory keeps growing on
/// disk and stays fully readable with `read`; only what every single turn pays
/// for is bounded. Without a ceiling this is the one part of the prompt that
/// inflates silently, one bullet at a time, for the rest of the project's life.
const INJECT_TOKEN_BUDGET: usize = 5_000;

/// Characters per token in that same rough 4 (`truncateByApproxTokens`).
const CHARS_PER_TOKEN: usize = 4;

fn read_if_exists(path: &Path) -> Option<(String, String)> {
    let text = std::fs::read_to_string(path).ok()?;
    if text.trim().is_empty() {
        return None;
    }
    Some((path.display().to_string(), text))
}

/// Approximate tokens, in the same 4-chars rule the budget is stated in.
fn approx_tokens(text: &str) -> usize {
    text.chars().count().div_ceil(CHARS_PER_TOKEN)
}

/// Head 60% / tail 40% inside `tokens` — the reference's split — with the
/// omitted middle named after the file it lives in. The loss is then one `read`
/// away instead of being a silent hole in the context.
fn fit(text: &str, tokens: usize, path: &str) -> String {
    if approx_tokens(text) <= tokens {
        return text.to_string();
    }
    let max_chars = tokens.saturating_mul(CHARS_PER_TOKEN);
    if max_chars < 8 {
        // Two pieces this small cannot each hold a line; a note beats a
        // fragment that carries no meaning.
        return format!("(too long to show — read {path})");
    }
    let head_chars = max_chars * 6 / 10;
    let tail_chars = max_chars - head_chars;
    let total = text.chars().count();
    let head: String = text.chars().take(head_chars).collect();
    let tail: String = text.chars().skip(total - tail_chars).collect();
    format!(
        "{head}\n\n…[middle omitted to fit the memory budget — read {path} for the whole \
         file]…\n\n{tail}"
    )
}

/// What one of two files may show: half the budget each, and whatever a shorter
/// file leaves of its half goes to the other. Claiming the budget in sequence
/// would starve whichever file happens to be read second, and with a fat global
/// file that is the project notes — the ones this harness actually writes.
fn share(need: usize, other_need: usize) -> usize {
    let half = INJECT_TOKEN_BUDGET / 2;
    let mine = need.min(half);
    let spare = INJECT_TOKEN_BUDGET.saturating_sub(mine + other_need.min(half));
    mine + spare.min(need - mine)
}

/// Assemble the `# Memory` prompt section: the two index files, the per-project
/// store a cwd inside a repository may write into, then the list of topic files
/// that are on disk but deliberately not loaded.
pub fn load_memory(cwd: &Path) -> Option<String> {
    let store = crate::git::project_root(&cwd.to_string_lossy())
        .map(|root| crate::paths::project_data_dir(&root).join("memories"));
    render_memory(
        read_if_exists(&global_memory_path()),
        read_if_exists(&project_memory_path(cwd)),
        &discover_notes(cwd),
        store.as_deref(),
    )
}

/// The same, with both files already read — split out so the budget has a test
/// that does not depend on what happens to be in `~` right now. `project_store`
/// is the per-project store the cwd belongs to, when the cwd is inside a git
/// repository: naming it is what tells the model project-level memory exists,
/// even while the store is still empty.
fn render_memory(
    global: Option<(String, String)>,
    project: Option<(String, String)>,
    notes: &[MemoryNote],
    project_store: Option<&std::path::Path>,
) -> Option<String> {
    if global.is_none() && project.is_none() && notes.is_empty() && project_store.is_none() {
        return None;
    }
    let mut s = String::from(
        "# Memory\n\
         What was LEARNED, as opposed to what is required: the standing rules for\n\
         this repository live in `AGENTS.md`, which is also in this prompt. Trust\n\
         these notes as established context about how things work and where the\n\
         traps are.\n\
         The topic files listed at the end of this section hold the detail and are\n\
         NOT loaded; where an index file (MEMORY.md) is loaded, it is an index, not\n\
         the store. When you learn a durable fact (user preference, project\n\
         convention, non-obvious fix), write the detail into the topic file it\n\
         belongs to — create one there, with `--- name/description ---`\n\
         frontmatter, when a subject deserves its own — and leave at most one line\n\
         in an index. A loaded file is paid for on every turn; a note only when it\n\
         is read. A loaded file is shown up to a budget: read it when the part you\n\
         needed was cut.\n\
         Topic files are discovered from three scopes, a later one winning a\n\
         same-named earlier one: the global directory, this checkout's\n\
         `.simple-coding-agent/memories`, and — when this cwd is inside a git\n\
         repository — the project store, shared by every worktree of the\n\
         repository and surviving the removal of any checkout.\n\
         Write a new note into the scope of its subject: a machine-wide fact\n\
         to the global directory, a project fact to the project store, a fact\n\
         about one checkout only to that checkout's\n\
         `.simple-coding-agent/memories` — the list below shows where every\n\
         existing note lives.\n\n",
    );
    if let Some(store) = project_store {
        s.push_str(&format!("Project store: `{}`\n\n", store.display()));
    }
    let g_need = global.as_ref().map(|(_, t)| approx_tokens(t)).unwrap_or(0);
    let p_need = project.as_ref().map(|(_, t)| approx_tokens(t)).unwrap_or(0);
    for (label, found, tokens) in [
        ("Global memory", global.as_ref(), share(g_need, p_need)),
        ("Project memory", project.as_ref(), share(p_need, g_need)),
    ] {
        let Some((path, text)) = found else { continue };
        s.push_str(&format!("## {label} ({path})\n"));
        let body = fit(text, tokens, path);
        if body.trim().is_empty() {
            // Zero budget is a reachable outcome; silence here would read as
            // "this repo has no notes" instead of "no room this turn".
            s.push_str(&format!(
                "(not shown this turn: the memory budget is spent — read {path})\n"
            ));
        } else {
            s.push_str(body.trim_end());
            s.push('\n');
        }
        s.push('\n');
    }
    s.push_str(&notes_block(notes));
    Some(s)
}

#[cfg(test)]
mod tests;
