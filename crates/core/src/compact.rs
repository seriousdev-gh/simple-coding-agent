use anyhow::Result;
use chrono::Utc;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::agent::{AgentConfig, estimate_tokens};
use crate::provider::{ChatRequest, ProviderClient};
use crate::store::Store;
use crate::types::*;

/// The deterministic fold: a summary built by extraction, with no model call.
pub mod digest;

/// Floor of the recent-context budget kept verbatim after compaction
/// (tokens). The budget itself scales with the model's window (see
/// [`keep_recent_tokens`]); this is what a window too small for a third of
/// itself falls back to — the fixed budget oh-my-pi's keepRecentTokens uses.
const KEEP_RECENT_TOKENS_FLOOR: u64 = 20_000;

/// The verbatim recent-context budget for a fold against a model window: a
/// third of the window, never less than the floor. The retained tail is what
/// the next turns still see word for word; with a fixed budget a large window
/// kept a small slice of itself verbatim and folded away context it could
/// carry, leaving the summary as the only copy of the recent past (the
/// author's loss: a spec paragraph survived compaction in the database and
/// nowhere in the prompt).
pub fn keep_recent_tokens(window: u64) -> u64 {
    (window / 3).max(KEEP_RECENT_TOKENS_FLOOR)
}
/// Minimum number of newest messages kept verbatim regardless of budget.
const KEEP_TAIL_MIN: usize = 4;

const SUMMARY_SYSTEM: &str = "You are a context-compaction engine. You are NOT in \
the main conversation; you never call tools. Summarize the conversation excerpt \
provided by the user so a coding agent can continue the task seamlessly. Preserve: \
the user's goal and constraints; decisions made and why; file paths touched and \
what changed in each; the files that were READ or examined but not changed, each \
with a one-line note of what it holds and its current state, so the agent does not \
re-read them; pending work and the immediate next step; any identifiers, \
signatures, error messages, or commands that must be reproduced exactly. Drop \
pleasantries and tool noise. Output plain structured markdown, no preamble.";
/// Hard ceiling on one generated summary, mirroring oh-my-pi's
/// `MAX_SUMMARY_TOKENS` (`packages/agent/src/compaction/compaction.ts:227`),
/// which is set equal to its `DEFAULT_RESERVE_TOKENS` (16 384): beyond that the
/// model copies the conversation instead of compressing it, and output tokens
/// are the slowest, most expensive class. Capping absolutely keeps the
/// compression ratio improving as the window grows.
const SUMMARY_TOKEN_CAP: u64 = 16_384;
/// Floor for the same budget. The summary has a fixed skeleton to fill (goal,
/// constraints, decisions, files touched, next step); below ~1k tokens it gets
/// cut mid-section, which is exactly how a fold loses the work in progress.
const SUMMARY_TOKEN_MIN: u64 = 1_024;

/// Output budget for the summary request: 80% of the tokens the compaction
/// trigger reserves for the reply, clamped into `[MIN, CAP]` — oh-my-pi's
/// `Math.min(Math.floor(0.8 * reserveTokens), MAX_SUMMARY_TOKENS)`.
///
/// Derived instead of fixed because the code asked for a flat 2048 whatever the
/// model was: a 1M-token window earned the same 2k summary as a 32k one, while
/// a window so small that its whole reserve is 2k was promised more output than
/// the reserve it borrows from.
pub fn summary_token_budget(reserve_tokens: u64) -> u64 {
    (reserve_tokens * 4 / 5).clamp(SUMMARY_TOKEN_MIN, SUMMARY_TOKEN_CAP)
}
/// What the summarizer is shown: the rows being folded, in order, as `ROLE: text`
/// lines with tool calls named and each text capped.
///
/// Break notes are NOT in it, and that is the point of the function existing:
/// they are `Role::User` rows the model never sees (`Store::list_model_messages`
/// drops them), and a summarizer handed `USER: [harness note] The turn stopped
/// here… Re-read the state on disk` is handed an order attributed to the person.
/// That is the channel by which a harness note comes back to a model as a prompt
/// injection. The excerpt is built from what the model is
/// shown, so the two cannot disagree about what this session said.
fn excerpt_of(rows: &[Message]) -> String {
    let mut out = String::new();
    for m in rows.iter().filter(|m| m.break_kind != BreakKind::Note) {
        let head = match m.role {
            Role::User => "USER",
            Role::Assistant => "ASSISTANT",
            Role::Tool => "TOOL_RESULT",
            Role::System => "SYSTEM",
        };
        for c in m.tool_calls() {
            out.push_str(&format!(
                "{head} [tool_call {name} {args}]\n",
                name = c.name,
                args = trim(&c.arguments.to_string(), 400)
            ));
        }
        let text = m.text();
        if !text.is_empty() {
            out.push_str(&format!("{head}: {}\n", trim(&text, 4000)));
        }
    }
    tail_chars(&out, 200_000)
}

/// Which producer writes the summary a fold leaves behind — `settings.fold_algo`.
///
/// Read inside [`compact`] rather than passed in, so the automatic pass in the
/// turn loop and the manual one in the daemon cannot fold the same session two
/// different ways, and so the choice is one row a person can change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FoldAlgo {
    /// A model rewrites the folded half as prose: it keeps the goal and the
    /// reasons, and it costs a request.
    #[default]
    Llm,
    /// [`digest`]: facts extracted from the rows, no model call at all.
    Digest,
}

impl FoldAlgo {
    /// The `settings` key, next to `edit_mode`.
    pub const SETTING: &'static str = "fold_algo";

    /// Unknown or absent means the default: a setting nobody has chosen yet is
    /// not a vote for the newer algorithm.
    pub fn from_store(store: &Store) -> Self {
        match store.setting(Self::SETTING).ok().flatten().as_deref() {
            Some("digest") => Self::Digest,
            _ => Self::Llm,
        }
    }

    /// The stored spelling, and what the marker's header calls the fold.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Llm => "llm",
            Self::Digest => "digest",
        }
    }
}

impl std::fmt::Display for FoldAlgo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Summarize everything except the newest messages that fit the recent-context
/// budget into one marker message. Returns the number of messages folded.
///
/// The cut, the marker and the retained tail are the same for both algorithms —
/// only the text between the header and the tail differs. Everything a fold
/// promises about the history (`fold_window`, `first_kept_seq`, what the chat
/// draws) therefore holds whichever algorithm wrote it.
pub async fn compact(
    store: &Store,
    client: &ProviderClient,
    session: &mut Session,
    cfg: &AgentConfig,
    _system_prompt: &str,
    _events: &mpsc::UnboundedSender<BusEvent>,
    cancel: &CancellationToken,
) -> Result<usize> {
    let all = store.list_messages(session.id)?;
    // Old boundary: previous compaction message folds into the new summary.
    let start = all.iter().rposition(|m| m.is_compaction).unwrap_or(0);
    let window = &all[start..];
    let keep = keep_recent_tokens(cfg.effective_window(store.model_context_window(session)));
    let Some(fold) = fold_boundary(window, keep) else {
        return Ok(0);
    };
    let to_summarize = &window[..fold];
    // The marker this fold continues, when there is one: its row carries the
    // state the next digest merges into.
    let prev = all[start].is_compaction.then_some(&all[start]);

    let algo = FoldAlgo::from_store(store);
    let (summary, state, usage) = match algo {
        FoldAlgo::Digest => {
            let carried = prev
                .and_then(|m| store.compact_state(m.id).ok().flatten())
                .as_deref()
                .and_then(digest::DigestState::from_json);
            // The working copy's own commits, however their messages were
            // written. A repository that will not answer is no reason to skip
            // the fold: the transcript's commands are still read.
            let git_commits = match session.baseline_commit.as_deref() {
                Some(base) => crate::git::since(&session.cwd, base, 64)
                    .await
                    .unwrap_or_default()
                    .iter()
                    .map(|c| format!("{}: {}", c.short, c.subject))
                    .collect::<Vec<_>>(),
                None => Vec::new(),
            };
            let built = digest::DigestState::build(
                to_summarize,
                carried.as_ref(),
                &session.cwd,
                &git_commits,
            );
            // An empty digest is not a fold: the marker would replace the
            // history with nothing and the caller would report a success. The
            // STATE is what is checked, not the text — a digest always ends with
            // the line that points at `recall`, and that line alone must not
            // pass for a summary.
            anyhow::ensure!(!built.is_empty(), "the digest found nothing to summarize");
            let text = built.render();
            (text, Some(built.to_json()), Usage::default())
        }
        FoldAlgo::Llm => {
            let (text, usage) =
                model_summary(store, client, session, cfg, to_summarize, cancel).await?;
            (text, None, usage)
        }
    };

    let folded_tokens = estimate_tokens(to_summarize);
    let first_kept_seq = window.get(fold).map(|m| m.seq);
    let summary_msg = Message {
        id: Uuid::new_v4(),
        session_id: session.id,
        role: Role::User,
        blocks: vec![ContentBlock::Text {
            text: format!(
                "[Context compaction — {fold} earlier messages summarized; ~{folded_tokens} tokens \
                 folded · {algo}]\n\n{summary}"
            ),
        }],
        tool_call_id: None,
        created_at: Utc::now(),
        usage: None,
        is_compaction: true,
        steering: false,
        truncated: false,
        seq: 0,
        first_kept_seq,
        break_kind: BreakKind::None,
    };
    store.append_message(&summary_msg)?;
    // The digest's state rides on the marker row it describes, so a rewind that
    // deletes the marker deletes the state with it.
    if let Some(state) = state {
        store.set_compact_state(summary_msg.id, &state)?;
    }
    session.total_usage.add(&usage);
    // The turn this fold belongs to may have moved the session since;
    // the summary step owns its usage, nothing else on the row.
    store.add_usage(session.id, &session.total_usage)?;
    Ok(fold)
}

/// The LLM producer: the folded rows as an excerpt, the model's answer as the
/// summary. Everything here is the request the setting `llm` has always made;
/// only the digest branch above is new.
async fn model_summary(
    store: &Store,
    client: &ProviderClient,
    session: &Session,
    cfg: &AgentConfig,
    to_summarize: &[Message],
    cancel: &CancellationToken,
) -> Result<(String, Usage)> {
    // Serialize the excerpt cheaply; cap size so the summarizer itself fits.
    let excerpt = excerpt_of(to_summarize);

    // The summary's own output budget, derived from the same reserve policy
    // that produced the trigger (see [`summary_token_budget`]).
    let ctx_window = cfg.effective_window(store.model_context_window(session));
    let reserve = ctx_window.saturating_sub(cfg.compact_threshold(ctx_window));
    let summary_tokens = summary_token_budget(reserve);

    let req = ChatRequest {
        model: session.model.clone(),
        messages: vec![
            Message {
                id: Uuid::nil(),
                session_id: session.id,
                role: Role::System,
                blocks: vec![ContentBlock::Text {
                    text: SUMMARY_SYSTEM.to_string(),
                }],
                tool_call_id: None,
                created_at: Utc::now(),
                usage: None,
                is_compaction: false,
                steering: false,
                truncated: false,
                seq: 0,
                first_kept_seq: None,
                break_kind: BreakKind::None,
            },
            Message {
                id: Uuid::nil(),
                session_id: session.id,
                role: Role::User,
                blocks: vec![ContentBlock::Text { text: excerpt }],
                tool_call_id: None,
                created_at: Utc::now(),
                usage: None,
                is_compaction: false,
                steering: false,
                truncated: false,
                seq: 0,
                first_kept_seq: None,
                break_kind: BreakKind::None,
            },
        ],
        tools: Vec::new(),
        temperature: Some(0.1),
        max_tokens: Some(summary_tokens as u32),
        extra: None,
    };
    let (tx, _rx) = mpsc::unbounded_channel();
    // Cancellable end to end: `stream_chat` only watches `cancel` while SSE
    // bytes arrive, so an endpoint that accepted the request and never
    // answered would park an interrupted pass until the client's 600 s
    // timeout. Abandoning the future closes the connection, and nothing has
    // been persisted at this point — the history survives either way.
    let outcome = tokio::select! {
        r = client.stream_chat(&req, &tx, cancel) => r?,
        _ = cancel.cancelled() => anyhow::bail!("compaction interrupted before persist"),
    };
    // An interrupted summary arrives as Ok with a truncated body; persisting
    // it would replace the originals with a half summary (the caller keeps
    // the full history when we bail instead).
    if cancel.is_cancelled() {
        anyhow::bail!("compaction interrupted before persist");
    }
    let summary = outcome
        .blocks
        .iter()
        .filter_map(|b| b.text())
        .collect::<Vec<_>>()
        .join("");
    if summary.trim().is_empty() {
        anyhow::bail!("model returned empty summary");
    }
    Ok((summary, outcome.usage))
}

/// Index into `window` where the verbatim tail starts: the newest suffix
/// fitting `keep` tokens (at least KEEP_TAIL_MIN messages, never the whole
/// window), backed up so the tail does not start on a Tool message.
/// `None` means compaction cannot help this window.
///
/// A tail starting on Tool leaves a dangling `tool_call_id`: the matching
/// assistant tool_calls live in the summary, and strict OpenAI-compatible
/// servers reject the rebuilt history — every later send in the session
/// fails because the compaction marker is already committed.
fn fold_boundary(window: &[Message], keep: u64) -> Option<usize> {
    if window.len() <= KEEP_TAIL_MIN + 1 {
        return None;
    }
    let mut fold = window.len();
    let mut acc = 0u64;
    while fold > KEEP_TAIL_MIN.max(1) {
        let next = estimate_tokens(&window[fold - 1..fold]);
        if acc + next > keep && fold < window.len() {
            break;
        }
        acc += next;
        fold -= 1;
    }
    if fold >= window.len() {
        return None;
    }
    while fold > 1 && matches!(window[fold].role, Role::Tool) {
        fold -= 1;
    }
    Some(fold)
}
/// What a fold leaves in play - and the one rule for both readers of it: the
/// chat draws this window, and `agent::build_context` sends the same rows to the
/// model, so the two cannot disagree about what the conversation still is.
///
/// The window is the newest summary marker, the verbatim turns that marker
/// stands for, and everything appended after it. Those turns are why this is a
/// function and not a slice: a fold APPENDS its summary, so what it kept lives
/// BEFORE the marker in history. Cutting at the marker (what this used to do)
/// dropped them - the prompt lost recent turns of the very conversation its
/// summary described, and the chat, right after a fold, showed the summary plus
/// the one message just sent, as though the history had been deleted. The
/// requirement, stated by the author: after a fold the chat shows the whole
/// history from the cut-off onward, the message just sent included.
///
/// What the fold folded away is gone from this window and stays only in the
/// database (`dump`, a rewind and the model's own estimate still address it).
pub fn fold_window(msgs: Vec<Message>) -> Vec<Message> {
    let Some(i) = msgs.iter().rposition(|m| m.is_compaction) else {
        return msgs;
    };
    let marker = &msgs[i];
    let mut out = vec![marker.clone()];
    if let Some(first_kept) = marker.first_kept_seq {
        out.extend(
            msgs.iter()
                .filter(|m| !m.is_compaction && m.seq >= first_kept && m.seq < marker.seq)
                .cloned(),
        );
    }
    out.extend(msgs[i + 1..].iter().cloned());
    out
}

fn trim(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let end = s
        .char_indices()
        .take_while(|(i, _)| *i < max)
        .last()
        .map(|(i, c)| i + c.len_utf8())
        .unwrap_or(max);
    format!("{}…[trimmed]", &s[..end])
}

fn tail_chars(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let start = s
        .char_indices()
        .rev()
        .take_while(|(i, _)| s.len() - i <= max)
        .last()
        .map(|(i, _)| i)
        .unwrap_or(0);
    s[start..].to_string()
}

#[cfg(test)]
mod tests;
