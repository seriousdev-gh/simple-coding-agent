use super::build_system_prompt;

/// The restart procedure (`go-run-yourself`) is driven by the agent itself,
/// and a session can only be reopened by id - so the id must be in the
/// prompt it reads.
#[test]
fn environment_names_the_cwd_and_the_session_id() {
    let sid = uuid::Uuid::new_v4();
    let p = build_system_prompt("/tmp/somewhere", sid);
    assert!(p.contains("/tmp/somewhere"), "cwd missing from:\n{p}");
    assert!(
        p.contains(&format!("Session id: {sid}")),
        "session id missing from:\n{p}"
    );
}

/// What a ticking prompt costs: it is the FIRST message, so one stamp that
/// re-derives itself dropped the engine's prefix cache for the whole request
/// (measured locally: `reused 6219` of `prompt_tokens 33489`). The work
/// list used to be that stamp's host; it belongs at the end of the history
/// now (`tools::todo::plan_restatement`), and so does anything else that
/// changes faster than once a day.
#[test]
fn the_system_prompt_holds_nothing_that_ticks_within_a_day() {
    let sid = uuid::Uuid::new_v4();
    let p = build_system_prompt("/tmp/x", sid);
    assert!(
        !p.contains("# Current todo"),
        "the plan belongs at the tail:\n{p}"
    );
    assert!(
        !p.contains("(last updated"),
        "a relative age re-derives per minute:\n{p}"
    );
    assert!(
        !p.contains(" min ago") && !p.contains(" h ago"),
        "no clock age:\n{p}"
    );
    assert_eq!(
        p,
        build_system_prompt("/tmp/x", sid),
        "two builds of one session agree"
    );
}

/// Instructions a person wrote for the directory have to reach the model,
/// not just sit on disk — and they are printed before the agent's own
/// memory notes, because the project file is the one that should win when
/// the two disagree.
#[test]
fn the_projects_instructions_file_reaches_the_system_prompt() {
    let dir = crate::testing::tmp("prompt-agents");
    std::fs::write(dir.join("AGENTS.md"), "Always run the frog test.").unwrap();
    let p = build_system_prompt(&dir.display().to_string(), uuid::Uuid::new_v4());
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        p.contains("Always run the frog test."),
        "AGENTS.md content missing:\n{p}"
    );
    let rules = p.find("Instruction files").expect("section heading");
    let memory = p.find("# Memory").unwrap_or(usize::MAX);
    assert!(
        rules < memory,
        "project rules must be printed before memory:\n{p}"
    );
}

/// The agent is not the only writer in a working tree: whatever differs from
/// the file it last read was changed beside it, and the failure mode is
/// "helpfully" restoring what the agent expected — overwriting the person's
/// work. Wording borrowed from oh-my-pi's `prompts/system/system-prompt.md`
/// ("Unexpected repo changes are the user's; adapt").
#[test]
fn the_working_rules_say_who_else_writes_in_the_repo() {
    let p = build_system_prompt("/tmp/x", uuid::Uuid::new_v4());
    let line = p
        .lines()
        .find(|l| l.contains("Unexpected repo changes"))
        .expect("the rule belongs to the working rules");
    assert!(line.contains("the user's"), "attribution missing: {line}");
    // Both ends of the sentence on one line also proves the bullet was not
    // split into continuation lines, which is what its siblings are not.
    assert!(
        line.contains("re-read"),
        "the rule must say what to do: {line}"
    );
}

/// The chat turns a mention of a file that exists into a clickable link that
/// opens the file (`app::file_links` on the GUI side); the agent has to know
/// the feature exists — and the rule has to say plain mentions need no
/// special formatting, because the scan picks them up as they are.
#[test]
fn the_working_rules_say_file_mentions_are_clickable() {
    let p = build_system_prompt("/tmp/x", uuid::Uuid::new_v4());
    let line = p
        .lines()
        .find(|l| l.contains("clickable link"))
        .expect("the rule belongs to the working rules");
    assert!(
        line.contains("crates/gui/src/app.rs:120"),
        "the rule should show the path:line shape: {line}"
    );
    assert!(
        line.contains("no special formatting"),
        "the agent must not have to format mentions: {line}"
    );
}
