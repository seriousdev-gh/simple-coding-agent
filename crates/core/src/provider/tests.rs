use super::*;
use crate::types::{Message, Role};

/// End-to-end proof of the watchdog: a mock server streams the live
/// `offset` loop (value-stuffed XML cycle) as tool-call argument deltas.
/// The stream must be cut at the 8th cycle and the call repaired back to
/// the call the model actually wanted (offset = "820").
#[tokio::test]
async fn stream_watchdog_cuts_and_repairs_the_live_loop() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut scratch = [0u8; 4096];
        let _ = sock.read(&mut scratch).await;
        sock.write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\r\n")
            .await
            .unwrap();
        let line = |v: serde_json::Value| format!("data: {v}\n\n");
        let arg_delta = |a: &str| json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":a}}]}}]});
        sock.write_all(
                line(json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_x","function":{"name":"read","arguments":"{\"limit\":110,\"path\":\"crates/gui/src/app.rs\",\"offset\":\"820"}}]}}]})).as_bytes(),
            )
            .await
            .unwrap();
        // Above ARGS_MIN_REPS: a real attractor crosses it in a few
        // hundred streamed bytes, a tiled line in a body does not.
        for _ in 0..40 {
            sock.write_all(line(arg_delta("\n</parameter\n<parameter=offset\n820")).as_bytes())
                .await
                .unwrap();
        }
        sock.write_all(
            line(json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]})).as_bytes(),
        )
        .await
        .unwrap();
        sock.write_all(b"data: [DONE]\n\n").await.unwrap();
        let _ = sock.shutdown().await;
    });

    let provider = Provider {
        context_window: 128_000,
        id: uuid::Uuid::new_v4(),
        name: "mock".into(),
        base_url: format!("http://{addr}/v1"),
        api_key: None,
        model: "m".into(),
        is_default: false,
        created_at: chrono::Utc::now(),
    };
    let client = ProviderClient::new(&provider).unwrap();
    let (tx, _rx) = mpsc::unbounded_channel();
    let req = ChatRequest {
        model: "m".into(),
        messages: vec![],
        tools: vec![],
        temperature: None,
        max_tokens: None,
        extra: None,
    };
    let outcome = client
        .stream_chat(&req, &tx, &CancellationToken::new())
        .await
        .unwrap();
    server.abort();

    let call = outcome
        .blocks
        .iter()
        .find_map(|b| match b {
            ContentBlock::ToolCall { call } => Some(call),
            _ => None,
        })
        .expect("tool call survived the cut");
    assert_eq!(call.name, "read");
    assert_eq!(call.arguments["path"], "crates/gui/src/app.rs");
    assert_eq!(call.arguments["limit"], 110);
    // the loop residue is gone and the intended value is preserved
    assert_eq!(call.arguments["offset"], "820");
    assert!(!call.arguments.to_string().contains("</parameter"));
    // value-trim counts as repair: the agent may run it for readers but
    // must refuse it for mutating tools (agent::executes_repaired_call)
    assert!(call.repaired);
    // the model's finish_reason never arrived — the harness cut the
    // stream, so the turn closes as a plain stop, tool call and all
    assert!(matches!(outcome.stop_reason, StopReason::Stop));
}

/// The other way a call stops being what was streamed: the arguments simply
/// stop being valid JSON — the stream ends before the closing brace, with no
/// repetition anywhere in them. The call is rebuilt, and must be TOLD that is
/// why: it used to be told a repetition loop had cut it, which sent readers of
/// the transcript looking for a cycle in calls that had none.
#[tokio::test]
async fn truncated_arguments_are_reported_as_truncated() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut scratch = [0u8; 4096];
        let _ = sock.read(&mut scratch).await;
        sock.write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\r\n")
            .await
            .unwrap();
        // one delta, and the closing `}` never arrives
        let args = "{\"limit\":12,\"offset\":\"1058\",\"path\":\"crates/gui/src/app.rs\"";
        let delta = json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_x","function":{"name":"read","arguments":args}}]}}]});
        sock.write_all(format!("data: {delta}\n\n").as_bytes())
            .await
            .unwrap();
        sock.write_all(
            b"data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\ndata: [DONE]\n\n",
        )
        .await
        .unwrap();
        let _ = sock.shutdown().await;
    });

    let provider = Provider {
        context_window: 128_000,
        id: uuid::Uuid::new_v4(),
        name: "mock".into(),
        base_url: format!("http://{addr}/v1"),
        api_key: None,
        model: "m".into(),
        is_default: false,
        created_at: chrono::Utc::now(),
    };
    let client = ProviderClient::new(&provider).unwrap();
    let (tx, _rx) = mpsc::unbounded_channel();
    let req = ChatRequest {
        model: "m".into(),
        messages: vec![],
        tools: vec![],
        temperature: None,
        max_tokens: None,
        extra: None,
    };
    let outcome = client
        .stream_chat(&req, &tx, &CancellationToken::new())
        .await
        .unwrap();
    server.abort();

    let call = outcome
        .blocks
        .iter()
        .find_map(|b| match b {
            ContentBlock::ToolCall { call } => Some(call),
            _ => None,
        })
        .expect("the call survived the repair");
    assert!(call.repaired, "the arguments were rebuilt");
    // every field the model did stream is there
    assert_eq!(call.arguments["offset"], "1058");
    assert_eq!(call.arguments["path"], "crates/gui/src/app.rs");
    // and the reason names what happened, not a loop
    let why = call.args_cut.as_deref().expect("the cause is recorded");
    assert!(why.contains("not valid JSON"), "{why}");
    assert!(!why.contains("repetition"), "{why}");
}

/// The loop can also lock inside visible text: 300 cycles of one line
/// must stop at the first 8-run, not at the provider's token ceiling.
#[tokio::test]
async fn stream_watchdog_cuts_text_loops() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut scratch = [0u8; 4096];
        let _ = sock.read(&mut scratch).await;
        sock.write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\r\n")
            .await
            .unwrap();
        for _ in 0..300 {
            sock.write_all(b"data: {\"choices\":[{\"delta\":{\"content\":\"la la \"}}]}\n\n")
                .await
                .unwrap();
        }
        sock.write_all(b"data: [DONE]\n\n").await.unwrap();
        let _ = sock.shutdown().await;
    });

    let provider = Provider {
        context_window: 128_000,
        id: uuid::Uuid::new_v4(),
        name: "mock".into(),
        base_url: format!("http://{addr}/v1"),
        api_key: None,
        model: "m".into(),
        is_default: false,
        created_at: chrono::Utc::now(),
    };
    let client = ProviderClient::new(&provider).unwrap();
    let (tx, _rx) = mpsc::unbounded_channel();
    let req = ChatRequest {
        model: "m".into(),
        messages: vec![],
        tools: vec![],
        temperature: None,
        max_tokens: None,
        extra: None,
    };
    let outcome = client
        .stream_chat(&req, &tx, &CancellationToken::new())
        .await
        .unwrap();
    server.abort();

    let text = outcome
        .blocks
        .iter()
        .find_map(|b| b.text())
        .expect("text present");
    assert!(
        text.contains("[repetition x8 cut by harness]"),
        "got {text:?}"
    );
    assert!(text.len() < 200, "loop cut early, got {} chars", text.len());
}

#[test]
fn thinking_travels_as_reasoning_content_not_content() {
    let msg = Message {
        id: uuid::Uuid::new_v4(),
        session_id: uuid::Uuid::new_v4(),
        role: Role::Assistant,
        blocks: vec![
            ContentBlock::Thinking {
                text: "secret deliberations".into(),
            },
            ContentBlock::Text {
                text: "the answer".into(),
            },
        ],
        tool_call_id: None,
        created_at: chrono::Utc::now(),
        usage: None,
        is_compaction: false,
        steering: false,
        truncated: false,
        seq: 0,
        first_kept_seq: None,
        break_kind: BreakKind::None,
    };
    let wire = to_wire(&[msg]);
    // Thinking never leaks into the visible content; it rides the
    // dedicated reasoning_content field the template replays.
    assert_eq!(
        wire[0].content.as_ref().unwrap().as_str().unwrap(),
        "the answer"
    );
    assert_eq!(
        wire[0].reasoning_content.as_deref(),
        Some("secret deliberations")
    );
}

#[test]
fn thinking_free_history_has_no_reasoning_field() {
    let msg = Message {
        id: uuid::Uuid::new_v4(),
        session_id: uuid::Uuid::new_v4(),
        role: Role::Assistant,
        blocks: vec![ContentBlock::Text {
            text: "plain".into(),
        }],
        tool_call_id: None,
        created_at: chrono::Utc::now(),
        usage: None,
        is_compaction: false,
        steering: false,
        truncated: false,
        seq: 0,
        first_kept_seq: None,
        break_kind: BreakKind::None,
    };
    let v = serde_json::to_value(&to_wire(&[msg])[0]).unwrap();
    assert_eq!(v["content"], "plain");
    assert!(v.get("reasoning_content").is_none());
}

/// A server that is still booting answers `max_model_len: 0`. That is not
/// a tiny window but "not known yet": it must fall through to the next
/// source, and never be stored as the session's context window (the stored
/// 0 gave a compaction threshold of 0).
#[test]
fn zero_from_a_booting_server_is_not_a_context_window() {
    let ctx = |s: &str| serde_json::from_str::<RawModel>(s).unwrap().context();
    assert_eq!(ctx(r#"{"id":"m"}"#), None);
    assert_eq!(ctx(r#"{"id":"m","max_model_len":0}"#), None);
    assert_eq!(
        ctx(r#"{"id":"m","context_length":0,"meta":{"n_ctx":0}}"#),
        None
    );
    assert_eq!(
        ctx(r#"{"id":"m","max_model_len":0,"meta":{"n_ctx":262144}}"#),
        Some(262144)
    );
    assert_eq!(ctx(r#"{"id":"m","max_model_len":262144}"#), Some(262144));
    assert_eq!(ctx(r#"{"id":"m","meta":{"n_ctx":8192}}"#), Some(8192));
}

/// A server that accepts the connection and then says nothing must not be
/// able to hold a metadata probe: `create_session` waits on `/models` while
/// it is still on the UI worker, and the streaming client it used to share
/// answers in 600 s. The probe rides its own three-second client now. The
/// outer timeout exists only so that a regression fails this test in ten
/// seconds instead of hanging the suite for ten minutes.
#[tokio::test]
async fn a_silent_server_cannot_hold_the_models_probe() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((sock, _)) = listener.accept().await {
            // hold the socket open without writing a single byte: closing it
            // would give the client a refused connection, which fails for a
            // different reason and would hide the regression
            tokio::spawn(async move {
                let _sock = sock;
                tokio::time::sleep(Duration::from_secs(30)).await;
            });
        }
    });
    let provider = Provider {
        context_window: 128_000,
        id: Default::default(),
        name: "silent".into(),
        base_url: format!("http://{addr}"),
        api_key: None,
        model: String::new(),
        is_default: false,
        created_at: chrono::Utc::now(),
    };
    let client = ProviderClient::new(&provider).unwrap();

    let started = std::time::Instant::now();
    let outcome = tokio::time::timeout(Duration::from_secs(10), client.list_models()).await;
    match outcome {
        Ok(Ok(models)) => panic!("a silent server answered with {models:?}"),
        Ok(Err(_)) => {}
        Err(_) => panic!("the models probe outlived its own metadata timeout"),
    }
    let took = started.elapsed();
    assert!(
        took >= Duration::from_secs(2),
        "gave up after {took:?}: that is a connection error, not the metadata \
             timeout - the server must be held open, not refused"
    );
    assert!(
        took < Duration::from_secs(9),
        "the probe took {took:?}: it is riding the 600 s streaming client again"
    );
}

/// The shape of "the turn just stopped": half a sentence arrives, then the
/// connection closes with no `finish_reason` and no `[DONE]`. By content it
/// is indistinguishable from a finished answer, so the reader has to say
/// otherwise - otherwise the loop persists a truncated message as if the
/// model had finished, and the next turn believes it wrote the rest.
#[tokio::test]
async fn a_dropped_stream_is_not_reported_as_a_clean_stop() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut scratch = [0u8; 4096];
        let _ = sock.read(&mut scratch).await;
        sock.write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\r\n")
            .await
            .unwrap();
        let line = |v: serde_json::Value| format!("data: {v}\n\n");
        sock.write_all(
            line(json!({"choices":[{"index":0,"delta":{"content":"half an answer, then"}}]}))
                .as_bytes(),
        )
        .await
        .unwrap();
        let _ = sock.shutdown().await; // no finish_reason, no [DONE]
    });
    let provider = Provider {
        context_window: 128_000,
        id: uuid::Uuid::new_v4(),
        name: "mock".into(),
        base_url: format!("http://{addr}/v1"),
        api_key: None,
        model: "m".into(),
        is_default: false,
        created_at: chrono::Utc::now(),
    };
    let client = ProviderClient::new(&provider).unwrap();
    let (tx, _rx) = mpsc::unbounded_channel();
    let req = ChatRequest {
        model: "m".into(),
        messages: vec![],
        tools: vec![],
        temperature: None,
        max_tokens: None,
        extra: None,
    };
    let outcome = client
        .stream_chat(&req, &tx, &CancellationToken::new())
        .await;
    server.abort();
    // An Err is honest as well (nothing arrived worth persisting). What
    // must never happen is a clean Stop on a stream that never finished.
    if let Ok(o) = outcome {
        assert!(
            matches!(o.stop_reason, StopReason::Error),
            "a dropped stream must not read as a stop: {:?}",
            o.stop_reason
        );
    }
}
/// The repetition watchdog's false positive, end to end: a `write` whose body
/// contains an ASCII divider rule used to come back cut and marked
/// "repaired" - and a repaired mutation is refused by the agent gate, so
/// the file never landed and the turn went in circles. The rule must reach
/// the tool byte for byte.
#[tokio::test]
async fn stream_watchdog_leaves_a_separator_rule_in_the_arguments() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    fn body() -> String {
        format!("@echo off\r\n{} rem step\r\n", "-".repeat(70))
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut scratch = [0u8; 4096];
        let _ = sock.read(&mut scratch).await;
        sock.write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\r\n")
            .await
            .unwrap();
        let line = |v: serde_json::Value| format!("data: {v}\n\n");
        let arg_delta = |a: &str| json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":a}}]}}]});
        sock.write_all(
                line(json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_w","function":{"name":"write"}}]}}]})).as_bytes(),
            )
            .await
            .unwrap();
        // 24-byte deltas: at some point the accumulated tail IS the 70-dash
        // rule, which is the instant the old watchdog called it a loop.
        let args = json!({"path": "run.ps1", "content": body()}).to_string();
        for chunk in args.as_bytes().chunks(24) {
            let piece = String::from_utf8_lossy(chunk).into_owned();
            sock.write_all(line(arg_delta(&piece)).as_bytes())
                .await
                .unwrap();
        }
        sock.write_all(
            line(json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]})).as_bytes(),
        )
        .await
        .unwrap();
        sock.write_all(b"data: [DONE]\n\n").await.unwrap();
        let _ = sock.shutdown().await;
    });

    let provider = Provider {
        context_window: 128_000,
        id: uuid::Uuid::new_v4(),
        name: "mock".into(),
        base_url: format!("http://{addr}/v1"),
        api_key: None,
        model: "m".into(),
        is_default: false,
        created_at: chrono::Utc::now(),
    };
    let client = ProviderClient::new(&provider).unwrap();
    let (tx, _rx) = mpsc::unbounded_channel();
    let req = ChatRequest {
        model: "m".into(),
        messages: vec![],
        tools: vec![],
        temperature: None,
        max_tokens: None,
        extra: None,
    };
    let outcome = client
        .stream_chat(&req, &tx, &CancellationToken::new())
        .await
        .unwrap();
    server.abort();

    let call = outcome
        .blocks
        .iter()
        .find_map(|b| match b {
            ContentBlock::ToolCall { call } => Some(call),
            _ => None,
        })
        .expect("the call survived the stream");
    assert_eq!(call.name, "write");
    assert_eq!(
        call.arguments["content"],
        body(),
        "the divider reached the tool intact"
    );
    assert!(
        !call.repaired,
        "nothing was reconstructed: {:?}",
        call.arguments
    );
    assert!(call.args_cut.is_none(), "no cut note: {:?}", call.args_cut);
}

/// The client a mock server is reached through, with both stream timeouts
/// shortened: their real values are minute-scale on purpose, and a test may
/// not wait for them.
fn mock_client(addr: std::net::SocketAddr, first: Duration, idle: Duration) -> ProviderClient {
    let provider = Provider {
        context_window: 128_000,
        id: uuid::Uuid::new_v4(),
        name: "mock".into(),
        base_url: format!("http://{addr}/v1"),
        api_key: None,
        model: "m".into(),
        is_default: false,
        created_at: chrono::Utc::now(),
    };
    ProviderClient::new(&provider)
        .unwrap()
        .with_stream_timeouts(first, idle)
}

fn empty_chat() -> ChatRequest {
    ChatRequest {
        model: "m".into(),
        messages: vec![],
        tools: vec![],
        temperature: None,
        max_tokens: None,
        extra: None,
    }
}

/// A socket that is accepted and never answers. Nothing bounded this
/// before: a total deadline is meaningless when there is no body to reach a
/// deadline in. It is also exactly what a retry is for - the reader was
/// shown nothing, so a second attempt is free - which is why this counts the
/// sockets the client opens.
#[tokio::test]
async fn a_provider_that_sends_no_response_head_is_stopped_by_the_timer() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::AsyncReadExt;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let counted = hits.clone();
    let server = tokio::spawn(async move {
        for _ in 0..4 {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            counted.fetch_add(1, Ordering::SeqCst);
            // One task per connection: a serial loop here would leave the
            // NEXT attempt waiting in the backlog instead of opening the
            // fresh socket the test is counting.
            tokio::spawn(async move {
                let mut scratch = [0u8; 4096];
                let _ = sock.read(&mut scratch).await;
                // ...and then nothing at all, for as long as it lives.
                tokio::time::sleep(Duration::from_secs(30)).await;
            });
        }
    });

    let client = mock_client(addr, Duration::from_millis(300), Duration::from_millis(300))
        .with_retries(2, &[Duration::from_millis(10)]);
    let (tx, _rx) = mpsc::unbounded_channel();
    let began = std::time::Instant::now();
    let err = client
        .stream_chat(&empty_chat(), &tx, &CancellationToken::new())
        .await
        .expect_err("a head that never arrives must not be waited out");
    server.abort();

    let text = format!("{err:#}");
    assert!(
        text.contains("no response head"),
        "it says WHICH phase timed out: {text}"
    );
    assert!(
        text.contains("2 attempts"),
        "and how many times it asked: {text}"
    );
    assert_eq!(
        hits.load(Ordering::SeqCst),
        2,
        "each attempt opened its own socket"
    );
    assert!(
        began.elapsed() < Duration::from_secs(5),
        "our timer ended it, not the 30 s sockets: {:?}",
        began.elapsed()
    );
}

/// The case the old note could not tell apart from any other: the engine
/// dies mid-answer, the socket stays open, nothing follows the first
/// sentence. The text already on screen must survive, and the reason has to
/// travel with the outcome.
#[tokio::test]
async fn an_answer_that_goes_silent_is_cut_and_names_the_stall() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut scratch = [0u8; 4096];
        let _ = sock.read(&mut scratch).await;
        sock.write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\r\n")
            .await
            .unwrap();
        let line = json!({"choices":[{"delta":{"content":"half an answer"}}]});
        sock.write_all(format!("data: {line}\n\n").as_bytes())
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_secs(30)).await;
    });

    let client = mock_client(addr, Duration::from_secs(5), Duration::from_millis(400));
    let (tx, _rx) = mpsc::unbounded_channel();
    let outcome = client
        .stream_chat(&empty_chat(), &tx, &CancellationToken::new())
        .await
        .expect("a stalled answer is still an answer that arrived");
    server.abort();

    assert_eq!(outcome.stop_reason, StopReason::Error);
    let kept: String = outcome
        .blocks
        .iter()
        .map(|b| match b {
            ContentBlock::Text { text } => text.clone(),
            _ => String::new(),
        })
        .collect();
    assert_eq!(
        kept, "half an answer",
        "what the reader saw is not thrown away"
    );
    let fail = outcome.fail.expect("the reason travels with the outcome");
    assert!(
        fail.reason.contains("went silent"),
        "the note can say WHICH failure: {fail:?}"
    );
    assert!(
        fail.elapsed >= 0.3,
        "and how long the request ran: {fail:?}"
    );
}

/// The other half of the same timer: a stream that keeps talking - even
/// when it says nothing but keepalives for most of a second - is never a
/// failure. Without the reset, the test's own gaps would read as a stall.
#[tokio::test]
async fn keepalive_bytes_hold_a_slow_answer_alive() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut scratch = [0u8; 4096];
        let _ = sock.read(&mut scratch).await;
        sock.write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\r\n")
            .await
            .unwrap();
        // 12 pings over 720 ms against a 300 ms idle allowance.
        for _ in 0..12 {
            sock.write_all(b": keepalive\n\n").await.unwrap();
            tokio::time::sleep(Duration::from_millis(60)).await;
        }
        let line =
            json!({"choices":[{"delta":{"content":"late but alive"},"finish_reason":"stop"}]});
        sock.write_all(format!("data: {line}\n\n").as_bytes())
            .await
            .unwrap();
        sock.write_all(b"data: [DONE]\n\n").await.unwrap();
        let _ = sock.shutdown().await;
    });

    let client = mock_client(addr, Duration::from_secs(5), Duration::from_millis(300));
    let (tx, _rx) = mpsc::unbounded_channel();
    let outcome = client
        .stream_chat(&empty_chat(), &tx, &CancellationToken::new())
        .await
        .unwrap();
    server.abort();

    assert_eq!(outcome.stop_reason, StopReason::Stop);
    assert!(
        outcome.fail.is_none(),
        "a live stream is never a stall: {:?}",
        outcome.fail
    );
    let kept: String = outcome
        .blocks
        .iter()
        .map(|b| match b {
            ContentBlock::Text { text } => text.clone(),
            _ => String::new(),
        })
        .collect();
    assert_eq!(kept, "late but alive");
}

/// The other half of the retry policy: a provider that says THIS request is
/// wrong must be believed the first time. The real case in the history was
/// `request exceeds the context window`, and three attempts of that only
/// buy three prefills on a loaded GPU before the same note lands.
#[tokio::test]
async fn a_refused_request_is_never_sent_again() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let counted = hits.clone();
    let server = tokio::spawn(async move {
        for _ in 0..4 {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let mut scratch = [0u8; 8192];
            let _ = sock.read(&mut scratch).await;
            counted.fetch_add(1, Ordering::SeqCst);
            let body = "{\"error\":{\"message\":\"request exceeds the context window\"}}";
            let head = format!(
                "HTTP/1.1 400 Bad Request\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n",
                body.len()
            );
            let _ = sock.write_all(head.as_bytes()).await;
            let _ = sock.write_all(body.as_bytes()).await;
        }
    });

    let client = mock_client(addr, Duration::from_secs(5), Duration::from_secs(5))
        .with_retries(3, &[Duration::from_millis(10)]);
    let (tx, _rx) = mpsc::unbounded_channel();
    let err = client
        .stream_chat(&empty_chat(), &tx, &CancellationToken::new())
        .await
        .expect_err("a 400 is an error, not a wait");
    // A wrong retry with a 10 ms pause would have arrived long before this.
    tokio::time::sleep(Duration::from_millis(150)).await;
    server.abort();

    assert!(
        format!("{err:#}").contains("400"),
        "the provider's own answer travels: {err:#}"
    );
    assert_eq!(
        hits.load(Ordering::SeqCst),
        1,
        "a refused request is sent ONCE"
    );
}

/// And the case a retry is FOR: the attempt died before it showed the reader
/// anything, so sending it again costs nobody a thing and usually answers.
#[tokio::test]
async fn an_attempt_that_showed_nothing_is_sent_again() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let counted = hits.clone();
    let server = tokio::spawn(async move {
        for i in 0..2 {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let mut scratch = [0u8; 8192];
            let _ = sock.read(&mut scratch).await;
            counted.fetch_add(1, Ordering::SeqCst);
            sock.write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\r\n")
                .await
                .unwrap();
            if i == 0 {
                // The engine dies just after the head: nothing was streamed.
                drop(sock);
                continue;
            }
            let line = json!({"choices":[{"delta":{"content":"the second attempt answered"},"finish_reason":"stop"}]});
            sock.write_all(format!("data: {line}\n\n").as_bytes())
                .await
                .unwrap();
            sock.write_all(b"data: [DONE]\n\n").await.unwrap();
            let _ = sock.shutdown().await;
        }
    });

    let client = mock_client(addr, Duration::from_secs(5), Duration::from_millis(600))
        .with_retries(3, &[Duration::from_millis(20)]);
    let (tx, mut rx) = mpsc::unbounded_channel();
    let outcome = client
        .stream_chat(&empty_chat(), &tx, &CancellationToken::new())
        .await
        .expect("the repeat is allowed to answer");
    server.abort();

    assert_eq!(outcome.stop_reason, StopReason::Stop);
    assert!(
        outcome.fail.is_none(),
        "the turn that answered is not a failure"
    );
    let kept: String = outcome
        .blocks
        .iter()
        .map(|b| match b {
            ContentBlock::Text { text } => text.clone(),
            _ => String::new(),
        })
        .collect();
    assert_eq!(kept, "the second attempt answered");
    assert_eq!(
        hits.load(Ordering::SeqCst),
        2,
        "the dead attempt was sent again"
    );
    // And the person watching the spinner was told why it stayed a spinner.
    let notices: Vec<String> = std::iter::from_fn(|| rx.try_recv().ok())
        .filter_map(|d| match d {
            StreamDelta::Notice(t) => Some(t),
            _ => None,
        })
        .collect();
    assert_eq!(
        notices.len(),
        1,
        "one honest line about the repeat: {notices:?}"
    );
    assert!(
        notices[0].contains("attempt 2 of 3"),
        "it says what happens next: {}",
        notices[0]
    );
}

/// The refusal this harness actually got, and the wordings the other
/// OpenAI-compatible engines use, must read as "fold the history" — while a
/// rate limit or a bad key must not, because folding fixes neither and the
/// folds are the only remedy the loop has.
#[test]
fn an_engines_own_overflow_is_known_by_the_words_it_uses() {
    // Verbatim from daemon.db, session 017a3f1b, 2026-11-29.
    let ours = r#"chat request failed (400 Bad Request): {"error": {"type":
            "invalid_request_error", "message": "request exceeds the context window: prompt
            (262881 tokens) leaves no room to answer in the context (262144); requests are
            never truncated"}}"#;
    assert!(is_context_overflow(ours));
    for words in [
        "This model's maximum context length is 32768 tokens. However, you requested 40000 tokens",
        "prompt is too long: 210000 tokens > 200000 maximum",
        "context_length_exceeded",
        "the request exceeds the available context size, try increasing it",
        "too many tokens: input has 300000 tokens",
        "400 Bad Request: context window exceeded",
    ] {
        assert!(is_context_overflow(words), "missed: {words}");
    }
    for words in [
        "chat request failed (400 Bad Request): model \"q3-x\" not found",
        "invalid API key",
        "429 Too Many Requests: rate limit exceeded for tokens per minute",
        "the provider stream went silent after 180 s with no byte of the answer within",
    ] {
        assert!(!is_context_overflow(words), "false overflow: {words}");
    }
}

/// A picture the harness resampled travels with its own coordinate mapping: the
/// note is a text part beside THAT image — two pictures of different sizes must
/// not share one mapping — and a picture nobody resized adds nothing.
#[test]
fn a_resampled_picture_travels_with_its_own_mapping() {
    let note = "[Image: original 3840x2160, displayed at 1568x882. Multiply coordinates by 2.45 to map to original image.]";
    let pic = |note: Option<String>| ContentBlock::Image {
        media_type: "image/png".into(),
        data_base64: "AA".into(),
        note,
    };
    let msg = Message {
        id: uuid::Uuid::new_v4(),
        session_id: uuid::Uuid::new_v4(),
        role: Role::User,
        blocks: vec![
            ContentBlock::Text {
                text: "what is on this?".into(),
            },
            pic(Some(note.into())),
            pic(None),
        ],
        tool_call_id: None,
        created_at: chrono::Utc::now(),
        usage: None,
        is_compaction: false,
        steering: false,
        truncated: false,
        seq: 0,
        first_kept_seq: None,
        break_kind: BreakKind::None,
    };
    let v = serde_json::to_value(&to_wire(&[msg])[0]).unwrap();
    let parts = v["content"].as_array().expect("multimodal parts array");
    assert_eq!(parts.len(), 4, "words, image, its note, image");
    assert_eq!(parts[0]["type"], "text");
    assert_eq!(parts[1]["type"], "image_url");
    assert_eq!(
        parts[2]["text"], note,
        "the note sits beside its own picture"
    );
    assert_eq!(
        parts[3]["type"], "image_url",
        "an unfitted one adds nothing"
    );

    // The note belongs to the block and not to the user's words, so a block
    // without one stores exactly what it always stored: old rows load unchanged.
    let bare = serde_json::to_value(pic(None)).unwrap();
    assert!(bare.get("note").is_none(), "no note, no field");
    let back: ContentBlock = serde_json::from_value(bare).unwrap();
    let ContentBlock::Image { note, .. } = back else {
        panic!("shape changed")
    };
    assert!(
        note.is_none(),
        "a stored row from before the note exists loads"
    );
}

/// The setting's whole point, end to end: with a proxy configured the request
/// goes to THE PROXY — the base URL here is a name that cannot resolve, so a
/// client that ignored the proxy fails — and the proxy sees the absolute-form
/// request line a plain-HTTP target produces.
#[tokio::test]
async fn with_proxy_routes_the_request_through_the_proxy() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let proxy = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut buf = [0u8; 8192];
        let n = sock.read(&mut buf).await.unwrap();
        let req = String::from_utf8_lossy(&buf[..n]).into_owned();
        assert!(
            req.starts_with("GET http://provider.invalid/v1/models"),
            "the proxy must see an absolute-form request line, got: {req}"
        );
        let body = b"{\"data\":[]}";
        sock.write_all(
            format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n",
                body.len()
            )
            .as_bytes(),
        )
        .await
        .unwrap();
        sock.write_all(body).await.unwrap();
        sock.shutdown().await.unwrap();
    });

    let provider = Provider {
        context_window: 128_000,
        id: uuid::Uuid::new_v4(),
        name: "mock".into(),
        base_url: "http://provider.invalid/v1".into(),
        api_key: None,
        model: "m".into(),
        is_default: false,
        created_at: chrono::Utc::now(),
    };
    let client = ProviderClient::new(&provider)
        .unwrap()
        .with_proxy(&ProxyConfig {
            enabled: true,
            host: "127.0.0.1".into(),
            port: addr.port(),
        })
        .unwrap();
    assert!(client.list_models().await.unwrap().is_empty());
    proxy.await.unwrap();
}

/// A config that does not mean "through a proxy" routes direct: off, no host,
/// port 0. Half-filled forms must not fail every request.
#[test]
fn proxy_url_only_when_the_form_is_complete() {
    assert_eq!(ProxyConfig::default().proxy_url(), None);
    let base = ProxyConfig {
        enabled: true,
        host: "h".into(),
        port: 1,
    };
    assert!(base.proxy_url().is_some());
    assert_eq!(
        ProxyConfig {
            enabled: false,
            ..base.clone()
        }
        .proxy_url(),
        None
    );
    assert_eq!(
        ProxyConfig {
            host: " ".into(),
            ..base.clone()
        }
        .proxy_url(),
        None
    );
    assert_eq!(ProxyConfig { port: 0, ..base }.proxy_url(), None);
}

/// The body inside an error is evidence at READABLE length: a mistyped base
/// URL answered a 5.6 KB HTML page, the toast painted the error whole, and
/// the notification outgrew the window. Whitespace folds, the head stays,
/// the ellipsis says there was more.
#[test]
fn a_huge_error_body_is_cut_to_a_readable_excerpt() {
    let html = "<!DOCTYPE html>\n<html>\n<body>error</body>\n</html>\n".repeat(200);
    let ex = body_excerpt(&html);
    assert!(
        ex.chars().count() <= 241,
        "the excerpt stays toast-sized: {}",
        ex.chars().count()
    );
    assert!(
        ex.starts_with("<!DOCTYPE html> <html> <body>error</body> </html>"),
        "whitespace folds into single spaces: {}",
        ex.chars().take(60).collect::<String>()
    );
    assert!(ex.ends_with('…'), "and the cut says so");
    assert_eq!(
        body_excerpt("short\n body"),
        "short body",
        "a short body keeps its words, folded"
    );
}

/// The silent case the flags exist for: a COMPLETE JSON document followed by
/// leaked call grammar that was carrying the model's real `offset`. The head
/// parses, so the old logic flagged nothing — the call ran with a default the
/// model never asked for, and the transcript kept no trace of the dropped
/// tail. Now it is flagged like any other reconstruction: the reader is told
/// (args_cut), and the agent gate can refuse it for a mutating tool.
#[tokio::test]
async fn a_grammar_tail_after_a_complete_document_is_flagged() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let args = "{\"path\":\"crates/gui/src/app.rs\"}";
    let expected_byte = args.len();
    let server = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut scratch = [0u8; 4096];
        let _ = sock.read(&mut scratch).await;
        sock.write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\r\n")
            .await
            .unwrap();
        let line = |v: serde_json::Value| format!("data: {v}\n\n");
        // one complete document,
        sock.write_all(
            line(json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_x","function":{"name":"read","arguments":args}}]}}]})).as_bytes(),
        )
        .await
        .unwrap();
        // then the leaked grammar holding the offset. ONE copy: below
        // ARGS_MIN_REPS, so the repetition watchdog must not fire.
        sock.write_all(
            line(json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\n</parameter\n<parameter=offset\n325"}}]}}]})).as_bytes(),
        )
        .await
        .unwrap();
        sock.write_all(
            b"data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\ndata: [DONE]\n\n",
        )
        .await
        .unwrap();
        let _ = sock.shutdown().await;
    });
    let provider = Provider {
        context_window: 128_000,
        id: uuid::Uuid::new_v4(),
        name: "mock".into(),
        base_url: format!("http://{addr}/v1"),
        api_key: None,
        model: "m".into(),
        is_default: false,
        created_at: chrono::Utc::now(),
    };
    let client = ProviderClient::new(&provider).unwrap();
    let (tx, _rx) = mpsc::unbounded_channel();
    let req = ChatRequest {
        model: "m".into(),
        messages: vec![],
        tools: vec![],
        temperature: None,
        max_tokens: None,
        extra: None,
    };
    let outcome = client
        .stream_chat(&req, &tx, &CancellationToken::new())
        .await
        .unwrap();
    server.abort();
    let call = outcome
        .blocks
        .iter()
        .find_map(|b| match b {
            ContentBlock::ToolCall { call } => Some(call),
            _ => None,
        })
        .expect("the call survived");
    assert_eq!(call.arguments["path"], "crates/gui/src/app.rs");
    assert!(
        call.arguments.get("offset").is_none(),
        "the offset lived in the dropped tail"
    );
    assert!(call.repaired, "a dropped grammar tail is a reconstruction");
    let why = call.args_cut.as_deref().expect("the cause is recorded");
    assert!(why.contains("leaked call grammar"), "{why}");
    assert!(why.contains(&format!("byte {expected_byte}")), "{why}");
}

/// The forensic switch's file side: one header line naming the request, then
/// the wire verbatim. The helper takes the directory as a parameter because
/// the env is process-global and these tests run in parallel.
#[test]
fn the_raw_dump_writes_its_header_into_the_named_directory() {
    let dir = std::env::temp_dir().join(format!("sca-raw-dump-{}", uuid::Uuid::new_v4()));
    let mut f = super::stream::open_raw_dump(&dir, "http://mock/v1", "m").expect("the dump opens");
    std::io::Write::write_all(&mut f, b"data: {\"choices\":[]}\n").unwrap();
    drop(f);
    let files: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(files.len(), 1, "one file per stream");
    let content = std::fs::read_to_string(&files[0]).unwrap();
    assert!(content.starts_with("# raw SSE dump"), "{content}");
    assert!(content.contains("model=m"), "{content}");
    assert!(content.contains("data: {"), "{content}");
    std::fs::remove_dir_all(&dir).ok();
}
