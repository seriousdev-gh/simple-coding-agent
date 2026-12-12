use super::report::brief;
use super::*;

fn spawn_json(v: Value) -> Vec<Spawn> {
    parse_spawns(&v).expect("parses")
}

#[test]
fn both_wire_shapes_parse() {
    let flat = spawn_json(json!({"agent": "scout", "task": "find the loop"}));
    assert_eq!(flat.len(), 1);
    assert_eq!(flat[0].agent, "scout");
    // Omitted agent is the default worker, not an error.
    let anon = spawn_json(json!({"task": "x"}));
    assert_eq!(anon[0].agent, DEFAULT_AGENT);
    let batch = spawn_json(json!({
        "context": "shared",
        "tasks": [{"task": "one"}, {"agent": "scout", "task": "two"}]
    }));
    assert_eq!(batch.len(), 2);
    assert_eq!(batch[1].agent, "scout");
}

#[test]
fn bad_calls_are_refused_before_anything_is_spawned() {
    assert!(parse_spawns(&json!({})).is_err());
    assert!(parse_spawns(&json!({"tasks": []})).is_err());
    assert!(parse_spawns(&json!({"tasks": [{"task": "  "}]})).is_err());
    let many: Vec<Value> = (0..=MAX_BATCH)
        .map(|i| json!({"task": format!("t{i}")}))
        .collect();
    let err = parse_spawns(&json!({"tasks": many})).unwrap_err();
    assert!(err.contains(&MAX_BATCH.to_string()), "{err}");
}

#[test]
fn bundled_types_exist_and_scout_reads_only() {
    let dir = std::env::temp_dir();
    let defs = discover_agents(&dir);
    let worker = defs
        .iter()
        .find(|d| d.name == "worker")
        .expect("worker bundled");
    let scout = defs
        .iter()
        .find(|d| d.name == "scout")
        .expect("scout bundled");
    assert!(worker.tools.is_none(), "worker keeps the default toolset");
    assert_eq!(
        scout.tools.as_deref(),
        Some(&["read".to_string(), "grep".to_string(), "glob".to_string()][..])
    );
    let parent = Registry::default_set();
    let r = child_registry(&parent, scout);
    assert!(
        r.has("read") && r.has("grep") && !r.has("bash"),
        "scout toolset wrong"
    );
    let w = child_registry(&parent, worker);
    assert!(w.has("edit") && w.has("bash"), "worker toolset wrong");
    // Neither child can park on a user or spawn a third generation.
    for r in [&r, &w] {
        assert!(!r.has("ask"), "a child must not have `ask`");
        assert!(!r.has("task"), "a child must not have `task`");
    }

    // And a definition that NAMES them still cannot have them: the two
    // names are denied, not merely absent by default.
    let greedy = AgentDef {
        name: "greedy".to_string(),
        description: "wants everything".to_string(),
        tools: Some(vec!["ask".into(), "task".into(), "read".into()]),
        body: String::new(),
        scope: "bundled",
    };
    let g = child_registry(&parent, &greedy);
    assert!(g.has("read"), "what it may have, it has");
    assert!(!g.has("ask") && !g.has("task"), "the two names are denied");
}

#[test]
fn a_project_definition_overrides_a_bundled_name() {
    let root = crate::testing::tmp("agents-defs");
    let dir = root.join(".simple-coding-agent").join("agents");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("scout.md"),
        "---\ndescription: project scout\ntools: read\n---\nLook here only.\n",
    )
    .unwrap();
    std::fs::write(dir.join("auditor.md"), "Audit everything.").unwrap();
    let defs = discover_agents(&root);
    let scout = defs.iter().find(|d| d.name == "scout").unwrap();
    assert_eq!(scout.description, "project scout", "project scope must win");
    assert_eq!(scout.tools.as_deref(), Some(&["read".to_string()][..]));
    let auditor = defs
        .iter()
        .find(|d| d.name == "auditor")
        .expect("file agent found");
    assert_eq!(auditor.body, "Audit everything.");
    assert_eq!(
        auditor.description, "Audit everything.",
        "body line is the fallback blurb"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn reserved_names_are_not_agents() {
    assert!(parse_agent_file("---\nname: main\n---\nhi\n", "main", "project").is_none());
    assert!(parse_agent_file("---\nname: sub\n---\nhi\n", "sub", "project").is_none());
}

#[test]
fn the_child_prompt_is_not_the_user_prompt() {
    let dir = crate::testing::tmp("child-prompt");
    std::fs::write(dir.join("AGENTS.md"), "Always run the frog test.").unwrap();
    let defs = discover_agents(&dir);
    let scout = defs.iter().find(|d| d.name == "scout").unwrap();
    let sid = Uuid::new_v4();
    let p = child_prompt(
        scout,
        &dir.display().to_string(),
        sid,
        Some("the goal is X"),
    );
    assert!(p.contains("SUBAGENT"), "{p}");
    assert!(p.contains("Shared context from the spawner"), "{p}");
    assert!(p.contains("the goal is X"), "{p}");
    assert!(p.contains("cannot ask a human"), "{p}");
    assert!(p.contains("cannot spawn subagents"), "{p}");
    assert!(p.contains(&format!("Session id: {sid}")), "{p}");
    // The project's standing rules reach an unattended child...
    assert!(p.contains("Always run the frog test."), "{p}");
    // ...and the user-facing parts of the parent's prompt do not.
    assert!(!p.contains("# Current todo"), "{p}");
    assert!(!p.contains("Ask the user only"), "{p}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_report_names_status_and_transcript() {
    let outcomes = vec![
        ChildOutcome {
            agent: "scout".to_string(),
            session_id: Uuid::nil(),
            status: "ok",
            text: "the loop is in agent.rs:396".to_string(),
            usage: Usage {
                input_tokens: 120,
                output_tokens: 30,
                cached_tokens: 0,
            },
            iterations: 3,
            note: String::new(),
        },
        ChildOutcome {
            agent: "worker".to_string(),
            session_id: Uuid::nil(),
            status: "capped",
            text: String::new(),
            usage: Usage::default(),
            iterations: 40,
            note: "its budget of 40 iterations ran out before it answered".to_string(),
        },
    ];
    let r = render_report(&outcomes);
    assert!(
        r.starts_with("2 subagent(s): scout ok; worker capped"),
        "{r}"
    );
    assert!(r.contains("the loop is in agent.rs:396"), "{r}");
    assert!(r.contains("(no report text)"), "{r}");
    assert!(r.contains("open it by id"), "{r}");
}

#[test]
fn titles_and_depth_read_the_kv_table() {
    assert_eq!(
        brief("one  two\nthree some long words here", 10),
        "one two th…"
    );
    assert_eq!(brief("short", 10), "short");
}
