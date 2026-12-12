//! The deterministic fold: a summary built by EXTRACTION, not by a model.
//!
//! The LLM path in `super` asks a model to rewrite the old half of a session as
//! prose. This path writes the same marker with no request at all: sections of
//! facts lifted straight out of the rows being folded — which files were touched
//! and read, the commits made, what the person asked for, and the conversation
//! in order with every tool call shortened to one line. Nothing here interprets
//! wording, so it works the same in every language, it returns the same summary
//! for the same history, and it costs nothing.
//!
//! The shape follows [pi-vcc](https://github.com/sting8k/pi-vcc) (algorithmic
//! compaction for Pi, itself inspired by VCC), with the parts that belong to
//! Pi's host left out. Two of its rules are worth naming because they are what
//! makes repeated folds safe:
//!
//! - **A fold merges into the previous one.** Sections are sets, so the second
//!   digest does not rewrite the first — it unions with it and re-caps. A list
//!   that is re-summarized by a model each time loses a little every pass; a
//!   list that is merged cannot.
//! - **Every line keeps a `(#seq)` ref.** The rows a fold takes out of the
//!   context stay in the database (`Store::list_messages`), and `seq` is the
//!   number that finds them again. The refs are what a recall tool will resolve;
//!   until one exists they are at least a way for a person to look something up.
//!
//! What this gives up, stated plainly: tool RESULT bodies are not summarized
//! here (the brief drops them, as pi-vcc does), and no prose explains the goal
//! or the next step. A session that needs that reasoning wants the LLM fold;
//! the setting chooses, and both write the same marker.

use regex::Regex;
use serde::{Deserialize, Serialize};
use std::sync::OnceLock;

use crate::types::{BreakKind, Message, Role};

/// Files kept per category in `[Files And Changes]` — the newest are kept.
const FILES_PER_CATEGORY: usize = 10;
/// Commits kept in `[Commits]`, newest last.
const COMMITS_KEPT: usize = 8;
/// The person's own messages kept in `[User Messages]`, newest last.
const USER_MESSAGES_KEPT: usize = 15;
/// One of those messages, in characters.
const USER_LINE_CHARS: usize = 300;
/// Lines of the brief transcript kept after a merge; the oldest are dropped and
/// counted, which is the only place a fold's own history is allowed to expire.
const BRIEF_MAX_LINES: usize = 120;
/// One brief line for a message the person wrote, in characters.
const BRIEF_USER_CHARS: usize = 256;
/// A commit subject, in characters.
const COMMIT_SUBJECT_CHARS: usize = 200;
/// One brief line for a tool call's argument, in characters.
const ARG_CHARS: usize = 160;
/// Words kept at the head and at the tail of an assistant message. The middle
/// of a long answer is where the reasoning wanders; the ends are where it says
/// what it did and what is left.
const ASSISTANT_HEAD_WORDS: usize = 80;
const ASSISTANT_TAIL_WORDS: usize = 120;

/// A bounded list of strings, oldest first.
///
/// `omitted` counts what the cap dropped, because a list that quietly stopped
/// growing reads to the model as a complete one. Merging keeps the NEWEST items
/// and moves a repeat to the end, so the cap follows the work instead of
/// freezing on the first entries — pi-vcc's `touchOnDup` rule.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct List {
    pub items: Vec<String>,
    pub omitted: usize,
}

impl List {
    /// Add one item, dropping an older copy of it: the newest position wins.
    fn push_unique(&mut self, item: String, cap: usize) {
        if let Some(at) = self.items.iter().position(|i| *i == item) {
            self.items.remove(at);
        }
        self.items.push(item);
        self.trim(cap);
    }
    /// Append lines in order — for the transcript, where the order IS the fact.
    fn push_lines(&mut self, lines: &[String], cap: usize) {
        self.items.extend(lines.iter().cloned());
        self.trim(cap);
    }
    /// Add a commit, hashed or bare. The two forms of one commit are one line:
    /// the transcript shows the command that ran (`fix: …`) and `git log` names
    /// the same commit with its hash (`a1b2c3d: fix: …`), and a list that kept
    /// both would tell the model twice about one commit.
    fn push_commit(&mut self, line: String, cap: usize) {
        let subject = subject_of(&line).to_string();
        if let Some(at) = self.items.iter().position(|i| subject_of(i) == subject) {
            // One commit, one line, and the hashed form is the better of the two.
            if !is_hashed(&line) && is_hashed(&self.items[at]) {
                return;
            }
            self.items[at] = line;
            return;
        }
        self.push_unique(line, cap);
    }
    fn trim(&mut self, cap: usize) {
        if self.items.len() > cap {
            self.omitted += self.items.len() - cap;
            self.items.drain(..self.items.len() - cap);
        }
    }
    fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
    /// `a, b, c` with a leading count when the cap dropped some.
    fn joined(&self) -> String {
        let mut out = String::new();
        if self.omitted > 0 {
            out.push_str(&format!("(+{} earlier) ", self.omitted));
        }
        let mut first = true;
        for item in &self.items {
            if !first {
                out.push_str(", ");
            }
            first = false;
            out.push_str(item);
        }
        out
    }
    /// One `- item` line each, with the count the cap dropped written into the
    /// first: a section that silently stops growing reads as a complete list.
    fn bullets(&self) -> Vec<String> {
        self.items
            .iter()
            .enumerate()
            .map(|(i, item)| {
                if i == 0 && self.omitted > 0 {
                    format!("- (+{} earlier) {item}", self.omitted)
                } else {
                    format!("- {item}")
                }
            })
            .collect()
    }
}

/// Everything a digest knows about the half of a session it folded away.
///
/// This is the state a marker carries (serialized into
/// `messages.compact_state` of that row) and the thing the next digest merges
/// into. It is structured on purpose: pi-vcc merges by re-parsing its own
/// formatted text, which makes every later fold depend on the exact heading
/// format of the earlier one. Here the marker's TEXT is for the model and this
/// is for the next fold, and the two cannot break each other.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DigestState {
    pub modified: List,
    pub created: List,
    pub read: List,
    pub commits: List,
    pub user_messages: List,
    pub brief: List,
}

impl DigestState {
    /// Build the state for `rows` (the rows being folded) on top of what the
    /// previous digest knew, if any. `cwd` only trims paths: a fold should name
    /// `crates/core/src/compact.rs`, not the whole absolute path of the window.
    ///
    /// `git_commits` are the working copy's own commits since the session began,
    /// as `"<hash>: <subject>"` — the source that does not depend on how a
    /// message was written. The command-parsed subjects and these are merged by
    /// subject, hashed form winning.
    pub fn build(
        rows: &[Message],
        prev: Option<&DigestState>,
        cwd: &str,
        git_commits: &[String],
    ) -> DigestState {
        let mut state = prev.cloned().unwrap_or_default();
        let fresh = extract(rows, cwd);
        for (slot, fresh_items, cap) in [
            (&mut state.modified, &fresh.modified, FILES_PER_CATEGORY),
            (&mut state.created, &fresh.created, FILES_PER_CATEGORY),
            (&mut state.read, &fresh.read, FILES_PER_CATEGORY),
            (
                &mut state.user_messages,
                &fresh.user_messages,
                USER_MESSAGES_KEPT,
            ),
        ] {
            for item in &fresh_items.items {
                slot.push_unique(item.clone(), cap);
            }
            // What this fold's own extraction dropped at the cap is a fact about
            // the history, not about the merge: it survives into the count the
            // marker shows.
            slot.omitted += fresh_items.omitted;
        }
        for item in fresh.commits.items.iter().chain(git_commits) {
            state.commits.push_commit(item.clone(), COMMITS_KEPT);
        }
        state.commits.omitted += fresh.commits.omitted;
        // A file already modified cannot also be new: it existed before.
        let modified = state.modified.items.clone();
        state.created.items.retain(|p| !modified.contains(p));
        state.brief.push_lines(&fresh.brief.items, BRIEF_MAX_LINES);
        state
    }

    /// The marker's body: what the model reads after the fold.
    pub fn render(&self) -> String {
        let mut out = Vec::new();
        let mut files = Vec::new();
        for (name, list) in [
            ("Modified", &self.modified),
            ("Created", &self.created),
            ("Read", &self.read),
        ] {
            if !list.is_empty() {
                files.push(format!("- {name}: {}", list.joined()));
            }
        }
        section(&mut out, "Files And Changes", &files);
        section(&mut out, "Commits", &self.commits.bullets());
        section(&mut out, "User Messages", &self.user_messages.bullets());
        if !self.brief.is_empty() {
            if !out.is_empty() {
                out.push(String::new());
            }
            // The transcript is the one place a fold lets its own history run
            // out, so the cut is written into it: a reader that cannot see the
            // missing head reads a short transcript as a whole session.
            if self.brief.omitted > 0 {
                out.push(format!("…({} earlier lines omitted)", self.brief.omitted));
                out.push(String::new());
            }
            out.extend(self.brief.items.iter().cloned());
        }
        // The refs are only worth printing if the reader knows they can be
        // looked up: one line, written here rather than stored, so a merge can
        // never stack a second copy of it.
        out.push(String::new());
        out.push(
            "Every #N above is an entry of this session: `recall` reads one back \
             in full (entries, range, query, touched), tool results included."
                .to_string(),
        );
        out.join("\n")
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    /// Nothing was learned about this history: every list empty. A fold that
    /// produces this writes no marker — the caller keeps the history it has.
    pub fn is_empty(&self) -> bool {
        self.modified.is_empty()
            && self.created.is_empty()
            && self.read.is_empty()
            && self.commits.is_empty()
            && self.user_messages.is_empty()
            && self.brief.is_empty()
    }
    /// A state that cannot be read is no state: the digest starts fresh rather
    /// than folding a marker on top of a guess.
    pub fn from_json(json: &str) -> Option<DigestState> {
        serde_json::from_str(json).ok()
    }
}

/// The subject of a commit line, without a leading `<hash>: `. A short hash is
/// hex and never longer than 40 characters, so a subject that merely CONTAINS
/// ": " is left alone.
fn subject_of(line: &str) -> &str {
    match line.split_once(": ") {
        Some((head, rest))
            if !head.is_empty()
                && head.len() <= 40
                && head.chars().all(|c| c.is_ascii_hexdigit()) =>
        {
            rest
        }
        _ => line,
    }
}

/// Does this commit line carry its hash?
fn is_hashed(line: &str) -> bool {
    !line.is_empty() && subject_of(line) != line
}

/// One `[Section]` block. A blank line between them is not decoration: the
/// marker is read as text by a model, and a wall of headings without air is
/// read as one block.
fn section(out: &mut Vec<String>, title: &str, items: &[String]) {
    if items.is_empty() {
        return;
    }
    if !out.is_empty() {
        out.push(String::new());
    }
    out.push(format!("[{title}]"));
    out.extend(items.iter().cloned());
}

/// Fold `rows` into a state on its own — the half a fold is about to summarize.
fn extract(rows: &[Message], cwd: &str) -> DigestState {
    let mut state = DigestState::default();
    for m in rows {
        if hidden(m) {
            continue;
        }
        if m.role == Role::User
            && let Some(line) = user_line(m)
        {
            state.user_messages.push_unique(line, USER_MESSAGES_KEPT);
        }
        for call in m.tool_calls() {
            if let (Some(path), Some(slot)) = (arg_path(call), slot_for(&call.name)) {
                let path = trim_cwd(&path, cwd);
                match slot {
                    Slot::Modified => state.modified.push_unique(path, FILES_PER_CATEGORY),
                    Slot::Created => state.created.push_unique(path, FILES_PER_CATEGORY),
                    Slot::Read => state.read.push_unique(path, FILES_PER_CATEGORY),
                }
            }
            if call.name == "bash" {
                for subject in commit_subjects(&call.arguments) {
                    state.commits.push_unique(subject, COMMITS_KEPT);
                }
            }
        }
    }
    state.brief.items = brief_lines(rows, cwd);
    state
}

/// Rows a digest must not read: an older marker (its text is a summary, and
/// summarizing a summary is how a fact dies) and a break note (a row stored
/// under the person's role that the person did not write).
fn hidden(m: &Message) -> bool {
    m.is_compaction || m.break_kind == BreakKind::Note
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Slot {
    Modified,
    Created,
    Read,
}

/// Which half of `[Files And Changes]` a tool's path belongs to. Names are
/// matched case-insensitively and lowercased, which is how this harness writes
/// them (`read`, `edit`, `write`).
fn slot_for(name: &str) -> Option<Slot> {
    match name.to_ascii_lowercase().as_str() {
        "read" => Some(Slot::Read),
        "edit" => Some(Slot::Modified),
        "write" => Some(Slot::Created),
        _ => None,
    }
}

/// The one path a tool call names, whatever key it wrote it under.
fn arg_path(call: &crate::types::ToolCall) -> Option<String> {
    ["path", "file_path"]
        .iter()
        .filter_map(|k| call.arguments.get(*k))
        .find_map(|v| v.as_str())
        .map(str::to_string)
}

fn trim_cwd(path: &str, cwd: &str) -> String {
    let cwd = cwd.trim_end_matches(['/', '\\']);
    if cwd.is_empty() {
        return path.to_string();
    }
    for sep in ['/', '\\'] {
        let prefix = format!("{cwd}{sep}");
        if let Some(rest) = path.strip_prefix(&prefix) {
            return rest.to_string();
        }
    }
    path.to_string()
}

/// The person's own words, on one line: what `[User Messages]` is made of.
/// A message that is not words — a tool echo, a fragment — says nothing and is
/// left out rather than rendered as noise the model has to read past.
fn user_line(m: &Message) -> Option<String> {
    let flat = one_line(&m.text());
    if flat.split_whitespace().count() < 2 {
        return None;
    }
    Some(clip(&flat, USER_LINE_CHARS))
}

/// Subjects of the commits a command makes, in the order they appear.
///
/// Both ways a message reaches git are read: `-m "…"` / `-m '…'`, and `-F -` /
/// `--file=-` fed by a heredoc — the first non-empty line of the body is the
/// subject. The second is not an edge case here: this harness writes long
/// messages through stdin (`git commit -q -F - <<'MSG'`), so reading only the
/// flag left `[Commits]` empty in almost every session.
///
/// Still deliberately narrow: the subject comes from the flag or the heredoc,
/// never from the command's prose, so a sentence that mentions `git commit`
/// records nothing. A message written to a file (`-F msg.txt`) is not readable
/// from the transcript at all, and `git log` still has it.
fn commit_subjects(arguments: &serde_json::Value) -> Vec<String> {
    static FLAG: OnceLock<Regex> = OnceLock::new();
    let flag = FLAG.get_or_init(|| {
        Regex::new(r#"(?i)git\s+commit[^\n]*?\s--?m\s+(?:"([^"\n]{1,200})"|'([^'\n]{1,200})')"#)
            .expect("the commit pattern is a literal")
    });
    let Some(cmd) = arguments.get("command").and_then(|v| v.as_str()) else {
        return Vec::new();
    };
    let mut found: Vec<(usize, String)> = flag
        .captures_iter(cmd)
        .filter_map(|caps| {
            caps.get(1)
                .or_else(|| caps.get(2))
                .map(|m| (m.start(), clip(m.as_str(), COMMIT_SUBJECT_CHARS)))
        })
        .collect();
    found.extend(heredoc_subjects(cmd));
    found.sort_by_key(|(at, _)| *at);
    found.into_iter().map(|(_, subject)| subject).collect()
}

/// Subjects of the commits whose message arrives through a heredoc, each with
/// the position its opener sits at so the two kinds can be ordered together.
fn heredoc_subjects(cmd: &str) -> Vec<(usize, String)> {
    static OPEN: OnceLock<Regex> = OnceLock::new();
    let open = OPEN.get_or_init(|| {
        Regex::new(
            r#"(?i)git\s+commit[^\n]*?(?:\s--?F\b|\s--file\b)[^\n]*?<<-?\s*['"]?([A-Za-z_]\w*)['"]?"#,
        )
        .expect("the heredoc pattern is a literal")
    });
    let lines: Vec<&str> = cmd.split('\n').collect();
    let mut out = Vec::new();
    for caps in open.captures_iter(cmd) {
        let Some(delim) = caps.get(1) else { continue };
        // The opener is one line; the body starts under it and ends at a line
        // that is nothing but the delimiter.
        let opener_line = cmd[..delim.end()].matches('\n').count();
        let body: Vec<&str> = lines
            .iter()
            .skip(opener_line + 1)
            .take_while(|line| line.trim() != delim.as_str())
            .map(|line| line.trim())
            .collect();
        if let Some(subject) = body.iter().find(|line| !line.is_empty()) {
            out.push((
                caps.get(0).map(|m| m.start()).unwrap_or(0),
                clip(subject, COMMIT_SUBJECT_CHARS),
            ));
        }
    }
    out
}

/// The brief transcript: the session in order, tool bodies dropped.
fn brief_lines(rows: &[Message], cwd: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let mut header = "";
    for m in rows {
        if hidden(m) {
            continue;
        }
        match m.role {
            // A tool result is the one thing the brief never carries: it is the
            // bulk of a session and the part a fold exists to take out.
            Role::Tool | Role::System => continue,
            Role::User => {
                let text = clip(&one_line(&m.text()), BRIEF_USER_CHARS);
                if text.is_empty() {
                    continue;
                }
                header_for(&mut lines, &mut header, "[user]");
                // The ref goes on the line too: a cut message is exactly the one
                // whose whole text somebody will want, and the number is how.
                lines.push(format!("{text} (#{})", m.seq));
            }
            Role::Assistant => {
                let text = head_tail(&m.text());
                if !text.trim().is_empty() {
                    header_for(&mut lines, &mut header, "[assistant]");
                    // One line per answer after `head_tail` flattens it, so the
                    // ref lands on the line the answer ends with.
                    lines.push(format!("{text} (#{})", m.seq));
                }
                for call in m.tool_calls() {
                    header_for(&mut lines, &mut header, "[assistant]");
                    lines.push(tool_line(call, m.seq, cwd));
                }
            }
        }
    }
    lines
}

/// Start a `[user]`/`[assistant]` block only when the speaker changes, so a
/// turn reads as one block instead of a header per line.
fn header_for(lines: &mut Vec<String>, header: &mut &str, title: &'static str) {
    if *header != title {
        lines.push(title.to_string());
        *header = title;
    }
}

/// One line naming a tool call, with the ref its row can be found by. The path
/// is trimmed to the session like every other path here: a brief of absolute
/// windows is a brief of noise.
///
/// ONE argument per call, chosen by the tool — pi-vcc's and pi-blackhole's rule
/// (`Read`/`Edit`/`Write` → the path, `Glob`/`Grep` → the pattern, `bash` → the
/// command). The order of the candidate keys cannot decide this: a `grep` that
/// searched `crates/core` for `fold_algo` would otherwise print the directory it
/// searched and say nothing about what it looked for. What a call did BEYOND
/// that one argument (`read`'s offset and limit, `edit`'s strings) is not the
/// brief's to carry — the ref is how it is read back, and `recall` prints all of
/// it for an expanded entry.
fn tool_line(call: &crate::types::ToolCall, seq: i64, cwd: &str) -> String {
    let keys: &[&str] = match call.name.to_ascii_lowercase().as_str() {
        "grep" | "glob" => &["pattern", "path"],
        _ => &["path", "file_path", "command", "pattern", "query"],
    };
    let arg = keys
        .iter()
        .find_map(|key| {
            call.arguments
                .get(*key)
                .and_then(|v| v.as_str())
                .map(|v| (*key, v))
        })
        .map(|(key, value)| {
            let value = match key {
                "path" | "file_path" => trim_cwd(value, cwd),
                "command" => strip_heredoc_bodies(value),
                _ => value.to_string(),
            };
            clip(&one_line(&value), ARG_CHARS)
        });
    match arg {
        Some(arg) => format!("* {} \"{}\" (#{seq})", call.name, arg),
        None => format!("* {} (#{seq})", call.name),
    }
}

/// A heredoc's body is not the command. `git commit -q -F - <<'MSG'` followed by
/// thirty lines of message is thirty lines the brief does not need: the opener
/// says what ran, and `[Commits]` already carries the subject. Each body is
/// dropped up to the line that is nothing but its delimiter; a stray `<<` that
/// opens nothing leaves the rest of the command alone.
fn strip_heredoc_bodies(cmd: &str) -> String {
    static OPEN: OnceLock<Regex> = OnceLock::new();
    let open = OPEN.get_or_init(|| {
        Regex::new(r#"<<-?\s*['"]?([A-Za-z_]\w*)['"]?"#).expect("the heredoc pattern is a literal")
    });
    let lines: Vec<&str> = cmd.split('\n').collect();
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        out.push(lines[i].to_string());
        let Some(caps) = open.captures(lines[i]) else {
            i += 1;
            continue;
        };
        let Some(delim) = caps.get(1) else {
            i += 1;
            continue;
        };
        let mut j = i + 1;
        while j < lines.len() && lines[j].trim() != delim.as_str() {
            j += 1;
        }
        i = j + 1;
    }
    out.join("\n")
}

/// Whitespace collapsed to single spaces, so a message cannot smuggle a whole
/// transcript into one line of the brief.
fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Head and tail of a message, in words: the answer's opening (what it set out
/// to do) and its ending (what it concluded), without the middle.
fn head_tail(text: &str) -> String {
    let flat = one_line(text);
    let words: Vec<&str> = flat.split_whitespace().collect();
    if words.len() <= ASSISTANT_HEAD_WORDS + ASSISTANT_TAIL_WORDS {
        return words.join(" ");
    }
    let head = words[..ASSISTANT_HEAD_WORDS].join(" ");
    let tail = words[words.len() - ASSISTANT_TAIL_WORDS..].join(" ");
    let dropped = words.len() - ASSISTANT_HEAD_WORDS - ASSISTANT_TAIL_WORDS;
    format!("{head} …[{dropped} words omitted]… {tail}")
}

/// Cut to a character count without splitting a character in half — and say how
/// much went. A bare ellipsis reads as the message's own end, which is the one
/// thing it is not: the rest is in the row the ref names.
fn clip(text: &str, max: usize) -> String {
    let total = text.chars().count();
    if total <= max {
        return text.to_string();
    }
    let end = text
        .char_indices()
        .take(max)
        .last()
        .map(|(i, c)| i + c.len_utf8())
        .unwrap_or(0);
    format!("{}…[{} omitted]", &text[..end], total - max)
}

#[cfg(test)]
mod tests;
