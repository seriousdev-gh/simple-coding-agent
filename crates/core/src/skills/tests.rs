use super::parse_frontmatter;

/// The shape upstream `rust-skills` ships: a folded description, and a
/// `metadata:` block whose own keys must not be read as this document's.
#[test]
fn a_folded_description_is_read_as_one_line() {
    let text = "---\nname: rust-skills\ndescription: >\n  Rust rules for writing, reviewing, and\n  refactoring Rust code. Use when editing .rs files.\nlicense: MIT\nmetadata:\n  author: someone\n  name: not-this-one\n---\n\n# Rust Skills\n";
    let (name, desc) = parse_frontmatter(text, "dir");
    assert_eq!(name, "rust-skills", "a nested metadata name must not win");
    assert_eq!(
        desc,
        "Rust rules for writing, reviewing, and refactoring Rust code. Use when editing .rs files."
    );
    assert!(!desc.contains('\n'), "a bullet stays one line: {desc}");
}

/// The other shapes files are really written in still yield a value: a
/// quoted line, a literal block, chomping, and bare continuation.
#[test]
fn the_other_yaml_shapes_all_yield_a_value() {
    assert_eq!(
        parse_frontmatter("---\nname: \"q\"\ndescription: \"one line\"\n---\n", "d").1,
        "one line"
    );
    assert_eq!(
        parse_frontmatter("---\ndescription: |\n  first\n  second\n---\n", "d").1,
        "first second"
    );
    assert_eq!(
        parse_frontmatter("---\ndescription: >-\n  folded\n---\n", "d").1,
        "folded"
    );
    assert_eq!(
        parse_frontmatter("---\ndescription: starts\n  and continues\n---\n", "d").1,
        "starts and continues"
    );
    assert_eq!(
        parse_frontmatter("---\nname: \"q\"\ndescription: x\n---\n", "d").0,
        "q",
        "quotes are YAML, not part of the name"
    );
}

/// No frontmatter is not a lost skill: the directory names it, as before.
#[test]
fn a_file_without_frontmatter_keeps_the_directory_name() {
    let (name, desc) = parse_frontmatter("# Just a heading\n", "my-skill");
    assert_eq!(name, "my-skill");
    assert_eq!(desc, "");
}

/// The per-project skill store `~/.simple-coding-agent/projects/<key>/skills`
/// is discovered for any cwd inside the repository, labelled "project" like
/// the in-repo one, and shared by every checkout of the same repository (a
/// worktree and its main checkout carry one project key).
#[test]
fn the_project_skill_store_is_discovered() {
    let data = crate::testing::tmp("skill-proj");
    crate::paths::test_support::set_data_dir(Some(data.clone()));
    let repo = data.join("repo");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    let sub = repo.join("crates").join("gui");
    std::fs::create_dir_all(&sub).unwrap();
    let root = crate::git::project_root(repo.to_str().unwrap()).unwrap();
    let store = crate::paths::project_data_dir(&root)
        .join("skills")
        .join("ship");
    std::fs::create_dir_all(&store).unwrap();
    std::fs::write(
        store.join("SKILL.md"),
        "---\nname: ship\ndescription: how to ship\n---\nsteps\n",
    )
    .unwrap();

    let found = super::discover_skills(&sub);
    let ship = found
        .iter()
        .find(|s| s.name == "ship")
        .expect("the project skill store is scanned");
    assert_eq!(ship.scope, "project", "it is a project skill");
    assert!(
        ship.path.starts_with(&data.to_string_lossy().to_string()),
        "the skill lives beside the settings, not in the repo: {}",
        ship.path
    );
    crate::paths::test_support::set_data_dir(None);
}

/// The section is not only a read list: it must also tell the model how to
/// save a new procedure — which directory, which file, which frontmatter —
/// or "save it as one" points at nothing.
#[test]
fn the_section_tells_the_model_how_to_save_a_new_skill() {
    let data = crate::testing::tmp("skill-section");
    crate::paths::test_support::set_data_dir(Some(data.clone()));
    let skill = data.join("skills").join("demo");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        "---\nname: demo\ndescription: a demo skill\n---\n",
    )
    .unwrap();
    let section = super::skills_section(&data.join("work")).expect("a skill exists");
    assert!(section.contains("save it as one"), "{section}");
    assert!(
        section.contains("<skills-dir>/<name>/SKILL.md"),
        "the layout must be named: {section}"
    );
    assert!(
        section.contains("name`/`description` frontmatter"),
        "{section}"
    );
    crate::paths::test_support::set_data_dir(None);
}
