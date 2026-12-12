use std::path::{Path, PathBuf};

use crate::paths::data_dir;

/// Name of the file a person writes to give this harness standing instructions
/// for a directory (the `AGENTS.md` convention used by Codex, opencode and
/// others).
pub const FILE_NAME: &str = "AGENTS.md";

/// Cap for one file, in bytes. A single runaway instructions file must not eat
/// the window the conversation needs; the truncation is announced inside the
/// block, so nobody reads a clipped file as the whole file.
const MAX_FILE_BYTES: usize = 32 * 1024;

/// How far below the working directory to look for nested instruction files.
/// Deeper than that, `glob` is the right tool when the agent edits there.
const NESTED_MAX_DEPTH: usize = 3;
/// Listing cap for those files; the total count is reported either way.
const NESTED_MAX_FILES: usize = 24;

/// One instruction file that was read.
pub struct InstructionsFile {
    pub path: PathBuf,
    pub text: String,
}

/// Machine-wide file: `~/.simple-coding-agent/AGENTS.md`, the counterpart of the
/// global `MEMORY.md`. Deliberately not `~/AGENTS.md`: other tools read that
/// path as project scope, so its meaning would depend on which app is asking.
pub fn user_instructions_path() -> PathBuf {
    data_dir().join(FILE_NAME)
}

/// Compare paths the way a walk-up needs: separator-insensitive, and on Windows
/// case-insensitive (`C:\Users\Dev` and `c:\users\dev` are one scope).
fn norm(p: &Path) -> String {
    let s = p.to_string_lossy().replace('\\', "/");
    let trimmed = s.trim_end_matches('/');
    if std::env::consts::OS == "windows" {
        trimmed.to_ascii_lowercase()
    } else {
        trimmed.to_string()
    }
}

fn same_path(a: &Path, b: &Path) -> bool {
    norm(a) == norm(b)
}

/// `a` is `base` or below it. A raw string prefix would call `/home/foo2` under
/// `/home/foo`, so what follows the prefix has to be a separator.
fn under(a: &Path, base: &Path) -> bool {
    let (sa, sb) = (norm(a), norm(base));
    match sa.strip_prefix(&sb) {
        Some(rest) => rest.is_empty() || rest.starts_with('/'),
        None => false,
    }
}

/// Nearest ancestor that is a repo root, i.e. holds a `.git` directory or file
/// (worktrees and submodules use a file). Detected by stat rather than by
/// running `git`: the prompt is assembled on a UI thread, and the answer does
/// not need the binary.
fn repo_root(cwd: &Path) -> Option<PathBuf> {
    cwd.ancestors()
        .find(|dir| dir.join(".git").symlink_metadata().is_ok())
        .map(Path::to_path_buf)
}

/// Where a walk-up stops, and whether that directory's own `AGENTS.md` counts.
/// `home` and `repo` are parameters so the rules are testable without touching
/// the machine's real home directory. Mirrors oh-my-pi's boundary
/// (`discovery/helpers.ts:727-783`):
///
/// - a repo inside the home directory scans up to home but does NOT read home's
///   own file — outer directories (`~/Workspace/AGENTS.md`) still scope it, while
///   home itself belongs to the user-level file;
/// - a repo outside home stops at the repo root, its file included;
/// - no repo: scan home inclusive when inside home, otherwise the filesystem root.
fn bounds(cwd: &Path, home: Option<&Path>, repo: Option<&Path>) -> (PathBuf, bool) {
    match (repo, home) {
        (Some(repo), Some(home)) if under(repo, home) && !same_path(repo, home) => {
            (home.to_path_buf(), false)
        }
        (Some(repo), _) => (repo.to_path_buf(), true),
        (None, Some(home)) if under(cwd, home) => (home.to_path_buf(), true),
        (None, _) => {
            let root = cwd
                .ancestors()
                .last()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| cwd.to_path_buf());
            (root, true)
        }
    }
}

/// Directories whose own `AGENTS.md` is in scope, nearest first.
fn scan_dirs_with(cwd: &Path, boundary: &Path, include_boundary: bool) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut cur = cwd.to_path_buf();
    loop {
        let at_boundary = same_path(&cur, boundary);
        let dot_dir = cur
            .file_name()
            .map(|n| n.to_string_lossy().starts_with('.'))
            .unwrap_or(false);
        // A dot-directory is an implementation detail, so its file must not
        // claim rules for the tree above it. The directory the session was
        // opened in is the exception: that one was chosen on purpose (oh-my-pi
        // skips it too, which surprises anyone whose project lives in a dot-dir).
        if (!at_boundary || include_boundary) && (!dot_dir || out.is_empty()) {
            out.push(cur.clone());
        }
        if at_boundary {
            break;
        }
        match cur.parent() {
            Some(p) if !same_path(p, &cur) => cur = p.to_path_buf(),
            _ => break,
        }
    }
    out
}

/// Directories in scope for `cwd`, nearest first.
pub fn scan_dirs(cwd: &Path) -> Vec<PathBuf> {
    let (boundary, include) = bounds(cwd, dirs::home_dir().as_deref(), repo_root(cwd).as_deref());
    scan_dirs_with(cwd, &boundary, include)
}

/// Read a file as instructions: `None` when missing or blank, capped text plus a
/// note when oversized, lossy conversion for a legacy encoding — a CP1251 file
/// is worth reading with a few replacement characters rather than being silently
/// dropped.
fn read_instructions(path: &Path) -> Option<InstructionsFile> {
    let raw = std::fs::read(path).ok()?;
    if raw.iter().all(|b| b.is_ascii_whitespace()) {
        return None;
    }
    let lossy = String::from_utf8_lossy(&raw);
    let text = if lossy.len() <= MAX_FILE_BYTES {
        lossy.into_owned()
    } else {
        let mut cut = MAX_FILE_BYTES;
        while cut > 0 && !lossy.is_char_boundary(cut) {
            cut -= 1;
        }
        let dropped = lossy.len() - cut;
        let mut s = lossy[..cut].to_string();
        s.push_str(&format!(
            "\n\n[truncated: {dropped} more bytes of this file were not loaded]"
        ));
        s
    };
    Some(InstructionsFile {
        path: path.to_path_buf(),
        text,
    })
}

/// The instruction files in scope: the user-level file first, then the walked-up
/// directories from the outermost in, so the nearest file is read last and reads
/// as the override it is.
pub fn load(cwd: &Path) -> Vec<InstructionsFile> {
    let mut files = Vec::new();
    if let Some(f) = read_instructions(&user_instructions_path()) {
        files.push(f);
    }
    let mut dirs = scan_dirs(cwd);
    dirs.reverse();
    for dir in dirs {
        if let Some(f) = read_instructions(&dir.join(FILE_NAME)) {
            files.push(f);
        }
    }
    // A session opened on the data directory would otherwise carry its file
    // twice under two headings.
    files.dedup_by(|a, b| a.path == b.path);
    files
}

/// The walk behind [`nested`], handing every entry it visits to `visit` on the
/// way. One builder config for every caller: the production path counts the
/// work and forgets the paths, the test keeps them. Returns the `AGENTS.md`
/// files found (capped), how many there were, and how many ENTRIES were
/// visited to find them.
fn walk_nested(cwd: &Path, mut visit: impl FnMut(&Path)) -> (Vec<PathBuf>, usize, usize) {
    let mut found: Vec<PathBuf> = Vec::new();
    let mut total = 0usize;
    let mut visited = 0usize;
    for entry in ignore::WalkBuilder::new(cwd)
        .max_depth(Some(NESTED_MAX_DEPTH))
        .build()
        .flatten()
    {
        visited += 1;
        let path = entry.path();
        visit(path);
        if !entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
            continue;
        }
        if path.file_name().map(|n| n != FILE_NAME).unwrap_or(true) {
            continue;
        }
        if path.parent().map(|p| same_path(p, cwd)).unwrap_or(false) {
            continue;
        }
        total += 1;
        if found.len() < NESTED_MAX_FILES {
            found.push(path.to_path_buf());
        }
    }
    (found, total, visited)
}

/// `AGENTS.md` files *below* the working directory. They are listed, not
/// loaded: a monorepo with one file per package would pay for all of them in
/// every turn of a session that touches one. The directory the session was
/// opened in is already loaded scope, so its own file is not part of the
/// listing. Returns the paths (capped) and how many were found.
pub fn nested(cwd: &Path) -> (Vec<PathBuf>, usize) {
    let (found, total, _visited) = walk_nested(cwd, |_| {});
    (found, total)
}

/// Every entry the nested walk visited. Test-only: the property worth
/// asserting is WHAT was entered — a tree the project gitignores must not be
/// walked — and only the walk itself can answer that.
#[cfg(test)]
pub(crate) fn nested_paths(cwd: &Path) -> Vec<PathBuf> {
    let mut seen = Vec::new();
    walk_nested(cwd, |p| seen.push(p.to_path_buf()));
    seen
}

/// Render the prompt section, or `None` when there is nothing to say.
pub fn render(
    files: &[InstructionsFile],
    deeper: &[PathBuf],
    deeper_total: usize,
) -> Option<String> {
    if files.is_empty() && deeper_total == 0 {
        return None;
    }
    let mut s = String::from(
        "# Instruction files (AGENTS.md)\n\
         Standing instructions a person keeps for this project, loaded\n\
         automatically. Follow them; the user's current request still outranks\n\
         them. Do not `grep` or `glob` to look for these files: the ones in\n\
         scope are printed here, and anything deeper is listed at the end. A\n\
         deeper file overrides a shallower one.\n\n",
    );
    for f in files {
        s.push_str(&format!(
            "## {}\n{}\n\n",
            f.path.display(),
            f.text.trim_end()
        ));
    }
    if deeper_total > 0 {
        s.push_str(&format!(
            "## Deeper `{FILE_NAME}` files not loaded ({deeper_total})\n\
             Read the one for a directory before changing files in it:\n"
        ));
        for p in deeper {
            s.push_str(&format!("- {}\n", p.display()));
        }
        s.push('\n');
    }
    Some(s)
}

/// The whole section for one working directory.
pub fn prompt_block(cwd: &Path) -> Option<String> {
    let files = load(cwd);
    let (deeper, deeper_total) = nested(cwd);
    render(&files, &deeper, deeper_total)
}

#[cfg(test)]
mod tests;
