use super::*;

struct Tmp(PathBuf);
impl Tmp {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "sca-agentsmd-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Tmp(dir)
    }
    fn write(&self, rel: &str, text: &str) -> PathBuf {
        let p = self.0.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, text).unwrap();
        p
    }
}
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn root() -> PathBuf {
    Path::new(if cfg!(windows) { "C:/w" } else { "/w" }).to_path_buf()
}

#[test]
fn bounds_follow_the_home_and_repo_rules() {
    let home = Path::new(if cfg!(windows) {
        "C:/Users/b"
    } else {
        "/home/b"
    });
    let repo = home.join("Workspace/app");
    // Repo inside home: scan up to home, but home's own file is not project scope.
    let (b, incl) = bounds(&repo.join("src"), Some(home), Some(&repo));
    assert!(
        same_path(&b, home) && !incl,
        "a repo inside home scans to home, not into it: {b:?}"
    );
    let dirs = scan_dirs_with(&repo.join("src"), &b, incl);
    assert!(dirs.iter().any(|d| same_path(d, &repo)), "{dirs:?}");
    assert!(
        dirs.iter().any(|d| d.ends_with("Workspace")),
        "outer dirs scope the repo"
    );
    assert!(
        !dirs.iter().any(|d| same_path(d, home)),
        "home must stay out of project scope"
    );
    // Repo outside home: stop at the repo root, its file included.
    let outside = Path::new(if cfg!(windows) {
        "D:/work/app"
    } else {
        "/srv/app"
    });
    let (b, incl) = bounds(&outside.join("src"), Some(home), Some(outside));
    assert!(
        same_path(&b, outside) && incl,
        "a repo outside home stops at its root: {b:?}"
    );
    // No repo at all: home is the boundary and IS read.
    let (b, incl) = bounds(&home.join("notes"), Some(home), None);
    assert!(
        same_path(&b, home) && incl,
        "no repo: home is the boundary and is read: {b:?}"
    );
}

#[test]
fn dot_directories_do_not_scope_but_the_opened_one_does() {
    let r = root();
    let cwd = r.join("app/.tmp/build");
    let dirs = scan_dirs_with(&cwd, &r, true);
    assert!(
        dirs.iter().any(|d| same_path(d, &cwd)),
        "the opened directory always counts"
    );
    assert!(
        !dirs.iter().any(|d| d.to_string_lossy().ends_with(".tmp")),
        "{dirs:?}"
    );
}

#[test]
fn blank_files_are_not_instructions() {
    let tmp = Tmp::new("blank");
    let blank = tmp.write(FILE_NAME, "   \n\t\n");
    assert!(
        read_instructions(&blank).is_none(),
        "a blank file must contribute nothing"
    );
    assert!(read_instructions(&tmp.0.join("nope").join(FILE_NAME)).is_none());
}

#[test]
fn an_oversized_file_is_cut_on_a_char_boundary_and_says_so() {
    let tmp = Tmp::new("big");
    let body = "ключ ".repeat(20_000); // multibyte: a raw byte cut would split a char
    let p = tmp.write(FILE_NAME, &body);
    let f = read_instructions(&p).expect("file is non-blank");
    assert!(f.text.len() < body.len(), "must be capped");
    assert!(
        f.text.ends_with("were not loaded]"),
        "the cut must be announced"
    );
    assert!(
        std::str::from_utf8(f.text.as_bytes()).is_ok(),
        "cut must land on a char boundary"
    );
}

#[test]
fn the_nearest_file_is_rendered_last_and_paths_are_named() {
    let tmp = Tmp::new("order");
    let far = tmp.write(FILE_NAME, "outer rule");
    let near = tmp.write(&format!("sub/{FILE_NAME}"), "inner rule");
    let files = vec![
        read_instructions(&far).unwrap(),
        read_instructions(&near).unwrap(),
    ];
    let block = render(&files, &[], 0).expect("non-empty");
    assert!(block.contains("# Instruction files (AGENTS.md)"), "{block}");
    assert!(
        block.find("outer rule").unwrap() < block.find("inner rule").unwrap(),
        "deepest last"
    );
    assert!(
        block.contains(&far.display().to_string()),
        "paths must be named"
    );
    assert!(block.contains("overrides a shallower one"), "{block}");
    assert!(
        render(&[], &[], 0).is_none(),
        "nothing loaded, nothing to say"
    );
}

#[test]
fn nested_files_are_listed_not_loaded() {
    let tmp = Tmp::new("nested");
    tmp.write(FILE_NAME, "here");
    let deep = tmp.write(&format!("packages/a/{FILE_NAME}"), "there");
    let too_deep = tmp.write(&format!("a/b/c/d/{FILE_NAME}"), "buried");
    let (found, total) = nested(&tmp.0);
    assert!(found.iter().any(|p| same_path(p, &deep)), "{found:?}");
    assert!(
        !found.iter().any(|p| same_path(p, &too_deep)),
        "depth limit respected"
    );
    assert_eq!(
        total, 1,
        "cwd's own file is loaded scope, not a listing: {found:?}"
    );
    let block = render(&[], &found, total).expect("non-empty");
    assert!(block.contains("not loaded (1)"), "{block}");
    assert!(block.contains("packages"), "{block}");
    assert!(!block.contains("there"), "listed files are not inlined");
}

/// This section is built on every turn and on session open, so the nested
/// search must not degrade into a full-tree walk. The real repo is the
/// measuring stick, and the question it asks is WHAT was entered, not how long
/// it took: a wall-clock assertion here went red by itself under a full
/// `cargo test` (2026-12-04 — the same walk on its own is 0.00 s),
/// because it asked the machine how busy it was. The trees that make this repo
/// big are gitignored, so "the walk entered one of them" is the failure, and
/// it reads the same on an idle machine and under load.
#[test]
fn walking_the_repo_for_nested_files_stays_cheap() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();
    let start = std::time::Instant::now();
    let paths = nested_paths(repo);
    let secs = start.elapsed().as_secs_f64();
    eprintln!(
        "nested walk over {}: {} entries visited in {secs:.3} s",
        repo.display(),
        paths.len()
    );
    for ignored in ["target", "run", "_refs"] {
        let root = repo.join(ignored);
        let entered = paths.iter().filter(|p| p.starts_with(&root)).count();
        assert_eq!(
            entered, 0,
            "the nested walk entered {ignored}/ — {entered} of its entries are \
             in the listing; a directory the project gitignores is not walked"
        );
    }
    // The iteration above is not vacuous: the walk really did visit files, and
    // one of them is the repository's own.
    assert!(
        paths
            .iter()
            .any(|p| p.file_name().map(|n| n == "AGENTS.md").unwrap_or(false)),
        "the walk visited nothing at all: {:?}",
        paths.first()
    );
    // The same property without naming a directory: 45 entries is what this
    // repository visits today, and a walk that stopped skipping the gitignored
    // trees visits several hundred — so the headroom is generous and still
    // catches it, while an ignored tree nobody named above cannot hide.
    assert!(
        paths.len() < 300,
        "the nested walk visited {} entries on {} — something gitignored is \
         being walked",
        paths.len(),
        repo.display()
    );
}
