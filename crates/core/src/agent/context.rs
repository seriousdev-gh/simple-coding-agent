//! What the model is sent, and what that costs.
//!
//! The budget here is not a display number: every fold decision in `compact`
//! budgets against the same measurement the request is built with, so the window
//! the header shows is the window the next turn really has. The floor constants
//! live with it for the same reason — a window below them cannot hold a system
//! prompt and an answer, and a number that small in a saved entry means the form,
//! not the model.

use super::*;

/// Below this a "context window" cannot hold the system prompt plus one tool
/// result, so such a number means "unknown", not "tiny model".
pub const MIN_USABLE_WINDOW: u64 = 4_096;

/// What the next model request would carry, against which window, and where the
/// automatic fold triggers. Built by [`AgentConfig::budget`] and published as
/// `AgentEvent::ContextBudget`, so the header bar and the compaction trigger
/// read the same numbers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContextBudget {
    pub est_tokens: u64,
    pub window: u64,
    pub threshold: u64,
}

impl ContextBudget {
    /// Fraction of the window in use (0.0..=1.0).
    pub fn fill(&self) -> f32 {
        if self.window == 0 {
            0.0
        } else {
            (self.est_tokens as f32 / self.window as f32).clamp(0.0, 1.0)
        }
    }

    /// Where the fold happens on the same scale; 1.0 means "never, no window
    /// is known", which the UI shows as a bar without a tick.
    pub fn threshold_pos(&self) -> f32 {
        if self.window == 0 {
            1.0
        } else {
            (self.threshold as f32 / self.window as f32).clamp(0.0, 1.0)
        }
    }

    /// Past the trigger: the loop would fold before sending.
    pub fn over(&self) -> bool {
        self.est_tokens > self.threshold
    }
}

/// Build the model-facing context: system prompt; when a compaction exists,
/// the summary marker first, then the retained tail it refers to (kept
/// messages live *before* the marker in history), then everything appended
/// after the marker. Without a compaction, replay the whole history.
pub fn build_context(
    store: &Store,
    session: &Session,
    system_prompt: &str,
) -> Result<Vec<Message>> {
    // The MODEL's view of the history, not the window's: the break notes this
    // session collected are dropped here, while the chat reads `list_messages`
    // and shows every one of them. A note is written for the person who has to
    // decide what to do next; handing it to the model taxed every later turn of
    // a long session with an accident that had already been paid for.
    //
    // Read windowed (`list_window_model_messages`): below the newest fold's
    // floor there is nothing `fold_window` would keep, so this returns the same
    // rows as loading the session whole — one indexed range instead of every
    // megabyte the conversation ever grew.
    let all = store.list_window_model_messages(session.id)?;
    let mut out = vec![Message {
        id: Uuid::nil(),
        session_id: session.id,
        role: Role::System,
        blocks: vec![ContentBlock::Text {
            text: system_prompt.to_string(),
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
    }];
    // The same rows the chat draws: summary, the turns the fold kept, what came
    // after. One rule for both readers, in `compact::fold_window`.
    out.extend(compact::fold_window(all));
    Ok(out)
}

/// Rough token estimate for what no engine has counted yet: **UTF-8 bytes at
/// 2.5 bytes per token**. The unit is the point — `str::len()` is already bytes,
/// and a Cyrillic char is two of them while tokenizing at about one, so counting
/// chars halves a Russian history (and a CJK one by three).
///
/// The rate is measured, not a convention. Comparing the engine's own
/// `usage.input_tokens` with this harness's previous `bytes/4` over 522 answered
/// requests gives a median ratio of **1.54** (p25 1.42, p75 2.20), and the window
/// a provider refused on 2026-11-29 — `400 request exceeds the context window:
/// prompt (262881)` — held 676 461 bytes in 261 533 tokens: **2.59 bytes per
/// token**. Includes thinking, which is replayed into later prompts
/// (`reasoning_content`). Pictures are deliberately NOT in that rate: a base64
/// blob says how well a file was compressed, not what the vision encoder read,
/// so they are priced by their pixels in [`image_tokens`] instead.
///
/// A local count is the fallback, not the rule: [`context_tokens`] stands on the
/// number the engine itself reported and uses this only for what arrived since.
pub fn estimate_tokens(messages: &[Message]) -> u64 {
    messages
        .iter()
        .map(|m| {
            let bytes = row_bytes(m);
            let pictures = m
                .blocks
                .iter()
                .filter_map(|b| match b {
                    ContentBlock::Image { data_base64, .. } => Some(image_tokens(data_base64)),
                    _ => None,
                })
                .sum::<u64>();
            (bytes * 2 / 5 + 4) as u64 + pictures
        })
        .sum::<u64>()
}

/// What one vision token covers: a 28x28 patch of pixels. Anthropic bills
/// `(w*h)/750` per picture and says outright that this is 28 px patches; a
/// Qwen2-VL-style backend (14 px patches merged 2x2, which is what vLLM serves here) lands on the same 784 px grid. OpenAI's 32 px patches x
/// 1.2 come out ~10 % cheaper, so pricing on this grid never undercounts a
/// reader this harness talks to. Reference: oh-my-pi prices pictures the same
/// way per wire in `packages/catalog/src/compat/image-tokenization.ts`, and its
/// local counter and remote fit probe share one function for the same reason.
const PATCH_PX: u32 = 28;

/// The most one picture is ever charged: Claude's visual-token budget for a
/// single image (oh-my-pi's `anthropic-patch` fallback rule names 4784). A
/// fitted picture cannot reach it — 1568x1568 is 3136 patches — so the cap
/// binds only for a header this build cannot read, which is charged the worst
/// case rather than a guess.
pub const IMAGE_MAX_TOKENS: u64 = 4_784;

/// Input tokens one image block costs the reader: pixels divided into patches.
///
/// The byte rate it replaced priced a picture like text, which is a category
/// error — and a large one, because a PNG of a screen is the most expensive
/// possible way to say "these pixels". Measured in the author's session on
/// 2026-12-04: a pasted 554x483 photo filled the bar from 25k to 180k tokens,
/// and the first usage report from the provider said the turn had really cost
/// ~355 of them, so the bar fell back to 40k mid-answer. Folding decisions and
/// the pre-send floor both read this function, so both were acting on that
/// 400x error.
fn image_tokens(data_base64: &str) -> u64 {
    let Some((w, h)) = crate::image_fit::pixel_dims(data_base64) else {
        return IMAGE_MAX_TOKENS;
    };
    let patches = u64::from(w.div_ceil(PATCH_PX)) * u64::from(h.div_ceil(PATCH_PX));
    patches.clamp(1, IMAGE_MAX_TOKENS)
}

/// Bytes of one row the engine will be charged for reading again: text, replayed
/// thinking, the note beside a resampled picture, and the JSON of every tool call
/// it makes. The pixels themselves contribute nothing here and are priced by
/// [`image_tokens`].
fn row_bytes(m: &Message) -> usize {
    let mut n = m.text().len();
    for b in &m.blocks {
        match b {
            ContentBlock::Thinking { text } => n += text.len(),
            ContentBlock::Image { note, .. } => n += note.as_deref().map_or(0, str::len),
            _ => {}
        }
    }
    for c in m.tool_calls() {
        n += c.name.len() + c.arguments.to_string().len();
    }
    n
}

/// The tool schemas ride on every request and the engine charges them, yet they
/// are not messages, so nothing else here counts them. Only needed while nothing
/// has answered: an anchored estimate already contains them, because the provider
/// billed them into the number it reported.
pub fn schema_tokens(specs: &[crate::provider::ToolSpec]) -> u64 {
    specs
        .iter()
        .map(|t| t.name.len() + t.description.len() + t.parameters.to_string().len())
        .sum::<usize>() as u64
        * 2
        / 5
}

/// What the next request will cost, as the engine counts it.
///
/// Every model call answers with `usage.input_tokens` — the provider's own count
/// of the prompt it read, including the two things no local count can see: the
/// chat template around each row and the tool schemas. That number is stored on
/// the assistant row it describes, so the estimate stands on it and counts
/// locally only the rows that came AFTER it (oh-my-pi does the same in
/// `estimateTranscriptTokens` + `findTranscriptUsageAnchor, including the warning
/// that a caller adding non-message tokens must know which of the two shapes it
/// holds — hence [`ContextEstimate::anchored`]).
///
/// A fold invalidates every report made before it: its summary row reports the
/// SUMMARIZATION prompt, not this conversation, and the history the report
/// counted has been replaced. So the anchor is searched only among the rows the
/// engine saw AFTER the fold — and a fold keeps rows of the old history in the
/// window, which is the difference this function used to miss. With no anchor
/// left the number is the local sum plus `tools_tokens`.
pub fn context_tokens(context: &[Message], tools_tokens: u64) -> ContextEstimate {
    // The window a fold leaves behind is [summary, the rows it KEPT, what came
    // after], and the kept rows sit AFTER the marker in that slice while their
    // usage report counted the prompt as it was BEFORE the fold. Observed
    // 2026-11-30: a session folded at 20:41 answered the next hour at ~66k; a
    // restart inside that window re-opened it and the bar re-anchored on the
    // newest kept row's report — 215 858 tokens of a 262 144 window, 82% and
    // yellow, beside a `compact` that righteously answered "nothing to fold".
    // A row may anchor only if it was sent after the marker, which `seq` states
    // exactly: the same discriminator `compact::fold_window` used to choose the
    // kept rows, read here in the other direction.
    let sent_after_fold = context
        .iter()
        .rposition(|m| m.is_compaction)
        .map_or(i64::MIN, |i| context[i].seq + 1);
    for (i, m) in context.iter().enumerate().rev() {
        if m.is_compaction {
            break;
        }
        if m.seq < sent_after_fold {
            // Kept by the fold: its number describes a prompt that no longer exists.
            continue;
        }
        if let Some(u) = &m.usage
            && u.input_tokens > 0
        {
            return ContextEstimate {
                // `input_tokens` is the prompt BEFORE this answer and
                // `output_tokens` the answer itself: together they cover this
                // row, so only what follows it is counted locally.
                tokens: u.input_tokens + u.output_tokens + estimate_tokens(&context[i + 1..]),
                anchored: true,
            };
        }
    }
    ContextEstimate {
        tokens: estimate_tokens(context) + tools_tokens,
        anchored: false,
    }
}

/// A budget and whether the engine's own number produced it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContextEstimate {
    pub tokens: u64,
    /// False while nothing has answered yet — a fresh session, or the first call
    /// after a fold, whose marker invalidated every report before it.
    pub anchored: bool,
}

/// The smallest answer worth sending a request for. A prompt that leaves less
/// than this has nowhere to answer: the engine refuses the request outright
/// (`leaves no room to answer in the context`), which discards the whole turn —
/// nothing is persisted, and the history ends on the user's own message.
pub const MIN_ANSWER_TOKENS: u64 = 4096;

/// How many times a turn may fold the history because the prompt did not fit,
/// before it says so instead of folding on and on. Bounded because a window the
/// harness cannot measure can be refused again after every fold.
pub(super) const MAX_FIT_FOLDS: u32 = 3;

/// One line, at most `n` chars, for a provider sentence that has to fit in a
/// chat row without replacing it.
pub(super) fn shorten(s: &str, n: usize) -> String {
    let one = s.replace('\n', " ");
    if one.chars().count() <= n {
        return one;
    }
    let mut out: String = one.chars().take(n.saturating_sub(1)).collect();
    out.push('…');
    out
}
