//! The text the spawner reads back: one block per child, in request order.
//!
//! Blocks are numbered and the order is the CALLER'S order, so an agent that
//! wrote "item 2 is the parser" can still say which child it meant after the
//! batch finished out of sequence. Usage is printed because a delegated turn costs
//! the same money as a turn in this window, and the person reading the report is
//! the one paying it.

use super::*;

/// One line of a child's title: its first words, bounded, on one line.
pub(super) fn brief(text: &str, max: usize) -> String {
    let one = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let cut = one
        .char_indices()
        .nth(max)
        .map(|(i, _)| i)
        .unwrap_or(one.len());
    if cut < one.len() {
        format!("{}…", &one[..cut])
    } else {
        one
    }
}

pub(super) fn tokens(u: &Usage) -> String {
    format!("{} in / {} out", u.input_tokens, u.output_tokens)
}

/// The report as the spawner sees it: one header line with the statuses (so a
/// partial success cannot be read as a full one), then each child's own words
/// with the id its transcript lives under.
pub(super) fn render_report(outcomes: &[ChildOutcome]) -> String {
    let mut out = String::new();
    let head: Vec<String> = outcomes
        .iter()
        .map(|o| format!("{} {}", o.agent, o.status))
        .collect();
    out.push_str(&format!(
        "{} subagent(s): {}.\nEach transcript is a session: open it by id to read what it \
         really did.\n\n",
        outcomes.len(),
        head.join("; ")
    ));
    for o in outcomes {
        out.push_str(&format!(
            "## {} — {} (session {}, {} iterations, {})\n",
            o.agent,
            o.status,
            o.session_id,
            o.iterations,
            tokens(&o.usage)
        ));
        if !o.note.is_empty() && o.status != "ok" {
            out.push_str(&format!("note: {}\n", o.note));
        }
        if o.text.trim().is_empty() {
            out.push_str("(no report text)\n");
        } else {
            out.push_str(o.text.trim());
            out.push('\n');
        }
        out.push('\n');
    }
    out
}
