//! The working copy: which files differ, and the two sides of one file.
//!
//! Both halves are read with a ceiling, because the reader is a panel and not a
//! terminal: a 40 MB generated file is listed with its real size rather than
//! painted, and the note that says so travels with the answer.

use serde::Serialize;

use super::*;

/// What the person chose in the Changes panel. Turning the choice into revisions
/// is a git question — a base branch has to become a merge base, a commit has to
/// find its parent — so the choice lives next to the code that answers it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangesTarget {
    /// The working tree against HEAD: everything not committed yet.
    Uncommitted,
    /// The working tree against where HEAD left `base`: this branch's own work,
    /// uncommitted and untracked included.
    Base { base: String },
    /// One commit against its parent (against an empty tree for a root commit).
    Commit { hash: String },
}

/// The choice become revisions, plus the commit's message when the comparison IS
/// a commit: a panel showing one commit's files has to say which commit they
/// belong to, or the person reads a change nobody can attribute.
pub async fn resolve_changes(
    cwd: &str,
    target: &ChangesTarget,
) -> Result<(Comparison, Option<CommitDetail>)> {
    match target {
        ChangesTarget::Uncommitted => Ok((
            Comparison::Working {
                from: "HEAD".into(),
            },
            None,
        )),
        ChangesTarget::Base { base } => {
            let base = base.trim();
            if base.is_empty() {
                return Ok((
                    Comparison::Working {
                        from: "HEAD".into(),
                    },
                    None,
                ));
            }
            Ok((
                Comparison::Working {
                    from: merge_base(cwd, base).await?,
                },
                None,
            ))
        }
        ChangesTarget::Commit { hash } => {
            guard_ref(hash)?;
            let here = git(cwd, &["rev-parse", "--verify", "--quiet", hash]).await?;
            ok_text(&here, "rev-parse")?;
            let parent = git(
                cwd,
                &["rev-parse", "--verify", "--quiet", &format!("{hash}^")],
            )
            .await?;
            let from = match ok_text(&parent, "rev-parse") {
                Ok(h) if !h.trim().is_empty() => h.trim().to_string(),
                _ => EMPTY_TREE.to_string(),
            };
            let detail = commit_detail(cwd, hash).await.ok();
            Ok((
                Comparison::Refs {
                    from,
                    to: hash.clone(),
                },
                detail,
            ))
        }
    }
}

#[derive(Debug, Serialize)]
pub struct StatusEntry {
    pub path: String,
    pub status: String,
}

/// `git status --porcelain` entries.
pub async fn status(cwd: &str) -> Result<Vec<StatusEntry>> {
    let out = git(cwd, &["status", "--porcelain"]).await?;
    let text = ok_text(&out, "status")?;
    Ok(text
        .lines()
        .filter(|l| l.len() > 3)
        .map(|l| StatusEntry {
            status: l[..2].trim().to_string(),
            path: l[3..].trim().to_string(),
        })
        .collect())
}

/// The paths of one working tree that live OUTSIDE git, in the two shapes the
/// Files tree paints them.
#[derive(Debug, Default)]
pub struct OutsideGit {
    /// Untracked files, one record per file (`-uall`): a directory that is
    /// wholly untracked is never listed as itself, only through its files.
    pub untracked: Vec<String>,
    /// Ignored paths. An ignored DIRECTORY arrives as the directory itself —
    /// `--ignored=matching` does not walk into it — so a huge build tree is
    /// one record, not the ten thousand files inside it.
    pub ignored: Vec<String>,
}

/// One `git status` answers both halves of the Files tree's gray.
///
/// * `-uall` lists untracked files individually — normally few, and the only
///   way an untracked directory becomes visible (it is never listed as one);
/// * `--ignored=matching` shows an ignored directory as ONE `dir/` record.
///   The default `traditional` mode would not do: with `-uall` it lists the
///   individual files INSIDE ignored directories too (the docs say so), which
///   is exactly the walk of an ignored build tree this must never do.
///
/// Paths come back relative to the repository root — every porcelain answer
/// in this module is — with the trailing slash of an ignored directory
/// stripped, so both halves hold plain tree paths. An `Err` means git refused
/// (no repository among the usual reasons): the caller paints every row
/// normal rather than guessing.
pub async fn outside_git(cwd: &str) -> Result<OutsideGit> {
    let out = git(
        cwd,
        &["status", "--porcelain", "-z", "-uall", "--ignored=matching"],
    )
    .await?;
    let text = ok_text(&out, "status")?;
    let mut me = OutsideGit::default();
    for rec in text.split('\0') {
        // A porcelain `-z` record is `XY <path>`; the two prefixes select the
        // rows the tree cares about, and rename records — the one shape with a
        // second NUL-separated field — start with neither, so they can never
        // be mistaken for a path. The path is taken as-is: `-z` does not quote,
        // and no trim may eat a name that legitimately starts or ends with a
        // space.
        let path = match rec.as_bytes().get(..3) {
            Some(b) if b == b"?? " => &rec[3..],
            Some(b) if b == b"!! " => &rec[3..],
            _ => continue,
        };
        let path = path.strip_suffix('/').unwrap_or(path);
        if path.is_empty() {
            continue;
        }
        if rec.starts_with("??") {
            me.untracked.push(path.to_string());
        } else {
            me.ignored.push(path.to_string());
        }
    }
    Ok(me)
}

// ---------------------------------------------------------------------------
// Changes: the files one comparison holds, and one file inside it
// ---------------------------------------------------------------------------

/// One file in the Changes list.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ChangesFile {
    pub path: String,
    /// `M` modified, `A` added, `D` deleted, `?` untracked.
    pub status: char,
    pub adds: usize,
    pub dels: usize,
}

/// The commit this branch left `base` at — the point a review measures from.
/// Not `base` itself: `base` may have moved on since, and its newer commits
/// would then read as deletions of someone else's work.
pub async fn merge_base(cwd: &str, base: &str) -> Result<String> {
    guard_ref(base)?;
    let out = git(cwd, &["merge-base", base, "HEAD"]).await?;
    let hash = ok_text(&out, "merge-base")?.trim().to_string();
    if hash.is_empty() {
        return Err(anyhow!(
            "no merge base with {base} — nothing to review against"
        ));
    }
    Ok(hash)
}

/// Every file the comparison holds: `git diff` for what git tracks, plus — only
/// for a comparison with the working tree — the files git does not know yet.
///
/// The working tree, not `HEAD`, is the default on purpose: the half the agent
/// has not committed is exactly the half a person most needs to read, and a list
/// built from commits alone hides it.
pub async fn changes_files(cwd: &str, cmp: &Comparison) -> Result<Vec<ChangesFile>> {
    let revs = cmp.diff_args()?;
    let mut argv: Vec<&str> = vec!["diff", "--name-status", "--no-renames", "-z"];
    argv.extend(revs.iter().map(String::as_str));
    let names = git(cwd, &argv).await?;
    let names = ok_text(&names, "diff --name-status")?;
    let mut status_of = std::collections::BTreeMap::new();
    {
        let mut fields = names.split('\0');
        while let (Some(s), Some(p)) = (fields.next(), fields.next()) {
            if !p.is_empty() {
                status_of.insert(p.to_string(), s.chars().next().unwrap_or('M'));
            }
        }
    }
    let mut argv: Vec<&str> = vec!["diff", "--numstat", "--no-renames", "-z"];
    argv.extend(revs.iter().map(String::as_str));
    let counts = git(cwd, &argv).await?;
    let counts = ok_text(&counts, "diff --numstat")?;
    let mut files: Vec<ChangesFile> = Vec::new();
    for rec in counts.split('\0') {
        let mut f = rec.splitn(3, '\t');
        let (Some(a), Some(d), Some(p)) = (f.next(), f.next(), f.next()) else {
            continue;
        };
        // A binary file reports "-" for both counts; it still has to be listed.
        let n = |s: &str| s.parse::<usize>().unwrap_or(0);
        files.push(ChangesFile {
            path: p.to_string(),
            status: status_of.get(p).copied().unwrap_or('M'),
            adds: n(a),
            dels: n(d),
        });
    }
    if !cmp.includes_untracked() {
        files.sort_by(|a, b| a.path.cmp(&b.path));
        return Ok(files);
    }
    let untracked = git(cwd, &["ls-files", "--others", "--exclude-standard", "-z"]).await?;
    let names = ok_text(&untracked, "ls-files")?;
    let paths: Vec<&str> = names.split('\0').filter(|p| !p.is_empty()).collect();
    // Counting lines means opening each untracked file, and an untracked tree is
    // exactly where a build output or a data dump hides. The list stops at
    // `UNTRACKED_LIST_MAX` and says how many it left out, because a Changes panel
    // that froze for a minute measuring 20 000 files is not a Changes panel.
    for path in paths.iter().take(UNTRACKED_LIST_MAX) {
        let adds = line_count(&std::path::Path::new(cwd).join(path)).await;
        files.push(ChangesFile {
            path: path.to_string(),
            status: '?',
            adds,
            dels: 0,
        });
    }
    if let Some(more) = paths.len().checked_sub(UNTRACKED_LIST_MAX) {
        files.push(ChangesFile {
            path: format!("… {more} more untracked file(s) not listed"),
            status: '?',
            adds: 0,
            dels: 0,
        });
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(files)
}

/// How many untracked files get their line count measured; the rest are counted
/// in one honest line at the end of the list.
const UNTRACKED_LIST_MAX: usize = 200;

/// The ceiling for ONE copy of a file in the review view. It is deliberately the
/// same number the GUI's file tabs use (`UiCmd::FileContent` in the gui crate),
/// and the two must not drift apart: a file a person can open as a plain file
/// has to show its text when the same file is opened as a diff, or the diff tab
/// paints line numbers over an empty page. That is what this repository's own
/// `crates/gui/src/app.rs` hit at 648 KB under the older 512 KiB cap — the
/// listing showed the file, the tab drew its gutters and its `+` marks, and no
/// code anywhere. What the cap really buys is syntect's time, measured here at
/// 664 ms per 10 601 lines, paid in a blocking task while the tab says "reading
/// both copies…" — never on a frame.
pub const CHANGES_MAX_BYTES: u64 = 1024 * 1024;

/// The Changes LIST only counts lines, so it reads far less than a copy needs:
/// an untracked tree is exactly where a 40 MB data dump hides, and the listing
/// measures up to `UNTRACKED_LIST_MAX` files in one pass.
const LINE_COUNT_MAX_BYTES: u64 = 512 * 1024;

/// Lines of a file, 0 when it is binary, unreadable or enormous. The size is
/// checked BEFORE reading: an untracked 1 GB file is exactly the case a review
/// measurement has to survive, and reading one in order to discover it was too
/// big is both slow and pointless.
async fn line_count(path: &std::path::Path) -> usize {
    match tokio::fs::metadata(path).await {
        Ok(m) if m.is_file() && m.len() <= LINE_COUNT_MAX_BYTES => {}
        _ => return 0,
    }
    let mut file = match tokio::fs::File::open(path).await {
        Ok(f) => f,
        Err(_) => return 0,
    };
    // At most LINE_COUNT_MAX_BYTES of it in memory, and only to count newlines.
    let mut buf = Vec::with_capacity(16 * 1024);
    if tokio::io::AsyncReadExt::read_to_end(&mut file, &mut buf)
        .await
        .is_err()
    {
        return 0;
    }
    // Not valid UTF-8 means binary: a line count of mojibake would list a file
    // the panel cannot show anyway.
    let Ok(text) = std::str::from_utf8(&buf) else {
        return 0;
    };
    text.lines().count()
}

/// Both copies are shown with LF endings. Git's side is always LF (the blob
/// holds LF, and `core.autocrlf` normalises the working file before diffing it),
/// so on a machine with `autocrlf=true` a file read straight off the disk would
/// disagree with its own base copy on every single line.
fn to_lf(s: String) -> String {
    if s.contains('\r') {
        s.replace("\r\n", "\n")
    } else {
        s
    }
}

/// Both copies of one file, and the diff that pairs them.
#[derive(Debug)]
pub struct Sides {
    /// Contents at the comparison's base side; `None` when the file was not
    /// there (a new file, a root commit) or when it was refused for being too
    /// big — [`Sides::oversize`] is what tells those two apart, because from
    /// here they look identical and the panel has to say the one it means.
    pub old: Option<String>,
    /// Contents on the new side: the working file for a comparison with the tree,
    /// the blob at `to` for a comparison of two revisions. `None` when deleted,
    /// or for the same oversize reason as `old`.
    pub new: Option<String>,
    /// Unified diff of this file alone. Empty for a file git does not track.
    pub diff: String,
    /// A copy IS there on a side of this comparison, but it is bigger than
    /// [`CHANGES_MAX_BYTES`] so it was never read. Without this the panel can
    /// only guess, and it guessed "new file — the left copy does not exist" for
    /// a file that exists on both sides and merely does not fit.
    pub oversize: bool,
}

pub async fn changes_file(cwd: &str, cmp: &Comparison, path: &str) -> Result<Sides> {
    let revs = cmp.diff_args()?;
    if path.is_empty() || path.starts_with('-') {
        return Err(anyhow!("bad path: {path:?}"));
    }
    // `rev:./path` resolves the way the caller's paths do: from the session
    // directory. The argument starts with the revision, so it can never read as
    // an option whatever the path contains.
    let blob = |rev: &str| format!("{rev}:./{path}");
    let (old, old_big) = blob_side(cwd, &blob(cmp.from())).await;
    let (new, new_big) = match cmp {
        Comparison::Working { .. } => file_side(&std::path::Path::new(cwd).join(path)).await?,
        Comparison::Refs { to, .. } => blob_side(cwd, &blob(to)).await,
    };
    let mut argv: Vec<&str> = vec!["diff", "--no-color", "--no-renames"];
    argv.extend(revs.iter().map(String::as_str));
    argv.extend(["--", path]);
    let diff = git(cwd, &argv).await?;
    Ok(Sides {
        old,
        new,
        diff: ok_text(&diff, "diff")?,
        oversize: old_big || new_big,
    })
}

/// One copy out of a revision: its text, and whether it is there but too big to
/// put on screen. The size is asked for BEFORE the blob is read: a 200 MB build
/// artifact committed to the tree is refused by its stat, not by 200 MB of
/// stdout first.
async fn blob_side(cwd: &str, spec: &str) -> (Option<String>, bool) {
    let size = match git(cwd, &["cat-file", "-s", spec]).await {
        Ok(o) if o.status.success() => o,
        // Nothing at that path in that revision: a new file, or a deleted one.
        _ => return (None, false),
    };
    let len = String::from_utf8_lossy(&size.stdout)
        .trim()
        .parse::<u64>()
        .unwrap_or(0);
    if len > CHANGES_MAX_BYTES {
        return (None, true);
    }
    match git(cwd, &["cat-file", "blob", spec]).await {
        Ok(o) if o.status.success() => (String::from_utf8(o.stdout).ok().map(to_lf), false),
        // A tree or a gitlink rather than a blob: nothing to show.
        _ => (None, false),
    }
}

/// One copy off the disk, answering the same two questions. Binary content
/// lands as `None` like a deleted file does; `oversize` is what keeps "too big"
/// from being reported to a reviewer as "not there".
async fn file_side(on_disk: &std::path::Path) -> Result<(Option<String>, bool)> {
    let len = match tokio::fs::metadata(on_disk).await {
        Ok(m) if m.is_file() => m.len(),
        _ => return Ok((None, false)),
    };
    if len > CHANGES_MAX_BYTES {
        return Ok((None, true));
    }
    Ok((
        String::from_utf8(tokio::fs::read(on_disk).await?)
            .ok()
            .map(to_lf),
        false,
    ))
}
