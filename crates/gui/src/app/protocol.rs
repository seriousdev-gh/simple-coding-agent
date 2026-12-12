// The two directions of the one channel between the UI and the worker thread.
//
// `UiCmd` is what the frame asks for; `UiMsg` is what comes back. They live
// together here because they are read as a contract: every command has a reply
// shape, and adding one means touching both halves. No drawing code is in this
// file, and nothing here knows how a reply is painted.

use super::*;

#[derive(Debug)]
pub enum UiCmd {
    RefreshSessions,
    /// Switch the edit tool between replace-mode and hashline patches;
    /// persisted daemon-wide, echoed back as UiMsg::EditMode.
    SetEditMode(bool),
    /// Which producer writes a fold's summary; persisted daemon-wide, echoed
    /// back as UiMsg::FoldAlgo.
    SetFoldAlgo(harness_core::compact::FoldAlgo),
    /// The global proxy for provider traffic; persisted daemon-wide, echoed
    /// back as UiMsg::Proxy. `port` is already parsed — the form validates
    /// the field and sends nothing it cannot.
    SetProxy {
        enabled: bool,
        host: String,
        port: u16,
    },
    /// Full-text (message-content) session search; hits arrive as
    /// UiMsg::SessionHits.
    SearchSessions(String),
    RefreshProviders,
    CheckProvider(Uuid),
    /// Fetch the model list from an unsaved endpoint (settings form).
    ProbeModels {
        base_url: String,
        api_key: Option<String>,
    },
    /// Add a (provider endpoint, single model) pair. `context_window` is the
    /// number every session on this entry budgets against — the field's value,
    /// not something a probe slipped in on its own. Below the believable floor the
    /// worker refuses rather than clamps: a window that small means a mistake, and
    /// a silent fix leaves a number nobody typed.
    AddProvider {
        name: String,
        base_url: String,
        api_key: Option<String>,
        model: String,
        context_window: u64,
        is_default: bool,
    },
    UpdateProvider {
        id: Uuid,
        name: String,
        base_url: String,
        api_key: Option<String>,
        model: String,
        context_window: u64,
    },
    SetDefaultProvider(Uuid),
    DeleteProvider(Uuid),
    /// Empty cwd → scratch dir under the system temp dir. Empty title →
    /// auto-titled from the first message; `pair_id` None → default model.
    /// A non-empty `branch` first makes a git worktree of `cwd` on that branch
    /// (a sibling directory of the project) and puts the session inside it;
    /// `carry` copies the uncommitted work in as well.
    CreateSession {
        cwd: String,
        title: String,
        pair_id: Option<Uuid>,
        branch: String,
        carry: bool,
    },
    /// Open one session's chat. `clicked` is the moment a person pressed the
    /// row, when a person pressed one: the worker compares it with the moment
    /// its loop got round to the command, so "opened slowly" can say whether the
    /// wait was in the queue or in the reading (`perf.log`).
    OpenSession {
        sid: Uuid,
        clicked: Option<std::time::Instant>,
    },
    /// Remember how this session is left on screen (one row in `session_kv`).
    SaveView {
        sid: Uuid,
        view: ViewState,
    },
    /// Open (or focus) one of this session's subagents in a tab beside the
    /// chat — NOT `OpenSession`: the child is read ALONGSIDE the conversation
    /// that spawned it, and switching sessions would cost the person their own
    /// panels, draft and file tabs.
    OpenSubagent(Uuid),
    /// The remembered children of a session being reopened, asked for as ONE
    /// batch: the reply puts the tabs back in the order they were saved in and
    /// hands the focus to the one that had it (`focus`). Per-child asks would each
    /// insert at index 1 and let the last worker to answer decide what is open.
    OpenSubagents {
        children: Vec<Uuid>,
        focus: Option<Uuid>,
    },
    /// The children whose tabs the window is showing are derived from the saved
    /// view (`UiCmd::SaveView`) rather than announced here: the view is rewritten
    /// whenever a tab opens or closes, and a list kept beside it would drift.
    /// Delete a session, which means ARCHIVE it: the row and its whole history
    /// stay in the DB, the conversation is still readable, and the row leaves the
    /// active list until it is restored (`archived: false` again). The word in the
    /// menu is "delete" because that is what the row does for the person using it;
    /// a row that could not be brought back would need a confirmation this path
    /// deliberately does not have. A session whose `cwd` is a linked worktree does
    /// NOT come through here: it has a directory to lose, so it goes through
    /// `ArchiveWorktree` behind the modal that names it.
    SetArchived {
        sid: Uuid,
        archived: bool,
    },
    RenameSession {
        sid: Uuid,
        title: String,
    },
    /// Point a live session at another configured pair.
    SetModel {
        sid: Uuid,
        pair_id: Uuid,
    },
    /// User turn: text block plus any pasted/attached images.
    Prompt {
        sid: Uuid,
        blocks: Vec<ContentBlock>,
        message_id: Uuid,
    },
    /// Rewind: delete the user message `message_id` and everything after it,
    /// then continue the session with `text` as the new message at that point.
    Rewind {
        sid: Uuid,
        message_id: Uuid,
        text: String,
    },
    Interrupt(Uuid),
    /// Fold the history into a summary marker now — the manual counterpart
    /// of the automatic compaction at the token threshold. The daemon runs
    /// it as its own pass and reports through `CompactionStart`/`CompactionEnd`.
    CompactNow(Uuid),
    /// Repeat the request that died: the model runs again over what the history
    /// already holds, and NO new user message is invented for it. Offered when
    /// the tail of the transcript is not a finished answer — see
    /// [`harness_core::Store::tail_broken`].
    RetryTurn(Uuid),
    /// Ask whether that tail still says "unfinished". The answer comes from the
    /// store rather than from the live events: a session reopened after a
    /// restart has no events left to read the fact from, and that is exactly
    /// when the button matters most.
    TailState(Uuid),
    /// Answer a parked `ask` question; the answer becomes the tool result.
    AnswerAsk {
        sid: Uuid,
        call_id: String,
        answer: String,
    },
    /// Input typed while the turn runs: queue it (steering = before the
    /// next model call; follow_up = only when the agent yields). The worker
    /// falls back to a normal turn when the session is idle.
    Steer {
        sid: Uuid,
        id: Uuid,
        blocks: Vec<ContentBlock>,
        follow_up: bool,
    },
    /// Pull a still-queued input back out (chip ✕).
    Unqueue {
        sid: Uuid,
        id: Uuid,
    },
    /// Hold (or release) the session's running turn at its next boundary.
    /// Nothing in flight is aborted; no new model call leaves until released.
    /// A queued steer releases the hold by its own nature (see `Steer`).
    SetPaused {
        sid: Uuid,
        paused: bool,
    },
    Files {
        sid: Uuid,
        path: String,
    },
    /// `dark` picks the syntect theme; highlighting runs in the worker so a
    /// cold syntect load or a big file never freezes a frame.
    FileContent {
        sid: Uuid,
        path: String,
        dark: bool,
    },
    GitLog(Uuid),
    /// Ask where HEAD is in the session directory: branch, short hash, and the
    /// branch the current one was probably cut from.
    GitHead(Uuid),
    /// The Changes panel: the file list of one comparison. The choice travels as
    /// a [`ChangesTarget`] and is resolved in the worker, because only git can
    /// turn "this branch's base" into a merge base or find a commit's parent.
    Changes {
        sid: Uuid,
        target: harness_core::git::ChangesTarget,
    },
    /// Both copies of one file of that comparison, for the split view. The
    /// comparison is the one the list was measured from, so a row can never open
    /// against a revision the panel no longer shows. `dark` picks the syntect
    /// theme; highlighting runs in the worker, as for a file tab.
    ChangesFile {
        sid: Uuid,
        cmp: harness_core::git::Comparison,
        path: String,
        dark: bool,
    },
    /// Every branch to offer as a comparison base.
    Branches(Uuid),
    /// Create a git worktree of this session's repository next to the project,
    /// on a new branch cut from HEAD (`carry` copies the uncommitted work in).
    /// `relocate` moves this session into it; otherwise a new session opens
    /// there, on the same model.
    CreateWorktree {
        sid: Uuid,
        branch: String,
        carry: bool,
        relocate: bool,
    },
    /// Delete a worktree session: archive it AND delete the worktree directory,
    /// leaving the branch and its commits alone. Offered only for a session
    /// whose `cwd` is a linked worktree, and sent only from the confirmation
    /// modal: whatever was uncommitted inside that directory goes with it.
    ArchiveWorktree {
        sid: Uuid,
    },
    /// Point this session at another working directory — the reverse of
    /// `CreateWorktree { relocate }` and the way back from a checkout that has
    /// been removed. The branch chip follows, because it only ever reads HEAD of
    /// wherever the session works. Refused unless the path is an existing
    /// absolute directory; the worker writes the row with `Store::set_session_cwd`
    /// (the only write that carries `cwd`), reopens the session there and toasts
    /// the branch the move landed on.
    MoveSession {
        sid: Uuid,
        cwd: String,
    },
    Todo(Uuid),
    /// Read the Subagents panel: every child of this session off disk, with the
    /// live flag from this process. The panel asks on opening and again at every
    /// turn boundary — a child that finished while nobody was looking would
    /// otherwise sit there claiming to still work.
    Subagents(Uuid),
    /// Read the Background panel: this session's rows off the registry, which is
    /// the only thing that knows what is running. Asked when the tab opens and
    /// again on every `BgJob` while it is open — a job starting, ending or being
    /// stopped is exactly the moment a row can go stale, and unlike the git-backed
    /// tabs this one has no turn boundary to wait for: a job ends whenever it
    /// ends, turn or no turn.
    Background(Uuid),
    /// Stop one of this session's background jobs. The registry's own sentence
    /// comes back as the toast — including when it says nothing was running.
    KillJob {
        sid: Uuid,
        id: String,
    },
    /// Re-read the chat of an IDLE session. A notice a background job writes by
    /// itself lands in the history with no stream deltas around it, so nothing
    /// else in a window that is not mid-turn would ever show it.
    RefreshChat(Uuid),
    /// Debug: serialize the exact LLM context (system prompt + stored history
    /// through build_context/to_wire) to a temp JSON and toast its path.
    DumpSession(Uuid),
}

/// The Changes panel needs no mode of its own either: what it compares is a
/// [`harness_core::git::ChangesTarget`], decided where the revisions are
/// decided, so the header and the git call cannot come from different moments.
#[derive(Debug)]
pub enum UiMsg {
    Sessions(Arc<Vec<SessionRow>>),
    /// Message-content hits for a search query; stale replies (query moved
    /// on) are dropped by the GUI comparing the echo.
    SessionHits {
        query: String,
        ids: Vec<Uuid>,
    },
    Providers(Vec<Provider>),
    /// `GET /v1/models` answered for the Providers form, which is the only
    /// reason to ask. It names the endpoint it came from and carries its own
    /// refusal: the probe now runs off the command pump, so it answers whenever it
    /// answers — and since `probing` is cleared only by this message, a refusal
    /// that travelled as a toast left the button showing "…" for the rest of the
    /// process.
    Probed {
        base_url: String,
        models: Vec<ModelInfo>,
        why: Option<String>,
    },
    SessionOpened(Box<ActiveInit>),
    /// One child session's own chat, built exactly the way a session's is (the
    /// worker is the one holding the store). The `String` is the agent type for
    /// the tab label.
    SubagentOpened(Box<ActiveInit>, String),
    /// The remembered children whose tabs are coming back: `(init, agent)` per
    /// child that still exists, in the order they were saved. A child deleted or
    /// archived since is simply not in the list — the tab is skipped, not invented.
    SubagentsOpened {
        rows: Vec<(ActiveInit, String)>,
        focus: Option<Uuid>,
    },
    /// The view this session was left in, read from `session_kv` while the
    /// session was being opened. Sent right after `SessionOpened`, and applied
    /// only while the new window is still untouched.
    ViewRestore {
        sid: Uuid,
        view: ViewState,
    },
    /// The store's answer about one session's tail: does the transcript end on
    /// something other than a finished answer? Drives the composer's Retry.
    TailState {
        sid: Uuid,
        broken: bool,
    },
    /// Every child of a session with the `task` call that made it. The live
    /// roster streams over the bus; a session reopened from disk has no bus
    /// history, so without this its children would be unopenable — they are in
    /// the database and in no tool block.
    SubagentRoster {
        sid: Uuid,
        kids: Vec<(Uuid, String, String)>,
    },
    /// Measured context budget of one session (header bar). Sent with the open,
    /// then kept fresh by `AgentEvent::ContextBudget`.
    ContextBudget {
        sid: Uuid,
        budget: ContextBudget,
    },
    Event(BusEvent),
    /// Every reply names the session it belongs to: the worker is async, and
    /// a reply must never land in whichever session happens to be active.
    Files {
        sid: Uuid,
        path: String,
        rows: Vec<FileRow>,
    },
    /// Listing failed; the path must not be re-requested every frame.
    FilesFailed(String),
    /// Which paths of the session's tree live outside git — the Files tab
    /// paints them gray. Rides along with the ROOT listing (the tree's
    /// re-read), so a turn boundary re-measures it and a status change
    /// repaints the tree instead of a cached colour. The two halves stay
    /// separate because the tree matches them differently: an ignored
    /// directory is one record (git never lists its contents), an untracked
    /// directory only ever appears through its files.
    GitOutside {
        sid: Uuid,
        untracked: Vec<String>,
        ignored: Vec<String>,
    },
    FileContent {
        sid: Uuid,
        path: String,
        lines: Option<Vec<crate::highlight::Line>>,
    },
    GitLog {
        sid: Uuid,
        commits: Vec<Commit>,
    },
    /// Why the commit list could not be listed, said where the list is shown.
    /// `UiMsg::Error` was a toast that vanished in five seconds, and an empty
    /// dropdown beside it is indistinguishable from a load still running.
    GitLogFailed {
        sid: Uuid,
        why: String,
    },
    /// Where HEAD is; `None` means the session directory is not a git repo.
    GitHead {
        sid: Uuid,
        head: Option<HeadRef>,
    },
    /// The Changes list. `pick` is the choice the worker was given, echoed back so
    /// the panel can tell an answer to its current question from an answer to the
    /// one it asked a moment ago; `cmp` is what that choice resolved to, and
    /// opening a file re-asks for THAT comparison, not for wherever the branch has
    /// moved to since. `detail` is the commit's own message when the comparison is
    /// one commit, because a change nobody can attribute is not a review.
    Changes {
        sid: Uuid,
        pick: harness_core::git::ChangesTarget,
        cmp: harness_core::git::Comparison,
        files: Vec<harness_core::git::ChangesFile>,
        detail: Option<harness_core::git::CommitDetail>,
    },
    /// One side is `None` when that copy does not exist (a new file, a deleted
    /// one, or a binary the panel cannot show). `rows` is the whole comparison
    /// already aligned: one entry per painted line, with a side empty where that
    /// copy has no line to face — the panes only paint it.
    ///
    /// `cmp` names WHICH question this answers. The path alone cannot: the same
    /// file opened under two commits is two tabs, and an answer that only says
    /// "this path" was handed to the first tab of that path — the older tab
    /// silently took the newer comparison, and the tab that had actually asked
    /// spun forever. `note` carries a failure too, for the same reason: a tab
    /// that cannot be answered has to stop looking like it still is.
    FileSides {
        sid: Uuid,
        path: String,
        cmp: harness_core::git::Comparison,
        left: Option<Vec<crate::highlight::Line>>,
        right: Option<Vec<crate::highlight::Line>>,
        rows: Vec<harness_core::diff::AlignedRow>,
        note: Option<String>,
    },
    /// What to offer as a comparison base.
    Branches {
        sid: Uuid,
        branches: Vec<String>,
    },
    /// The list could not be measured. The panel keeps the reason visible (not
    /// only in a toast that fades) and re-asks at the next turn boundary, never
    /// every frame.
    ChangesFailed(String),
    Todo {
        sid: Uuid,
        items: Vec<Value>,
    },
    /// The Subagents panel's rows, newest first.
    Subagents {
        sid: Uuid,
        rows: Vec<SubagentEntry>,
    },
    /// The read failed; the panel keeps its last rows and says what went wrong.
    SubagentsFailed {
        sid: Uuid,
        note: String,
    },
    /// The Background panel's rows: running first, newest first within a state.
    Background {
        sid: Uuid,
        rows: Vec<harness_core::jobs::JobView>,
    },
    /// The chat re-read from disk (see `UiCmd::RefreshChat`).
    ChatRows {
        sid: Uuid,
        msgs: Vec<RenderMsg>,
    },
    Toast(String),
    /// Current edit-tool mode (true = hashline); pushed at startup and
    /// after every SetEditMode.
    EditMode(bool),
    /// Current fold algorithm; pushed at startup and after every SetFoldAlgo.
    FoldAlgo(harness_core::compact::FoldAlgo),
    /// Current proxy setting; pushed at startup and after every SetProxy.
    Proxy(harness_core::types::ProxyConfig),
    /// The daemon holds no running turn for this session. Every "busy" in this
    /// client is optimistic - Send locks it before the worker starts the turn,
    /// `compact` before the summary call - and an optimistic lock with no unwind
    /// is a spinner that never stops. `Idle` arrives only if the daemon really
    /// took the session; this is the unwind for the commands that found or left
    /// nothing running.
    NotRunning(Uuid),
    Error(String),
}
