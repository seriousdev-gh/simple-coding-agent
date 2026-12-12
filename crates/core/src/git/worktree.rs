//! Branches, worktrees, and moving a session from one to the other.
//!
//! This is the only part of `git` that WRITES to a repository, so it is the part
//! that refuses: a branch name is validated before anything is created, a ref that
//! a human is reading is never rewritten, and the directory a session works in is
//! read off the files git wrote rather than guessed at.

use super::*;

/// Every ref to offer as a comparison base: local branches first, then the
/// remotes' (a fresh clone often holds the counterpart of the work only on
/// `origin`). `origin/HEAD` is a pointer, not a branch, so it is dropped.
pub async fn branches(cwd: &str) -> Vec<String> {
    let out = git(
        cwd,
        &[
            "for-each-ref",
            "--format=%(refname:short)",
            "refs/heads",
            "refs/remotes",
        ],
    )
    .await
    .ok();
    out.and_then(|o| ok_text(&o, "for-each-ref").ok())
        .map(|t| {
            t.lines()
                .map(str::trim)
                .filter(|l| !l.is_empty() && !l.ends_with("/HEAD"))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Worktrees: the same repo checked out twice, side by side
// ---------------------------------------------------------------------------

/// What a directory name holds: letters, digits, `_` and `-`, in lowercase.
/// Everything else becomes a dash; runs of them collapse to one, so the name
/// still reads like the branch it came from instead of losing its separators.
fn dir_name_chars(s: &str) -> String {
    let mut out = String::new();
    let mut dashed = true; // swallow a leading separator instead of "-wt"
    for c in s.chars() {
        if c.is_alphanumeric() || c == '_' {
            out.extend(c.to_lowercase());
            dashed = false;
        } else if !dashed {
            out.push('-');
            dashed = true;
        }
    }
    out
}

/// A branch name has to work as a directory name too, so it is normalized to
/// what a directory name always holds — letters, digits, `_` and `-`, all
/// lowercase — and everything else collapses to a single dash. The project half goes through
/// the same normalization: the directory is a sibling of the project, its name
/// is this feature's own to shape, and nothing reads the project back out of it.
pub fn worktree_dir_name(project: &str, branch: &str) -> String {
    // A long branch should not push the path past what a tool can open.
    const MAX_BRANCH: usize = 48;
    let mut slug = dir_name_chars(branch);
    if slug.chars().count() > MAX_BRANCH {
        slug = slug.chars().take(MAX_BRANCH).collect();
    }
    let trim = slug.trim_matches('-');
    let slug = if trim.is_empty() { "wt" } else { trim };
    format!("{}-worktree-{slug}", dir_name_chars(project))
}

/// Git's rules for a branch name, checked here so the dialog can say which
/// field is wrong instead of surfacing a `fatal:` from deep inside git.
pub fn validate_branch(name: &str) -> Result<()> {
    let bad = name.is_empty()
        || name.starts_with('-')
        || name.ends_with('/')
        || name.ends_with(".lock")
        || name.contains("..")
        || name.contains("//")
        || name.contains(' ')
        || name
            .chars()
            .any(|c| matches!(c, '~' | '^' | ':' | '?' | '*' | '[' | '\\'))
        || name.chars().any(char::is_control);
    if bad {
        return Err(anyhow!(
            "not a usable branch name: {name:?} — no spaces, no `..`, no `~^:?*[`, \
             must not start with `-` or end with `/`"
        ));
    }
    Ok(())
}

/// Settle a path on ONE separator style. A session's cwd usually arrives with
/// forward slashes - git prints them even on Windows, and so does the new-session
/// dialog - and `Path::join` appends the platform separator to whatever string it
/// was handed, which is how a worktree sibling came out as
/// `C:/Users/dev\myharness-worktree-fix`: one path written in two styles, in a
/// row the author reads all day. Components, not `canonicalize`, which on Windows
/// would also hang a `\\?\` prefix on everything and make the path untypeable.
pub fn normalize_separators(p: &std::path::Path) -> std::path::PathBuf {
    p.components().collect()
}

/// Where the worktree for `branch` goes: a sibling of the project named after
/// it (`../<project>-worktree-<branch>`), with `-2`, `-3`… when that name is
/// taken. Both registries matter — a path git already knows blocks `worktree
/// add`, and a leftover directory from an interrupted add blocks it too.
pub fn worktree_target(
    root: &std::path::Path,
    branch: &str,
    registered: &[String],
) -> std::path::PathBuf {
    let project = root
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let parent = root
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| root.to_path_buf());
    let name = worktree_dir_name(&project, branch);
    let known: Vec<String> = registered
        .iter()
        .map(|p| p.replace('\\', "/").trim_end_matches('/').to_lowercase())
        .collect();
    for attempt in 0..100 {
        let dir = if attempt == 0 {
            parent.join(&name)
        } else {
            parent.join(format!("{name}-{}", attempt + 1))
        };
        let flat = dir.to_string_lossy().replace('\\', "/").to_lowercase();
        if known.iter().any(|r| r == &flat) {
            continue;
        }
        if !dir.exists() {
            return normalize_separators(&dir);
        }
    }
    normalize_separators(&parent.join(format!("{name}-{}", std::process::id())))
}

/// Paths git has registered as worktrees of this repo (the main checkout first).
pub async fn worktree_list(cwd: &str) -> Result<Vec<String>> {
    let out = git(cwd, &["worktree", "list", "--porcelain"]).await?;
    let text = ok_text(&out, "worktree list")?;
    Ok(text
        .lines()
        .filter_map(|l| l.strip_prefix("worktree "))
        .map(|l| l.trim().to_string())
        .collect())
}

/// The top level of the repository containing `cwd`, as git sees it.
pub async fn toplevel(cwd: &str) -> Result<std::path::PathBuf> {
    let out = git(cwd, &["rev-parse", "--show-toplevel"]).await?;
    Ok(std::path::PathBuf::from(
        ok_text(&out, "rev-parse --show-toplevel")?.trim(),
    ))
}

/// A checkout that is not the main one. git marks it by keeping `.git` as a
/// FILE that names the main repository's `…/.git/worktrees/<name>` directory,
/// while a normal checkout has a `.git` DIRECTORY. `main` is where the registry
/// lives — so it is also where a worktree has to be removed FROM: on Windows a
/// process cannot sit inside the directory that is being deleted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkedWorktree {
    /// The checkout itself, i.e. a session's `cwd`.
    pub path: std::path::PathBuf,
    /// The checkout git considers the main one.
    pub main: std::path::PathBuf,
    /// The branch this checkout has checked out. `None` means a detached HEAD —
    /// the confirmation dialog then says so instead of inventing a name.
    pub branch: Option<String>,
}

/// Is `cwd` a linked worktree, and whose? Read from the files git wrote rather
/// than by calling git: the session list asks this for every row it paints, and
/// one `git worktree list` per row would be a process per row.
///
/// A submodule's `.git` file also points under the main `.git`, but into
/// `modules/` instead of `worktrees/`, and it is deliberately NOT taken for a
/// worktree — a button that archives a session has no business deleting a
/// submodule checkout.
pub fn linked_worktree(cwd: &str) -> Option<LinkedWorktree> {
    let dir = std::path::Path::new(cwd);
    // symlink_metadata, so a symlinked `.git` (a checkout of its own) is not
    // mistaken for the file that marks a linked worktree.
    let dot = dir.join(".git");
    let meta = std::fs::symlink_metadata(&dot).ok()?;
    if !meta.is_file() {
        return None;
    }
    let text = std::fs::read_to_string(&dot).ok()?;
    // git writes forward slashes even on Windows; the gitdir may also be written
    // relative to the checkout, so each case is resolved on its own terms.
    // `is_absolute` is the only honest test here: on Windows a leading "/" is
    // NOT absolute, and `join` would quietly resolve such a path against the
    // checkout's drive.
    let gitdir = text
        .trim()
        .strip_prefix("gitdir:")?
        .trim()
        .replace('\\', "/");
    let at = gitdir.find("/.git/worktrees/")?;
    let abs = |p: &str| -> std::path::PathBuf {
        let p = std::path::Path::new(p);
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            dir.join(p)
        }
    };
    let main = abs(&gitdir[..at]);
    let head = std::fs::read_to_string(abs(&gitdir).join("HEAD")).unwrap_or_default();
    Some(LinkedWorktree {
        path: dir.to_path_buf(),
        branch: head
            .trim()
            .strip_prefix("ref: refs/heads/")
            .map(|b| b.trim().to_string())
            .filter(|b| !b.is_empty()),
        main,
    })
}

/// The project a working directory belongs to: the top level of the git
/// repository that contains it. A linked worktree resolves to its MAIN
/// checkout, so a session running in the worktree and one running in the main
/// checkout share a single project — and a single per-project data dir under
/// `~/.simple-coding-agent/projects/`. `None` when the directory is inside no
/// repository at all (scratch dirs, temp dirs): those sessions have no project.
///
/// Read off the files git wrote (`.git` as a directory, or as a worktree /
/// submodule file), never by spawning `git`: the session list asks this for
/// every row it paints, every frame.
pub fn project_root(cwd: &str) -> Option<std::path::PathBuf> {
    for anc in std::path::Path::new(cwd).ancestors() {
        let dot = anc.join(".git");
        let Ok(meta) = std::fs::symlink_metadata(&dot) else {
            continue;
        };
        if meta.is_dir() {
            // An ordinary checkout: its top level is the project.
            return Some(normalize_separators(anc));
        }
        if meta.is_file() {
            // A worktree's `.git` names the main checkout — that is the
            // project, not the worktree directory beside it. Anything else
            // that leaves a `.git` file (a submodule) is its own root.
            if let Some(wt) = linked_worktree(&anc.to_string_lossy()) {
                return Some(normalize_separators(&wt.main));
            }
            return Some(normalize_separators(anc));
        }
    }
    None
}

/// What HEAD is in some directory, asked of the files git wrote rather than of
/// a git process. The move dialog paints this line while the person is still
/// typing: changing the directory of a session IS changing its branch — the
/// header chip only ever reads HEAD of the cwd — and "which branch am I moving
/// to" has to be answerable per keystroke, which no `git` call per keystroke is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckoutHead {
    /// No repository at or above this directory: the session lands outside
    /// version control and its branch chip goes blank.
    NotGit,
    /// There is a repository, but HEAD names a commit, not a branch — the
    /// dialog says so instead of inventing a name (the same rule the archive
    /// confirmation follows).
    Detached,
    Branch(String),
}

/// Which branch a session would work on if its cwd were `cwd` — asked of the
/// files git wrote, and asked of the directory UPWARDS, because that is where
/// git itself looks. A session usually works in `crates/gui/src` of a
/// repository, and a preview that examined only the directory itself would say
/// "not a git checkout" about the very case whose branch the chip names every
/// day.
pub fn checkout_head(cwd: &str) -> CheckoutHead {
    for dir in std::path::Path::new(cwd).ancestors() {
        if let Some(gitdir) = gitdir_of(dir) {
            return head_in_gitdir(&gitdir);
        }
    }
    CheckoutHead::NotGit
}

/// Where git keeps the state of the checkout at `dir`: the `.git` directory of a
/// plain checkout, or the directory that a linked worktree's (or a submodule's)
/// one-line `.git` FILE points at. git writes forward slashes even on Windows,
/// and the pointer may be written relative to the checkout, so each case is
/// resolved on its own terms; `is_absolute` is the only honest test, because on
/// Windows a leading "/" is NOT absolute and `join` would quietly resolve such a
/// path against the checkout's own drive.
fn gitdir_of(dir: &std::path::Path) -> Option<std::path::PathBuf> {
    let dot = dir.join(".git");
    let meta = std::fs::symlink_metadata(&dot).ok()?;
    if meta.is_dir() {
        return Some(dot);
    }
    if !meta.is_file() {
        return None;
    }
    let text = std::fs::read_to_string(&dot).ok()?;
    let written = text
        .trim()
        .strip_prefix("gitdir:")?
        .trim()
        .replace('\\', "/");
    let p = std::path::Path::new(&written);
    Some(if p.is_absolute() {
        p.to_path_buf()
    } else {
        dir.join(p)
    })
}

fn head_in_gitdir(gitdir: &std::path::Path) -> CheckoutHead {
    let text = std::fs::read_to_string(gitdir.join("HEAD")).unwrap_or_default();
    match text.trim().strip_prefix("ref: refs/heads/").map(str::trim) {
        Some(b) if !b.is_empty() => CheckoutHead::Branch(b.to_string()),
        _ => CheckoutHead::Detached,
    }
}

/// Delete a linked worktree's directory and its registration, LEAVING THE BRANCH
/// ALONE: `worktree remove` takes the directory, `prune` clears what a directory
/// deleted by hand left behind, and neither touches a ref — the commits stay
/// reachable by name, which is the whole point of this cleanup.
///
/// Runs from the main checkout. A refusal that only says the directory is not
/// there is the outcome we asked for, so it is not reported as a failure.
pub async fn remove_worktree(main: &std::path::Path, path: &std::path::Path) -> Result<()> {
    let main_s = main.to_string_lossy().to_string();
    let p = path.to_string_lossy().to_string();
    let out = git(&main_s, &["worktree", "remove", "--force", &p]).await?;
    if let Err(e) = ok_text(&out, "worktree remove") {
        let msg = e.to_string();
        if !(msg.contains("does not exist") || msg.contains("not a working tree")) {
            return Err(anyhow!(msg));
        }
    }
    let _ = git(&main_s, &["worktree", "prune"]).await;
    if path.exists() {
        // git took the registration and left the files: saying so beats
        // reporting a cleanup that put a directory on screen and kept it.
        return Err(anyhow!(
            "{} is still on disk after worktree remove",
            path.display()
        ));
    }
    Ok(())
}

/// A worktree that was just created (or already existed), and what came along
/// with it.
#[derive(Debug)]
pub struct WorktreeCreated {
    pub path: std::path::PathBuf,
    /// Tracked files whose uncommitted changes were carried over.
    pub tracked: usize,
    /// Untracked files copied over.
    pub untracked: usize,
    /// `true` when a worktree for this branch already existed and is handed
    /// back as is: nothing was created and nothing was carried.
    pub existing: bool,
}

/// The checkout that already holds `branch` in this repository, if any. Read
/// from `git worktree list --porcelain`: an entry starts with a
/// `worktree <path>` line and carries a `branch refs/heads/<name>` (or
/// `detached`) line after it.
async fn worktree_for_branch(root_cwd: &str, branch: &str) -> Result<Option<std::path::PathBuf>> {
    let out = git(root_cwd, &["worktree", "list", "--porcelain"]).await?;
    let text = ok_text(&out, "worktree list")?;
    let mut current: Option<std::path::PathBuf> = None;
    for line in text.lines() {
        if let Some(p) = line.strip_prefix("worktree ") {
            current = Some(std::path::PathBuf::from(p.trim()));
        }
        if let Some(name) = line.strip_prefix("branch refs/heads/")
            && name.trim() == branch
            && let Some(path) = current.take()
        {
            return Ok(Some(path));
        }
    }
    Ok(None)
}

/// Does a local branch with this name exist? `rev-parse --verify --quiet`
/// exits 0 only when the ref resolves.
async fn branch_exists(root_cwd: &str, branch: &str) -> bool {
    git(
        root_cwd,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("refs/heads/{branch}"),
        ],
    )
    .await
    .map(|o| o.status.success())
    .unwrap_or(false)
}

/// Create the worktree for `branch` next to `cwd`'s repository, or return the
/// one that already is: a branch that is checked out somewhere comes back as
/// it stands (nothing created, nothing carried), an existing branch without a
/// worktree gets a fresh checkout on top of it, and a branch that does not
/// exist yet is created from HEAD.
///
/// With `carry`, the uncommitted work is copied in — the source keeps its own
/// copy either way, because silently emptying a checkout the user did not ask
/// to empty is not what a "create" button should do.
///
/// A failed carry leaves nothing behind: the directory just made is removed
/// again, so the repo never holds a half-built worktree.
pub async fn create_worktree(cwd: &str, branch: &str, carry: bool) -> Result<WorktreeCreated> {
    validate_branch(branch)?;
    let root = toplevel(cwd).await?;
    let root_str = root.to_string_lossy().to_string();
    let root_cwd = root_str.as_str();
    // A worktree of this branch already exists: opening it is what "a
    // worktree for branch X" means — and git would not check the same
    // branch out a second time anyway.
    if let Some(path) = worktree_for_branch(root_cwd, branch).await? {
        return Ok(WorktreeCreated {
            path,
            tracked: 0,
            untracked: 0,
            existing: true,
        });
    }
    if head_commit(root_cwd).await.is_none() {
        return Err(anyhow!(
            "no commits yet in {} — nothing to branch from",
            root.display()
        ));
    }
    let target = worktree_target(&root, branch, &worktree_list(root_cwd).await?);
    let target_str = target.to_string_lossy().to_string();
    let mut args = vec!["worktree", "add", target_str.as_str()];
    if branch_exists(root_cwd, branch).await {
        // The branch exists but has no worktree: check it out, do not
        // invent a fresh one on top of it.
        args.push(branch);
    } else {
        args.push("-b");
        args.push(branch);
    }
    let added = git(root_cwd, &args).await?;
    if let Err(e) = ok_text(&added, "worktree add") {
        return Err(anyhow!("{e} — branch {branch:?} may already exist"));
    }
    let mut created = WorktreeCreated {
        path: target,
        tracked: 0,
        untracked: 0,
        existing: false,
    };
    if carry {
        match carry_changes(root_cwd, &created.path).await {
            Ok((tracked, untracked)) => {
                created.tracked = tracked;
                created.untracked = untracked;
            }
            Err(e) => {
                let _ = git(root_cwd, &["worktree", "remove", "--force", &target_str]).await;
                let _ = std::fs::remove_dir_all(&created.path);
                return Err(anyhow!(
                    "worktree created, but carrying changes failed: {e:#}"
                ));
            }
        }
    }
    Ok(created)
}

/// Copy the uncommitted state of `src` into the worktree at `dst`: the tracked
/// diff (staged and unstaged, as `git diff HEAD` sees it) applied with
/// `git apply`, then the untracked files copied over.
///
/// A patch that does not apply is an error rather than a partial carry: work
/// that lands half-done is worse work that refused to start.
pub async fn carry_changes(src: &str, dst: &std::path::Path) -> Result<(usize, usize)> {
    let patch = git(src, &["diff", "HEAD", "--binary", "--no-renames"]).await?;
    let patch = ok_bytes(&patch, "diff HEAD")?;
    let mut tracked = 0;
    if !patch.is_empty() {
        let names = git(src, &["diff", "--name-only", "HEAD"]).await?;
        tracked = ok_text(&names, "diff --name-only")?
            .lines()
            .filter(|l| !l.trim().is_empty())
            .count();
        let dst_str = dst.to_string_lossy().to_string();
        let applied = git_stdin(
            &dst_str,
            &["apply", "--binary", "--whitespace=nowarn", "-"],
            &patch,
        )
        .await?;
        ok_text(&applied, "apply carried diff")?;
    }
    let list = git(src, &["ls-files", "--others", "--exclude-standard", "-z"]).await?;
    let mut untracked = 0;
    for path in ok_text(&list, "ls-files")?
        .split('\0')
        .filter(|p| !p.is_empty())
    {
        let from = std::path::Path::new(src).join(path);
        let to = dst.join(path);
        if let Some(dir) = to.parent() {
            std::fs::create_dir_all(dir).map_err(|e| anyhow!("{path}: {e}"))?;
        }
        std::fs::copy(&from, &to).map_err(|e| anyhow!("copy {path}: {e}"))?;
        untracked += 1;
    }
    Ok((tracked, untracked))
}

/// git with bytes on stdin — the way to hand `git apply` a patch without
/// leaving a temp file behind for nobody to clean.
async fn git_stdin(cwd: &str, args: &[&str], input: &[u8]) -> Result<std::process::Output> {
    use tokio::io::AsyncWriteExt;
    let mut child = Command::new("git")
        .no_window()
        .args(args)
        .current_dir(cwd)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| anyhow!("git not available: {e}"))?;
    // Close stdin before reading: a patch larger than the pipe buffer would
    // otherwise wait for a reader that is waiting for it.
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(input).await;
        let _ = stdin.shutdown().await;
    }
    child
        .wait_with_output()
        .await
        .map_err(|e| anyhow!("git {args:?}: {e}"))
}

fn ok_bytes(out: &std::process::Output, ctx: &str) -> Result<Vec<u8>> {
    if !out.status.success() {
        return Err(anyhow!(
            "{ctx} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(out.stdout.clone())
}
