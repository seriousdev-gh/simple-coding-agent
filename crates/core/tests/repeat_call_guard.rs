//! The loop-level proof for the repeated-failing-call guard
//! (`agent::REPEAT_FAIL_LIMIT`), with no live model.
//!
//! The field failure this answers (retro analysis, session 608ad5f2): one
//! mangled `read` re-issued SEVEN times in a single turn, interleaved with
//! successful calls, because nothing bounded the repetition. oh-my-pi's
//! ToolCallLoopGuard hashes whole assistant-message batches and would not see
//! this shape at all; the harness counts per (tool, arguments) signature.
//! The local SSE endpoint scripts every answer, so every assertion below is
//! about what the loop really did.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use serde_json::json;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use harness_core::agent::{AgentConfig, AgentDeps, TurnEnv, run_turn};
use harness_core::jobs::JobRegistry;
use harness_core::provider::ProviderClient;
use harness_core::store::Store;
use harness_core::tools::Registry;
use harness_core::types::*;

// ---------------------------------------------------------------------------
// The fake chat endpoint (same shape as tests/background_notice_delivery.rs)
// ---------------------------------------------------------------------------

/// One scripted answer: a tool call, or the final text that ends the turn.
enum Step {
    Read(&'static str),
    Bash(&'static str),
    Done(&'static str),
}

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

/// Answer request `n` with what the script returns for it, recording every
/// body in order. Tool calls go out as one `tool_calls` delta plus the
/// `finish_reason` chunk (the shape `provider::tests` locks); `Done` ends the
/// turn with plain content.
fn start_chat(
    script: impl Fn(usize) -> Step + Send + Sync + 'static,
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
            let (name, args) = match script(n) {
                Step::Read(a) => ("read", a),
                Step::Bash(c) => ("bash", c),
                Step::Done(text) => {
                    let sse = format!(
                        "data: {{\"choices\":[{{\"delta\":{{\"content\":\"{text}\"}},\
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
                    continue;
                }
            };
            // The arguments travel as a JSON string inside the delta; quoting
            // and escaping is serde's job, not the test's.
            let args_val: serde_json::Value = serde_json::from_str(args).unwrap();
            let frame = json!({"choices":[{"delta":{"tool_calls":[{"index":0,
                "id":format!("call_{n}"),
                "function":{"name":name,"arguments":args_val.to_string()}}]}}]});
            let stop = json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]});
            let sse = format!("data: {frame}\n\ndata: {stop}\n\ndata: [DONE]\n\n");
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

/// Provider + session rows over a FRESH empty cwd: the guard's scenarios all
/// need "this path does not exist" to be true and stay true.
fn harness(
    port: u16,
) -> (
    Arc<Store>,
    Session,
    Provider,
    JobRegistry,
    std::path::PathBuf,
) {
    let store = Arc::new(Store::open_in_memory().unwrap());
    let now = chrono::Utc::now();
    let pair = Provider {
        context_window: 128_000,
        id: Uuid::new_v4(),
        name: "fake".into(),
        base_url: format!("http://127.0.0.1:{port}/v1"),
        api_key: None,
        model: "m".into(),
        is_default: true,
        created_at: now,
    };
    store.add_provider(&pair).unwrap();
    let cwd = std::env::temp_dir().join(format!("sca-repeat-guard-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&cwd).unwrap();
    let session = Session {
        id: Uuid::new_v4(),
        title: "guard".to_string(),
        cwd: cwd.display().to_string(),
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
    let (tx, _rx) = tokio::sync::broadcast::channel(16);
    let reg = JobRegistry::with_sink(store.clone(), tx);
    (store, session, pair, reg, cwd)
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
    let (tx, _rx) = mpsc::unbounded_channel();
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
            text: "keep going".to_string(),
        }],
        Uuid::new_v4(),
    )
    .await;
}

/// Text of every tool-role row, oldest first.
fn tool_rows(store: &Store, sid: Uuid) -> Vec<String> {
    store
        .list_messages(sid)
        .unwrap()
        .iter()
        .filter(|m| m.role == Role::Tool)
        .map(|m| m.blocks.iter().filter_map(|b| b.text()).collect::<String>())
        .collect()
}

// ---------------------------------------------------------------------------

/// The measured field failure: the same exact `read` of a missing file,
/// re-issued every iteration while other calls around it succeeded. Three
/// real failures, then the fourth is refused without executing.
#[tokio::test]
async fn the_fourth_identical_failing_call_is_refused_without_executing() {
    let (store, session, pair, reg, cwd) = harness(0);
    let missing = "no-such-file-zz.txt";
    let (port, bodies) = start_chat(move |n| {
        if n < 4 {
            Step::Read(format!(r#"{{"path":"{missing}"}}"#).leak())
        } else {
            Step::Done("done")
        }
    });
    let pair = Provider {
        base_url: format!("http://127.0.0.1:{port}/v1"),
        ..pair
    };
    one_turn(&store, &pair, &reg, &session).await;

    let rows = tool_rows(&store, session.id);
    let real_failures = rows.iter().filter(|t| t.contains("cannot read")).count();
    let refusals = rows.iter().filter(|t| t.contains("REFUSED")).count();
    assert_eq!(
        real_failures, 3,
        "exactly three real executions, got rows: {rows:?}"
    );
    assert_eq!(
        refusals, 1,
        "the fourth attempt is refused, not executed: {rows:?}"
    );
    // The refusal says what to do instead, and points at the hint the read
    // error now carries.
    let refusal = rows.iter().find(|t| t.contains("REFUSED")).unwrap();
    assert!(
        refusal.contains("REPEAT") || refusal.contains("failed 3 times"),
        "{refusal}"
    );
    // The model SAW the refusal before it answered: the request after it
    // carries it.
    let sent = bodies.lock().unwrap().clone();
    assert_eq!(sent.len(), 5, "four calls plus the final answer request");
    assert!(
        sent[4].contains("REFUSED"),
        "the last request carries the refusal"
    );
    // And nothing was created: a refusal must not touch the disk.
    assert!(!cwd.join(missing).exists());
}

/// A success of the SAME call clears its count: two failures, the file appears
/// (the script creates it mid-flight), the identical read succeeds, then two
/// more failures — never three in a row, never a refusal.
#[tokio::test]
async fn a_success_of_the_same_call_clears_its_count() {
    let (store, session, pair, reg, cwd) = harness(0);
    let name = "appears-mid-flight.txt";
    let path = cwd.join(name);
    let (port, _bodies) = start_chat(move |n| {
        if n == 2 {
            // The disk changes between the second failure and the third call.
            std::fs::write(&path, "here now\n").unwrap();
        }
        if n == 3 {
            // ...and changes back, so the SAME call fails again after its
            // success: a count that survived the success would refuse here.
            std::fs::remove_file(&path).unwrap();
        }
        if n < 5 {
            Step::Read(format!(r#"{{"path":"{name}"}}"#).leak())
        } else {
            Step::Done("done")
        }
    });
    let pair = Provider {
        base_url: format!("http://127.0.0.1:{port}/v1"),
        ..pair
    };
    one_turn(&store, &pair, &reg, &session).await;

    let rows = tool_rows(&store, session.id);
    assert!(
        !rows.iter().any(|t| t.contains("REFUSED")),
        "a cleared count must never refuse: {rows:?}"
    );
    // two real failures, one success, two more failures = five tool rows
    assert_eq!(rows.len(), 5, "{rows:?}");
    assert_eq!(
        rows.iter().filter(|t| t.contains("cannot read")).count(),
        4,
        "{rows:?}"
    );
}

/// `bash` is deliberately NOT guarded: a test-first workflow re-runs the same
/// failing command by design, and refusing it would break the loop the repo's
/// own gate runs on.
#[tokio::test]
async fn bash_is_never_refused() {
    let (store, session, pair, reg, _cwd) = harness(0);
    let (port, _bodies) = start_chat(|n| {
        if n < 5 {
            Step::Bash(r#"{"command":"exit 7"}"#)
        } else {
            Step::Done("done")
        }
    });
    let pair = Provider {
        base_url: format!("http://127.0.0.1:{port}/v1"),
        ..pair
    };
    one_turn(&store, &pair, &reg, &session).await;

    let rows = tool_rows(&store, session.id);
    assert!(
        !rows.iter().any(|t| t.contains("REFUSED")),
        "a failing bash command is the test-first loop, not a loop bug: {rows:?}"
    );
    assert_eq!(
        rows.iter().filter(|t| t.contains("exit code 7")).count(),
        5,
        "all five failing runs happened: {rows:?}"
    );
}
