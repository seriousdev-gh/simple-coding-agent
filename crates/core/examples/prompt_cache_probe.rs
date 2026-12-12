//! Does the request we build for one session stay byte-identical between turns,
//! and what does any change cost the engine's prefix cache?
//!
//! cargo run -p harness-core --example prompt_cache_probe -- <session-id> [hash|full] [wait-secs]
//!
//! `hash` (cheap, no GPU): build the session's request twice, `wait-secs` apart,
//! and diff it. `full`: also send it — build A, send A, send A again (the
//! control: identical bytes, it must hit), wait, rebuild A′ from the SAME stored
//! history and send. Only the rebuild differs, so whatever the reuse collapses
//! to is the price of what changed in between.
//!
//! Two independent readouts, deliberately:
//! - `usage.prompt_tokens_details.cached_tokens` from the reply — the same field
//!   `Usage::cached_tokens` now stores per message, i.e. what the harness itself
//!   can see;
//! - `reused` / `prompt_ms` / `ttft_s` from the engine's `/metrics` — what it
//!   actually did. the engine reports cache hits only here, so a harness that wants
//!   the number per request must read the reply's usage (see `Usage::cached_tokens`).
//!
//! The dump path is the harness's own (`Daemon::dump_session`), so what is hashed
//! and sent is exactly what a turn would send. After the plan left the system
//! prompt, send #3 is expected to reuse ≈ the whole prompt; before, the
//! `(last updated N min ago)` stamp collapsed it to the tools+system prefix
//! (~6.2k of 33.5k measured).

use std::time::Duration;

use anyhow::{Result, anyhow};
use serde_json::{Value, json};
use uuid::Uuid;

use harness_core::daemon::Daemon;
use harness_core::paths::data_dir;
use harness_core::store::Store;

fn h(text: &str) -> u32 {
    xxhash_rust::xxh32::xxh32(text.as_bytes(), 0)
}

fn pct(part: u64, whole: u64) -> u64 {
    part.checked_mul(100)
        .and_then(|v| v.checked_div(whole))
        .unwrap_or(0)
}

/// The request one turn would send right now, in wire form.
fn build(daemon: &Daemon, sid: Uuid) -> Result<(Vec<Value>, Vec<Value>)> {
    let dump: Value = serde_json::from_str(&daemon.dump_session(sid)?)?;
    let messages = dump["wire_messages"]
        .as_array()
        .ok_or_else(|| anyhow!("dump has no wire_messages"))?
        .clone();
    let tools = dump["tools"].as_array().cloned().unwrap_or_default();
    Ok((messages, tools))
}

fn describe(tag: &str, messages: &[Value]) {
    let system = messages
        .first()
        .and_then(|m| m["content"].as_str())
        .unwrap_or_default();
    let wire = serde_json::to_string(messages).unwrap_or_default();
    println!(
        "[{tag}] system: {} bytes xxh32 {:08x}",
        system.len(),
        h(system)
    );
    println!(
        "[{tag}] wire  : {} bytes xxh32 {:08x}, {} messages",
        wire.len(),
        h(&wire),
        messages.len()
    );
}

/// Line diff of two system prompts — the first place they stop agreeing.
fn first_diff(a: &str, b: &str) {
    let (la, lb): (Vec<_>, Vec<_>) = (a.lines().collect(), b.lines().collect());
    for i in 0..la.len().max(lb.len()) {
        let (x, y) = (
            la.get(i).copied().unwrap_or("<none>"),
            lb.get(i).copied().unwrap_or("<none>"),
        );
        if x != y {
            println!("  first difference at system-prompt line {}:", i + 1);
            println!("    before: {x}");
            println!("    after : {y}");
            return;
        }
    }
    println!("  system prompts are identical");
}

/// One probe request: what the reply's `usage` says about caching.
async fn send(
    client: &reqwest::Client,
    base: &str,
    model: &str,
    messages: &[Value],
    tools: &[Value],
) -> Result<(u64, u64)> {
    let body = json!({
        "model": model,
        "messages": messages,
        "tools": tools,
        "max_tokens": 1,
        "stream": false,
    });
    let resp = client
        .post(format!("{base}/chat/completions"))
        .json(&body)
        .send()
        .await?;
    let status = resp.status();
    let value: Value = resp
        .json()
        .await
        .map_err(|e| anyhow!("body not json ({status}): {e}"))?;
    if !status.is_success() {
        return Err(anyhow!(
            "chat request failed: {status}: {}",
            serde_json::to_string(&value)?
        ));
    }
    let usage = &value["usage"];
    Ok((
        usage["prompt_tokens"].as_u64().unwrap_or(0),
        usage["prompt_tokens_details"]["cached_tokens"]
            .as_u64()
            .unwrap_or(0),
    ))
}

/// The newest engine request whose prompt size is `want`, with its reuse.
async fn engine_reuse(client: &reqwest::Client, base: &str, want: u64) -> Result<Value> {
    let root = base.trim_end_matches("/v1");
    for _ in 0..10 {
        let metrics: Value = client
            .get(format!("{root}/metrics"))
            .send()
            .await?
            .json()
            .await?;
        if let Some(hit) = metrics["requests"]
            .as_array()
            .unwrap_or(&vec![])
            .iter()
            .rev()
            .find(|r| r["prompt_tokens"].as_u64() == Some(want))
        {
            return Ok(hit.clone());
        }
        tokio::time::sleep(Duration::from_millis(700)).await;
    }
    Err(anyhow!("no engine request with prompt_tokens={want}"))
}

/// Both readouts on one line.
async fn report(client: &reqwest::Client, base: &str, label: &str, prompt: u64, cached: u64) {
    let hit = engine_reuse(client, base, prompt)
        .await
        .unwrap_or_else(|e| {
            eprintln!("  ({label}: no engine row — {e})");
            Value::default()
        });
    let reused = hit["reused"].as_u64().unwrap_or(0);
    println!(
        "{label}: prompt {prompt} · usage.cached_tokens {cached} ({}%) · engine reused {reused} \
         ({}%) · prefill {:.0} ms · ttft {:.2} s",
        pct(cached, prompt),
        pct(reused, prompt),
        hit["prompt_ms"].as_f64().unwrap_or(0.0),
        hit["ttft_s"].as_f64().unwrap_or(0.0),
    );
}

#[tokio::main]
async fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let Some(arg) = args.next() else {
        eprintln!("usage: prompt_cache_probe <session-id> [hash|full] [wait-secs]");
        std::process::exit(2);
    };
    // `hash` rebuilds and compares only (no GPU time); `full` also sends.
    let mode = args.next().unwrap_or_else(|| "full".to_string());
    let wait: u64 = args.next().and_then(|s| s.parse().ok()).unwrap_or(65);

    // Sessions are addressed by any prefix of the id, like the GUI does.
    let store = Store::open(data_dir().join("daemon.db"))?;
    let daemon = Daemon::new(store);
    let all = daemon.store().list_sessions()?;
    let session = all
        .iter()
        .find(|s| s.id.to_string().starts_with(&arg))
        .ok_or_else(|| anyhow!("no session matches {arg}"))?;
    let sid = session.id;
    let base = daemon
        .store()
        .get_provider(session.provider_id)?
        .ok_or_else(|| anyhow!("session has no provider"))?
        .base_url;
    let model = session.model.clone();
    println!("session {sid} · {} · {base} · {model}", session.title);

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(600))
        .build()?;
    let (messages, tools) = build(&daemon, sid)?;
    describe("A", &messages);
    // The appended tail carries a nonce, so two probe sends of one build are two
    // engine requests rather than one served twice.
    let tagged = |n: u32, base: &[Value]| {
        let mut v = base.to_vec();
        v.push(json!({"role": "user", "content": format!("probe marker {n}: reply with the single word ok")}));
        v
    };

    if mode == "full" {
        for n in [1u32, 2] {
            let msgs = tagged(n, &messages);
            let (prompt, cached) = send(&client, &base, &model, &msgs, &tools).await?;
            report(&client, &base, &format!("send #{n}"), prompt, cached).await;
        }
    }

    println!("rebuilding the same session's prompt after {wait} s (history unchanged)");
    tokio::time::sleep(Duration::from_secs(wait)).await;
    let (again, _) = build(&daemon, sid)?;
    describe("B", &again);
    let a_system = messages
        .first()
        .and_then(|m| m["content"].as_str())
        .unwrap_or_default();
    let b_system = again
        .first()
        .and_then(|m| m["content"].as_str())
        .unwrap_or_default();
    first_diff(a_system, b_system);

    if mode == "full" {
        let msgs = tagged(3, &again);
        let (prompt, cached) = send(&client, &base, &model, &msgs, &tools).await?;
        report(&client, &base, "send #3 (rebuilt)", prompt, cached).await;
    }
    Ok(())
}
