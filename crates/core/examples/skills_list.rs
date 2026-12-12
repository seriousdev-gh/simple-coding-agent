//! What the `# Skills` section of the system prompt actually says, straight from
//! `discover_skills`: proof that an installed skill is listed and that the files
//! under it (a rule per file) are not.
fn main() {
    let cwd = std::env::current_dir().unwrap();
    for sk in harness_core::skills::discover_skills(&cwd) {
        println!(
            "{}\t{}\t{} bytes of description\t{}",
            sk.scope,
            sk.name,
            sk.description.len(),
            sk.description
        );
    }
    let section = harness_core::skills::skills_section(&cwd).unwrap_or_default();
    println!(
        "\n--- injected section: {} bytes, {} lines ---",
        section.len(),
        section.lines().count()
    );
    print!("{section}");
}
