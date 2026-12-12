// What a turn looks like once it is on screen: the rows the chat paints, and the
// translation from stored messages into those rows.
//
// No egui widget is built here. This is the model the chat body draws, which is
// why the same rules can be asserted without a window.

use super::*;

#[derive(Debug)]
pub struct SessionRow {
    pub session: Session,
    pub running: bool,
    /// Whether the session's running turn is held (`Daemon::is_paused`), the
    /// half of the badge the daemon knows about: a folded project's rows wear
    /// the pause mark without the window having to be looking at them.
    pub paused: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Who {
    User,
    Assistant,
    System,
}

#[derive(Debug)]
pub struct ToolRow {
    pub call_id: String,
    pub name: String,
    pub args: String,
    pub out: Option<String>,
    pub ok: bool,
    pub open: bool,
    /// Data-URI images produced by the tool (e.g. reading an image file).
    pub images: Vec<String>,
    /// For a `task` call: the children it spawned, in the order they reported.
    /// Rendered as buttons — a child session is otherwise invisible everywhere
    /// (the sidebar hides subagents on purpose).
    pub kids: Vec<SubagentRow>,
}

/// One child named on a `task` tool block. `status` is empty for a child read
/// back off disk: how it ended was streamed while nobody was watching, and the
/// transcript is the honest answer, not a status we invented.
#[derive(Clone, Debug)]
pub struct SubagentRow {
    pub sid: Uuid,
    pub agent: String,
    pub status: String,
    pub detail: String,
}

#[derive(Debug)]
pub struct RenderMsg {
    pub who: Who,
    pub text: String,
    /// Model reasoning (thinking-mode models); rendered collapsed.
    pub thinking: String,
    pub tools: Vec<ToolRow>,
    /// Data-URI images attached to the message itself.
    pub images: Vec<String>,
    /// Persistent id of the underlying message (rewind anchor; None for
    /// synthesized rows like system notes).
    pub msg_id: Option<Uuid>,
    /// Whether the chat offers a rewind-edit on this row. The turns a fold kept
    /// verbatim are history its summary already vouches for: rewinding one of
    /// them would discard rows the marker's `first_kept_seq` still points at, so
    /// the chat shows them read-only and only what came after a fold can be
    /// rewritten.
    pub editable: bool,
    /// Small badge next to the role label ("steered", "later").
    pub tag: Option<String>,
}

impl RenderMsg {
    pub(super) fn new(who: Who, text: impl Into<String>) -> Self {
        Self {
            who,
            text: text.into(),
            thinking: String::new(),
            tools: Vec::new(),
            images: Vec::new(),
            msg_id: None,
            editable: true,
            tag: None,
        }
    }
}

/// Data-URI list for a message's image blocks.
pub(crate) fn data_uris(m: &Message) -> Vec<String> {
    m.blocks
        .iter()
        .filter_map(|b| match b {
            ContentBlock::Image {
                media_type,
                data_base64,
                ..
            } => Some(format!("data:{media_type};base64,{data_base64}")),
            _ => None,
        })
        .collect()
}

/// Concatenated model reasoning stored in an assistant message.
pub(super) fn thinking_of(m: &Message) -> String {
    m.blocks
        .iter()
        .filter_map(|b| match b {
            ContentBlock::Thinking { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("")
}

pub(crate) fn map_history(messages: Vec<Message>) -> Vec<RenderMsg> {
    // The turns a fold kept verbatim sit BEFORE its marker in history, and that
    // summary already vouches for them: rewinding one would discard rows the
    // marker's `first_kept_seq` still points at, and nothing about a fold says
    // what such a rewind should become. So the retained past is on screen to read,
    // and the edit handle stays on the messages that came after the fold.
    let folded_at = messages
        .iter()
        .filter(|m| m.is_compaction)
        .map(|m| m.seq)
        .max();
    let mut out: Vec<RenderMsg> = Vec::new();
    for m in messages {
        match m.role {
            Role::System => out.push(RenderMsg::new(Who::System, m.text())),
            Role::User => {
                // Both of these are the harness speaking in a row stored under the
                // person's role: a fold's summary, and a break note. The note used
                // to fall through to the branch below, so one row carried two
                // identities — the live turn showed it as a system line (it arrives
                // as `AgentEvent::Error`), and the next reload showed the same text
                // as a message the person had typed, complete with the edit handle
                // that would rewind the session to a turn nobody wrote. Harness
                // voice reads as harness, wherever it came from.
                if m.is_compaction || m.break_kind == BreakKind::Note {
                    out.push(RenderMsg::new(Who::System, m.text()));
                } else {
                    let mut r = RenderMsg::new(Who::User, m.text());
                    r.images = data_uris(&m);
                    r.msg_id = Some(m.id);
                    r.editable = folded_at.is_none_or(|seq| m.seq > seq);
                    out.push(r);
                }
            }
            Role::Assistant => {
                let mut r = RenderMsg::new(Who::Assistant, m.text());
                r.thinking = thinking_of(&m);
                for c in m.tool_calls() {
                    r.tools.push(ToolRow {
                        call_id: c.id.clone(),
                        name: c.name.clone(),
                        args: c.arguments.to_string(),
                        out: None,
                        ok: true,
                        open: false,
                        images: Vec::new(),
                        kids: Vec::new(),
                    });
                }
                out.push(r);
            }
            Role::Tool => {
                let text = m.text();
                let looks_err = text.starts_with("cannot ")
                    || text.starts_with("unknown tool")
                    || text.starts_with("missing ")
                    || text.starts_with("old_string")
                    || text.starts_with("command timed out");
                'back: for r in out.iter_mut().rev() {
                    for t in r.tools.iter_mut() {
                        if Some(&t.call_id) == m.tool_call_id.as_ref() {
                            t.out = Some(text.clone());
                            t.ok = !looks_err;
                            t.images = data_uris(&m);
                            // a tool that produced a picture must show it:
                            // collapsed, the image is invisible in the chat
                            if !t.images.is_empty() {
                                t.open = true;
                            }
                            break 'back;
                        }
                    }
                }
            }
        }
    }
    out
}

/// The `ask` a parked turn is still waiting on, recovered from stored history.
/// The question and its options are inside the tool call the agent made, and no
/// tool result has landed for that call yet: that pair is what identifies the
/// row as "the question this session hangs on", so the card can be rebuilt when
/// the session is reopened instead of leaving a spinner with nothing to answer.
pub fn parked_ask(msgs: &[RenderMsg]) -> Option<PendingAsk> {
    for m in msgs.iter().rev() {
        for t in m.tools.iter().rev() {
            if t.name != "ask" || t.out.is_some() {
                continue;
            }
            let v: Value = serde_json::from_str(&t.args).unwrap_or_default();
            let text = |k: &str| {
                v.get(k)
                    .and_then(|s| s.as_str())
                    .unwrap_or_default()
                    .to_string()
            };
            let options = v
                .get("options")
                .and_then(|o| o.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|s| s.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            return Some(PendingAsk {
                call_id: t.call_id.clone(),
                question: text("question"),
                options,
                draft: String::new(),
            });
        }
    }
    None
}

/// One row of the Subagents panel: what disk says about a child, and whether
/// the daemon has a turn in flight for it RIGHT NOW. The split is the store's
/// (`SubagentInfo` is read off `sessions` + its KV markers); only a process
/// holding a live `Daemon` can say `running`, so that half arrives here.
#[derive(Debug, Clone)]
pub struct SubagentEntry {
    pub info: harness_core::store::SubagentInfo,
    pub running: bool,
}

impl SubagentEntry {
    /// One word for where the child is, in the colour that word earns. A live
    /// turn outranks the recorded end: a child answering now has not ended,
    /// whatever a previous spawner's deadline wrote about it.
    ///
    /// `stopped` with nothing recorded is its own case and the honest one —
    /// the spawner died before it could say how the child ended, so nobody
    /// knows whether it finished. The panel says so instead of inventing a
    /// status; the transcript opened by clicking the row is the evidence.
    pub fn state(&self) -> (&'static str, egui::Color32) {
        if self.running {
            return ("running", egui::Color32::from_rgb(74, 158, 255));
        }
        match self.info.ended.as_deref() {
            Some("ok") => ("answered", egui::Color32::from_rgb(94, 168, 122)),
            Some("error") => ("error", egui::Color32::from_rgb(248, 81, 73)),
            Some("timeout") => ("timed out", egui::Color32::from_rgb(210, 153, 34)),
            Some("capped") => ("out of turns", egui::Color32::from_rgb(210, 153, 34)),
            Some("cancelled") => ("cancelled", egui::Color32::from_rgb(150, 150, 150)),
            Some(_) => ("stopped", egui::Color32::from_rgb(150, 150, 150)),
            None => ("no end recorded", egui::Color32::from_rgb(150, 150, 150)),
        }
    }

    /// The row's second line: when it was spawned and how far it got. Tokens
    /// rather than turns alone, because the number that makes a delegation
    /// look expensive is the one that was spent.
    pub fn caption(&self) -> String {
        let spent = &self.info.usage;
        format!(
            "{} · {} answer(s) · {} in / {} out",
            self.info
                .created_at
                .with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M"),
            self.info.turns,
            spent.input_tokens,
            spent.output_tokens
        )
    }
}

/// A child session read inside the parent's window. It carries a whole
/// `Active`, not a copy of a few fields: the child's events stream on the
/// CHILD's session id, and folding them through the same `Active::apply` a
/// real session uses is what keeps a subagent's transcript from being a second
/// chat that drifts the first time an event type is added. Commands it emits
/// are dropped — the side panels, the git chip and the re-read after a fold
/// belong to the session the person is actually in.
pub struct SubagentTab {
    pub chat: Active,
    /// The agent type, for the tab label (the session title already carries it
    /// too, but the title is the assignment text and gets ellipsized).
    pub agent: String,
}

/// A parked `ask` question awaiting the user's answer in the chat.
#[derive(Debug)]
pub struct PendingAsk {
    pub call_id: String,
    pub question: String,
    pub options: Vec<String>,
    /// Free-text draft in the card's input.
    pub draft: String,
}

pub(super) fn shorten(s: &str, max: usize) -> String {
    // byte-length prefilter: a string whose BYTE length is under the cap
    // cannot be over it in graphemes either (a cluster is at least one byte),
    // so the wide blobs (tool output, thinking) never walk at all — this ran
    // over every tool-args blob every frame. Past the prefilter the walk is by
    // grapheme clusters: a `chars` cut is valid UTF-8 yet can split a family
    // emoji or a base+combining-mark pair, and the orphan mark then composes
    // with the ellipsis that follows it.
    if s.len() <= max {
        return s.to_string();
    }
    ellipsize(s, max)
}

/// Path shortened from the FRONT: the tail is the part that identifies the
/// project/worktree, the drive + user prefix is boilerplate.
#[cfg(test)]
use harness_core::text::take_graphemes_tail;

#[cfg(test)]
pub(super) fn tail_path(s: &str, max: usize) -> String {
    // the `…` eats one slot of the width, and the cut is a grapheme boundary:
    // text that opens mid-cluster starts with a mark with no base to sit on
    if take_graphemes_tail(s, max).1 {
        format!("…{}", take_graphemes_tail(s, max.saturating_sub(1)).0)
    } else {
        s.to_string()
    }
}
