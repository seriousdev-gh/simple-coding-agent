// What a tab IS: the two center shapes (a file, a diff) and the side shapes
// (files, changes, subagents), plus the remembered view a tab restores.
//
// The rules that live here are the ones a reader keeps needing: which comparison
// a diff tab belongs to, what counts as "the copies are still coming", and what
// a session must restore when it opens again.

use super::*;

#[derive(Clone, Debug)]
pub struct FileRow {
    pub name: String,
    pub is_dir: bool,
}

#[derive(Debug, PartialEq, Eq, Clone, Copy, serde::Serialize, serde::Deserialize)]
pub enum SideTab {
    Files,
    Git,
    /// What differs from what was chosen to compare against: the working tree, a
    /// base branch, or one commit. Named for what it shows, not for the act of
    /// reading it — it replaced a `Diff` tab that showed one unstructured patch
    /// for the whole repository and needed a button pressed to produce it.
    Changes,
    Todo,
    /// Every session this one ever spawned, running or long finished. The
    /// roster streamed onto a `task` tool block holds ONE call's children and
    /// is only visible while that block is expanded; a person who delegated
    /// work wants the whole list of it, including the children that stopped
    /// days ago. Newest first.
    Subagents,
    /// What this session detached and did not wait for: a `cargo build` started
    /// with `background: true`, a subagent batch that is still working after the
    /// turn that asked for it has ended. Re-read from the registry rather than
    /// remembered — the one question this tab answers ("is it still running?") has
    /// no answer anywhere else in the process, and a row that outlives its job is
    /// worse than no row at all. Its re-read is event-driven (`BgJob`), not tied to
    /// a turn: a background job ends while the session sits idle as often as not.
    Background,
}

/// A file opened as a center tab. Content is highlighted once on arrival and
/// re-fetched when a turn ends (`Active::refresh_files`), so a tab never keeps
/// showing a file the agent has rewritten since it was opened.
#[derive(Debug)]
pub struct FileTab {
    pub path: String,
    pub loading: bool,
    pub lines: Vec<crate::highlight::Line>,
    pub status: Option<String>,
    /// Theme the tab was opened under: a refresh re-asks the worker for the
    /// same one it drew, not for whichever theme is current in settings.
    pub dark: bool,
    /// The one-based line a file-mention click asked to land on, waiting for
    /// the content to arrive: the viewer centres on it the first frame it can
    /// and consumes it (`App::file_tab_view`), so a later scroll is the
    /// reader's own and not a command that keeps re-issuing itself.
    pub goto: Option<usize>,
    /// The line a mention jump landed on, and the frame time its flash
    /// started: that line wears a tint for a moment (`center::flash_color`)
    /// so the reader sees WHERE they landed. Purely transient — nothing
    /// persists it, and an expired flash paints nothing.
    pub flash: Option<(usize, f64)>,
}

/// The Changes list, measured from one comparison. It carries the choice it was
/// asked for and the comparison that choice resolved to: a refresh re-asks the
/// same question, and opening a file uses the comparison the list showed — never
/// wherever HEAD has moved to since.
#[derive(Debug, Clone)]
pub struct ChangesList {
    /// The choice this answer belongs to, echoed by the worker. A panel showing an
    /// answer to a question it has already stopped asking says so — and keeps the
    /// list on screen while the new one is measured, instead of blanking the file
    /// the reader was about to click.
    pub pick: harness_core::git::ChangesTarget,
    pub cmp: harness_core::git::Comparison,
    pub files: Vec<harness_core::git::ChangesFile>,
    /// Set when the comparison is ONE commit: its subject and message belong
    /// above the list, because a change nobody can attribute is not a review.
    pub detail: Option<harness_core::git::CommitDetail>,
}

impl ChangesList {
    /// What to show above the list: a commit names itself and its subject, any
    /// other comparison names the revisions it was measured from.
    pub fn header(&self) -> String {
        match &self.detail {
            Some(d) => format!("{}  {}", d.commit.short, d.commit.subject),
            None => self.cmp.label(),
        }
    }
}

/// One file of a comparison: its two copies, highlighted, painted as ONE sequence
/// of aligned rows — so a changed line faces the line it changed into even after
/// an earlier hunk moved the numbering (that is `harness_core::diff::aligned`).
/// Each half keeps its own gutter, its own colors and its own horizontal
/// scrollbar; what it does not keep is a vertical step of its own, because two
/// copies drifting apart vertically stop being a comparison.
///
/// Only the hunks are painted: `open` holds the stretches of folded context the
/// reader has asked to see on top of what the changes already bring with them.
/// The same shape used to render as a table of centered code — that was `Ui::put`
/// centering its child, not the pairing; see the `egui-text-placement` note.
#[derive(Debug)]
pub struct ChangesView {
    pub path: String,
    /// The comparison this file was opened from; re-asking after a turn re-reads
    /// exactly that pair.
    pub cmp: harness_core::git::Comparison,
    pub loading: bool,
    pub note: Option<String>,
    pub left: Vec<crate::highlight::Line>,
    pub right: Vec<crate::highlight::Line>,
    /// One entry per painted line of the comparison; both halves index it, so the
    /// same row means the same y in each half.
    pub rows: Vec<harness_core::diff::AlignedRow>,
    /// Ranges the reader revealed with "load 10 lines above/below", on top of the
    /// context the hunks bring by themselves.
    pub open: Vec<(usize, usize)>,
    pub dark: bool,
}

impl ChangesView {
    /// Is there any TEXT on either half? Line numbers and `+`/`−` marks over an
    /// empty page are not a diff, and that is exactly what a large source file
    /// drew while the copies were capped lower than a file tab will go: this
    /// repository's own `crates/gui/src/app.rs` (648 KB) had BOTH copies refused
    /// at 512 KiB, while the row grid comes from git's diff — which has no cap —
    /// so the tab painted sixteen thousand gutters and not one character of code.
    pub(super) fn has_text(&self) -> bool {
        !(self.left.is_empty() && self.right.is_empty())
    }
}

/// The one size cap, in the words a person reads: `1 MiB`, not `1048576`. A note
/// that names a number with its own source of truth is a note nobody can act on.
pub fn changes_max_label() -> String {
    const MIB: u64 = 1024 * 1024;
    let max = harness_core::git::CHANGES_MAX_BYTES;
    if max >= MIB && max.is_multiple_of(MIB) {
        format!("{} MiB", max / MIB)
    } else {
        format!("{} KiB", max / 1024)
    }
}

/// What a diff tab says when a copy is not on screen. Decided in ONE place and
/// tested, because the guesses used to be wrong: a file too big to paint was
/// announced as "new file — the left copy does not exist", which is a different
/// fact about a file that exists on both sides and merely does not fit.
pub fn sides_note(
    rows_empty: bool,
    oversize: bool,
    old_missing: bool,
    new_missing: bool,
) -> Option<String> {
    if rows_empty {
        // git had nothing to say either, so there is no grid to paint over.
        Some(format!(
            "nothing to show — binary, over {}, or identical to the base",
            changes_max_label()
        ))
    } else if oversize {
        Some(format!(
            "a copy is over {} — its text is not painted, only what git's diff says",
            changes_max_label()
        ))
    } else if old_missing {
        Some("new file — the left copy does not exist".to_string())
    } else if new_missing {
        Some("deleted — the right copy is gone".to_string())
    } else {
        None
    }
}

/// Shorthand for one painted row of the review grid: the line each side carries
/// there, and whether git says it changed. `None` is a void — this copy has no
/// line at this height. Lives at module level so every test module can use it.
#[cfg(test)]
pub(super) fn ar(
    left: Option<usize>,
    right: Option<usize>,
    changed: bool,
) -> harness_core::diff::AlignedRow {
    harness_core::diff::AlignedRow {
        left,
        right,
        changed,
    }
}

pub enum CenterTab {
    Chat,
    // Boxed: a whole transcript lives in there, and the enum is copied around
    // by every tab-bar paint (clippy::large_enum_variant). Boxed also dodges a
    // self-referential type — `SubagentTab` holds an `Active`, which is what
    // owns the transcript.
    Subagent(Box<SubagentTab>),
    File(FileTab),
    Changes(ChangesView),
}

/// The key under which a session's view is remembered, in the store's
/// `session_kv` (so it is deleted with the session and lives beside it).
pub const VIEW_KEY: &str = "gui_view";

/// One remembered center tab: its identity, and none of its content.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TabSpec {
    Chat,
    File {
        path: String,
    },
    Changes {
        path: String,
        cmp: harness_core::git::Comparison,
    },
    Subagent {
        child: Uuid,
    },
}

/// How a session was left on screen: which tabs, which one active, what the file
/// tree had expanded, which side panel was up, and what the Changes panel was
/// comparing (a tab of that panel and the base branch are the same choice —
/// `ChangesTarget::Base { base }` carries the branch, so there is nothing to keep
/// in step by hand, which is how a remembered pair like this usually drifts).
///
/// Saved from `App::render` whenever it differs from what was last written, and
/// read back by the worker as the session opens. No content: a remembered file
/// tab is a question to ask again, so a file the agent rewrote since comes back
/// as it is now rather than as it was left.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ViewState {
    pub tabs: Vec<TabSpec>,
    /// Index into `tabs`; index 0 is always the chat.
    pub active: usize,
    pub side: SideTab,
    /// Directory paths relative to the session cwd, as the tree keys them.
    pub expanded: Vec<String>,
    pub pick: harness_core::git::ChangesTarget,
}

impl ViewState {
    /// Read the view off a live session. Only identity is taken, so what is
    /// written stays a handful of paths whatever the tabs are holding.
    pub fn of(a: &Active) -> Self {
        // Read off a live session: identity only, so what gets written stays a
        // handful of ids and paths whatever the tabs are holding. Every center tab
        // has a spec now that a child's tab is remembered too, which is why no
        // index juggling is left here — the saved order IS the tab order, and
        // `active` indexes both.
        let tabs: Vec<TabSpec> = a
            .tabs
            .iter()
            .map(|t| match t {
                CenterTab::Chat => TabSpec::Chat,
                CenterTab::File(f) => TabSpec::File {
                    path: f.path.clone(),
                },
                CenterTab::Changes(r) => TabSpec::Changes {
                    path: r.path.clone(),
                    cmp: r.cmp.clone(),
                },
                // A child's tab by id, not by content — and kept even though the
                // child may be deleted or archived before this session reopens:
                // restore skips a tab whose session is gone instead of inventing
                // one, which is how a remembered file that has since vanished is
                // handled too.
                CenterTab::Subagent(s) => TabSpec::Subagent {
                    child: s.chat.session.id,
                },
            })
            .collect();
        let active = a.tab_ix.min(tabs.len().saturating_sub(1));
        let mut expanded: Vec<String> = a.expanded.iter().cloned().collect();
        // Sorted so that the same view serializes the same way twice: the write
        // only happens when the value differs, and a HashSet iterates in order
        // that can change between runs.
        expanded.sort();
        Self {
            tabs,
            active,
            side: a.tab,
            expanded,
            pick: a.changes_pick.clone(),
        }
    }
}
