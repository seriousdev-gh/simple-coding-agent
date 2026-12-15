//! The stream itself: one attempt, and the policy that decides whether to make
//! another.
//!
//! A stream that stops early is NOT an error. The events already delivered are kept,
//! tool calls already executed stay executed, and only a stream that produced nothing
//! at all is retried — a retry that re-ran a side effect would duplicate it, so the
//! boundary between "resume" and "start over" is the one decision in this file that
//! cannot be a heuristic. Timeouts, attempts and pauses are constants here because
//! they are read by whoever explains to a person why the turn is still running.

use super::*;

impl ProviderClient {
    /// POST /chat/completions with SSE streaming, sent again while the reader
    /// has been shown NOTHING.
    ///
    /// What is retried: the connection refused, the response head or the stream
    /// dying before the first delta, a 5xx, a 429. What is not: a 4xx, which is
    /// the provider saying THIS request is wrong, and a stream that already
    /// delivered text - by then the answer is on the reader's screen and in the
    /// database, so silently throwing it away and starting a second version of
    /// it is a decision the harness has no right to make alone. That case ends
    /// with `StopReason::Error` and the reason, and the composer's Retry is the
    /// human pressing it.
    pub async fn stream_chat(
        &self,
        req: &ChatRequest,
        tx: &mpsc::UnboundedSender<StreamDelta>,
        cancel: &CancellationToken,
    ) -> Result<ChatOutcome> {
        let mut attempt = 1usize;
        loop {
            match self.stream_attempt(req, tx, cancel).await {
                Ok(outcome) => return Ok(outcome),
                Err(Failure::Refused(text)) => return Err(anyhow!(text)),
                Err(Failure::Dropped(e)) => {
                    if attempt >= self.attempts || cancel.is_cancelled() {
                        return Err(e.context(format!("{attempt} attempts, none answered")));
                    }
                    let pause = self.pause(attempt);
                    let _ = tx.send(StreamDelta::Notice(format!(
                        "the provider died before answering ({e:#}); sending again in {} s \
                         (attempt {} of {})",
                        pause.as_secs_f32(),
                        attempt + 1,
                        self.attempts
                    )));
                    tokio::select! {
                        _ = tokio::time::sleep(pause) => {}
                        _ = cancel.cancelled() => return Err(e),
                    }
                    attempt += 1;
                }
            }
        }
    }
    /// One POST, one stream. The body is rebuilt per attempt because it is a
    /// pure function of the request - and the prompt PREFIX the engine caches is
    /// the same bytes, so a repeat does not start the cache over.
    async fn stream_attempt(
        &self,
        req: &ChatRequest,
        tx: &mpsc::UnboundedSender<StreamDelta>,
        cancel: &CancellationToken,
    ) -> std::result::Result<ChatOutcome, Failure> {
        let mut body = json!({
            "model": req.model,
            "messages": to_wire(&req.messages),
            "stream": true,
            "stream_options": { "include_usage": true },
        });
        // When the history carries prior thinking, ask the chat template to
        // render it back (`<think>` for earlier assistant turns). Both naming
        // conventions are sent: llama.cpp reads `preserve_reasoning`
        // from chat_template_kwargs, Qwen3 templates check `preserve_thinking`.
        let has_thinking = req.messages.iter().any(|m| {
            m.blocks
                .iter()
                .any(|b| matches!(b, ContentBlock::Thinking { .. }))
        });
        if has_thinking {
            body["chat_template_kwargs"] = json!({
                "preserve_reasoning": true,
                "preserve_thinking": true,
            });
        }
        if !req.tools.is_empty() {
            let tools: Vec<WireTool> = req
                .tools
                .iter()
                .map(|t| WireTool {
                    r#type: "function",
                    function: WireToolDef {
                        name: t.name.clone(),
                        description: t.description.clone(),
                        parameters: t.parameters.clone(),
                    },
                })
                .collect();
            body["tools"] = json!(tools);
        }
        if let Some(t) = req.temperature {
            body["temperature"] = json!(t);
        }
        if let Some(m) = req.max_tokens {
            body["max_tokens"] = json!(m);
        }
        if let Some(extra) = &req.extra
            && let (Some(obj), Some(extra_obj)) = (body.as_object_mut(), extra.as_object())
        {
            for (k, v) in extra_obj {
                obj.insert(k.clone(), v.clone());
            }
        }

        // The response head is the first thing that can hang forever, now that
        // no total deadline backs this client up.
        let sent = tokio::time::timeout(
            self.first_byte_timeout,
            self.request(&self.http, reqwest::Method::POST, "/chat/completions")
                .json(&body)
                .send(),
        )
        .await
        .map_err(|_| {
            Failure::Dropped(anyhow!(
                "the provider accepted the request but sent no response head within {:.0} s",
                self.first_byte_timeout.as_secs_f32()
            ))
        })?;
        let resp = sent
            .with_context(|| format!("POST {}/chat/completions", self.base_url))
            .map_err(Failure::Dropped)?;
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            let text = format!("chat request failed ({status}): {}", body_excerpt(&body));
            // 429 is the one 4xx that means "later"; the rest mean the request
            // itself is wrong, where another attempt can only fail the same way
            // (and buys it another prefill on a loaded GPU).
            return Err(
                if status == reqwest::StatusCode::TOO_MANY_REQUESTS || status.is_server_error() {
                    Failure::Dropped(anyhow!(text))
                } else {
                    Failure::Refused(text)
                },
            );
        }
        // Raw wire dump, off unless `SCA_RAW_STREAM` names a directory: the
        // parsed blocks in daemon.db cannot answer "what did the server
        // actually stream", and a tool-call argument that vanished needs
        // exactly that answer. One file per attempt, every line as it comes
        // off the socket. A forensic switch never takes the app down: any
        // failure here leaves the stream running without a dump.
        let mut dump = std::env::var_os("SCA_RAW_STREAM")
            .and_then(|dir| open_raw_dump(std::path::Path::new(&dir), &self.base_url, &req.model));

        let mut stream = resp.bytes_stream();
        // Bytes, not String: a multi-byte UTF-8 sequence can straddle TCP
        // chunk boundaries, and decoding per chunk would corrupt it to U+FFFD.
        let mut buf: Vec<u8> = Vec::new();
        let mut text = String::new();
        let mut reasoning = String::new();
        // index -> (id, name, arguments buffer)
        let mut calls: BTreeMap<usize, (String, String, String)> = BTreeMap::new();
        // Per call index: where the watchdog cut its arguments, for the refusal.
        let mut cuts: BTreeMap<usize, String> = BTreeMap::new();
        let mut finish: Option<String> = None;
        let mut usage = Usage::default();

        let mut done = false;
        let mut stream_err: Option<String> = None;
        // Idle supervision, by our own timer rather than reqwest's
        // `read_timeout`, because the reason has to name the phase it timed out
        // in. ANY byte resets it - an SSE keepalive comment is a byte - so a
        // model that thinks for two minutes without emitting a token stays
        // alive, while a socket that carries nothing is caught.
        let started = std::time::Instant::now();
        let elapsed = || (started.elapsed().as_secs_f32() * 10.0).round() / 10.0;
        let mut got_bytes = false;
        let idle = tokio::time::sleep_until(tokio::time::Instant::now() + self.first_byte_timeout);
        tokio::pin!(idle);
        // Repetition watchdog: quantized local models can lock into a
        // repeating unit for tens of thousands of tokens (seen live on the
        // `offset` value of a read call). The first 8-cycle is cut where it
        // forms — before the wire bill arrives. A model that self-recovers
        // within 8 reps is never touched.
        let cut = |acc: &mut String| crate::repetition::trim_repetition_tail(acc).is_some();
        while !done && stream_err.is_none() {
            tokio::select! {
                _ = cancel.cancelled() => {
                    // Persist what we have; treat as interrupted.
                    finish.get_or_insert_with(|| "interrupt".to_string());
                    break;
                }
                _ = idle.as_mut() => {
                    stream_err = Some(if got_bytes {
                        format!(
                            "the provider went silent for {:.0} s, {:.1} s into the answer",
                            self.idle_timeout.as_secs_f32(),
                            elapsed()
                        )
                    } else {
                        format!(
                            "the provider sent no byte of the answer within {:.0} s",
                            self.first_byte_timeout.as_secs_f32()
                        )
                    });
                    break;
                }
                chunk = stream.next() => {
                    let Some(chunk) = chunk else { break };
                    match chunk {
                        Ok(b) => {
                            buf.extend_from_slice(&b);
                            got_bytes = true;
                            idle.as_mut().reset(tokio::time::Instant::now() + self.idle_timeout);
                        }
                        Err(e) => {
                            stream_err =
                                Some(format!("stream interrupted {:.1} s in: {e}", elapsed()));
                            break;
                        }
                    }
                    while let Some(pos) = buf.iter().position(|&c| c == b'\n') {
                        let raw: Vec<u8> = buf.drain(..=pos).collect();
                    if let Some(f) = dump.as_mut() {
                        let _ = std::io::Write::write_all(f, &raw);
                    }
                        // Decode whole lines: no chunk-boundary corruption.
                        let line = String::from_utf8_lossy(&raw).trim().to_string();
                        let Some(data) = line.strip_prefix("data:") else { continue };
                        let data = data.trim();
                        if data == "[DONE]" {
                            buf.clear();
                            done = true;
                            break;
                        }
                        let Ok(value): anyhow::Result<Value, _> = serde_json::from_str(data) else {
                            continue; // ignore keepalives / malformed lines
                        };
                        // llama.cpp style: {"error":{...}} arrives with no choices.
                        if let Some(err) = value.get("error").filter(|_| value.get("choices").is_none()) {
                            stream_err = Some(
                                err.get("message")
                                    .and_then(Value::as_str)
                                    .unwrap_or("provider stream error")
                                    .to_string(),
                            );
                            break;
                        }
                        // `"usage": null` in intermediate chunks (include_usage)
                        // must not wipe values already seen.
                        if let Some(u) = value.get("usage").filter(|u| !u.is_null()) {
                            usage.input_tokens = u.get("prompt_tokens").and_then(Value::as_u64).unwrap_or(0);
                            usage.output_tokens = u.get("completion_tokens").and_then(Value::as_u64).unwrap_or(0);
                            // How much of the prompt the engine did NOT recompute.
                            // Three spellings are live today: the OpenAI
                            // `prompt_tokens_details.cached_tokens` (vLLM),
                            // a bare `cached_tokens`, and Anthropic-style
                            // `cache_read_input_tokens`. Absent means 0, NOT
                            // "nothing was cached" — see `Usage::cached_tokens`.
                            usage.cached_tokens = u
                                .get("prompt_tokens_details")
                                .and_then(|d| d.get("cached_tokens"))
                                .and_then(Value::as_u64)
                                .or_else(|| u.get("cached_tokens").and_then(Value::as_u64))
                                .or_else(|| u.get("cache_read_input_tokens").and_then(Value::as_u64))
                                .unwrap_or(0);
                        }
                        let Some(choice) = value.get("choices").and_then(|c| c.get(0)) else { continue };
                        if let Some(fr) = choice.get("finish_reason").and_then(Value::as_str) {
                            finish = Some(fr.to_string());
                        }
                        let Some(delta) = choice.get("delta") else { continue };
                        if let Some(t) = delta.get("content").and_then(Value::as_str)
                            && !t.is_empty() {
                                text.push_str(t);
                                let _ = tx.send(StreamDelta::Text(t.to_string()));
                                if cut(&mut text) {
                                    finish.get_or_insert_with(|| "repetition".to_string());
                                    let _ = tx.send(StreamDelta::Text(
                                        "\n[repetition loop cut by harness]".to_string(),
                                    ));
                                    buf.clear();
                                    done = true;
                                    break;
                                }
                            }
                        // Reasoning models (vLLM/DeepSeek) stream the
                        // chain-of-thought in a separate delta field.
                        if let Some(t) = delta.get("reasoning_content").and_then(Value::as_str)
                            && !t.is_empty() {
                                reasoning.push_str(t);
                                let _ = tx.send(StreamDelta::Reasoning(t.to_string()));
                                // The loop can lock inside thinking too; that
                                // blob would be replayed every turn after.
                                if cut(&mut reasoning) {
                                    finish.get_or_insert_with(|| "repetition".to_string());
                                    buf.clear();
                                    done = true;
                                    break;
                                }
                            }
                        if let Some(deltas) = delta.get("tool_calls").and_then(Value::as_array) {
                            for d in deltas {
                                let idx = d.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                                let e = calls.entry(idx).or_insert_with(|| (String::new(), String::new(), String::new()));
                                if let Some(id) = d.get("id").and_then(Value::as_str) {
                                    e.0 = id.to_string();
                                }
                                if let Some(f) = d.get("function") {
                                    if let Some(n) = f.get("name").and_then(Value::as_str) {
                                        e.1.push_str(n);
                                    }
                                    if let Some(a) = f.get("arguments").and_then(Value::as_str) {
                                        e.2.push_str(a);
                                        // Args are the agent's own payload, not
                                        // prose: a higher threshold, NO marker
                                        // inside the JSON (it would break the
                                        // document and then ride along in what
                                        // the model writes next), and the
                                        // position kept so the refusal names it.
                                        if let Some(cut) =
                                            crate::repetition::trim_args_repetition_tail(&mut e.2)
                                        {
                                            finish.get_or_insert_with(|| "repetition".to_string());
                                            cuts.insert(idx, cut.describe());
                                            buf.clear();
                                            done = true;
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        // The tail without its newline: whatever broke the loop left bytes
        // on the wire, and a dump that stops at the last \n would hide
        // exactly the mid-answer cut it exists for.
        if let Some(f) = dump.as_mut()
            && !buf.is_empty()
        {
            let _ = std::io::Write::write_all(f, &buf);
        }

        // A stream that closes without `[DONE]` and without a `finish_reason`
        // did not finish - the server or the wire dropped it mid-answer. By
        // content alone it looks exactly like a normal stop, and that is what
        // the two live "the turn just stopped" cases were: a half sentence
        // persisted, the UI quietly idle, the next turn believing the work was
        // done. Only `[DONE]` (or a real finish_reason) says "answered".
        if !done && finish.is_none() && stream_err.is_none() {
            stream_err = Some(format!(
                "connection closed without [DONE] or finish_reason {:.1} s in (dropped mid-answer)",
                elapsed()
            ));
        }
        let mut blocks = Vec::new();
        if !reasoning.is_empty() {
            blocks.push(ContentBlock::Thinking { text: reasoning });
        }
        if !text.is_empty() {
            blocks.push(ContentBlock::Text { text });
        }
        for (idx, (id, name, args)) in calls {
            // Cascade: valid JSON with loop-residue string values is cleaned
            // in place (the intended values survive: "820\n</parameter..." →
            // "820"); cut-off JSON is structurally repaired; only truly
            // unparseable payloads stay raw, compressed so the replay of a
            // poisoned history can no longer re-ignite the loop.
            // Leaked XML call-grammar ends the payload here, before the escape
            // repair: escaping first would hide the marker, because a raw
            // newline becomes the two characters of an escape and the residue
            // then reads as string content. The strict parse still sees the
            // whole text — a payload whose residue sits inside a quoted value
            // is valid JSON and is cleaned per value instead.
            let head_end = crate::repetition::loop_marker_cut(&args);
            let head = &args[..head_end];
            // Grammar residue AFTER a complete document is the silent case:
            // the head parses, `sanitized == parsed`, and nothing would flag
            // that the tail — possibly the only place an intended value lived
            // (a live case: an `offset` that arrived only inside the leaked
            // grammar) — was dropped. The arguments are then not what the
            // model streamed, so they carry the same flags as a value trim:
            // the reader is told, the mutator is refused.
            let grammar_cut = (head_end < args.len()).then(|| {
                format!("leaked call grammar after byte {head_end} of the arguments was dropped")
            });
            // A backslash JSON refuses (`\U`, `\d`, a lone tail) would fail the
            // whole payload, so it is doubled first and the model's own
            // characters survive; every repair below works on that text.
            let lenient = crate::json_repair::repair_escapes(head);
            let parsed = serde_json::from_str::<Value>(&args).ok().or_else(|| {
                lenient
                    .as_deref()
                    .and_then(|r| serde_json::from_str::<Value>(r).ok())
            });
            let sanitized = parsed.as_ref().map(crate::repetition::sanitize_args_value);
            // "repaired" = the final arguments are NOT what the model
            // literally streamed: a structural repair, a grammar tail dropped
            // at its marker, or a value trimmed of loop residue (a mid-body
            // trim of an edit's PUT block is exactly the silent-partial-
            // mutation the agent gate must refuse). An escape repair is
            // deliberately NOT that: the decoded value holds every character
            // the model typed, only its JSON text gained a backslash, so the
            // call runs instead of being refused for a quoting slip the
            // harness can answer faithfully.
            let repaired = match (&sanitized, &parsed) {
                (Some(s), Some(p)) => *s != *p,
                (None, _) => true,
                _ => false,
            } || grammar_cut.is_some();
            // WHY the call was rebuilt — the words the refusal and the notice
            // print. The watchdog's own description wins when it cut (it knows
            // the byte and the repeat count); then the grammar cut (it knows
            // the byte the tail was dropped at); the two remaining ways a
            // value stops being what was streamed are named here, because a
            // call that merely arrived unparsable used to be told a loop had
            // cut it.
            let cut = cuts.remove(&idx).or_else(|| {
                grammar_cut.clone().or_else(|| {
                    repaired.then(|| {
                        if parsed.is_some() {
                            "a value carried leaked call grammar and was trimmed at it".to_string()
                        } else {
                            "the streamed arguments were not valid JSON".to_string()
                        }
                    })
                })
            });
            let arguments: Value = sanitized
                .or_else(|| {
                    crate::repetition::repair_tool_args(lenient.as_deref().unwrap_or(head))
                        .and_then(|r| serde_json::from_str(&r).ok())
                })
                .unwrap_or_else(
                    || json!({ "_raw": crate::repetition::compress_repetitions(&args) }),
                );
            blocks.push(ContentBlock::ToolCall {
                call: ToolCall {
                    id: if id.is_empty() {
                        uuid::Uuid::new_v4().to_string()
                    } else {
                        id
                    },
                    name,
                    arguments,
                    repaired,
                    args_cut: cut,
                },
            });
        }

        // A mid-stream failure must not discard text/reasoning already shown
        // to the user: persist it minus the possibly-truncated tool-call
        // deltas, and report Error so the runner stops the turn cleanly. The
        // WHY travels with the outcome - history has to say which accident this
        // was, and the fixed sentence could not.
        if let Some(reason) = stream_err {
            let fail = StreamFail {
                reason,
                elapsed: elapsed(),
            };
            blocks.retain(|b| !matches!(b, ContentBlock::ToolCall { .. }));
            if blocks.is_empty() {
                // Nothing reached the reader: this is the case the policy says
                // is worth sending again.
                return Err(Failure::Dropped(anyhow!("stream error: {}", fail.reason)));
            }
            return Ok(ChatOutcome {
                blocks,
                stop_reason: StopReason::Error,
                usage,
                fail: Some(fail),
            });
        }

        let stop_reason = match finish.as_deref() {
            Some("tool_calls") => StopReason::ToolCalls,
            Some("length") => StopReason::Length,
            Some("stop") | Some("interrupt") | None => {
                if blocks
                    .iter()
                    .any(|b| matches!(b, ContentBlock::ToolCall { .. }))
                {
                    StopReason::ToolCalls
                } else {
                    StopReason::Stop
                }
            }
            _ => StopReason::Stop,
        };
        Ok(ChatOutcome {
            blocks,
            stop_reason,
            usage,
            fail: None,
        })
    }
}

/// One raw SSE dump file: the directory (created if missing), named by start
/// time and a random suffix so concurrent streams never collide. The header
/// says which request produced it; every line that comes off the socket
/// follows verbatim, because the dump exists to answer what the wire carried,
/// not what survived parsing. `SCA_RAW_STREAM` is read by the caller, which
/// turns this into one file per attempt.
pub(super) fn open_raw_dump(
    dir: &std::path::Path,
    base_url: &str,
    model: &str,
) -> Option<std::fs::File> {
    std::fs::create_dir_all(dir).ok()?;
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let path = dir.join(format!(
        "{millis}-{}.sse",
        &uuid::Uuid::new_v4().simple().to_string()[..8]
    ));
    let mut file = std::fs::File::create(&path).ok()?;
    let _ = std::io::Write::write_all(
        &mut file,
        format!("# raw SSE dump  {base_url}  model={model}\n").as_bytes(),
    );
    Some(file)
}
