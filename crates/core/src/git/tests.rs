use super::*;

/// The sibling a worktree lands in is one path, not two. The session's cwd
/// usually carries forward slashes (git prints them even on Windows), and `join`
/// adds the platform separator, so the directory came out as
/// `C:/Users/dev\myharness-worktree-fix` - and that row is on screen all day.
#[test]
fn a_worktree_sibling_path_keeps_one_separator_style() {
    let root = std::path::Path::new(if cfg!(windows) {
        "C:/Users/dev/proj"
    } else {
        "/home/dev/proj"
    });
    let dir = worktree_target(root, "fix-thing", &[]);
    let s = dir.to_string_lossy();
    let foreign = if cfg!(windows) { '/' } else { '\\' };
    assert!(
        !s.contains(foreign),
        "one separator style through the whole path: {s}"
    );
    assert!(
        s.ends_with("proj-worktree-fix-thing"),
        "and still the sibling git expects: {s}"
    );
}

/// Real git in a temp dir: every rule above is about what git actually
/// writes, and a fake would only test my memory of the reflog format.
struct Repo(std::path::PathBuf);

fn git_sync(dir: &std::path::Path, args: &[&str]) -> String {
    // `-c` belongs BEFORE the subcommand, and the developer's own config must
    // not decide the outcome: identity, signing and the default branch are
    // all set here.
    let out = std::process::Command::new("git")
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.com",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .current_dir(dir)
        .output()
        .expect("git on PATH");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).to_string()
}

fn repo() -> Repo {
    let dir = std::env::temp_dir().join(format!(
        "sca-git-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    git_sync(&dir, &["init", "-b", "main", "."]);
    std::fs::write(dir.join("a.txt"), "one\n").unwrap();
    git_sync(&dir, &["add", "a.txt"]);
    git_sync(&dir, &["commit", "-m", "first"]);
    Repo(dir)
}

impl Repo {
    fn cwd(&self) -> &str {
        self.0.to_str().unwrap()
    }
    fn commit_file(&self, name: &str, body: &str, msg: &str) -> String {
        std::fs::write(self.0.join(name), body).unwrap();
        git_sync(&self.0, &["add", name]);
        git_sync(&self.0, &["commit", "-m", msg]);
        git_sync(&self.0, &["rev-parse", "HEAD"]).trim().to_string()
    }
}

impl Drop for Repo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// What a directory would give a session as its branch, asked of the files
/// git wrote. Moving a session IS changing its branch — the header chip only
/// reads HEAD of the cwd — so the move dialog answers this per keystroke.
#[test]
fn a_directory_says_which_branch_it_would_give_a_session() {
    let r = repo();
    assert_eq!(
        checkout_head(r.cwd()),
        CheckoutHead::Branch("main".into()),
        "a plain checkout"
    );

    // A SUBDIRECTORY of the checkout — the ordinary case: a session usually
    // works in `crates/gui/src` of a repository. git looks upwards, and so must
    // this, or the preview would call the everyday case "not a git checkout"
    // while the chip beside it names its branch all day.
    let deep = r.0.join("crates").join("gui").join("src");
    std::fs::create_dir_all(&deep).unwrap();
    assert_eq!(
        checkout_head(deep.to_str().unwrap()),
        CheckoutHead::Branch("main".into()),
        "the branch of the repository the directory stands in"
    );

    git_sync(&r.0, &["switch", "-c", "feature"]);
    assert_eq!(
        checkout_head(r.cwd()),
        CheckoutHead::Branch("feature".into()),
        "and after a switch"
    );

    let sha = git_sync(&r.0, &["rev-parse", "HEAD"]).trim().to_string();
    git_sync(&r.0, &["checkout", "--detach", &sha]);
    assert_eq!(
        checkout_head(r.cwd()),
        CheckoutHead::Detached,
        "no branch to name, and no branch invented (the rule the archive dialog follows)"
    );

    // A linked worktree: its `.git` is a FILE pointing under the main `.git`,
    // so the HEAD read here is the one git wrote for that worktree, not the
    // main checkout's.
    let name = r.0.file_name().unwrap().to_string_lossy().into_owned();
    let wt = r.0.parent().unwrap().join(format!("{name}-wt"));
    let _ = std::fs::remove_dir_all(&wt);
    let wt_s = wt.to_string_lossy().into_owned();
    git_sync(&r.0, &["worktree", "add", "-b", "wt-branch", &wt_s]);
    assert_eq!(
        checkout_head(&wt_s),
        CheckoutHead::Branch("wt-branch".into()),
        "the branch of the checkout the move would land the session in"
    );
    git_sync(&r.0, &["worktree", "remove", "--force", &wt_s]);

    let nowhere = crate::testing::tmp("nogit");
    assert_eq!(
        checkout_head(nowhere.to_str().unwrap()),
        CheckoutHead::NotGit,
        "a plain directory is not a checkout: the chip would go blank"
    );
    let _ = std::fs::remove_dir_all(&nowhere);
}

#[tokio::test]
async fn a_branch_remembers_the_branch_it_was_cut_from() {
    let r = repo();
    let first = git_sync(&r.0, &["rev-parse", "HEAD"]).trim().to_string();
    git_sync(&r.0, &["switch", "-c", "feature"]);
    r.commit_file("b.txt", "work\n", "on the branch");
    let head = head_ref(r.cwd()).await.expect("a repo");
    assert_eq!(head.branch.as_deref(), Some("feature"));
    assert_eq!(
        head.base.as_deref(),
        Some("main"),
        "the reflog says where it came from"
    );
    assert!(head.short.len() >= 8);
    // The branch comparison carries the branch's own change and the new
    // untracked file, and nothing that happened on main.
    std::fs::write(r.0.join("scratch.txt"), "not committed\n").unwrap();
    let (cmp, detail) = resolve_changes(
        r.cwd(),
        &ChangesTarget::Base {
            base: "main".into(),
        },
    )
    .await
    .expect("a base comparison");
    assert!(detail.is_none(), "a branch comparison names no commit");
    let paths: Vec<String> = changes_files(r.cwd(), &cmp)
        .await
        .expect("list")
        .iter()
        .map(|f| f.path.clone())
        .collect();
    assert_eq!(paths, ["b.txt", "scratch.txt"], "{paths:?}");
    let br = branches(r.cwd()).await;
    assert!(
        br.contains(&"main".to_string()) && br.contains(&"feature".to_string()),
        "{br:?}"
    );
    // One commit holds its own change and NO untracked file: a commit cannot
    // carry something git has never seen, and this one is the root commit, so
    // its base side is an empty tree and everything in it reads as added.
    let (cmp, detail) = resolve_changes(r.cwd(), &ChangesTarget::Commit { hash: first })
        .await
        .expect("a commit comparison");
    let detail = detail.expect("a commit comparison carries its message");
    assert_eq!(detail.commit.subject, "first", "{detail:?}");
    let files = changes_files(r.cwd(), &cmp).await.expect("root list");
    assert_eq!(
        files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(),
        ["a.txt"],
        "the root commit added a.txt against nothing: {files:?}"
    );
    assert_eq!(files[0].status, 'A');
    // A commit with a paragraph under the subject: the paragraph is the
    // `body`, and the subject stays one line.
    git_sync(
        &r.0,
        &[
            "commit",
            "--allow-empty",
            "-m",
            "second",
            "-m",
            "why it was done",
        ],
    );
    let second = git_sync(&r.0, &["rev-parse", "HEAD"]).trim().to_string();
    let (_, detail) = resolve_changes(r.cwd(), &ChangesTarget::Commit { hash: second })
        .await
        .expect("second");
    let detail = detail.expect("a commit comparison carries its message");
    assert_eq!(detail.commit.subject, "second", "{detail:?}");
    assert_eq!(
        detail.body, "why it was done",
        "the paragraph is the body: {detail:?}"
    );
    // Revisions that are not revisions never reach git.
    let bad = resolve_changes(
        r.cwd(),
        &ChangesTarget::Commit {
            hash: "--output=x".into(),
        },
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(bad.contains("bad revision"), "{bad}");
    assert!(
        resolve_changes(
            r.cwd(),
            &ChangesTarget::Base {
                base: "a..b".into()
            }
        )
        .await
        .is_err(),
        "a range is not a revision"
    );
}

#[tokio::test]
async fn main_falls_back_to_itself_and_detached_head_has_no_base() {
    let r = repo();
    let head = head_ref(r.cwd()).await.expect("a repo");
    assert_eq!(head.branch.as_deref(), Some("main"));
    assert_eq!(head.base, None, "the trunk has no parent branch to name");
    git_sync(&r.0, &["switch", "-c", "side"]);
    git_sync(&r.0, &["switch", "--detach"]);
    let det = head_ref(r.cwd()).await.expect("still a repo");
    assert_eq!(det.branch, None, "detached HEAD has no name");
    assert_eq!(det.base, None, "and nothing to inherit from");
    assert!(!det.short.is_empty());
}

#[tokio::test]
async fn a_directory_that_is_not_a_repo_has_no_head() {
    let dir = crate::testing::tmp("git-nothing");
    assert!(head_ref(dir.to_str().unwrap()).await.is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A worktree is a second directory, outside the `Repo` that Drop cleans:
/// unregister it with git first, then remove what is left.
fn drop_worktree(repo: &std::path::Path, wt: &std::path::Path) {
    let _ = std::process::Command::new("git")
        .args(["worktree", "remove", "--force", &wt.to_string_lossy()])
        .current_dir(repo)
        .output();
    let _ = std::fs::remove_dir_all(wt);
}

#[tokio::test]
async fn a_worktree_lands_next_to_the_project_and_can_carry_the_work() {
    let r = repo();
    std::fs::write(r.0.join("a.txt"), "one\nchanged\n").unwrap();
    std::fs::write(r.0.join("fresh.txt"), "new file\n").unwrap();
    let made = create_worktree(r.cwd(), "review/first", true)
        .await
        .expect("created");
    // Next to the project, named after it, with the branch name normalized
    // for a directory: myproject + review/first → myproject-worktree-review-first.
    assert_eq!(
        made.path.parent(),
        r.0.parent(),
        "a sibling, not a child: {:?}",
        made.path
    );
    let dir = made
        .path
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert!(dir.ends_with("-worktree-review-first"), "{dir}");
    assert_eq!(
        (made.tracked, made.untracked),
        (1, 1),
        "the uncommitted work came along"
    );
    assert_eq!(
        std::fs::read_to_string(made.path.join("a.txt"))
            .unwrap()
            .replace("\r\n", "\n"),
        "one\nchanged\n"
    );
    assert!(made.path.join("fresh.txt").exists());
    assert!(
        r.0.join("fresh.txt").exists(),
        "the source keeps what it had"
    );
    assert_eq!(
        git_sync(&made.path, &["branch", "--show-current"]).trim(),
        "review/first"
    );
    assert_eq!(
        worktree_list(r.cwd()).await.unwrap().len(),
        2,
        "git knows about both"
    );
    // The same branch twice returns the worktree that already is, as it
    // stands: nothing is created and the checkout that is there comes back.
    let again = create_worktree(r.cwd(), "review/first", false)
        .await
        .expect("the existing worktree");
    assert!(again.existing, "nothing was created the second time");
    assert_eq!(again.path, made.path, "the same checkout comes back");
    assert_eq!(
        worktree_list(r.cwd()).await.unwrap().len(),
        2,
        "git still knows about exactly two"
    );
    // Without the carry switch the new checkout is HEAD and nothing else.
    let clean = create_worktree(r.cwd(), "clean-side", false)
        .await
        .expect("second worktree");
    assert_eq!((clean.tracked, clean.untracked), (0, 0));
    assert_eq!(
        std::fs::read_to_string(clean.path.join("a.txt"))
            .unwrap()
            .replace("\r\n", "\n"),
        "one\n"
    );
    assert!(!clean.path.join("fresh.txt").exists());
    drop_worktree(&r.0, &made.path);
    drop_worktree(&r.0, &clean.path);
}

#[tokio::test]
async fn an_existing_branch_gets_a_fresh_checkout_on_top_of_its_tip() {
    let r = repo();
    git_sync(&r.0, &["branch", "feature"]);
    let made = create_worktree(r.cwd(), "feature", false)
        .await
        .expect("worktree for the existing branch");
    assert!(!made.existing, "a new checkout was made");
    assert_eq!(
        git_sync(&made.path, &["branch", "--show-current"]).trim(),
        "feature",
        "the existing branch is checked out, not a fresh one from HEAD"
    );
    assert_eq!(
        git_sync(&r.0, &["rev-parse", "feature"]).trim(),
        git_sync(&made.path, &["rev-parse", "HEAD"]).trim(),
        "the checkout sits on the branch's tip"
    );
    drop_worktree(&r.0, &made.path);
}

#[tokio::test]
async fn a_linked_worktree_is_recognized_and_removed_without_its_branch() {
    let r = repo();
    let made = create_worktree(r.cwd(), "done/keep-me", false)
        .await
        .expect("created");
    let here = linked_worktree(made.path.to_str().unwrap()).expect("a linked worktree");
    assert_eq!(
        here.main.canonicalize().unwrap(),
        r.0.canonicalize().unwrap(),
        "the .git file names the checkout the cleanup has to run from"
    );
    assert_eq!(
        here.branch.as_deref(),
        Some("done/keep-me"),
        "the dialog names what survives"
    );
    assert!(
        linked_worktree(r.cwd()).is_none(),
        "the main checkout has a .git DIRECTORY"
    );

    remove_worktree(&here.main, &made.path)
        .await
        .expect("removed");
    assert!(!made.path.exists(), "the directory is gone");
    assert_eq!(
        worktree_list(r.cwd()).await.unwrap().len(),
        1,
        "only the main checkout is left"
    );
    assert!(
        resolves(r.cwd(), "done/keep-me").await,
        "the branch and its commits stay"
    );
    // Doing it twice is not a failure: the first one already deleted the
    // directory, and the second has only a stale registration to prune.
    remove_worktree(&here.main, &made.path)
        .await
        .expect("already gone is done");
}

#[test]
fn a_submodule_checkout_is_not_a_worktree_to_remove() {
    // A submodule's `.git` file points under the main .git too — into
    // modules/. Taking that for a worktree would let an archive button
    // delete somebody's vendored dependency.
    let dir = crate::testing::tmp("wt-submodule");
    std::fs::write(dir.join(".git"), "gitdir: /main/.git/modules/vendor\n").unwrap();
    assert_eq!(
        linked_worktree(dir.to_str().unwrap()),
        None,
        "modules/ is not worktrees/"
    );
    // A real one is recognized from the same kind of file, and the main
    // checkout comes out of it: an absolute gitdir is used as written (the
    // host's own temp dir stands in for the main checkout here, so the same
    // assertion holds on Windows and on Linux).
    let base = std::env::temp_dir().to_string_lossy().replace('\\', "/");
    std::fs::write(
        dir.join(".git"),
        format!("gitdir: {base}/.git/worktrees/vendor\n"),
    )
    .unwrap();
    let w = linked_worktree(dir.to_str().unwrap()).expect("a worktree");
    assert_eq!(
        w.main,
        std::env::temp_dir(),
        "the main checkout is read out of it"
    );
    assert_eq!(w.branch, None, "no HEAD to read means no branch claimed");
    // A relative gitdir is relative to the checkout, not to the drive root.
    std::fs::write(dir.join(".git"), "gitdir: ../main/.git/worktrees/vendor\n").unwrap();
    let rel = linked_worktree(dir.to_str().unwrap()).expect("still a worktree");
    assert_eq!(
        rel.main,
        dir.join("../main"),
        "resolved against the checkout"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn the_changes_list_covers_committed_uncommitted_and_untracked() {
    let r = repo();
    git_sync(&r.0, &["switch", "-c", "review-work"]);
    r.commit_file("b.txt", "b1\nb2\n", "on the branch");
    std::fs::write(r.0.join("a.txt"), "one\nchanged\n").unwrap();
    std::fs::write(r.0.join("new.txt"), "n1\nn2\nn3\n").unwrap();
    let mb = merge_base(r.cwd(), "main").await.expect("a base");
    let tree = Comparison::Working { from: mb.clone() };
    let files = changes_files(r.cwd(), &tree).await.expect("list");
    let paths: Vec<&str> = files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(paths, ["a.txt", "b.txt", "new.txt"], "{files:?}");
    let at = |p: &str| files.iter().find(|f| f.path == p).unwrap();
    assert_eq!(
        (at("a.txt").status, at("a.txt").adds, at("a.txt").dels),
        ('M', 1, 0)
    );
    assert_eq!(
        (at("b.txt").status, at("b.txt").adds),
        ('A', 2),
        "committed on the branch"
    );
    assert_eq!(
        (at("new.txt").status, at("new.txt").adds),
        ('?', 3),
        "untracked is counted by line"
    );

    // The same base measured against a COMMITTED side instead of the working
    // tree: git has never seen the untracked file, so a commit comparison
    // cannot hold it.
    let head = Comparison::Refs {
        from: mb.clone(),
        to: "HEAD".to_string(),
    };
    let list = changes_files(r.cwd(), &head).await.expect("committed list");
    let committed: Vec<&str> = list.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(
        committed,
        ["b.txt"],
        "no untracked file inside a commit: {committed:?}"
    );

    let sides = changes_file(r.cwd(), &tree, "a.txt").await.expect("sides");
    assert_eq!(sides.old.as_deref(), Some("one\n"), "the base copy");
    assert_eq!(
        sides.new.as_deref(),
        Some("one\nchanged\n"),
        "the working copy"
    );
    let rows = crate::diff::rows_from_unified(&sides.diff);
    assert!(
        matches!(rows[0], crate::diff::Row::Context { .. }),
        "{rows:?}"
    );
    assert!(
        matches!(rows[1], crate::diff::Row::Added { .. }),
        "{rows:?}"
    );
    // A file the base does not have has no left copy, and git has no diff
    // for it — the caller falls back to "everything is an addition".
    let sides = changes_file(r.cwd(), &tree, "new.txt")
        .await
        .expect("new file");
    assert!(sides.old.is_none() && sides.new.is_some());
    assert!(
        sides.diff.is_empty(),
        "git cannot diff what it does not track"
    );
    // And the other way round: a file the base HAS, deleted in the working
    // tree, has no right copy. (`b.txt` cannot show this — it was born on
    // this branch, so it is not in the base either.)
    std::fs::remove_file(r.0.join("a.txt")).unwrap();
    let sides = changes_file(r.cwd(), &tree, "a.txt")
        .await
        .expect("deleted file");
    assert_eq!(sides.old.as_deref(), Some("one\n"));
    assert!(
        sides.new.is_none(),
        "gone off the disk, gone from the right half"
    );
    // The same file inside the COMMIT comparison is read out of the commit,
    // not off the disk: the file the working tree lost is still there.
    let sides = changes_file(r.cwd(), &head, "a.txt")
        .await
        .expect("from the commit");
    assert_eq!(
        sides.new.as_deref(),
        Some("one\n"),
        "the new side is the blob"
    );
    assert!(
        changes_file(r.cwd(), &tree, "--output=/tmp/x")
            .await
            .is_err(),
        "no option injection"
    );
}

/// Both halves of one rule, learned the hard way: the size cap used to be 512
/// KiB — BELOW the 1 MiB a file tab will open — so this repository's own
/// `crates/gui/src/app.rs` at 648 KB arrived with NO copy while git's diff
/// (which has no cap of its own) still built the row grid. The review tab
/// painted 16 000 gutters with no code, and announced "new file — the left
/// copy does not exist", because a refused copy and an absent one were the
/// same value.
#[tokio::test]
async fn a_big_file_shows_its_text_and_a_bigger_one_says_why() {
    let r = repo();
    // The size class of this project's largest source file: over the 512 KiB
    // the copies used to be capped at, inside the 1 MiB a file tab opens.
    let big = format!("fn main() {{}}\n{}", "let x: i32 = 1;\n".repeat(40_000));
    assert!(
        big.len() > 512 * 1024 && big.len() as u64 <= CHANGES_MAX_BYTES,
        "the size this test is about, in bytes: {}",
        big.len()
    );
    std::fs::write(r.0.join("big.rs"), &big).unwrap();
    git_sync(&r.0, &["add", "big.rs"]);
    git_sync(&r.0, &["commit", "-m", "big"]);
    std::fs::write(r.0.join("big.rs"), format!("{big}// touched\n")).unwrap();
    let tree = Comparison::Working {
        from: "HEAD".into(),
    };
    let sides = changes_file(r.cwd(), &tree, "big.rs")
        .await
        .expect("a file the size of app.rs");
    assert!(
        sides.old.is_some() && sides.new.is_some(),
        "its text is on screen"
    );
    assert!(!sides.oversize, "and nothing was refused");
    assert!(!sides.diff.is_empty(), "git still pairs the two copies");

    // Past the cap: the copy is refused, and the tab is told it was the SIZE
    // that refused it rather than the file being absent.
    let huge = "x".repeat(CHANGES_MAX_BYTES as usize + 7);
    std::fs::write(r.0.join("huge.rs"), &huge).unwrap();
    git_sync(&r.0, &["add", "huge.rs"]);
    git_sync(&r.0, &["commit", "-m", "huge"]);
    let refs_ = Comparison::Refs {
        from: "HEAD~1".into(),
        to: "HEAD".into(),
    };
    let sides = changes_file(r.cwd(), &refs_, "huge.rs")
        .await
        .expect("a comparison still answers about a huge file");
    assert!(
        sides.old.is_none() && sides.new.is_none(),
        "neither copy is painted"
    );
    assert!(sides.oversize, "but the reason is the size");
    assert!(!sides.diff.is_empty(), "and git diffed it regardless");

    // A side that really is absent keeps its own answer: `oversize` false, so
    // the panel can say "new file" and mean it.
    std::fs::write(r.0.join("fresh.rs"), "fn fresh() {}\n").unwrap();
    let sides = changes_file(r.cwd(), &tree, "fresh.rs")
        .await
        .expect("an untracked file");
    assert!(sides.old.is_none() && sides.new.is_some());
    assert!(!sides.oversize, "nothing here was too big to read");
}

#[test]
fn a_branch_name_becomes_a_directory_name() {
    // What a directory name does not always hold becomes a dash, and runs of
    // them squish to one: the branch keeps its shape.
    assert_eq!(
        worktree_dir_name("myproject", "feature/login"),
        "myproject-worktree-feature-login"
    );
    assert_eq!(
        worktree_dir_name("myproject", "wt/20261127-153000"),
        "myproject-worktree-wt-20261127-153000"
    );
    assert_eq!(
        worktree_dir_name("myproject", "foo%%%bar"),
        "myproject-worktree-foo-bar",
        "a run of dashes is one dash"
    );
    assert_eq!(
        worktree_dir_name("myproject", "a--b"),
        "myproject-worktree-a-b",
        "dashes a branch already carried squish too"
    );
    assert_eq!(
        worktree_dir_name("myproject", "a  b"),
        "myproject-worktree-a-b"
    );
    assert_eq!(
        worktree_dir_name("myproject", "///"),
        "myproject-worktree-wt"
    );
    // Letters, digits, `_` and `-` stay; case does not: UPPERCASE -> lowercase.
    assert_eq!(
        worktree_dir_name("myproject", "Feature/BUG-123_Fix"),
        "myproject-worktree-feature-bug-123_fix"
    );
    // A dot is not in the allowed set: it becomes a dash, in the branch or in
    // the project name.
    assert_eq!(
        worktree_dir_name("myproject", "v1.2.3"),
        "myproject-worktree-v1-2-3"
    );
    assert_eq!(worktree_dir_name("My.Proj", "x"), "my-proj-worktree-x");
    let long = worktree_dir_name("p", &"x".repeat(200));
    assert_eq!(
        long,
        format!("p-worktree-{}", "x".repeat(48)),
        "a path a tool can still open"
    );
}

#[test]
fn a_taken_worktree_path_gains_a_number_and_stays_a_sibling() {
    // A directory that cannot exist on disk: the only thing that can make
    // the first candidate unusable is git's own registry.
    let root = crate::testing::tmp("wt-absent").join("myproject");
    let name = worktree_dir_name("myproject", "side");
    let first = worktree_target(&root, "side", &[]);
    assert_eq!(first.file_name().unwrap().to_string_lossy(), name);
    let taken = vec![first.to_string_lossy().to_string()];
    let second = worktree_target(&root, "side", &taken);
    assert_eq!(
        second.file_name().unwrap().to_string_lossy(),
        format!("{name}-2")
    );
    assert_eq!(second.parent(), first.parent());
    // Backslashes and case are the same path to git on Windows.
    let mixed = vec![first.to_string_lossy().to_uppercase().replace('/', "\\")];
    assert_ne!(worktree_target(&root, "side", &mixed), first);
}

#[test]
fn a_branch_name_has_to_be_one() {
    assert!(validate_branch("feature/login").is_ok());
    assert!(validate_branch("wt/20261127-153000").is_ok());
    for bad in [
        "", "-x", "a/", "a..b", "a  b", "a~b", "a^b", "a:b", "a?b", "a*b", "a[b", "a\\b", "a.lock",
        "a//b",
    ] {
        assert!(validate_branch(bad).is_err(), "{bad:?} must be refused");
    }
}

/// What a fold reads for `[Commits]`: the commits this working copy gained
/// since the session began, oldest first, each with its hash. The transcript
/// only ever shows the command, and a message written to a file is not in it at
/// all — git answers the same question without parsing anybody's shell.
#[tokio::test]
async fn the_commits_since_a_baseline_come_back_oldest_first_with_their_hashes() {
    let r = repo();
    let baseline = git_sync(&r.0, &["rev-parse", "HEAD"]).trim().to_string();
    r.commit_file("b.txt", "two\n", "second");
    r.commit_file("c.txt", "three\n", "third");
    let found = since(r.cwd(), &baseline, 16).await.unwrap();
    let subjects: Vec<&str> = found.iter().map(|c| c.subject.as_str()).collect();
    assert_eq!(
        subjects,
        vec!["second", "third"],
        "oldest first: {subjects:?}"
    );
    assert!(
        found.iter().all(|c| (7..=40).contains(&c.short.len())
            && c.short.chars().all(|ch| ch.is_ascii_hexdigit())),
        "every line names its commit: {found:?}"
    );
    // The baseline itself is not part of "since".
    let head = git_sync(&r.0, &["rev-parse", "HEAD"]).trim().to_string();
    let none = since(r.cwd(), &head, 16).await.unwrap();
    assert!(none.is_empty(), "HEAD..HEAD is nothing: {none:?}");
}

/// A directory's project is the git repository that holds it, read off the
/// files git wrote. The session list groups rows by this every frame, and the
/// per-project memory/skills store is keyed by it, so a worktree and its main
/// checkout MUST come out as the same project — otherwise a note written from
/// one is invisible from the other.
#[tokio::test]
async fn a_project_is_the_repository_top_and_a_worktree_shares_it() {
    let r = repo();
    let top = r.0.canonicalize().unwrap();
    // A subdirectory of the checkout still belongs to the same project: the
    // walk goes up to the `.git` directory, it does not stop at the cwd.
    let sub = r.0.join("crates").join("gui");
    std::fs::create_dir_all(&sub).unwrap();
    assert_eq!(
        project_root(sub.to_str().unwrap())
            .unwrap()
            .canonicalize()
            .unwrap(),
        top,
        "a subdirectory resolves up to the repository top"
    );
    // A linked worktree resolves to its MAIN checkout, not to its own
    // directory: one project, one per-project data dir, for both checkouts.
    let made = create_worktree(r.cwd(), "proj/root", false)
        .await
        .expect("created");
    assert_eq!(
        project_root(made.path.to_str().unwrap()).map(|p| p.canonicalize().unwrap()),
        Some(top),
        "a worktree belongs to the main checkout's project"
    );
    drop_worktree(&r.0, &made.path);
    // A directory in no repository has no project: those sessions land in the
    // list's nameless first group instead.
    let loose = crate::testing::tmp("proj-loose");
    assert_eq!(project_root(loose.to_str().unwrap()), None);
}

/// The key is stable and filesystem-safe: the same directory always maps to
/// the same key (so notes find each other across runs), two spellings of one
/// path are one project on a case-insensitive host, and the key can never
/// contain a separator or a `.`-only name that would climb out of `projects/`.
#[test]
fn a_project_key_is_stable_and_safe() {
    use crate::paths::project_key;
    let a = std::path::Path::new("C:/repos/backend");
    let key = project_key(a);
    assert_eq!(key, project_key(a), "the same path keeps one key");
    assert!(key.starts_with("backend-"), "the name leads: {key}");
    // Separator style and case are the same path to git on Windows, and the
    // key lowercases and flattens, so they cannot split one project in two.
    #[cfg(windows)]
    assert_eq!(
        key,
        project_key(std::path::Path::new("C:\\repos\\BACKEND")),
        "one project regardless of separators and case"
    );
    // Two `backend`s under different parents are different projects.
    assert_ne!(
        key,
        project_key(std::path::Path::new("D:/other/backend")),
        "the path is part of the key"
    );
    // The key is one path component: no separator can re-open a directory
    // inside `projects/`, whatever the project directory was called.
    for weird in [
        std::path::Path::new("/repos/a/b"),
        std::path::Path::new("/repos/.."),
        std::path::Path::new("/repos/a b/c:d"),
    ] {
        let k = project_key(weird);
        assert!(
            !k.contains('/') && !k.contains('\\') && !k.contains(' '),
            "{weird:?} produced a key with a separator in it: {k}"
        );
        assert!(!k.starts_with('.') || !k.chars().all(|c| c == '.'), "{k}");
    }
}

/// The Files tree's gray comes from ONE `git status`: untracked files one by
/// one, ignored directories as a single record each — never their contents.
/// That is the difference between one row per ignored directory and a walk of
/// a build tree tens of gigabytes deep.
#[tokio::test]
async fn outside_git_lists_untracked_files_and_collapses_ignored_directories() {
    let r = repo(); // a.txt is committed here
    std::fs::write(r.0.join("fresh.txt"), "new\n").unwrap();
    std::fs::create_dir_all(r.0.join("build")).unwrap();
    for i in 0..20 {
        std::fs::write(r.0.join("build").join(format!("f{i}.o")), "x").unwrap();
    }
    std::fs::create_dir_all(r.0.join("ignoredir")).unwrap();
    std::fs::write(r.0.join("ignoredir").join("deep.txt"), "x").unwrap();
    std::fs::write(r.0.join("skip.log"), "x").unwrap();
    std::fs::write(r.0.join(".gitignore"), "build/\n*.log\nignoredir/\n").unwrap();

    let out = outside_git(r.cwd()).await.unwrap();

    assert!(
        out.untracked.contains(&"fresh.txt".to_string()),
        "an untracked file: {:#?}",
        out
    );
    assert!(
        out.untracked.contains(&".gitignore".to_string()),
        "the ignore file itself is untracked until it is committed: {:#?}",
        out
    );
    let mut ignored = out.ignored.clone();
    ignored.sort();
    assert_eq!(
        ignored,
        vec![
            "build".to_string(),
            "ignoredir".to_string(),
            "skip.log".to_string()
        ],
        "an ignored directory collapses to its own name, an ignored file stays itself"
    );
    // The ignored tree was never walked file by file: `build/` is one record,
    // and not one of its 20 files appears anywhere.
    assert!(
        !out.untracked
            .iter()
            .chain(out.ignored.iter())
            .any(|p| p.starts_with("build/")),
        "the contents of an ignored directory are not listed: {:#?}",
        out
    );
}
