//! The activity stamp — the key the session list sorts by — moves at the
//! moments that mean something to the person: a message they sent, a turn
//! ending, a hold taken, a question parked. This is the loop-level proof of
//! the negative half: the agent's own chatter does NOT move it. A tool-loop
//! iteration persists an assistant message mid-turn; a stamp that moved on
//! every such row reshuffled every parallel run's project order on every tool
//! call — sessions jumping while several ran side by side, which is how the
//! bug was found, not a theory.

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
// The fake chat endpoint (same shape as tests/repeat_call_guard.rs)
// ---------------------------------------------------------------------------

/// One scripted answer: a tool call, or the final text that ends the turn.
enum Step {
    Read(&'static str),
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

/// Answer request `n` with what the script returns for it. Tool calls go out
/// as one `tool_calls` delta plus the `finish_reason` chunk (the shape
/// `provider::tests` locks); `Done` ends the turn with plain content.
fn start_chat(script: impl Fn(usize) -> Step + Send + Sync + 'static) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("free port");
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let mut next = 0usize;
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { continue };
            read_request(&mut sock);
            let n = next;
            next += 1;
            let (name, args) = match script(n) {
                Step::Read(a) => ("read", a),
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
    port
}

// ---------------------------------------------------------------------------

/// A turn that runs one tool iteration and then answers. The stamp is watched
/// from the endpoint thread at the one point that is mid-chatter and not
/// after the fact: request 2 leaves only after iteration 1's tool result is
/// stored, before any answer that would end the turn exists — whatever the
/// stamp says there, the loop has already persisted an assistant message and
/// a tool result.
#[tokio::test]
async fn the_activity_stamp_moves_when_the_turn_ends_not_while_it_runs() {
    let store = Arc::new(Store::open_in_memory().unwrap());
    let now = chrono::Utc::now();
    let sid = Uuid::new_v4();
    let cwd = std::env::temp_dir().join(format!("sca-stamp-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&cwd).unwrap();
    let pair = Provider {
        context_window: 128_000,
        id: Uuid::new_v4(),
        name: "fake".into(),
        base_url: "http://127.0.0.1:0/v1".into(),
        api_key: None,
        model: "m".into(),
        is_default: true,
        created_at: now,
    };
    store.add_provider(&pair).unwrap();
    let session = Session {
        id: sid,
        title: "stamp".to_string(),
        cwd: cwd.display().to_string(),
        provider_id: pair.id,
        model: "m".into(),
        created_at: now,
        updated_at: now,
        // An hour old: the sentinel both assertions compare against.
        last_activity_at: now - chrono::Duration::hours(1),
        baseline_commit: None,
        archived: false,
        total_usage: Usage::default(),
    };
    store.create_session(&session).unwrap();
    // The sentinel as the STORE returns it: the round trip through rfc3339
    // is what the mid-chatter assertion is compared against.
    let sentinel = store.get_session(sid).unwrap().unwrap().last_activity_at;
    let (tx, _rx) = tokio::sync::broadcast::channel(16);
    let reg = JobRegistry::with_sink(store.clone(), tx);

    let mid: Arc<Mutex<Option<chrono::DateTime<chrono::Utc>>>> = Default::default();
    let port = {
        let watcher = store.clone();
        let mid = mid.clone();
        start_chat(move |n| {
            if n == 0 {
                return Step::Read(r#"{"path":"no-such-file-zz.txt"}"#);
            }
            // Mid-chatter: the first assistant message and the tool result
            // are already stored; the stamp is whatever it is HERE.
            let s = watcher.get_session(sid).unwrap().expect("session");
            *mid.lock().unwrap() = Some(s.last_activity_at);
            Step::Done("done")
        })
    };
    let pair = Provider {
        base_url: format!("http://127.0.0.1:{port}/v1"),
        ..pair
    };

    let deps = Arc::new(AgentDeps {
        store: store.clone(),
        registry: Arc::new(Registry::default_set()),
        config: AgentConfig::default(),
        child_runs: harness_core::daemon::ChildRuns::default(),
        jobs: reg.clone(),
    });
    let client = Arc::new(ProviderClient::new(&pair).unwrap());
    let (etx, _erx) = mpsc::unbounded_channel();
    run_turn(
        TurnEnv {
            deps,
            client,
            events: etx,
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

    let after = store.get_session(sid).unwrap().unwrap();
    // Mid-chatter: an assistant message and a tool result landed, and the
    // stamp is still the hour-old sentinel — neither is a moment the list
    // owes the person.
    assert_eq!(
        *mid.lock().unwrap(),
        Some(sentinel),
        "the stamp must not move while the turn runs"
    );
    // The turn ending IS that moment: the stamp moved.
    assert!(
        after.last_activity_at > sentinel,
        "the stamp must move when the turn ends: {:?} -> {:?}",
        sentinel,
        after.last_activity_at
    );
    let _ = std::fs::remove_dir_all(&cwd);
}
