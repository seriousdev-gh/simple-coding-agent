use super::*;

fn blob(lines: usize) -> String {
    (0..lines)
        .map(|i| format!("- fact number {i} with enough words to cost tokens\n"))
        .collect()
}

#[test]
fn a_file_inside_the_budget_arrives_untouched() {
    let out = render_memory(
        None,
        Some(("p/MEMORY.md".into(), "one\nbullet\n".into())),
        &[],
        None,
    )
    .unwrap();
    assert!(out.contains("one\nbullet"), "{out}");
    assert!(!out.contains("middle omitted"), "{out}");
}

/// The cap is what makes growth safe: past the budget the head and the tail
/// stay, and the cut names the file the middle is still sitting in.
#[test]
fn an_oversized_file_is_cut_at_both_ends_and_points_at_the_file() {
    let big = blob(40_000);
    let out = render_memory(None, Some(("p/MEMORY.md".into(), big.clone())), &[], None).unwrap();
    assert!(out.contains("fact number 0"), "{out}");
    assert!(
        out.contains("fact number 39999"),
        "the newest facts must survive the cut"
    );
    assert!(out.contains("middle omitted"));
    assert!(out.contains("read p/MEMORY.md"));
    assert!(
        out.len() * 2 < big.len(),
        "the section must be much smaller than the file"
    );
}

/// Half the budget each — and the half a short file does not need is handed
/// over instead of wasted.
#[test]
fn a_short_file_hands_its_half_of_the_budget_to_the_long_one() {
    // ~12 KB ≈ 3000 tokens: more than one half (2500), less than the whole.
    let big = blob(250);
    let out = render_memory(
        Some(("g/MEMORY.md".into(), "small machine-wide fact\n".into())),
        Some(("p/MEMORY.md".into(), big.clone())),
        &[],
        None,
    )
    .unwrap();
    assert!(out.contains("small machine-wide fact"));
    assert!(
        !out.contains("middle omitted"),
        "the released half must reach the project file, not be wasted"
    );
    assert!(out.contains("fact number 249"));
}

/// Two long files both keep their head and tail: neither is dropped so the
/// other could be complete.
#[test]
fn two_long_files_share_the_budget_and_both_show_the_cut() {
    let out = render_memory(
        Some(("g/MEMORY.md".into(), blob(1_000))),
        Some(("p/MEMORY.md".into(), blob(1_000))),
        &[],
        None,
    )
    .unwrap();
    assert_eq!(out.matches("middle omitted").count(), 2, "{out}");
    assert!(out.contains("read g/MEMORY.md") && out.contains("read p/MEMORY.md"));
}

fn note(name: &str, path: &str) -> MemoryNote {
    MemoryNote {
        name: name.into(),
        description: "what it holds".into(),
        path: path.into(),
    }
}

/// The index lists a note by name and path and never carries its body: a
/// note is paid for when it is read, not on every turn.
#[test]
fn a_note_is_listed_by_name_and_path_without_being_loaded() {
    let out = render_memory(
        None,
        Some(("p/MEMORY.md".into(), "one line of index\n".into())),
        &[note(
            "gui-verification",
            "p/.simple-coding-agent/memories/gui-verification.md",
        )],
        None,
    )
    .unwrap();
    assert!(out.contains("Memory notes on disk"), "{out}");
    assert!(out.contains("**gui-verification**"), "{out}");
    assert!(
        out.contains("p/.simple-coding-agent/memories/gui-verification.md"),
        "the listing must name where to read it: {out}"
    );
}

/// A project note overrides the global one of the same name, as skills do.
#[test]
fn a_project_note_overrides_the_global_one_of_the_same_name() {
    let g = crate::testing::tmp("mem-global");
    let p = crate::testing::tmp("mem-project");
    for (dir, says) in [(&g, "global says"), (&p, "project says")] {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(
            dir.join("gui.md"),
            format!("---\nname: gui\ndescription: {says}\n---\nbody\n"),
        )
        .unwrap();
    }
    let mut by_name: std::collections::BTreeMap<String, MemoryNote> = Default::default();
    scan_notes(&g, &mut by_name);
    scan_notes(&p, &mut by_name);
    std::fs::remove_dir_all(&g).ok();
    std::fs::remove_dir_all(&p).ok();
    assert_eq!(by_name.len(), 1, "the same name is one note, not two");
    assert_eq!(by_name["gui"].description, "project says");
}

/// A long listing folds into a count: it must not outgrow the notes it
/// points away from.
#[test]
fn a_long_note_listing_folds_into_a_count() {
    let notes: Vec<MemoryNote> = (0..(NOTES_LIST_CAP + 5))
        .map(|i| note(&format!("topic{i}"), "p.md"))
        .collect();
    let out = render_memory(
        None,
        Some(("p/MEMORY.md".into(), "x\n".into())),
        &notes,
        None,
    )
    .unwrap();
    assert!(out.contains("**topic0**"), "{out}");
    assert!(out.contains("…and 5 more"), "{out}");
    assert!(
        !out.contains(&format!("**topic{NOTES_LIST_CAP}**")),
        "listed past the cap"
    );
}

/// The notes this repo keeps must be discoverable, and each has to say what
/// it holds: the listing is the only way the agent learns a note exists, and
/// a note whose file is not named after it is found under a stale path.
#[test]
fn the_project_memory_notes_are_discoverable_and_described() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();
    let notes = discover_notes(repo);
    assert!(
        !notes.is_empty(),
        "no memory notes found under {}",
        repo.display()
    );
    for n in &notes {
        assert!(
            !n.description.trim().is_empty(),
            "{} has no description",
            n.name
        );
        assert!(
            n.path.ends_with(&format!("{}.md", n.name)),
            "{} lives at {} — the file must be named after the note",
            n.name,
            n.path
        );
    }
}

/// The per-project store under `~/.simple-coding-agent/projects/<key>/memories`
/// is discovered for any cwd inside the repository, and a note written from a
/// worktree is the same note as one written from the main checkout (they share
/// a project key). The store lives beside the settings, not in the repo, so a
/// checkout can be deleted without losing its notes.
#[test]
fn the_project_store_is_discovered_and_shared_across_checkouts() {
    let data = crate::testing::tmp("mem-proj");
    crate::paths::test_support::set_data_dir(Some(data.clone()));
    // A fake repository: a directory with a `.git` subdirectory in it.
    let repo = data.join("repo");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    let sub = repo.join("crates").join("gui");
    std::fs::create_dir_all(&sub).unwrap();
    // The project store for this repository, written by "another checkout".
    let root = crate::git::project_root(repo.to_str().unwrap()).unwrap();
    let store = crate::paths::project_data_dir(&root).join("memories");
    std::fs::create_dir_all(&store).unwrap();
    std::fs::write(
        store.join("deploy.md"),
        "---\nname: deploy\ndescription: how deploys run\n---\nbody\n",
    )
    .unwrap();

    // A session working anywhere in the repository discovers the note…
    let found = discover_notes(&sub);
    assert!(
        found.iter().any(|n| n.name == "deploy"),
        "the project store is not scanned: {found:?}"
    );
    // …and the note's path is the data-dir store, NOT inside the repository.
    let note = found.iter().find(|n| n.name == "deploy").unwrap();
    assert!(
        note.path.starts_with(&data.to_string_lossy().to_string()),
        "the note must live beside the settings: {}",
        note.path
    );
    assert!(
        !note.path.starts_with(&repo.to_string_lossy().to_string()),
        "the note must not live in the repository: {}",
        note.path
    );
    crate::paths::test_support::set_data_dir(None);
}

/// A cwd outside any repository gets no project store — only the global one.
/// The session list leans on the same `project_root`, and its nameless first
/// group is exactly these sessions.
#[test]
fn a_directory_outside_any_repository_has_no_project_store() {
    let data = crate::testing::tmp("mem-noproj");
    crate::paths::test_support::set_data_dir(Some(data.clone()));
    let loose = crate::testing::tmp("mem-loose");
    let dirs = {
        // Reach the private helper through the public discovery: a loose dir
        // must not pick up a project store, so only global notes can appear.
        std::fs::create_dir_all(data.join("memories")).unwrap();
        std::fs::write(
            data.join("memories").join("global.md"),
            "---\nname: global\ndescription: machine-wide\n---\nx\n",
        )
        .unwrap();
        discover_notes(&loose)
    };
    assert!(
        dirs.iter().any(|n| n.name == "global"),
        "the global store is still scanned: {dirs:?}"
    );
    assert!(
        !dirs.iter().any(|n| n.path.contains("projects")),
        "a repository-less cwd must not reach into projects/: {dirs:?}"
    );
    crate::paths::test_support::set_data_dir(None);
}

/// The prompt must say that project-level memory exists: inside a repository
/// the section names the project store — even while it is still empty, which
/// is exactly when the model needs to know where its notes would go — and the
/// line states what the store is for. A cwd outside any repository gets no
/// store line, and with nothing else either, no section at all.
#[test]
fn the_prompt_names_the_project_store_inside_a_repository() {
    let data = crate::testing::tmp("mem-prompt-store");
    crate::paths::test_support::set_data_dir(Some(data.clone()));
    let repo = data.join("repo");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    let sub = repo.join("crates").join("gui");
    std::fs::create_dir_all(&sub).unwrap();
    // Nothing exists anywhere: no index files, no notes, an absent store.
    let out = load_memory(&sub).expect("a repository cwd always gets a Memory section");
    let store = crate::paths::project_data_dir(&repo).join("memories");
    assert!(
        out.contains(&store.to_string_lossy().to_string()),
        "the store path must be in the prompt: {out}"
    );
    assert!(out.contains("worktree"), "the sharing semantics: {out}");
    // A `\` line-continuation without its `\n` silently glues the paragraph
    // together ("cut.Topic files") — shipped once, caught by eyeballing the
    // rendered prompt, not by a `contains` on a word. Pin the seam.
    assert!(
        out.contains("was cut.\nTopic files are discovered"),
        "the header paragraph lost its line breaks: {out}"
    );
    // The routing sentence is what tells the model WHERE a new note goes;
    // without it "create one there" points at nothing. Pins its first seam
    // too — the `\`-continuation trap above applies to every added line.
    assert!(
        out.contains("Write a new note into the scope of its subject: a machine-wide fact\nto the global directory"),
        "the write routing must be in the prompt: {out}"
    );
    let loose = crate::testing::tmp("mem-prompt-loose");
    assert!(
        load_memory(&loose).is_none(),
        "a repository-less cwd with no memory anywhere stays silent"
    );
    crate::paths::test_support::set_data_dir(None);
}

/// The store line belongs to the section: with one, the section renders even
/// with no files and no notes; without one and without anything else, there
/// is no section.
#[test]
fn the_store_line_makes_the_section_and_without_it_there_is_none() {
    let store = std::path::Path::new("x/projects/backend-000000000000/memories");
    let with = render_memory(None, None, &[], Some(store)).unwrap();
    assert!(
        with.contains("Project store: `x/projects/backend-000000000000/memories`"),
        "{with}"
    );
    assert!(render_memory(None, None, &[], None).is_none());
}
