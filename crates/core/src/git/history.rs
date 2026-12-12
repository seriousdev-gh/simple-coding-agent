//! The history a repository answers with: commits, the comparison of two
//! revisions, and what a branch was actually cut from.
//!
//! A comparison is a TYPE here, not a pair of strings the caller assembles:
//! the panel that shows a diff and the git call that produced it must agree on
//! what is being compared, and an enum decided where the revisions are chosen is
//! the only place that agreement can be enforced.

use serde::Serialize;

use super::*;

/// Current HEAD commit hash, or None when cwd is not a git repo.
pub async fn head_commit(cwd: &str) -> Option<String> {
    let out = git(cwd, &["rev-parse", "HEAD"]).await.ok()?;
    ok_text(&out, "rev-parse")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

#[derive(Debug, Clone, Serialize)]
pub struct Commit {
    pub hash: String,
    pub short: String,
    pub author: String,
    pub date: String,
    pub subject: String,
}

/// Paginated commit log for the session directory.
pub async fn log(cwd: &str, limit: usize, skip: usize) -> Result<Vec<Commit>> {
    // \x1e record sep, \x1f field sep — safe against subject content.
    let fmt = "%H\x1f%an\x1f%aI\x1f%s\x1e";
    let out = git(
        cwd,
        &[
            "log",
            &format!("--pretty=format:{fmt}"),
            &format!("-{limit}"),
            &format!("--skip={skip}"),
        ],
    )
    .await?;
    let text = ok_text(&out, "log")?;
    let mut commits = Vec::new();
    for rec in text.split('\x1e') {
        let rec = rec.trim_matches(['\n', '\r']);
        if rec.is_empty() {
            continue;
        }
        let mut f = rec.split('\x1f');
        let (Some(hash), Some(author), Some(date), Some(subject)) =
            (f.next(), f.next(), f.next(), f.next())
        else {
            continue;
        };
        commits.push(Commit {
            hash: hash.to_string(),
            short: hash.chars().take(8).collect(),
            author: author.to_string(),
            date: date.to_string(),
            subject: subject.to_string(),
        });
    }
    Ok(commits)
}

/// The commits this working copy gained since `baseline`, oldest first.
///
/// This is what a fold reads `[Commits]` from: the transcript only shows the
/// command that made a commit, and a message written to a file (`-F msg.txt`)
/// or through a heredoc is not readable from it at all. Git answers the same
/// question without parsing anybody's shell, with the hash attached.
///
/// It is the WORKING COPY's history, not the session's: a commit somebody else
/// makes in the same directory while the session runs shows up here too. An
/// extra line is a smaller wrong than a missing one, and the digest merges.
pub async fn since(cwd: &str, baseline: &str, limit: usize) -> Result<Vec<Commit>> {
    guard_ref(baseline)?;
    let fmt = "%h\x1f%s\x1e";
    let range = format!("{baseline}..HEAD");
    let out = git(
        cwd,
        &[
            "log",
            &format!("--pretty=format:{fmt}"),
            &format!("-{limit}"),
            &range,
        ],
    )
    .await?;
    let text = ok_text(&out, "log")?;
    let mut commits = Vec::new();
    for rec in text.split('\x1e') {
        let rec = rec.trim_matches(['\n', '\r']);
        if rec.is_empty() {
            continue;
        }
        let mut f = rec.split('\x1f');
        let (Some(short), Some(subject)) = (f.next(), f.next()) else {
            continue;
        };
        commits.push(Commit {
            hash: short.to_string(),
            short: short.to_string(),
            author: String::new(),
            date: String::new(),
            subject: subject.to_string(),
        });
    }
    commits.reverse();
    Ok(commits)
}

/// One commit and the message that came with it. The patch is NOT part of it:
/// the Changes panel reads a commit's files through [`changes_file`] like any
/// other comparison, so asking git for the whole `git show` body would be paid
/// for on every click and thrown away.
#[derive(Debug, Clone, Serialize)]
pub struct CommitDetail {
    pub commit: Commit,
    /// The message below the subject line; empty for a one-line commit.
    pub body: String,
}

/// Commit metadata for one revision. `guard_ref` rather than `guard_hash`: the
/// Changes panel asks about `HEAD` as well as about hashes from the log.
pub async fn commit_detail(cwd: &str, rev: &str) -> Result<CommitDetail> {
    guard_ref(rev)?;
    // Subject and body get a separator of their own. `%s%n%b` glued them into
    // ONE field, so a multi-paragraph message arrived as a subject carrying
    // somebody's whole paragraph — and the `body` beside it was always empty.
    let fmt = "%H\x1f%an\x1f%aI\x1f%s\x1f%b\x1e";
    let meta = git(cwd, &["show", "-s", &format!("--pretty=format:{fmt}"), rev]).await?;
    let meta = ok_text(&meta, "show")?;
    let rec = meta.trim_matches(['\n', '\r']);
    let rec = rec.strip_suffix('\x1e').unwrap_or(rec);
    let mut f = rec.splitn(5, '\x1f');
    let (Some(hash), Some(author), Some(date), Some(subject), Some(body)) =
        (f.next(), f.next(), f.next(), f.next(), f.next())
    else {
        return Err(anyhow!("unparsable commit metadata"));
    };
    Ok(CommitDetail {
        commit: Commit {
            hash: hash.to_string(),
            short: hash.chars().take(8).collect(),
            author: author.to_string(),
            date: date.to_string(),
            subject: subject.to_string(),
        },
        // `%b` carries its own trailing newline; the panel shows the text as one
        // paragraph, so the padding is git's, not the author's.
        body: body.trim().to_string(),
    })
}

// ---------------------------------------------------------------------------
// Changes: one comparison, asked the same way for the list and for a file
// ---------------------------------------------------------------------------

/// What the Changes panel compares. `from` names the side read as the OLD copy;
/// the new side is the working tree for [`Comparison::Working`] and another
/// revision for [`Comparison::Refs`].
///
/// One type carries both because a file opened from the list has to be compared
/// against exactly the revisions the list was measured from. A bare `rev` string
/// cannot say which of its two sides it is, and that is how a panel ends up
/// painting the working tree under a header that names a commit.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Comparison {
    /// `from` against the working tree — staged, unstaged and untracked.
    Working { from: String },
    /// Two revisions, committed state only.
    Refs { from: String, to: String },
}

/// The tree of an empty commit: the base side of a ROOT commit, whose parent
/// does not exist. git takes it on a command line, and reading a file out of it
/// fails, which is exactly the answer "the file did not exist yet".
pub(super) const EMPTY_TREE: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

impl Comparison {
    /// The revision the old copy comes from.
    pub fn from(&self) -> &str {
        match self {
            Comparison::Working { from } | Comparison::Refs { from, .. } => from,
        }
    }

    /// What git needs to name this comparison, checked on the way out: no caller
    /// can build a command line with an unchecked revision in it.
    pub(super) fn diff_args(&self) -> Result<Vec<String>> {
        guard_ref(self.from())?;
        match self {
            Comparison::Working { .. } => Ok(vec![self.from().to_string()]),
            Comparison::Refs { to, .. } => {
                guard_ref(to)?;
                Ok(vec![self.from().to_string(), to.clone()])
            }
        }
    }

    /// Untracked files belong to a comparison with the working tree and to
    /// nothing else: a commit cannot hold files git has never seen.
    pub fn includes_untracked(&self) -> bool {
        matches!(self, Comparison::Working { .. })
    }

    /// How the comparison introduces itself. The list and the file view both
    /// show it, so the comparison a row came from stays named after it is opened.
    pub fn label(&self) -> String {
        let short = |r: &str| -> String {
            if r.len() > 12 && r.chars().all(|c| c.is_ascii_hexdigit()) {
                r.chars().take(8).collect()
            } else {
                r.to_string()
            }
        };
        match self {
            Comparison::Working { from } => format!("against {}", short(from)),
            Comparison::Refs { from, to } => format!("{} → {}", short(from), short(to)),
        }
    }
}

/// Where HEAD is, and what this branch was probably cut from. Built once per
/// session open and after a turn, for the branch chip and the diff panel.
#[derive(Debug, Clone, Serialize)]
pub struct HeadRef {
    /// Branch name; `None` on a detached HEAD.
    pub branch: Option<String>,
    /// Short hash — the label when there is no branch name to show.
    pub short: String,
    /// Full hash of that same commit. The Changes panel names a commit by this, so
    /// the commit it resolved to for an unnamed choice is a row its dropdown can
    /// find — and tick — in the list `log` returns.
    pub hash: String,
    /// Best guess at the branch this one started from (see [`base_branch`]).
    pub base: Option<String>,
}

/// HEAD for the interface. `None` means "not a git repository", which is what
/// lets the UI drop the chip instead of showing an error on every frame.
pub async fn head_ref(cwd: &str) -> Option<HeadRef> {
    let head = head_commit(cwd).await?;
    let short = head.chars().take(8).collect();
    let branch = git(cwd, &["branch", "--show-current"])
        .await
        .ok()
        .and_then(|o| ok_text(&o, "branch").ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let base = match &branch {
        Some(b) => base_branch(cwd, b).await,
        None => None,
    };
    Some(HeadRef {
        branch,
        hash: head,
        short,
        base,
    })
}

/// The branch `branch` was most likely cut from. Git stores no parent branch, so
/// the candidates are tried in the order that matches how branches are actually
/// made, and every answer has to resolve to a revision:
///
/// 1. the branch's own reflog — `branch: Created from X` (`git switch -c X`) or
///    `checkout: moving from X to <branch>`: the creation event itself, which is
///    the only record of an intent that exists nowhere else;
/// 2. the remote's default branch (`refs/remotes/origin/HEAD`), preferring the
///    local branch of that name when there is one;
/// 3. any long-lived name that exists here and is an ancestor of HEAD — newest
///    commit wins, because a branch cut off recent `main` should not be measured
///    against an older `develop`.
pub async fn base_branch(cwd: &str, branch: &str) -> Option<String> {
    if let Some(from) = created_from(cwd, branch).await
        && resolves(cwd, &from).await
    {
        return Some(from);
    }
    if let Some(def) = default_branch(cwd).await {
        let local = def.rsplit('/').next().unwrap_or("");
        let cand = if !local.is_empty() && resolves(cwd, &format!("refs/heads/{local}")).await {
            local.to_string()
        } else {
            def.clone()
        };
        if resolves(cwd, &cand).await {
            return Some(cand);
        }
    }
    let mut best: Option<(i64, String)> = None;
    for name in ["main", "master", "develop", "trunk", "stable"] {
        if name == branch {
            continue;
        }
        let cand = if resolves(cwd, &format!("refs/heads/{name}")).await {
            name.to_string()
        } else if resolves(cwd, &format!("refs/remotes/origin/{name}")).await {
            format!("origin/{name}")
        } else {
            continue;
        };
        if !is_ancestor(cwd, &cand).await {
            continue;
        }
        let when = commit_time(cwd, &cand).await.unwrap_or(i64::MIN);
        if best.as_ref().is_none_or(|(w, _)| when > *w) {
            best = Some((when, cand));
        }
    }
    best.map(|(_, c)| c)
}

/// The creation event in the branch's own reflog, oldest entry first.
async fn created_from(cwd: &str, branch: &str) -> Option<String> {
    guard_ref(branch).ok()?;
    let out = git(cwd, &["reflog", "show", "--format=%gs", branch])
        .await
        .ok()?;
    let text = ok_text(&out, "reflog").ok()?;
    for line in text.lines().rev() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("branch: Created from ") {
            let from = rest.trim();
            // `switch -c` with no start point records "Created from HEAD", which
            // names no branch and would make the base the branch itself.
            if from.is_empty() || from == "HEAD" || from.starts_with('@') {
                continue;
            }
            return Some(from.rsplit('/').next().unwrap_or(from).to_string());
        }
        if let Some(rest) = line.strip_prefix("checkout: moving from ")
            && let Some((from, to)) = rest.split_once(" to ")
            && to.trim() == branch
            && !from.trim().is_empty()
        {
            return Some(from.trim().to_string());
        }
    }
    None
}

/// The remote's default branch as git was told by the last fetch, e.g.
/// `origin/main`. `None` when there is no remote HEAD (a local-only repo).
async fn default_branch(cwd: &str) -> Option<String> {
    let out = git(
        cwd,
        &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"],
    )
    .await
    .ok()?;
    let name = ok_text(&out, "symbolic-ref").ok()?.trim().to_string();
    (!name.is_empty()).then_some(name)
}

/// Does this revision exist here? Every guess the base rules make has to pass
/// this before it reaches the interface: a name that does not resolve is worse
/// than no base, because the diff panel would then show an error instead.
pub(super) async fn resolves(cwd: &str, rev: &str) -> bool {
    if guard_ref(rev).is_err() {
        return false;
    }
    match git(cwd, &["rev-parse", "--verify", "--quiet", rev]).await {
        Ok(o) => o.status.success(),
        Err(_) => false,
    }
}

async fn is_ancestor(cwd: &str, rev: &str) -> bool {
    if guard_ref(rev).is_err() {
        return false;
    }
    match git(cwd, &["merge-base", "--is-ancestor", rev, "HEAD"]).await {
        Ok(o) => o.status.success(),
        Err(_) => false,
    }
}

async fn commit_time(cwd: &str, rev: &str) -> Option<i64> {
    if guard_ref(rev).is_err() {
        return None;
    }
    let out = git(cwd, &["log", "-1", "--format=%ct", rev]).await.ok()?;
    ok_text(&out, "log").ok()?.trim().parse().ok()
}
