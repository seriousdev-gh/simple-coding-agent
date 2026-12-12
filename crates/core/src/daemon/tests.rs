use super::*;
use std::net::TcpListener;

// One file per subject the daemon is tested on. This file holds the harness: the
// scripted provider, the SSE builders, and the two waiters every test starts from.
mod ask;
mod compaction;
mod context;
mod interrupt;
mod parallel;
mod pause;
mod queue;
mod scratch_dir;
mod wake;

/// A server that accepts connections and answers NOTHING: the turn
/// streams into the void and can only be released by cancel.
fn blackhole() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        // hold the socket open forever - request sent, no response; an
        // accept error ends the blackhole with the listener.
        while let Ok(c) = l.accept() {
            std::mem::forget(c);
        }
    });
    port
}

/// Wait up to five seconds for `f`. `what` names the condition in the panic:
/// the bare "condition never became true" left a failing run unable to say
/// which of the waits gave up — a flake that stayed undiagnosed for a week
/// because nothing recorded what it had been waiting for.
async fn wait_until(what: &str, mut f: impl FnMut() -> bool) {
    for _ in 0..500 {
        if f() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("waited 5s for: {what}");
}

// -- steering / queue tests ------------------------------------------------

/// Scripted OpenAI-ish streaming server: each completion request blocks
/// until the test hands it the SSE body to answer with (over `gate`).
/// `seen` pings per received request so the test can synchronize pushes
/// to "while the model is answering". Survives client disconnects
/// (reqwest closes after [DONE] because we omit content framing).
fn scripted_provider(
    gate: std::sync::mpsc::Receiver<String>,
) -> (u16, std::sync::mpsc::Receiver<()>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let (seen_tx, seen_rx) = std::sync::mpsc::channel::<()>();
    std::thread::spawn(move || {
        let seen_tx = Some(seen_tx);
        'conn: loop {
            let Ok((mut c, _)) = l.accept() else { break };
            // Exactly one request per connection (the body ends by
            // continuing `'conn`), so this is a block, not a loop.
            {
                use std::io::{Read as _, Write as _};
                let mut buf = Vec::new();
                let mut byte = [0u8; 1];
                loop {
                    match c.read(&mut byte) {
                        Ok(0) => continue 'conn,
                        Ok(_) => buf.push(byte[0]),
                        Err(_) => continue 'conn,
                    }
                    if buf.ends_with(b"\r\n\r\n") {
                        break;
                    }
                }
                let head = String::from_utf8_lossy(&buf).to_lowercase();
                let clen = head
                    .lines()
                    .find_map(|l| {
                        l.strip_prefix("content-length:")
                            .map(|v| v.trim().parse::<usize>().unwrap())
                    })
                    .unwrap_or(0);
                let mut body = vec![0u8; clen];
                if clen > 0 && c.read_exact(&mut body).is_err() {
                    continue 'conn;
                }
                if let Some(tx) = &seen_tx {
                    tx.send(()).ok();
                }
                let sse = match gate.recv() {
                    Ok(s) => s,
                    Err(_) => return,
                };
                // A scripted body starting `!400 ` is answered with that
                // status and body instead of a stream: the way a test reaches
                // the paths only a refusal has — a 400 the harness is meant
                // to fold for rather than report as a dead turn.
                let resp = match sse.strip_prefix("!400 ") {
                    Some(json) => format!(
                        "HTTP/1.1 400 Bad Request\r\ncontent-type: application/json\r\n\
                             connection: close\r\n\r\n{json}"
                    ),
                    None => format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\
                             connection: close\r\n\r\n{sse}"
                    ),
                };
                // body ends at close (no framing) — one response per conn
                let _ = c.write_all(resp.as_bytes());
                c.flush().ok();
                continue 'conn;
            }
        }
    });
    (port, seen_rx)
}

fn sse_stop(text: &str) -> String {
    format!(
        "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
        serde_json::to_string(
            &serde_json::json!({"choices":[{"index":0,"delta":{"content":text}}]})
        )
        .unwrap(),
        serde_json::to_string(
            &serde_json::json!({"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]})
        )
        .unwrap(),
    )
}
/// A stream that dies mid-answer: bytes, then EOF, no `finish_reason` and
/// no `[DONE]` - the live case the UI used to translate into a quiet idle.
fn sse_dropped(text: &str) -> String {
    format!(
        "data: {}\n\n",
        serde_json::to_string(
            &serde_json::json!({"choices":[{"index":0,"delta":{"content":text}}]})
        )
        .unwrap(),
    )
}

fn sse_tool_call(id: &str, name: &str, args: &str) -> String {
    format!(
        "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
        serde_json::to_string(
            &serde_json::json!({"choices":[{"index":0,"delta":{"tool_calls":[
                {"index":0,"id":id,"type":"function","function":{"name":name,"arguments":args}}
            ]}}]})
        )
        .unwrap(),
        serde_json::to_string(
            &serde_json::json!({"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]})
        )
        .unwrap(),
    )
}

struct Harness {
    daemon: Daemon,
    sid: Uuid,
    gate: std::sync::mpsc::Sender<String>,
    /// one ping per HTTP request the mock received
    seen: std::sync::mpsc::Receiver<()>,
    rx: tokio::sync::broadcast::Receiver<BusEvent>,
}

impl Harness {
    fn wait_request(&self) {
        self.seen
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("mock got no request");
    }
}

/// Wait for the mock to see a request WITHOUT blocking the thread: a turn
/// spawned by `spawn_turn` runs on the test's own runtime, and a blocking
/// `recv_timeout` held THIS test for its full 10 s while the turn sat
/// unpollled; yielding instead of blocking passed it in 0.11 s. A turn is
/// spawned on the runtime the test drives, so a wait inside a test has to
/// yield for that runtime to run the turn it is waiting for.
async fn wait_for_request(h: &Harness) {
    for _ in 0..500 {
        if h.seen.try_recv().is_ok() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("mock got no request");
}

fn harness() -> Harness {
    let (tx, rx_http) = std::sync::mpsc::channel::<String>();
    let (port, seen) = scripted_provider(rx_http);
    let store = Store::open_in_memory().unwrap();
    let provider = Provider {
        context_window: 128_000,
        id: Uuid::new_v4(),
        name: "p".into(),
        base_url: format!("http://127.0.0.1:{port}/v1"),
        api_key: None,
        model: "m".into(),
        is_default: true,
        created_at: chrono::Utc::now(),
    };
    store.add_provider(&provider).unwrap();
    let s = Session {
        id: Uuid::new_v4(),
        title: "t".into(),
        cwd: ".".into(),
        provider_id: provider.id,
        model: "m".into(),
        created_at: chrono::Utc::now(),
        updated_at: chrono::Utc::now(),
        last_activity_at: chrono::Utc::now(),
        baseline_commit: None,
        archived: false,
        total_usage: Usage::default(),
    };
    let sid = s.id;
    store.create_session(&s).unwrap();
    let daemon = Daemon::new(store);
    let rx = daemon.subscribe();
    Harness {
        daemon,
        sid,
        gate: tx,
        seen,
        rx,
    }
}

impl Harness {
    fn msgs(&self) -> Vec<Message> {
        self.daemon.store().list_messages(self.sid).unwrap()
    }
    async fn collect_until_idle(&mut self) -> Vec<AgentEvent> {
        let mut out = Vec::new();
        loop {
            match tokio::time::timeout(std::time::Duration::from_secs(10), self.rx.recv()).await {
                Ok(Ok(ev)) => {
                    let idle = matches!(ev.payload, AgentEvent::Idle);
                    out.push(ev.payload);
                    if idle {
                        return out;
                    }
                }
                Ok(_) => panic!("bus closed"),
                Err(_) => panic!("timeout waiting for Idle"),
            }
        }
    }
}

/// Drain the bus until the parked question shows up. An `Idle` first
/// would mean the turn did not actually park — that is the assertion.
async fn wait_ask(h: &mut Harness) -> (String, String, Vec<String>) {
    loop {
        match tokio::time::timeout(std::time::Duration::from_secs(10), h.rx.recv()).await {
            Ok(Ok(ev)) => match ev.payload {
                AgentEvent::AskRequested {
                    call_id,
                    question,
                    options,
                } => {
                    return (call_id, question, options);
                }
                AgentEvent::Idle => {
                    panic!("the turn parked nowhere — Idle before AskRequested")
                }
                _ => {}
            },
            _ => panic!("no AskRequested on the bus"),
        }
    }
}
