use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

// ---------------------------------------------------------------------------
// Chat primitives
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    System,
    User,
    Assistant,
    Tool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    /// Raw JSON arguments as produced by the model.
    pub arguments: serde_json::Value,
    /// True when `arguments` were reconstructed by the repetition repair
    /// (cut stream / XML residue removed). Mutating tools must not execute a
    /// reconstruction silently: see `agent::executes_repaired_call`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub repaired: bool,
    /// Where the watchdog cut this call's arguments, in words the model can
    /// act on (byte offset, unit length, repetition count). A refusal that
    /// names the position lets it rewrite ONE line, not re-issue the call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args_cut: Option<String>,
}

fn is_false(v: &bool) -> bool {
    !*v
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentBlock {
    Text {
        text: String,
    },
    /// Model's private reasoning (DeepSeek/vLLM `reasoning_content` stream).
    /// Persisted for the UI and replayed to the provider via
    /// `reasoning_content` + `chat_template_kwargs.preserve_thinking`.
    Thinking {
        text: String,
    },
    /// Inline image: MIME type + base64 payload (no data: prefix).
    Image {
        media_type: String,
        data_base64: String,
        /// What the harness did to these pixels before the model saw them —
        /// the coordinate mapping for a picture `image_fit` shrank. It belongs
        /// to the picture and not to the user's words, so it rides here and is
        /// sent as a text part beside the image (`wire::content_value`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    ToolCall {
        call: ToolCall,
    },
}

impl ContentBlock {
    pub fn text(&self) -> Option<&str> {
        match self {
            ContentBlock::Text { text } => Some(text),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// How much of `input_tokens` the engine served from its own prefix cache
    /// (`usage.prompt_tokens_details.cached_tokens` on an OpenAI-compatible
    /// reply; the local server reports the same number as `reused` on `/metrics`). This is
    /// the ONLY window the harness has onto prompt caching: a request that
    /// re-prefills the whole conversation costs the same `input_tokens` as one
    /// that hit, so without this number a cache regression is invisible — it
    /// looks like a slow model. A server that does not report it leaves 0.
    #[serde(default)]
    pub cached_tokens: u64,
}

impl Usage {
    pub fn add(&mut self, other: &Usage) {
        self.input_tokens += other.input_tokens;
        self.output_tokens += other.output_tokens;
        self.cached_tokens += other.cached_tokens;
    }
}

/// Why the assistant turn finished.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    Stop,
    ToolCalls,
    Length,
    Error,
}

/// What a row records about a turn that did not end normally. Stored per
/// message as an integer, so every row written before this existed reads as
/// `None` without a rewrite.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum BreakKind {
    /// Ordinary conversation.
    #[default]
    None,
    /// A `[harness note]` row: where the turn stopped and why. Written for the
    /// person reading this window and for whoever restarts it — the model has
    /// no use for it, and replaying one on every turn of a long session taxes
    /// an accident forever (`Store::list_model_messages` drops these).
    Note,
    /// An assistant answer that ended because the user pressed Interrupt. The
    /// model MUST still see it — it is what the model already said, and the
    /// next request continues from it — but it is not an answer, and the
    /// composer's Retry is what this row says the session is waiting for.
    Interrupted,
}

impl BreakKind {
    pub fn from_i64(v: i64) -> Self {
        match v {
            1 => Self::Note,
            2 => Self::Interrupted,
            _ => Self::None,
        }
    }

    pub fn as_i64(self) -> i64 {
        match self {
            Self::None => 0,
            Self::Note => 1,
            Self::Interrupted => 2,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Message {
    pub id: Uuid,
    pub session_id: Uuid,
    pub role: Role,
    pub blocks: Vec<ContentBlock>,
    /// Set when role == Tool: id of the ToolCall this message answers.
    pub tool_call_id: Option<String>,
    pub created_at: DateTime<Utc>,
    /// Usage reported for assistant turns.
    pub usage: Option<Usage>,
    /// Marks a compaction summary message (replaces prior history in context).
    pub is_compaction: bool,
    /// Mid-run steering input: persisted raw, but the model sees it wrapped
    /// in a system-notice envelope (provider::to_wire) and the UI never
    /// renders the envelope.
    pub steering: bool,
    /// True when a tool result was truncated for storage/transport limits.
    pub truncated: bool,
    /// Monotonic per-session order (assigned by the store).
    pub seq: i64,
    /// On a compaction summary: seq of the first pre-summary message kept
    /// verbatim (the retained tail lives before the marker in history).
    pub first_kept_seq: Option<i64>,
    /// Does this row mark a break? See [`BreakKind`].
    #[serde(default)]
    pub break_kind: BreakKind,
}

impl Message {
    pub fn text(&self) -> String {
        self.blocks
            .iter()
            .filter_map(|b| b.text())
            .collect::<Vec<_>>()
            .join("")
    }

    /// A bare text message with no tool linkage — host-generated notices that
    /// belong to the transcript (the GO_RUN_URSELF restart note is `System`).
    /// `seq` is assigned by the store.
    pub fn note(session_id: Uuid, role: Role, text: impl Into<String>) -> Self {
        Self {
            id: Uuid::new_v4(),
            session_id,
            role,
            blocks: vec![ContentBlock::Text { text: text.into() }],
            tool_call_id: None,
            created_at: Utc::now(),
            usage: None,
            is_compaction: false,
            steering: false,
            truncated: false,
            seq: 0,
            first_kept_seq: None,
            break_kind: BreakKind::None,
        }
    }

    pub fn tool_calls(&self) -> impl Iterator<Item = &ToolCall> {
        self.blocks.iter().filter_map(|b| match b {
            ContentBlock::ToolCall { call } => Some(call),
            _ => None,
        })
    }
}

// ---------------------------------------------------------------------------
// Sessions / providers
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Session {
    pub id: Uuid,
    pub title: String,
    /// Working directory the agent operates in.
    pub cwd: String,
    pub provider_id: Uuid,
    pub model: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    /// Last meaningful moment of the session, what the list's order and
    /// preview sort on: a message the person sent, a turn ending, a hold
    /// taken, a question parked. The agent's own chatter (text, thinking,
    /// tool calls) does not move it — a turn in progress is not a decision
    /// the list owes the person.
    pub last_activity_at: DateTime<Utc>,
    /// Commit HEAD pointed at when the session started (baseline for
    /// whole-session agent diff). None if cwd was not a git repo.
    pub baseline_commit: Option<String>,
    /// Session is read-only / finished.
    pub archived: bool,
    /// Running total of token usage.
    pub total_usage: Usage,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Provider {
    pub id: Uuid,
    /// User label for this (endpoint, model) pair.
    pub name: String,
    /// Base URL, e.g. http://localhost:8000/v1
    pub base_url: String,
    pub api_key: Option<String>,
    /// The one model this entry serves; several models from the same server
    /// mean several entries (endpoint config is duplicated on purpose).
    pub model: String,
    /// The context window every measurement of a session on this entry budgets
    /// against: what the server answered when the person picked the model, the
    /// default left in the field, or a number they typed. Read at every
    /// measurement, written only from the settings form — never by a turn, a
    /// restart, or the passage of time: when the server's own window changes,
    /// this entry stays as it was, and the server's refusal is the report.
    pub context_window: u64,
    /// Model used for new sessions; at most one row is flagged.
    pub is_default: bool,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelInfo {
    pub id: String,
    pub name: Option<String>,
    pub created: Option<i64>,
    /// Reported max context length, when the server exposes it.
    pub context_length: Option<u64>,
}

/// Global proxy for every provider endpoint, stored in the `settings` table
/// (`proxy_enabled` / `proxy_host` / `proxy_port`). Applied by
/// [`crate::provider::ProviderClient::with_proxy`] each time a client is built,
/// so a change reaches the next turn without anything holding old state.
///
/// The protocol is HTTP CONNECT: it is what an HTTP proxy speaks for both
/// plain and TLS targets, it needs nothing extra from reqwest, and it is the
/// shape almost every proxy on a desk already answers on. That is why there is
/// no scheme field — one proxy URL, `http://host:port`, for all of it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ProxyConfig {
    pub enabled: bool,
    pub host: String,
    pub port: u16,
}

impl ProxyConfig {
    /// The URL to dial when this config means "through a proxy": `None` when
    /// it does not (off, no host, port 0). An entry that half-fills the form
    /// routes direct rather than failing every request — the inline hint on
    /// the settings page is what says the entry is incomplete.
    pub fn proxy_url(&self) -> Option<String> {
        if self.enabled && !self.host.trim().is_empty() && self.port > 0 {
            Some(format!("http://{}:{}", self.host.trim(), self.port))
        } else {
            None
        }
    }
}

// ---------------------------------------------------------------------------
// Agent events (streamed to the UI)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum AgentEvent {
    /// Turn started: persisted assistant message id.
    TurnStart {
        message_id: Uuid,
    },
    TextDelta {
        text: String,
    },
    /// Model reasoning streamed live (models with a thinking mode).
    ReasoningDelta {
        text: String,
    },
    /// One attempt at the provider died and another is being sent. Live only,
    /// like the compaction lines: it explains a spinner that has gone quiet for
    /// another minute, and it is not something the transcript should keep.
    Notice {
        text: String,
    },
    /// The agent asked the user a question (`ask` tool) and is parked until
    /// `Daemon::answer_ask` delivers the answer (which becomes the tool
    /// result). `call_id` ties the answer to the pending tool call.
    AskRequested {
        call_id: String,
        question: String,
        options: Vec<String>,
    },
    /// A complete tool call as decided by the model (arguments final).
    ToolCallBegin {
        call_id: String,
        name: String,
        arguments: serde_json::Value,
    },
    /// Tool finished; output is the (possibly truncated) result text.
    /// `images` are data: URIs produced by the tool (image file reads).
    ToolCallEnd {
        call_id: String,
        ok: bool,
        output: String,
        truncated: bool,
        images: Vec<String>,
    },
    /// A subagent this session spawned changed state — the live roster inside
    /// the `task` tool block. Emitted on the PARENT's session id (that is the
    /// chat the roster belongs to); `child` is the child's own session id, and
    /// opening it shows the child's full transcript, which streams on that id.
    /// `status` is `running | ok | capped | error | timeout | cancelled`.
    SubagentProgress {
        call_id: String,
        child: Uuid,
        agent: String,
        status: String,
        /// One line of human detail: what it is doing, or what it cost
        /// ("3 iterations, 1.2k in / 300 out"), or why it stopped.
        detail: String,
    },
    /// A background job this session started wrote its result into the
    /// transcript. Emitted on the OWNER's session id, whoever delivered it:
    /// mid-turn the loop persists the row at its boundary, and while the
    /// session is idle the registry writes it the moment the job settles
    /// (see `jobs::JobRegistry`). The row is a `Role::User` one the model
    /// reads, so a window that only re-reads at turn boundaries would show
    /// nothing about a job that ended while nobody was watching — which is
    /// the whole reason this event exists next to the row.
    BgNotice {
        message_id: Uuid,
        text: String,
    },
    /// A background job changed state (started, ended, was stopped): the live
    /// rows of the Background tab. Emitted on the owner's session id; the
    /// snapshot itself is re-read from the registry, not carried here.
    BgJob {
        id: String,
        kind: String,
        label: String,
        status: String,
        detail: String,
        child: Option<Uuid>,
    },
    TurnEnd {
        stop_reason: StopReason,
        usage: Usage,
    },
    CompactionStart {
        reason: String,
    },
    CompactionEnd {
        summary_message_id: Uuid,
        replaced_messages: usize,
    },
    /// The context budget the loop is working against: what the next request
    /// would carry (`est_tokens`), the window it is measured against, and where
    /// the automatic fold triggers. The header's context bar is drawn from
    /// these numbers, so it cannot disagree with the compaction trigger.
    ContextBudget {
        est_tokens: u64,
        window: u64,
        threshold: u64,
    },
    /// Agent loop paused awaiting user input / interrupted.
    Idle,
    /// Mid-run input queues changed (authoritative snapshot; oh-my-pi
    /// `queue_update`). Texts are display-only chips in the composer band.
    QueueUpdate {
        steering: Vec<QueueChip>,
        follow_ups: Vec<QueueChip>,
    },
    /// A queued input was delivered into the transcript; the UI pops the
    /// matching chip and renders the message.
    SteerDelivered {
        message_id: Uuid,
        follow_up: bool,
    },
    /// The session's turn was held (or released) by the host. While held the
    /// loop parks at its boundaries: nothing in flight is aborted — provider
    /// streams and running tools finish — but no new model call leaves the
    /// process, and neither does a child's. A queued steer releases the hold.
    PauseChanged {
        paused: bool,
    },
    Error {
        message: String,
    },
}

/// One entry of the pending steering/follow-up queues, as shown in the UI.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueueChip {
    pub id: Uuid,
    pub text: String,
}

/// Input queued while a turn is running. Delivered at the next agent-loop
/// boundary: steering before the next model call, follow-ups only when the
/// model stops calling tools.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueuedInput {
    pub id: Uuid,
    pub follow_up: bool,
    pub blocks: Vec<ContentBlock>,
}

impl QueuedInput {
    pub fn text(&self) -> String {
        self.blocks
            .iter()
            .filter_map(|b| b.text())
            .collect::<Vec<_>>()
            .join("")
    }
}

/// Event with routing info, as published on the daemon bus.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BusEvent {
    pub session_id: Uuid,
    pub at: DateTime<Utc>,
    pub payload: AgentEvent,
}
