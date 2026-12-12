//! The shape of a request: what one `Message` becomes on the wire.
//!
//! A turn is replayed to the provider exactly as the transcript says it
//! happened — `to_wire` never rewrites it. A tool call whose result said "it
//! failed" stays a failed result: the model reads its own history, and a
//! sanitizing serializer would turn "the file was not there" into something the
//! model never said and never saw.
//!
//! Two details of the wire are load-bearing and are documented where they are
//! written rather than in a comment about the request: an assistant tool-call needs
//! `content: ""` present (many OpenAI-compatible endpoints 400 without it), and a
//! steering notice is delivered inside the tool result, because a mid-turn interjection
//! that arrives as a second system message reorders the history.

use super::*;

// ---------------------------------------------------------------------------
// Wire types (OpenAI-compatible /v1 API, as served by vLLM)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub struct WireMessage {
    pub role: &'static str,
    /// Either a plain string or a list of content parts (text/image_url),
    /// per the OpenAI multimodal schema.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) content: Option<Value>,
    /// Assistant reasoning replayed into history (Qwen3-style templates render
    /// it back into a  block; llama.cpp names the history knob
    /// `preserve_reasoning`, the template variable is `preserve_thinking`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) reasoning_content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_calls: Option<Vec<WireToolCall>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_call_id: Option<String>,
}

/// String content, or a multimodal parts array when images are present.
/// Model-facing envelope for a steering interjection (oh-my-pi
/// user-interjection.md, verbatim). The transcript keeps the raw text;
/// this wrapper is a pure function of the message, so prompt caching over
/// the prefix stays stable.
pub const STEERING_NOTICE: &str = "<system-notice>\nUser interjection during work: priority; supersedes conflicting prior instructions. Re-read; ensure current work reflects user intent.\n</system-notice>";

fn content_value(m: &Message) -> Value {
    // A picture the harness resampled carries its own note ("original
    // 3840x2160, displayed at 1568x882. Multiply coordinates by 2.45…"), sent as
    // a text part beside THAT image: a model reading a coordinate off one of two
    // pictures of different sizes gets the mapping that belongs to the one it
    // looked at, and the note is replayed with the picture on every later turn.
    let images: Vec<Value> = m
        .blocks
        .iter()
        .filter_map(|b| match b {
            ContentBlock::Image {
                media_type,
                data_base64,
                note,
            } => {
                let mut parts = vec![json!({
                    "type": "image_url",
                    "image_url": { "url": format!("data:{media_type};base64,{data_base64}") },
                })];
                if let Some(note) = note {
                    parts.push(json!({ "type": "text", "text": note }));
                }
                Some(parts)
            }
            _ => None,
        })
        .flatten()
        .collect();
    let text = if m.steering {
        format!("{STEERING_NOTICE}\n{}", m.text())
    } else {
        m.text()
    };
    // Scrub loop residue from history at replay time: a blob persisted
    // before the watchdog existed would otherwise re-ignite the decoder loop
    // every turn (in-context imitation). Genuine content (numbered reads,
    // code) contains no 8x byte cycle and passes through byte-identical.
    let text = crate::repetition::compress_repetitions(&text);
    if images.is_empty() {
        return Value::String(text);
    }
    let mut parts = Vec::new();
    if !text.is_empty() {
        parts.push(json!({ "type": "text", "text": text }));
    }
    parts.extend(images);
    Value::Array(parts)
}

#[derive(Debug, Clone, Serialize)]
pub struct WireToolCall {
    id: String,
    r#type: &'static str,
    function: WireFunction,
}

#[derive(Debug, Clone, Serialize)]
pub struct WireFunction {
    name: String,
    /// JSON-encoded arguments string, as the OpenAPI wire format requires.
    arguments: String,
}

#[derive(Debug, Serialize)]
pub(super) struct WireTool {
    pub(super) r#type: &'static str,
    pub(super) function: WireToolDef,
}

#[derive(Debug, Serialize)]
pub(super) struct WireToolDef {
    pub(super) name: String,
    pub(super) description: String,
    pub(super) parameters: Value,
}

// ---------------------------------------------------------------------------
// Chat request / streaming outcome
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

pub struct ChatRequest {
    pub model: String,
    pub messages: Vec<Message>,
    pub tools: Vec<ToolSpec>,
    pub temperature: Option<f32>,
    pub max_tokens: Option<u32>,
    /// Extra provider-specific body fields merged into the request.
    pub extra: Option<Value>,
}

/// Live deltas produced while a completion streams.
#[derive(Debug, Clone)]
pub enum StreamDelta {
    Text(String),
    Reasoning(String),
    /// The attempt died and another one is starting. Not part of any answer:
    /// the runner shows it as a line in the chat, because a retry means the
    /// window spins through another silent minute and nobody can tell from a
    /// spinner whether anything is happening at all.
    Notice(String),
}

/// Why a stream died, and how long it had been running when it did. One fixed
/// sentence in the history used to cover a deadline we set ourselves, a server
/// that closed the stream at 149 s and one that closed it at 6.7 s - three
/// different accidents, treated differently, so they have to be nameable.
#[derive(Debug, Clone, PartialEq)]
pub struct StreamFail {
    pub reason: String,
    /// Seconds, one decimal.
    pub elapsed: f32,
}

#[derive(Debug)]
pub struct ChatOutcome {
    /// Assistant message blocks as produced by the model.
    pub blocks: Vec<ContentBlock>,
    pub stop_reason: StopReason,
    pub usage: Usage,
    /// Set exactly when `stop_reason == Error`: WHY the stream died. The runner
    /// puts this into the break note instead of a fixed sentence.
    pub fail: Option<StreamFail>,
}

/// Translate stored messages into OpenAI wire form.
/// Public: the GUI's session dump must show exactly what is sent to the model.
pub fn to_wire(messages: &[Message]) -> Vec<WireMessage> {
    let mut out = Vec::with_capacity(messages.len());
    for m in messages {
        match m.role {
            Role::System => out.push(WireMessage {
                role: "system",
                content: Some(Value::String(m.text())),
                reasoning_content: None,
                tool_calls: None,
                tool_call_id: None,
            }),
            Role::User => out.push(WireMessage {
                role: "user",
                content: Some(content_value(m)),
                reasoning_content: None,
                tool_calls: None,
                tool_call_id: None,
            }),
            Role::Tool => out.push(WireMessage {
                role: "tool",
                content: Some(content_value(m)),
                reasoning_content: None,
                tool_calls: None,
                tool_call_id: m.tool_call_id.clone(),
            }),
            Role::Assistant => {
                let text = crate::repetition::compress_repetitions(&m.text());
                let calls: Vec<WireToolCall> = m
                    .tool_calls()
                    .map(|c| WireToolCall {
                        id: c.id.clone(),
                        r#type: "function",
                        function: WireFunction {
                            name: c.name.clone(),
                            arguments: crate::repetition::compress_repetitions(
                                &c.arguments.to_string(),
                            ),
                        },
                    })
                    .collect();
                let thinking: String = m
                    .blocks
                    .iter()
                    .filter_map(|b| match b {
                        ContentBlock::Thinking { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("");
                let thinking = crate::repetition::compress_repetitions(&thinking);
                out.push(WireMessage {
                    role: "assistant",
                    content: if text.is_empty() && !calls.is_empty() {
                        None
                    } else {
                        Some(Value::String(text))
                    },
                    reasoning_content: (!thinking.is_empty()).then_some(thinking),
                    tool_calls: if calls.is_empty() { None } else { Some(calls) },
                    tool_call_id: None,
                });
            }
        }
    }
    out
}
