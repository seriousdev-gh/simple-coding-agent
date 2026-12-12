fn main() {
    // Windows exe/taskbar icon: embed assets/app.ico as the RT_GROUP_ICON resource.
    // Two "windows" are involved and they are not the same one: the build script
    // COMPILES for the host (`#[cfg(windows)]` below selects the code), while the
    // resource belongs to the binary being BUILT. So a Windows host cross-
    // compiling for Linux compiles this but must not run it — otherwise all it
    // has to say is that no resource compiler was found.
    let builds_windows = std::env::var("CARGO_CFG_TARGET_OS")
        .map(|os| os == "windows")
        .unwrap_or(true);
    #[cfg(windows)]
    if builds_windows {
        let mut rc = winresource::WindowsResource::new();
        rc.set_icon("assets/app.ico");
        if let Err(e) = rc.compile() {
            println!("cargo:warning: {e}");
        }
    }
    let _ = builds_windows;
    println!("cargo:rerun-if-changed=assets/app.ico");
    println!("cargo:rerun-if-env-changed=CARGO_CFG_TARGET_OS");

    // The commit stamp the binary carries (main.rs `GIT_STAMP`: the composer
    // tray and the lifecycle `start` line). build.rs is the one place that
    // runs at compile time with the checkout in hand; `git -C` answers for a
    // main checkout and a linked worktree alike.
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    println!("cargo:rustc-env=SCA_GIT_STAMP={}", git_stamp(&root));
    // A commit moves the ref HEAD resolves to; a branch switch moves HEAD
    // itself. Watching both, where they exist, keeps the stamp from outliving
    // the checkout it describes.
    for path in ref_watch_paths(&root) {
        println!("cargo:rerun-if-changed={}", path.display());
    }
}

/// The stamp: the short commit hash, `*` appended when tracked files differed
/// from it, or `unknown` where git was not there to answer.
fn git_stamp(root: &std::path::Path) -> String {
    let Some(hash) = git(root, &["rev-parse", "--short", "HEAD"]) else {
        return "unknown".to_string();
    };
    let dirty = git(root, &["status", "--porcelain", "--untracked-files=no"])
        .is_some_and(|s| !s.is_empty());
    if dirty { format!("{hash}*") } else { hash }
}

/// One `git -C <root>` call, trimmed; None when git is missing, the call
/// failed, or it printed nothing.
fn git(root: &std::path::Path, args: &[&str]) -> Option<String> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8(out.stdout).ok()?;
    let s = s.trim().to_string();
    (!s.is_empty()).then_some(s)
}

/// The files whose movement means the stamp may be stale: HEAD, and the ref
/// HEAD points at — in the gitdir a worktree's `.git` file names, and in the
/// common dir its refs often live. A path that does not exist says nothing
/// and is left out.
fn ref_watch_paths(root: &std::path::Path) -> Vec<std::path::PathBuf> {
    let dot_git = root.join(".git");
    let gitdir = if dot_git.is_file() {
        std::fs::read_to_string(&dot_git)
            .ok()
            .and_then(|s| {
                s.lines()
                    .next()
                    .and_then(|l| l.strip_prefix("gitdir:"))
                    .map(|p| p.trim().to_string())
            })
            .map(|p| {
                let p = std::path::PathBuf::from(p);
                if p.is_absolute() { p } else { root.join(p) }
            })
    } else {
        Some(dot_git)
    };
    let Some(gitdir) = gitdir else {
        return Vec::new();
    };
    let mut out = vec![gitdir.join("HEAD")];
    if let Ok(head) = std::fs::read_to_string(gitdir.join("HEAD"))
        && let Some(r) = head.trim().strip_prefix("ref: ")
    {
        out.push(gitdir.join(r));
        if let Ok(common) = std::fs::read_to_string(gitdir.join("commondir")) {
            out.push(gitdir.join(common.trim()).join(r));
        }
    }
    for p in &mut out {
        if let Ok(c) = p.canonicalize() {
            *p = c;
        }
    }
    out.retain(|p| p.exists());
    out
}
