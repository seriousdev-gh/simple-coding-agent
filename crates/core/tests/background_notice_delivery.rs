//! The loop-level proof for background jobs, with no live model.
//!
//! The registry's own tests (`jobs::tests`) settle WHO gets a notice. What only a
//! turn can show is the other half: that a result which lands while a turn is in
//! flight is actually READ by that turn — the notice must sit in the next request
//! the harness sends, not merely in the database — and that a turn which ends
//! with work still detached says so before it closes. A local SSE endpoint
//! answers every request and RECORDS every body, so every assertion below is
//! about what the model was really sent.
//!
//! The timing trick is the endpoint itself: it settles the job from inside the
//! handler of the first request. At that moment the loop's `begin_turn` guard is
//! already up, so the settle queues its notice instead of writing it — which is
//! the mid-turn case, produced without a single `sleep`.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use serde_json::json;
use tokio::sync::{broadcast, mpsc};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use harness_core::agent::{AgentConfig, AgentDeps, TurnEnv, run_turn};
use harness_core::jobs::{JobRegistry, NEVER_POLL, status_of};
use harness_core::provider::ProviderClient;
use harness_core::store::Store;
use harness_core::tools::bash::BashTool;
use harness_core::tools::{Registry, Tool, ToolCtx};
use harness_core::types::*;

// ---------------------------------------------------------------------------
// The fake chat endpoint (same shape as tests/subagent_spawn.rs)
// ---------------------------------------------------------------------------

/// Read one HTTP request body: headers for Content-Length, then that many bytes.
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

/// Answer request `n` with the text the script returns for it, and record every
/// body in order. The answer must carry no quotes: it is pasted into the SSE
/// frame as-is, and this is a test, not a JSON encoder.
fn start_chat(
    script: impl Fn(usize) -> String + Send + Sync + 'static,
) -> (u16, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("free port");
    let port = listener.local_addr().unwrap().port();
    let bodies: Arc<Mutex<Vec<String>>> = Default::default();
    let sink = bodies.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { continue };
            let seen = read_request(&mut sock);
            let n = {
                let mut got = sink.lock().unwrap();
                got.push(seen);
                got.len() - 1
            };
            let answer = script(n);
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
    (port, bodies)
}

/// Provider + session rows, and the registry wired to write notices into that
/// session's transcript.
fn harness(port: Option<u16>) -> (Arc<Store>, Session, Provider, JobRegistry) {
    let store = Arc::new(Store::open_in_memory().unwrap());
    let now = chrono::Utc::now();
    let pair = Provider {
        context_window: 128_000,
        id: Uuid::new_v4(),
        name: "fake".into(),
        base_url: match port {
            Some(p) => format!("http://127.0.0.1:{p}/v1"),
            None => "http://127.0.0.1:9/v1".to_string(),
        },
        api_key: None,
        model: "m".into(),
        is_default: true,
        created_at: now,
    };
    store.add_provider(&pair).unwrap();
    let session = Session {
        id: Uuid::new_v4(),
        title: "the owner".to_string(),
        cwd: std::env::temp_dir().display().to_string(),
        provider_id: pair.id,
        model: "m".into(),
        created_at: now,
        updated_at: now,
        last_activity_at: now,
        baseline_commit: None,
        archived: false,
        total_usage: Usage::default(),
    };
    store.create_session(&session).unwrap();
    let (bus, _) = broadcast::channel(256);
    let reg = JobRegistry::with_sink(store.clone(), bus);
    (store, session, pair, reg)
}

/// One turn against the fake endpoint.
async fn one_turn(store: &Arc<Store>, pair: &Provider, reg: &JobRegistry, session: &Session) {
    let deps = Arc::new(AgentDeps {
        store: store.clone(),
        registry: Arc::new(Registry::default_set()),
        config: AgentConfig::default(),
        child_runs: harness_core::daemon::ChildRuns::default(),
        jobs: reg.clone(),
    });
    let client = Arc::new(ProviderClient::new(pair).unwrap());
    let (tx, _rx) = mpsc::unbounded_channel::<BusEvent>();
    run_turn(
        TurnEnv {
            deps,
            client,
            events: tx,
            cancel: CancellationToken::new(),
            queue: Default::default(),
            asks: Default::default(),
            gate: Default::default(),
        },
        session.clone(),
        "you are answering a harness test".to_string(),
        vec![ContentBlock::Text {
            text: "start the work and tell me when it is in".to_string(),
        }],
        Uuid::new_v4(),
    )
    .await;
}

/// The text of every harness-voice row, oldest first. A job's notice is written
/// by the harness about work the harness owns, so its role — not a wrapper in
/// the text — is what marks it.
fn harness_rows(store: &Store, sid: Uuid) -> Vec<String> {
    store
        .list_messages(sid)
        .unwrap()
        .iter()
        .filter(|m| m.role == Role::System)
        .map(|m| m.blocks.iter().filter_map(|b| b.text()).collect::<String>())
        .collect()
}

// ---------------------------------------------------------------------------

/// The whole point of the feature: a job that ends DURING a turn is not something
/// the agent has to go and look for. Its result is pushed in at the next boundary
/// and the same turn reads it — so the turn does not end on a stop it reached
/// while the result was already in.
#[tokio::test]
async fn a_result_that_lands_mid_turn_is_read_in_the_next_request() {
    let (store, session, pair, reg) = harness(None);
    let (id, _token) = reg.start_session(session.id, "survey the tree").unwrap();

    let settle_for = reg.clone();
    let job = id.clone();
    let (port, bodies) = start_chat(move |n| {
        if n == 0 {
            // Mid-turn by construction: this runs while the first request is being
            // answered, so the turn's guard is up and the notice is QUEUED.
            assert!(
                settle_for.settle(
                    &job,
                    true,
                    "exit code 0".to_string(),
                    Some("twelve tests passed")
                ),
                "the job was still running"
            );
            "waiting on it".to_string()
        } else {
            "then the build is green".to_string()
        }
    });
    let pair = Provider {
        base_url: format!("http://127.0.0.1:{port}/v1"),
        ..pair
    };
    one_turn(&store, &pair, &reg, &session).await;

    let sent = bodies.lock().unwrap().clone();
    assert_eq!(
        sent.len(),
        2,
        "the turn was to keep going after reading the notice, not stop on it"
    );
    assert!(
        !sent[0].contains("twelve tests passed"),
        "the first request cannot carry a result that had not happened yet"
    );
    assert!(
        sent[1].contains("twelve tests passed"),
        "the second request must carry the result the job wrote: {}",
        sent[1]
    );

    // The row the model read is a row in the transcript, written once.
    let rows: Vec<String> = harness_rows(&store, session.id)
        .into_iter()
        .filter(|t| t.contains("twelve tests passed"))
        .collect();
    assert_eq!(rows.len(), 1, "exactly one notice row, got {rows:?}");
    assert!(rows[0].contains(&id), "the row names its job: {}", rows[0]);
    assert!(
        rows[0].contains(NEVER_POLL),
        "the row also says what NOT to do next: {}",
        rows[0]
    );

    // Nothing is left to deliver afterwards: a turn that already read a result
    // must not be woken again by it.
    assert!(
        reg.take_notice(session.id).is_none(),
        "the notice was consumed by the turn that read it"
    );
    let rows = reg.list(session.id);
    assert_eq!(rows.len(), 1);
    assert_eq!(status_of(&rows[0]), "done", "the row is at rest");
}

/// A turn that closes with work still detached names that work in the history it
/// leaves behind. Without this row the next turn — or the person reading the chat
/// — cannot tell a delegation from an abandonment.
#[tokio::test]
async fn work_still_running_when_a_turn_closes_is_named() {
    let (store, session, pair, reg) = harness(None);
    let (id, _token) = reg.start_session(session.id, "the long survey").unwrap();
    let (port, bodies) = start_chat(|_| "I have delegated it".to_string());
    let pair = Provider {
        base_url: format!("http://127.0.0.1:{port}/v1"),
        ..pair
    };
    one_turn(&store, &pair, &reg, &session).await;

    // One request: the turn ended, and nothing woke it.
    assert_eq!(bodies.lock().unwrap().len(), 1);

    let rows = harness_rows(&store, session.id);
    let named = rows
        .iter()
        .filter(|t| t.contains("still running in the background"))
        .collect::<Vec<_>>();
    assert_eq!(named.len(), 1, "the open work is named once: {rows:?}");
    assert!(named[0].contains(&id), "by its job id: {}", named[0]);
    assert!(
        named[0].contains("subagent"),
        "and by what kind of work it is: {}",
        named[0]
    );
    assert!(
        !named[0].contains("  "),
        "a notice must not carry the gaps of a source line wrapped inside a \
         string literal: {:?}",
        named[0]
    );
    assert!(
        reg.take_notice(session.id).is_none(),
        "a running job has no result to announce yet"
    );

    // Closing the app stops it, and no row is left claiming to work.
    assert_eq!(reg.cancel_all("the app is closing"), 1);
    let live = reg.list(session.id);
    assert_eq!(live.len(), 1);
    assert_eq!(status_of(&live[0]), "cancelled");
    assert!(reg.running(session.id).is_empty());
}

/// What the model is told it may call: the four ops, the shape of an id, and the
/// one thing it must not do — poll.
#[test]
fn the_jobs_tool_offers_the_four_ops_and_forbids_polling() {
    let specs = Registry::default_set().specs();
    let jobs = specs
        .iter()
        .find(|s| s.name == "jobs")
        .expect("`jobs` is missing from the toolset");
    let flat = format!("{} {}", jobs.description, jobs.parameters);
    for op in ["list", "wait", "kill", "output"] {
        assert!(flat.contains(op), "the op `{op}` is not described: {flat}");
    }
    assert!(
        flat.contains("bg_"),
        "the id shape the model must pass is spelled out: {flat}"
    );
    assert!(
        flat.contains("Do NOT poll"),
        "the anti-poll rule belongs in the tool description: {flat}"
    );
    // `bash` and `task` both grow a background option, and both say what comes
    // back instead of a result.
    for name in ["bash", "task"] {
        let t = specs
            .iter()
            .find(|s| s.name == name)
            .unwrap_or_else(|| panic!("`{name}` is missing"));
        assert!(
            format!("{} {}", t.description, t.parameters).contains("background"),
            "`{name}` does not offer a detached call"
        );
    }
}

/// A detached `bash` needs somewhere to register the job it started. Without a
/// registry there is nothing to hand back and nothing to stop it later, so the
/// call refuses — and says so, rather than running the command invisibly.
#[test]
fn a_detached_bash_without_a_registry_refuses_instead_of_running() {
    let ctx = ToolCtx::new(std::env::temp_dir());
    assert!(ctx.jobs.is_none(), "a bare ctx owns no jobs");
    let got = BashTool.execute(
        &json!({"command": "echo this-must-not-run", "background": true}),
        &ctx,
    );
    assert!(!got.ok, "refused: {}", got.output);
    assert!(
        got.output.contains("background"),
        "the refusal says what was refused: {}",
        got.output
    );
}
