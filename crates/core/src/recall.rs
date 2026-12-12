//! Getting back into the half of a session a fold took out of the context.
//!
//! A fold appends its summary and leaves the rows it folded in the database, so
//! nothing is lost — but a model cannot read the database. This is the reader:
//! the session's own rows, indexed by the `seq` a digest's `(#N)` refs use, so
//! `* edit "src/auth.rs" (#142)` in a summary and `#142` in a recall call are
//! the same number.
//!
//! Ranking is BM25 over the session's own text: a rare term counts for more than
//! a common one, which is what makes "token refresh" find the turn that
//! discussed it instead of the twenty that mention tokens. Tool RESULT bodies
//! are searchable and expandable here even though a digest never carries them —
//! this is the one place their text is still reachable.

use std::collections::HashMap;

use regex::Regex;

use crate::types::{BreakKind, ContentBlock, Message, Role};

/// Results per page. Small on purpose: a page read twice is worse than two
/// pages asked for.
pub const PER_PAGE: usize = 5;
/// One entry's text in a search hit, in characters.
const SNIPPET_CHARS: usize = 700;
/// One expanded entry, in characters — the budget a single row may take.
const ENTRY_CHARS: usize = 12_000;
/// The whole answer, in characters.
pub const MAX_ANSWER: usize = 24_000;
/// BM25's term saturation and length normalization.
const K1: f64 = 1.2;
const B: f64 = 0.75;

/// A tool call a row made.
#[derive(Debug, Clone)]
pub struct Call {
    /// The id its result row answers with.
    pub id: String,
    pub name: String,
    pub args: serde_json::Value,
}

impl Call {
    /// Every argument the call carries, as `key=value`.
    ///
    /// This is the one place the whole call is shown: the digest prints a single
    /// argument per tool (`read`'s path, `grep`'s pattern) to stay small, and
    /// the ref is how the rest is read back — so an entry asked for by number
    /// answers with all of it, `read`'s offset and limit included. A call whose
    /// arguments are a whole file is clipped, and says so.
    pub fn args_line(&self) -> String {
        const CAP: usize = 400;
        let Some(obj) = self.args.as_object() else {
            return String::new();
        };
        let mut out = String::new();
        for (key, value) in obj {
            let rendered = match value {
                serde_json::Value::String(s) => format!("\"{s}\""),
                other => other.to_string(),
            };
            out.push(' ');
            out.push_str(key);
            out.push('=');
            out.push_str(&clip(&rendered.replace('\n', " "), 200));
        }
        if out.chars().count() > CAP {
            return format!(" {}…[arguments clipped]", clip(&out, CAP));
        }
        out
    }
}

/// One searchable row of a session.
#[derive(Debug, Clone)]
pub struct Entry {
    pub seq: i64,
    pub role: Role,
    /// What it says plus what it called: the text a search reads.
    pub text: String,
    pub calls: Vec<Call>,
    /// A `[harness note]` row — one the model never sees.
    pub note: bool,
    /// An answer cut short by Interrupt.
    pub interrupted: bool,
}

/// A session's rows, indexed once per search.
#[derive(Debug, Clone, Default)]
pub struct Index {
    entries: Vec<Entry>,
    /// Tool results by the call id they answer.
    results: HashMap<String, (i64, String)>,
    avg_len: f64,
    doc_len: Vec<usize>,
    /// How many rows carry each word: a word in every row says nothing.
    df: HashMap<String, usize>,
}

impl Index {
    /// Index every row but the fold markers: a summary of a summary is not a
    /// fact, and the digest that carries it is already in the context.
    pub fn build(rows: &[Message]) -> Index {
        let mut idx = Index::default();
        let mut lens = Vec::new();
        for m in rows {
            if m.is_compaction {
                continue;
            }
            if m.role == Role::Tool
                && let Some(id) = &m.tool_call_id
            {
                idx.results.insert(id.clone(), (m.seq, m.text()));
            }
            let calls: Vec<Call> = m
                .blocks
                .iter()
                .filter_map(|b| match b {
                    ContentBlock::ToolCall { call } => Some(Call {
                        id: call.id.clone(),
                        name: call.name.clone(),
                        args: call.arguments.clone(),
                    }),
                    // An image is not text; it is a row a search can still find.
                    _ => None,
                })
                .collect();
            let text = row_text(m);
            lens.push(text.split(|c: char| !c.is_alphanumeric()).count());
            let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
            for word in tokenize(&text) {
                if seen.insert(word.to_string()) {
                    *idx.df.entry(word.to_string()).or_default() += 1;
                }
            }
            idx.entries.push(Entry {
                seq: m.seq,
                role: m.role,
                text,
                calls,
                note: m.break_kind == BreakKind::Note,
                interrupted: m.break_kind == BreakKind::Interrupted,
            });
        }
        idx.avg_len = if lens.is_empty() {
            0.0
        } else {
            lens.iter().sum::<usize>() as f64 / lens.len() as f64
        };
        idx.doc_len = lens;
        idx
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Ranked search. `page` is 1-based and clamped to what there is.
    pub fn search(&self, query: &str, page: usize) -> Search {
        let terms = query_terms(query);
        let empty = Search {
            hits: Vec::new(),
            total: 0,
            page: 1,
            pages: 1,
        };
        if terms.is_empty() || self.entries.is_empty() {
            return empty;
        }
        let mut scored: Vec<(f64, i64, &Entry)> = Vec::new();
        for (i, entry) in self.entries.iter().enumerate() {
            let len = self.doc_len.get(i).copied().unwrap_or(0) as f64;
            let mut score = 0.0;
            for term in &terms {
                let tf = term_frequency(&entry.text, term) as f64;
                if tf == 0.0 {
                    continue;
                }
                let df = self.df.get(term).copied().unwrap_or(1);
                let idf =
                    ((self.entries.len() as f64 - df as f64 + 0.5) / (df as f64 + 0.5) + 1.0).ln();
                let norm = K1 * (1.0 - B + B * len / self.avg_len.max(1.0));
                score += idf * (tf * (K1 + 1.0)) / (tf + norm);
            }
            if score > 0.0 {
                scored.push((score, entry.seq, entry));
            }
        }
        // Best first; equal scores keep the session's own order.
        scored.sort_by(|a, b| {
            b.0.partial_cmp(&a.0)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.1.cmp(&b.1))
        });
        let total = scored.len();
        let pages = total.div_ceil(PER_PAGE).max(1);
        let page = page.clamp(1, pages);
        let start = (page - 1) * PER_PAGE;
        Search {
            hits: scored[start..(start + PER_PAGE).min(total)]
                .iter()
                .map(|(score, _, entry)| Hit {
                    seq: entry.seq,
                    role: entry.role,
                    score: *score,
                    note: entry.note,
                    snippet: snippet(&entry.text, &terms),
                })
                .collect(),
            total,
            page,
            pages,
        }
    }

    /// The entries behind numbers, each with the tool results its own calls
    /// produced — the body a digest drops is exactly what an expansion is for.
    pub fn expand(&self, seqs: &[i64]) -> String {
        let mut out = Vec::new();
        for seq in seqs {
            match self.entries.iter().find(|e| e.seq == *seq) {
                Some(entry) => {
                    out.push(render_entry(entry, ENTRY_CHARS));
                    for call in &entry.calls {
                        if let Some((result_seq, body)) = self.results.get(&call.id) {
                            out.push(format!(
                                "  ↳ result of {} — #{result_seq}\n{}",
                                call.name,
                                clip(body, ENTRY_CHARS)
                            ));
                        }
                    }
                }
                None => out.push(format!("#{seq}: no such entry in this session")),
            }
        }
        cap(&out.join("\n\n"))
    }

    /// A stretch of the transcript in order.
    pub fn stretch(&self, from: i64, to: i64) -> String {
        let (from, to) = if from <= to { (from, to) } else { (to, from) };
        let rows: Vec<&Entry> = self
            .entries
            .iter()
            .filter(|e| e.seq >= from && e.seq <= to)
            .collect();
        if rows.is_empty() {
            return format!("#{from}..#{to}: no entries in this range");
        }
        let out: Vec<String> = rows.iter().map(|e| render_entry(e, ENTRY_CHARS)).collect();
        cap(&out.join("\n\n"))
    }

    /// The files this session wrote or edited, with the entries that touched
    /// them: "what did we actually change", after a fold took the edits out.
    pub fn touched(&self) -> String {
        let mut by_path: Vec<(String, Vec<i64>)> = Vec::new();
        for entry in &self.entries {
            for call in &entry.calls {
                if !matches!(call.name.as_str(), "edit" | "write") {
                    continue;
                }
                let Some(path) = call.args.get("path").and_then(|v| v.as_str()) else {
                    continue;
                };
                match by_path.iter_mut().find(|(p, _)| p == path) {
                    Some((_, seqs)) => seqs.push(entry.seq),
                    None => by_path.push((path.to_string(), vec![entry.seq])),
                }
            }
        }
        if by_path.is_empty() {
            return "this session edited or wrote no files".to_string();
        }
        let lines: Vec<String> = by_path
            .iter()
            .map(|(path, seqs)| {
                let refs: Vec<String> = seqs.iter().map(|s| format!("#{s}")).collect();
                format!("- {path}  ({})", refs.join(", "))
            })
            .collect();
        cap(&format!(
            "files edited or written, oldest first:\n{}",
            lines.join("\n")
        ))
    }
}

/// What a search returned.
#[derive(Debug, Clone)]
pub struct Search {
    pub hits: Vec<Hit>,
    pub total: usize,
    pub page: usize,
    pub pages: usize,
}

#[derive(Debug, Clone)]
pub struct Hit {
    pub seq: i64,
    pub role: Role,
    pub score: f64,
    pub note: bool,
    pub snippet: String,
}

impl Search {
    /// The answer as text, with the page and the way to the next one in it.
    pub fn render(&self, query: &str) -> String {
        if self.hits.is_empty() {
            return format!("nothing in this session matches {query:?}");
        }
        let mut out = format!(
            "{} match(es) for {query:?} — page {}/{}\n\n",
            self.total, self.page, self.pages
        );
        for hit in &self.hits {
            let who = match hit.role {
                Role::User => "user",
                Role::Assistant => "assistant",
                Role::Tool => "tool result",
                Role::System => "system",
            };
            let kind = if hit.note { " [note]" } else { "" };
            out.push_str(&format!("#{} {who}{kind}\n{}\n\n", hit.seq, hit.snippet));
        }
        let tail: String = if self.page < self.pages {
            format!(
                "more on the next page: recall {{\"query\": {query:?}, \"page\": {}}}",
                self.page + 1
            )
        } else {
            "end of the results; one entry in full: recall {\"entries\": [#N]}".to_string()
        };
        out.push_str(&tail);
        cap(&out)
    }
}

/// A row's searchable text: what it says and what it was asked to do.
fn row_text(m: &Message) -> String {
    let mut out = m.text();
    for block in &m.blocks {
        if let ContentBlock::ToolCall { call } = block {
            out.push('\n');
            out.push_str(&call.name);
            for key in ["path", "command", "pattern", "query"] {
                if let Some(v) = call.arguments.get(key).and_then(|v| v.as_str()) {
                    out.push(' ');
                    out.push_str(v);
                }
            }
        }
    }
    out
}

/// A term's occurrences in a row: a pattern when the query wrote one, a
/// case-insensitive substring otherwise. A pattern that does not compile is a
/// literal — a query is more often a filename than a regex.
fn term_frequency(text: &str, term: &str) -> usize {
    let hay = text.to_lowercase();
    let needle = term.to_lowercase();
    if needle.is_empty() {
        return 0;
    }
    if needle.chars().any(|c| "{}[]()|*+?^$.".contains(c))
        && let Ok(re) = Regex::new(&needle)
    {
        return re.find_iter(&hay).count();
    }
    hay.matches(&needle).count()
}

/// The query's terms: words, lowercased, with the punctuation that would only
/// make a worse pattern stripped from the ends.
fn query_terms(query: &str) -> Vec<String> {
    query
        .split_whitespace()
        .map(|w| {
            w.trim_matches(|c: char| {
                !c.is_alphanumeric() && !matches!(c, '.' | '_' | '/' | '\\' | '-')
            })
            .to_lowercase()
        })
        .filter(|w| !w.is_empty())
        .collect()
}

/// Words for BM25's length normalization: runs of letters and digits.
fn tokenize(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !c.is_alphanumeric())
}

/// One entry as a block: who said it, what it said, what it called.
fn render_entry(entry: &Entry, cap_chars: usize) -> String {
    let who = match entry.role {
        Role::User => "user",
        Role::Assistant => "assistant",
        Role::Tool => "tool result",
        Role::System => "system",
    };
    let mut kind = String::new();
    if entry.note {
        kind.push_str(" [note]");
    }
    if entry.interrupted {
        kind.push_str(" [interrupted]");
    }
    let mut out = format!(
        "#{} {who}{kind}\n{}",
        entry.seq,
        clip(&entry.text, cap_chars)
    );
    for call in &entry.calls {
        out.push('\n');
        out.push_str("  * ");
        out.push_str(&call.name);
        out.push_str(&call.args_line());
    }
    out
}

/// The window a hit shows: from the first place any term appears, enough of the
/// row around it to say what the row is without reading all of it.
fn snippet(text: &str, terms: &[String]) -> String {
    let flat: String = text
        .chars()
        .map(|c| if c.is_control() && c != '\t' { ' ' } else { c })
        .collect();
    let lower = flat.to_lowercase();
    let at = terms
        .iter()
        .filter_map(|t| lower.find(&t.to_lowercase()))
        .min()
        .unwrap_or(0);
    let chars: Vec<char> = flat.chars().collect();
    // Character offsets, not byte offsets: a hit on a Cyrillic word would
    // otherwise slice the row in the middle of a letter.
    let at_char = flat[..at].chars().count();
    let start = at_char.saturating_sub(SNIPPET_CHARS / 3);
    let end = (start + SNIPPET_CHARS).min(chars.len());
    let mut out = String::new();
    if start > 0 {
        out.push('…');
    }
    out.extend(chars[start..end].iter());
    if end < chars.len() {
        out.push('…');
    }
    out
}

fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let end = text
        .char_indices()
        .take(max)
        .last()
        .map(|(i, c)| i + c.len_utf8())
        .unwrap_or(0);
    format!("{}…[{} omitted]", &text[..end], text.chars().count() - max)
}

fn cap(text: &str) -> String {
    if text.chars().count() <= MAX_ANSWER {
        return text.to_string();
    }
    let end = text
        .char_indices()
        .take(MAX_ANSWER)
        .last()
        .map(|(i, c)| i + c.len_utf8())
        .unwrap_or(0);
    format!(
        "{}…\n\n[cut: {} more characters — narrow the query, or ask for one entry at a time]",
        &text[..end],
        text.chars().count() - MAX_ANSWER
    )
}

#[cfg(test)]
mod tests;
