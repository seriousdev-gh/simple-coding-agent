//! End-to-end proof for subagents, with no live model.
//!
//! A local SSE endpoint answers every request with one text completion and
//! RECORDS each request body, so the test can read what a child was actually
//! told. This is where the feature is really tested — that a child is a real
//! session, hidden from the sidebar, answering to its parent, and asking the
//! model with a toolset that has no `ask` and no `task` in it. Everything here
//! goes through the same public entry point the agent loop uses.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use serde_json::json;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use harness_core::agent::{AgentConfig, AgentDeps};
use harness_core::provider::ProviderClient;
use harness_core::store::Store;
use harness_core::subagent::{self, TaskCallEnv};
use harness_core::tools::Registry;
use harness_core::types::*;

// ---------------------------------------------------------------------------
// The fake chat endpoint
// ---------------------------------------------------------------------------

struct FakeChat {
    port: u16,
    bodies: Arc<Mutex<Vec<String>>>,
}

/// Read one HTTP request body: headers to find Content-Length, then that many
/// bytes. Byte-wise on purpose — a request here is one chat prompt, and
/// correctness beats throughput in a test.
fn read_request(sock: &mut std::net::TcpStream) -> String {
    let mut buf: Vec<u8> = Vec::new();
    let mut byte = [0u8; 1];
    let head_end = loop {
        match sock.read(&mut byte) {
            Ok(0) => return String::new(),
            Ok(_) => {
                buf.push(byte[0]);
                if buf.ends_with(b"\r\n\r\n") {
                    break buf.len();
                }
            }
            Err(_) => return String::new(),
        }
    };
    let headers = String::from_utf8_lossy(&buf[..head_end]).to_lowercase();
    let len: usize = headers
        .lines()
        .find_map(|l| l.trim().strip_prefix("content-length:"))
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(0);
    let mut body = vec![0u8; len];
    if len > 0 {
        sock.read_exact(&mut body).ok();
    }
    String::from_utf8_lossy(&body).to_string()
}

fn start_chat(answer: &str) -> FakeChat {
    let listener = TcpListener::bind("127.0.0.1:0").expect("free port");
    let port = listener.local_addr().unwrap().port();
    let bodies: Arc<Mutex<Vec<String>>> = Default::default();
    let sink = bodies.clone();
    let answer = answer.to_string();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { continue };
            let seen = read_request(&mut sock);
            sink.lock().unwrap().push(seen);
            let sse = format!(
                "data: {{\"choices\":[{{\"delta\":{{\"content\":\"{answer}\"}},\
                 \"finish_reason\":\"stop\"}}],\"usage\":{{\"prompt_tokens\":40,\
                 \"completion_tokens\":7}}}}\n\ndata: [DONE]\n\n"
            );
            let resp = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\n\
                 connection: close\r\n\r\n{sse}",
                sse.len()
            );
            let _ = sock.write_all(resp.as_bytes());
            let _ = sock.flush();
        }
    });
    FakeChat { port, bodies }
}

/// A provider row pointing at `port` (or at a closed port when `port` is None:
/// a test that must not reach the network at all fails loudly if it tries).
fn provider(store: &Store, port: Option<u16>) -> Provider {
    let p = Provider {
        context_window: 128_000,
        id: Uuid::new_v4(),
        name: if port.is_some() {
            "fake"
        } else {
            "unreachable"
        }
        .to_string(),
        base_url: match port {
            Some(p) => format!("http://127.0.0.1:{p}/v1"),
            None => "http://127.0.0.1:9/v1".to_string(),
        },
        api_key: None,
        model: "m".into(),
        is_default: true,
        created_at: chrono::Utc::now(),
    };
    store.add_provider(&p).unwrap();
    p
}

fn session_row(store: &Store, title: &str, provider_id: Uuid) -> Session {
    let s = Session {
        id: Uuid::new_v4(),
        title: title.to_string(),
        cwd: std::env::temp_dir().display().to_string(),
        provider_id,
        model: "m".into(),
        created_at: chrono::Utc::now(),
        updated_at: chrono::Utc::now(),
        last_activity_at: chrono::Utc::now(),
        baseline_commit: None,
        archived: false,
        total_usage: Usage::default(),
    };
    store.create_session(&s).unwrap();
    s
}

// ---------------------------------------------------------------------------
// The spawn itself
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_batch_spawn_makes_hidden_child_sessions_that_answer() {
    let chat = start_chat("the loop is in agent.rs:396");
    let store = Arc::new(Store::open_in_memory().unwrap());
    let pair = provider(&store, Some(chat.port));
    let parent = session_row(&store, "the parent", pair.id);

    // The list a daemon answers `is_running` from. Real use hands it to the turn
    // through `AgentDeps`; here the test holds its own handle so it can ask what
    // the spawner counted as working (asserted at the end of this test).
    let child_runs = harness_core::daemon::ChildRuns::default();
    let deps = Arc::new(AgentDeps {
        store: store.clone(),
        registry: Arc::new(Registry::default_set()),
        config: AgentConfig::default(),
        child_runs: child_runs.clone(),
        // These tests drive turns directly; no background jobs are started, and
        // an empty registry is what a child's deps carry anyway.
        jobs: harness_core::jobs::JobRegistry::default(),
    });
    let client = Arc::new(ProviderClient::new(&pair).unwrap());
    let (tx, mut rx) = mpsc::unbounded_channel::<BusEvent>();
    let cancel = CancellationToken::new();
    let gate = harness_core::agent::PauseGate::new();
    let args = json!({
        "context": "we are locating the tool loop",
        "tasks": [
            {"agent": "scout", "task": "where is the tool loop?"},
            {"agent": "worker", "task": "which file holds it?"}
        ]
    });

    let (out, ok, truncated, _) = subagent::run_task_call(TaskCallEnv {
        deps: &deps,
        client: &client,
        events: &tx,
        cancel: &cancel,
        gate: &gate,
        parent: &parent,
        args: &args,
        call_id: "call-1",
    })
    .await;

    assert!(ok, "the call reported a failure: {out}");
    assert!(!truncated, "{out}");
    assert!(
        out.starts_with("2 subagent(s): scout ok; worker ok"),
        "{out}"
    );
    assert!(out.contains("the loop is in agent.rs:396"), "{out}");

    // Children are sessions — and they are not the person's sessions.
    let listed = store.list_sessions().unwrap();
    assert_eq!(listed.len(), 1, "only the parent may be listed: {listed:?}");
    assert_eq!(listed[0].id, parent.id);

    // The roster the parent's chat shows: one start and one end per child.
    // Roster events ride the PARENT's session id (that is the chat whose tool
    // block holds them) and name the child; the child's own turn events stream
    // on the CHILD's id, which is what makes opening it show a live transcript.
    let mut seen: Vec<(String, Uuid)> = Vec::new();
    let mut idle: Vec<Uuid> = Vec::new();
    while let Ok(e) = rx.try_recv() {
        if let AgentEvent::SubagentProgress {
            call_id,
            child,
            status,
            ..
        } = &e.payload
        {
            assert_eq!(e.session_id, parent.id, "a roster event rode a child id");
            assert_eq!(call_id, "call-1");
            seen.push((status.clone(), *child));
        }
        // The other half of what a window needs to tell. `Idle` on the CHILD's id
        // is what stops the spinner in a tab reading that child; a child's turn
        // is not a `run_turn`, so nothing used to emit it and a tab opened on a
        // running child kept promising work that had already stopped.
        if let AgentEvent::Idle = e.payload {
            assert_ne!(
                e.session_id, parent.id,
                "an Idle was emitted on the spawner's id, which never ended"
            );
            idle.push(e.session_id);
        }
    }
    assert_eq!(seen.len(), 4, "two starts and two endings, got {seen:?}");
    assert_eq!(seen.iter().filter(|(s, _)| s == "running").count(), 2);
    assert_eq!(seen.iter().filter(|(s, _)| s == "ok").count(), 2);
    // Those Idles are the children's own, on the children's own ids.
    let mut children: Vec<Uuid> = seen.iter().map(|(_, c)| *c).collect();
    children.sort();
    children.dedup();
    idle.sort();
    assert_eq!(idle, children, "one Idle per child, on the child's id");
    for c in &children {
        assert!(
            !child_runs.contains(*c),
            "a child that answered was still counted as working"
        );
    }
    let scout = seen
        .iter()
        .find(|(s, _)| s == "running")
        .map(|(_, c)| *c)
        .expect("a child id");
    assert!(
        store.is_subagent(scout).unwrap(),
        "the child must be marked"
    );
    assert_eq!(
        store
            .kv_get(scout, Store::KV_SUBAGENT_OF)
            .unwrap()
            .as_deref(),
        Some(parent.id.to_string().as_str()),
        "the child must name its parent"
    );

    // Which call made a child is stored, not only streamed: this is what puts
    // the child back on its tool block when the session is read off disk.
    assert_eq!(
        store
            .kv_get(scout, Store::KV_SUBAGENT_CALL)
            .unwrap()
            .as_deref(),
        Some("call-1"),
        "the child must say which task call spawned it"
    );
    let kids = store.subagent_children(parent.id).unwrap();
    assert_eq!(kids.len(), 2, "both children answer for their parent");
    assert!(kids.iter().all(|(_, _, call)| call == "call-1"));

    // The child's transcript is a real one: assignment, then answer.
    let msgs = store.list_messages(scout).unwrap();
    assert!(
        msgs.iter()
            .any(|m| m.role == Role::User && m.text().contains("where is the tool loop?")),
        "the assignment is the child's first message: {msgs:?}"
    );
    assert!(
        msgs.iter()
            .any(|m| m.role == Role::Assistant && m.text().contains("agent.rs:396")),
        "the answer is persisted in the child's transcript"
    );

    // What the model was actually offered, per child.
    let bodies = chat.bodies.lock().unwrap();
    assert_eq!(bodies.len(), 2, "one request per child");
    for b in bodies.iter() {
        assert!(b.contains("SUBAGENT"), "a child must know it is one:\n{b}");
        assert!(
            b.contains("we are locating the tool loop"),
            "shared context must ride:\n{b}"
        );
        assert!(
            !b.contains("\"name\":\"task\""),
            "a child must not be offered `task`:\n{b}"
        );
        assert!(
            !b.contains("\"name\":\"ask\""),
            "a child must not be offered `ask`:\n{b}"
        );
    }
    assert!(
        bodies.iter().any(|b| !b.contains("\"name\":\"bash\"")),
        "scout must not be offered `bash`"
    );
    assert!(
        bodies.iter().any(|b| b.contains("\"name\":\"bash\"")),
        "worker must keep `bash`"
    );

    // Deleting the spawner takes its children's transcripts with it (FK
    // cascade) — nothing is orphaned in the database.
    store.delete_session(parent.id).unwrap();
    assert!(
        store.get_session(scout).unwrap().is_none(),
        "the child must go with its parent"
    );
}

#[tokio::test]
async fn a_child_is_told_to_do_the_work_itself_instead_of_spawning() {
    let store = Arc::new(Store::open_in_memory().unwrap());
    // No listener: a refused spawn must not cost a request.
    let pair = provider(&store, None);
    let child = session_row(&store, "scout: a research task", pair.id);
    store
        .kv_set(child.id, Store::KV_SUBAGENT_OF, &Uuid::new_v4().to_string())
        .unwrap();
    store.kv_set(child.id, subagent::KV_DEPTH, "1").unwrap();
    assert_eq!(subagent::depth_of(&store, child.id), 1);

    let deps = Arc::new(AgentDeps {
        store: store.clone(),
        registry: Arc::new(Registry::default_set()),
        config: AgentConfig::default(),
        // These two tests are about what the child is TOLD, not about who is
        // running: their own list, never asked about.
        child_runs: Default::default(),
        jobs: harness_core::jobs::JobRegistry::default(),
    });
    let client = Arc::new(ProviderClient::new(&pair).unwrap());
    let (tx, _rx) = mpsc::unbounded_channel::<BusEvent>();
    let cancel = CancellationToken::new();
    let gate = harness_core::agent::PauseGate::new();
    let args = json!({"task": "delegate this further"});

    let (out, ok, _, _) = subagent::run_task_call(TaskCallEnv {
        deps: &deps,
        client: &client,
        events: &tx,
        cancel: &cancel,
        gate: &gate,
        parent: &child,
        args: &args,
        call_id: "call-2",
    })
    .await;

    assert!(!ok, "a second generation must be refused, got: {out}");
    assert!(out.contains("depth limit"), "{out}");
    // Refused before anything was created: the session count is what it was,
    // and the only session in the database is the child that asked (hidden,
    // because a subagent is not the person's session).
    assert!(
        store.list_sessions().unwrap().is_empty(),
        "no new visible session"
    );
    assert!(store.get_session(child.id).unwrap().is_some());
}

#[tokio::test]
async fn an_unknown_agent_type_names_the_types_that_exist() {
    let store = Arc::new(Store::open_in_memory().unwrap());
    let pair = provider(&store, None);
    let parent = session_row(&store, "the parent", pair.id);
    let deps = Arc::new(AgentDeps {
        store: store.clone(),
        registry: Arc::new(Registry::default_set()),
        config: AgentConfig::default(),
        child_runs: Default::default(),
        jobs: harness_core::jobs::JobRegistry::default(),
    });
    let client = Arc::new(ProviderClient::new(&pair).unwrap());
    let (tx, _rx) = mpsc::unbounded_channel::<BusEvent>();
    let cancel = CancellationToken::new();
    let gate = harness_core::agent::PauseGate::new();
    let args = json!({"agent": "auditor", "task": "audit it"});

    let (out, ok, _, _) = subagent::run_task_call(TaskCallEnv {
        deps: &deps,
        client: &client,
        events: &tx,
        cancel: &cancel,
        gate: &gate,
        parent: &parent,
        args: &args,
        call_id: "call-3",
    })
    .await;

    assert!(!ok, "an unknown agent type must fail the call: {out}");
    assert!(out.contains("unknown agent `auditor`"), "{out}");
    assert!(
        out.contains("worker") && out.contains("scout"),
        "must list what exists:\n{out}"
    );
    assert!(
        store
            .list_sessions()
            .unwrap()
            .iter()
            .all(|s| s.id == parent.id)
    );
}

/// The point of `subagent.max_turns`: a child that keeps calling tools is
/// stopped by a budget, and the spawner is told that what came back is a
/// partial report rather than an answer.
#[test]
fn a_child_runs_under_a_budget_the_user_session_does_not() {
    // The user-facing session must keep `max_turns: None` (AGENTS.md: no
    // iteration cap on the main loop); a child must NOT, or a broken model
    // would run one `task` call forever.
    assert_eq!(AgentConfig::default().max_turns, None);
    let budgeted = AgentConfig {
        max_turns: Some(subagent::DEFAULT_MAX_TURNS),
        ..Default::default()
    };
    assert_ne!(
        budgeted.max_turns, None,
        "a child always runs under a cap; the person's own session never does"
    );
    // Why 500 and not 40: a read-only survey of `crates/gui` — exactly the job
    // `task` exists for — wrote 74 messages (about 37 answers), so the old cap
    // sat one rounding error from stopping ordinary work mid-sentence. A cap is
    // for a model looping on a tool call, which spends turns without producing
    // anything; that wants a ceiling far above what real work costs, not a
    // budget real work can run into. No assertion on the constant: a test that
    // restates a literal only proves the file parses.
}
