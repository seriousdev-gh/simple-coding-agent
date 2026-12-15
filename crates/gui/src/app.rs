//! egui application state and rendering. All async work happens in the
//! worker (main.rs); the UI only sends commands and folds replies/events in.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use egui::text::LayoutJob;
use egui::{Color32, Context, FontId, Response, RichText, ScrollArea, Sense, TextEdit, Ui};
use egui_commonmark::CommonMarkCache;
use egui_commonmark::CommonMarkViewer;
use serde_json::Value;
use uuid::Uuid;

use harness_core::agent::{AgentConfig, ContextBudget, MIN_USABLE_WINDOW};
use harness_core::compact;
use harness_core::daemon::Daemon;
use harness_core::git::{Commit, HeadRef};
use harness_core::text::ellipsize;
use harness_core::types::*;

/// How long a notification stays on screen. Long enough to be read AFTER a person
/// looked away and came back — what announces itself is what finished while
/// nobody was watching — and short enough that an unanswered error does not sit
/// on the window for ever. The card carries its own × for whoever wants the space
/// back sooner (see the toast in `frame`).
pub(crate) const TOAST_SECS: f64 = 30.0;

/// A notification message longer than this is cut with an ellipsis before it
/// is painted: a toast must never outgrow the window it hangs over — a probe
/// of a mistyped provider URL once carried a 5.6 KB HTML error page (see
/// `body_excerpt` in the provider, which cuts the body at the source).
pub(crate) const TOAST_MSG_MAX: usize = 400;

// ---------------------------------------------------------------------------
// The app split by what a part does. A module that hands its names to the rest
// of the crate is re-exported below (`pub(crate) use`); one that only serves
// this module tree is imported privately, which keeps it out of the crate.
// ---------------------------------------------------------------------------
/// Protocol between the two threads: `UiCmd` out to the worker, `UiMsg` back.
mod protocol;
pub(crate) use protocol::*;
/// What the chat renders: the mapped history, the per-turn render model, and the helpers that build them.
mod model;
pub(crate) use model::*;
/// Tab plumbing: what the centre and side panels can show, and what was open when the app last ran.
mod tabs;
pub(crate) use tabs::*;
/// One open session: its history, composer state, tabs and the files it is reviewing.
mod active;
pub(crate) use active::*;
/// The context-usage dot in the header: an `egui::Widget` and its geometry.
mod context_bar;
use context_bar::*;
/// Markdown and table layout for assistant text.
mod markdown;
pub(crate) use markdown::*;
/// Clickable file mentions in the chat: the scan that rewrites them into
/// links, the destinations they carry, and the colour they wear.
mod file_links;
pub(crate) use file_links::*;
/// The diff pane: its items, its sides and the code that paints both.
mod pane;
/// Markdown → plain text for the per-message copy button.
mod plain_text;
pub(crate) use pane::*;
/// The input strip: the field, its menu and the attachment tray.
mod composer;
use composer::*;
/// The message list and the subagent view.
mod chat;
use chat::*;
/// What the centre panel shows: a file or the working-copy review.
mod center;
/// The session list, its dialogs and the welcome screen.
mod sessions;
use sessions::*;
/// Folding worker replies and events into the app, and waking the UI for it.
mod drain;
/// `eframe::App`: what a frame does, in the order the panels are drawn.
mod frame;
/// The providers page.
mod providers;
/// The side panel: the three tabs and the file tree inside Files.
mod side_panel;
/// Fonts, colours, the icon, and the settings file that carries them.
mod theme;
pub(crate) use theme::*;

// ---------------------------------------------------------------------------
// Win32 taskbar flash (notifications)
// ---------------------------------------------------------------------------

/// Minimal user32 surface for `FlashWindowEx`; user32 already links through
/// the winit stack, the explicit `#[link]` keeps it honest standalone.
#[cfg(windows)]
mod flash {
    #[repr(C)]
    pub struct FlashWindowInfo {
        pub cb_size: u32,
        pub hwnd: *mut core::ffi::c_void,
        pub dw_flags: u32,
        pub u_count: u32,
        pub dw_timeout: u32,
    }

    /// Blink caption and taskbar button…
    pub const FLASHW_ALL: u32 = 3;
    /// …until the window comes to the foreground again.
    pub const FLASHW_TIMER_NOFG: u32 = 12;

    #[link(name = "user32")]
    unsafe extern "system" {
        pub fn FlashWindowEx(pfi: *mut FlashWindowInfo) -> i32;
        pub fn FindWindowW(class: *const u16, window: *const u16) -> *mut core::ffi::c_void;
        pub fn GetForegroundWindow() -> *mut core::ffi::c_void;
        pub fn GetWindowThreadProcessId(hwnd: *mut core::ffi::c_void, pid: *mut u32) -> u32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        pub fn GetCurrentProcessId() -> u32;
    }
}

// ---------------------------------------------------------------------------
// Waking the window from another thread
// ---------------------------------------------------------------------------

// The windows a thread other than the event loop may need to wake. In the app
// there is one; a test that renders its own Context registers another, which is
// why this is a list — waking asks every window that ever framed, never "the
// last one", so a test cannot be disturbed by one that ran before it.
//
// The need: the worker answers on a channel, and a channel is not an event.
// With nothing streaming, this app repaints once per 1500 ms, so an answer that
// was ready in 26 ms went on the screen up to 1500 ms later. That gap — not the
// reading of the data — is what "a session opens slowly" was: `perf.log` on
// 2026-11-30 logged clicks at 1502, 1504 and 1504 ms for sessions whose open
// took 26 ms to serve.
static WAKE_CTX: std::sync::Mutex<Vec<egui::Context>> = std::sync::Mutex::new(Vec::new());

/// Register this window so threads that are not the event loop can wake it.
pub fn install_wake(ctx: &egui::Context) {
    WAKE_CTX.lock().unwrap().push(ctx.clone());
}

/// Nudge every registered window to take another frame. The worker calls it
/// after it puts a message on the channel; a no-op while no window has framed,
/// which is how it has to be — there is nothing to wake yet.
pub fn wake_ui() {
    for ctx in WAKE_CTX.lock().unwrap().iter() {
        ctx.request_repaint();
    }
}

/// The pause mark: two upright bars where a spinner would be. Painted as
/// shapes rather than a glyph because the window's font is a subset and the
/// "⏸" codepoint is not in it — two filled rects always draw. Sized to the
/// rect it is given (the list badge is 13 px, the chat spinner row taller),
/// centred in it.
pub(super) fn pause_glyph(ui: &Ui, rect: egui::Rect, color: Color32) {
    let bar_w = (rect.width() * 0.28).max(2.0);
    let gap = (rect.width() * 0.24).max(2.0);
    let h = rect.height() * 0.62;
    let total = bar_w * 2.0 + gap;
    let x0 = rect.center().x - total / 2.0;
    let y0 = rect.center().y - h / 2.0;
    let radius = egui::CornerRadius::same(1);
    ui.painter().rect_filled(
        egui::Rect::from_min_size(egui::pos2(x0, y0), egui::vec2(bar_w, h)),
        radius,
        color,
    );
    ui.painter().rect_filled(
        egui::Rect::from_min_size(egui::pos2(x0 + bar_w + gap, y0), egui::vec2(bar_w, h)),
        radius,
        color,
    );
}

/// The green a finished turn's ✔ wears: the same green the subagent panel
/// gives an answered child (`SubagentEntry::state`).
pub(super) const DONE_GREEN: Color32 = Color32::from_rgb(94, 168, 122);
/// The amber a failed turn's ⚠ wears: the same amber the attention counter
/// and the "?" badge are painted in.
pub(super) const WARN_AMBER: Color32 = Color32::from_rgb(210, 153, 34);

/// The done mark: a check stroke where a spinner would be, for a session whose
/// turn ended while another was on screen. Painted as a path for the same
/// reason `pause_glyph` is — the window's font is a subset and the "✔"
/// codepoint is not in it. Drawn in the SQUARE inscribed in the rect, not the
/// rect itself: the badge column is 18 wide and the row 13 tall, and a check
/// stretched across both is a stretched check (the author's screenshot,
/// 2026-12-15).
pub(super) fn check_glyph(ui: &Ui, rect: egui::Rect, color: Color32) {
    let side = rect.width().min(rect.height());
    let sq = egui::Rect::from_center_size(rect.center(), egui::vec2(side, side));
    let w = (side * 0.16).clamp(1.5, 2.5);
    let pts = vec![
        egui::pos2(sq.left() + side * 0.10, sq.top() + side * 0.52),
        egui::pos2(sq.left() + side * 0.38, sq.top() + side * 0.76),
        egui::pos2(sq.right() - side * 0.08, sq.top() + side * 0.24),
    ];
    ui.painter()
        .add(egui::Shape::line(pts, egui::Stroke::new(w, color)));
}

/// The warning mark: a triangle with an exclamation point inside, for a
/// session whose turn ended in an error. Shapes, not a glyph, for the same
/// reason `pause_glyph` is; OUTLINED rather than filled because the "!" has
/// to read against whatever the row is painted on, and a stroke always does.
/// The same inscribed square as `check_glyph`: a triangle stretched to the
/// badge column's 18 px is a wide flat triangle (the author's screenshot,
/// 2026-12-15).
pub(super) fn warn_glyph(ui: &Ui, rect: egui::Rect, color: Color32) {
    let side = rect.width().min(rect.height());
    let sq = egui::Rect::from_center_size(rect.center(), egui::vec2(side, side));
    let w = (side * 0.11).clamp(1.2, 2.0);
    let cx = sq.center().x;
    let tri = vec![
        egui::pos2(cx, sq.top() + side * 0.10),
        egui::pos2(sq.left() + side * 0.05, sq.bottom() - side * 0.08),
        egui::pos2(sq.right() - side * 0.05, sq.bottom() - side * 0.08),
    ];
    let p = ui.painter();
    p.add(egui::Shape::convex_polygon(
        tri,
        Color32::TRANSPARENT,
        egui::Stroke::new(w, color),
    ));
    p.add(egui::Shape::line_segment(
        [
            egui::pos2(cx, sq.top() + side * 0.38),
            egui::pos2(cx, sq.top() + side * 0.58),
        ],
        egui::Stroke::new(w, color),
    ));
    p.add(egui::Shape::circle_filled(
        egui::pos2(cx, sq.top() + side * 0.74),
        w * 0.62,
        color,
    ));
}

// ---------------------------------------------------------------------------
// App
// ---------------------------------------------------------------------------

pub struct App {
    cmd_tx: tokio::sync::mpsc::UnboundedSender<UiCmd>,
    msg_rx: crossbeam_channel::Receiver<UiMsg>,
    sessions: Arc<Vec<SessionRow>>,
    providers: Vec<Provider>,
    active: Option<Active>,
    // forms
    new_cwd: String,
    /// Optional name typed in the new-session modal (empty → auto-titled
    /// from the first message).
    new_title: String,
    /// Model pair pre-selected in the new-session modal (None → default).
    new_pair: Option<Uuid>,
    /// The new-session modal window (opened from the panel ＋ or welcome).
    show_new: bool,
    /// The "new worktree" dialog: the branch to cut, whether the uncommitted
    /// work comes along, and whether this session moves in or a new one opens.
    wt_open: bool,
    wt_branch: String,
    wt_carry: bool,
    /// The "move this session" modal: which session, and the directory it should
    /// work in. Opening a move is opening a BRANCH change too — the chip reads
    /// HEAD of the cwd — so the dialog shows what the target's HEAD is before the
    /// click, read off the files git wrote (`git::checkout_head`, no process).
    move_open: bool,
    move_sid: Option<Uuid>,
    move_cwd: String,
    /// A `move to` pressed in the composer menu, waiting for the frame that owns
    /// `App` to turn it into the open modal. The composer painter gets a `Tray`
    /// of borrowed fields, not the app, and a borrowed field cannot open a modal.
    move_request: Option<(Uuid, String)>,
    /// New-session dialog: an optional branch, created BEFORE the session so the
    /// session is born inside the worktree.
    new_branch: String,
    new_carry: bool,
    /// The project the new-session dialog was opened from (a group's ＋), if
    /// any. When set, the dialog's working directory is this project's root —
    /// filled in automatically and locked (it is derived, not typed), and a
    /// branch turns it into the worktree path shown below. `None` for the
    /// plain ＋, where the directory is the person's to pick.
    new_project: Option<String>,
    /// Sessions whose turn is parked on an unanswered `ask`, by the call id of
    /// that question (drives the "?" badge in the list and the notify-once
    /// guard). The id matters: it is what tells an answered question apart from
    /// one still open while the same turn keeps running.
    ask_waiting: std::collections::HashMap<Uuid, String>,
    /// Sessions whose turn ended while this window was showing ANOTHER session,
    /// until the person opens them: the list bolds their title and wears a ✔
    /// (`check_glyph`), so a finished turn is seen without unfolding every
    /// project. In memory only — a restart is not a reading.
    unviewed: HashSet<Uuid>,
    /// Sessions whose last turn ended in an error, until it is retired: the
    /// list's attention counter and a ⚠ (`warn_glyph`) on the row — marked
    /// wherever the error ended, the session on screen included. A later turn
    /// ending clean retires it, and so does opening the session.
    errors: HashSet<Uuid>,
    /// The width the header's right cluster (gear + build stamp) covered in
    /// the previous frame: the open session's context label is handed
    /// everything left of it, and a horizontal row hands a widget only what
    /// it asks for, so the cluster is measured, not guessed.
    header_right_w: f32,
    /// cwd → its HEAD branch, cached like `worktrees`: every painted row's
    /// tooltip names the branch, and the tooltip is read off the files git
    /// wrote once per directory, not once per frame.
    branches: HashMap<String, Option<String>>,
    /// Unsent composer text and its pasted images, per session, while the app
    /// runs. Switching sessions must not swallow a half-typed message.
    drafts: std::collections::HashMap<Uuid, (String, Vec<String>)>,
    /// Native window handle (HWND) as usize; resolved lazily for the
    /// taskbar-flash half of notifications — which is Windows-only code, so on
    /// another target the field is written and never read, legitimately.
    #[cfg_attr(not(windows), allow(dead_code))]
    hwnd: isize,
    /// Selection probe (diagnostics for the 2026-12-08 copy and scroll
    /// reports): the previous frame's selection presence and the clipboard
    /// text last seen while a selection was alive. `sel_probe` in frame.rs
    /// writes both; the UI never reads them.
    sel_probe_prev: Option<bool>,
    sel_probe_clip: Option<String>,
    p_name: String,
    p_url: String,
    p_key: String,
    p_model: String,
    /// The context window of the entry being added or edited, as TEXT: the field
    /// is typed into and filled from a fetched list, so the raw string is what a
    /// person sees mid-edit, and it is parsed where the entry is saved. The stored
    /// number is the budget of every session on that entry afterwards, and nothing
    /// in a running turn ever rewrites it.
    p_window: String,
    /// Pair being edited in the settings form (None → adding a new one).
    p_editing: Option<Uuid>,
    /// True when the add/save row should mark the pair as default model.
    p_default: bool,
    /// Models fetched from the form endpoint (ProbeModels result).
    probed: Vec<ModelInfo>,
    probing: bool,
    error: Option<(String, f64, bool)>,
    /// The top edge of the composer strip as THIS frame laid it out (None when no
    /// strip was painted: a file tab, or no session at all). The toast hangs above
    /// it, because a card parked on the tray hides the model picker and the
    /// session's actions behind its paint — and at 30 s it would do it for half a
    /// minute.
    composer_top: Option<f32>,
    focus_input: bool,
    pub(crate) input_rect: Option<egui::Rect>,
    /// The composer tray's manual-compaction button. Recording the rect is not
    /// only a test seam: it is how the "a widget moved into view, paint the frame
    /// that shows it" rule is checked at all.
    compact_rect: Option<egui::Rect>,
    /// The composer tray's Retry button, and whether the transcript's tail says
    /// there is something to repeat. The flag is the store's answer
    /// (`UiMsg::TailState`), never an inference from the events that happened to
    /// stream past while this window was open.
    retry_rect: Option<egui::Rect>,
    retry_ready: bool,
    /// The composer tray's context-fill bar.
    context_bar_rect: Option<egui::Rect>,
    /// The tray's `dump` button, and the repaint trigger that keeps it inside
    /// the panel once the tray row has grown.
    dump_rect: Option<egui::Rect>,
    /// The composer tray's one menu button: the session's instruments
    /// (`retry` · `compact` · `dump` · `move to`) behind a single control, in the
    /// place the three buttons used to take. The item rects are recorded the same
    /// way — they exist only while the menu is open, which is exactly when a test
    /// or a finger can press them.
    actions_rect: Option<egui::Rect>,
    /// The `move to` item and the dialog's confirm button, for the same reason.
    move_rect: Option<egui::Rect>,
    move_confirm_rect: Option<egui::Rect>,
    /// Set by a send, consumed by the chat ScrollArea: jump to the tail so
    /// the new row is visible even when the user had scrolled up.
    pub(crate) snap_chat: bool,
    /// Shared markdown cache across frames (highlighting happens in the
    /// worker; the UI never loads syntect).
    cm_cache: CommonMarkCache,
    /// (session id, live title buffer) while a list row is in rename mode.
    renaming: Option<(Uuid, String)>,
    /// Request focus on the rename editor exactly once, when rename starts.
    rename_focus: bool,
    /// Whether the window held the focus last frame: the sessions list is
    /// re-read when it comes back. Another instance can create, rename, archive
    /// or delete a session meanwhile, and nothing else would notice. Starts as
    /// though focus had been here, so the first frame is not a return.
    was_focused: bool,
    /// The confirmation modal for the only destructive row action: which
    /// session, the worktree directory it will delete, the branch it will not.
    archive_wt: Option<ArchiveAsk>,
    /// Cached "this session's cwd is a linked worktree", per session. The row is
    /// painted every frame and the answer is a filesystem read; the cache is
    /// dropped whenever the session list is re-read, so a directory that has
    /// since been deleted stops offering the button.
    worktrees: std::collections::HashMap<Uuid, Option<harness_core::git::LinkedWorktree>>,
    /// The entry being edited is already the default — the default checkbox
    /// is disabled for it (un-checking could only no-op: one entry must stay
    /// default, and switching is done via ☆ on another row).
    p_editing_is_default: bool,
    /// The settings window opened at least once — only the first time gets
    /// the default placement/size, afterwards egui remembers the user's.
    settings_shown_once: bool,
    /// (user message id, draft, focus-on-first-frame) while a chat row is in
    /// rewind-edit mode.
    edit_user: Option<(Uuid, String, bool)>,
    /// The settings window (providers/models + appearance).
    settings_open: bool,
    /// The landing-page logo, decoded once from the baked PNG (see `welcome`).
    logo_tex: Option<egui::TextureHandle>,
    /// The space the landing page was offered, for the headless test that checks
    /// the mark really is centered in it (same pattern as `context_bar_rect`).
    #[cfg(test)]
    landing_avail: Option<egui::Rect>,
    /// edit-tool mode mirror for the settings combo (source of truth is the
    /// daemon; UiMsg::EditMode syncs it).
    edit_hashline: bool,
    /// Fold-algorithm mirror for the settings combo (source of truth is the
    /// daemon; UiMsg::FoldAlgo syncs it).
    fold_algo: harness_core::compact::FoldAlgo,
    /// Proxy mirrors for the settings page (source of truth is the daemon's
    /// settings table; UiMsg::Proxy syncs them). The port is TEXT for the same
    /// reason `p_window` is: it is typed into, and parsed where it is sent.
    proxy_enabled: bool,
    proxy_host: String,
    proxy_port: String,
    /// Body font size in px; persisted, applied multiplicatively to all text
    /// styles on change.
    font_px: f32,
    /// The unscaled style captured once before the first scale — rescaling a
    /// already-scaled style would drift by a rounding factor every frame.
    style_base: Option<(egui::Style, egui::Style)>,
    /// `SCA_SHOT=<path>`: one native viewport screenshot on the 3rd frame
    /// (ground-truth UI capture when external screen grabs are defeated by
    /// the GPU compositor).
    shot: Option<std::path::PathBuf>,
    /// `SCA_SHOT_EVERY=n`: repeat shots into `<path>.<frameN>.png`.
    shot_every: Option<u32>,
    panel_w: f32,
    /// Frame at which SCA_SHOT fires (SCA_SHOT_FRAME; default 3 — right
    /// after first layout; raise it to screenshot after scripted input).
    shot_frame: u32,
    frames: u32,
    /// When a click on a session row asked for a chat, so the answer can say how
    /// long the reader waited (`perf.log`).
    open_at: Option<std::time::Instant>,
    /// This window's Context once it has been registered with `wake_ui`. The
    /// same Context comes back on every frame, so it is registered on the first
    /// one only — the registry is per window, not per frame.
    wake: Option<egui::Context>,
    /// Results of the native folder dialog (rfd on a spawned future).
    folder_tx: crossbeam_channel::Sender<String>,
    folder_rx: crossbeam_channel::Receiver<String>,
    /// Session-list filter; content hits arrive async per query.
    search: String,
    search_hits: Vec<Uuid>,
    /// Which half of the session list the panel shows — live rows or deleted
    /// ones. A delete only archives the row, so BOTH kinds live in the store
    /// for ever; this picks what the list is made of, and it is the way back to
    /// a session that was deleted by mistake.
    pub session_list: SessionList,

    /// The one project the session list has expanded, by project key (the
    /// nameless first group uses the empty key). `None` — the default — keeps
    /// every project collapsed, and opening one is an accordion that closes
    /// whatever was open before it. A search overrides this and shows whatever
    /// matches, folded or not.
    project_expanded: Option<String>,
    /// cwd → its project root, cached for the painting: the list asks this for
    /// every row every frame, and `git::project_root` is a filesystem walk.
    /// Dropped and re-read whenever the session list is re-read (same reason
    /// as `worktrees`), so a repository that appears or moves is noticed.
    project_roots: HashMap<String, Option<std::path::PathBuf>>,

    /// The font size currently baked into the context (restyle only on change;
    /// None = nothing applied yet — NaN comparisons silently killed the very
    /// first application, so the saved size never loaded at startup).
    font_applied: Option<f32>,
    /// One of "dark" | "light" | "system", persisted next to the font size.
    /// `theme_applied` is what the context is showing right now, so noticing a
    /// click is one string comparison - and the click path and the startup path
    /// end up in the same `apply_theme`.
    theme: String,
    theme_applied: String,
    /// The dark-or-light answer the open tabs' highlighted lines were painted
    /// for, as the context RESOLVED it (None until the first frame). `theme` alone
    /// cannot answer this: "system" is a preference, not a colour, and the OS can
    /// flip it while nobody clicks anything.
    hl_dark: Option<bool>,
    /// Which page the settings window's left column has selected: 0 Appearance,
    /// 1 Tools, 2 Providers & models, 3 Proxy.
    settings_section: usize,
    /// Sessions spawned by another session, seen since this window opened.
    /// A child is a normal session, so its `Idle` would otherwise notify "turn
    /// finished" once per child: the notification a person waits for is the
    /// spawner's. Fail-open — a child not in the set notifies like any session.
    subagent_sids: HashSet<Uuid>,
}

impl App {
    /// Register this window with `wake_ui` — on its first frame, once. Returns
    /// whether this call was the one that registered it.
    fn install_wake_once(&mut self, ctx: &egui::Context) -> bool {
        if self.wake.is_none() {
            install_wake(ctx);
            self.wake = Some(ctx.clone());
            true
        } else {
            false
        }
    }

    pub fn new(
        cmd_tx: tokio::sync::mpsc::UnboundedSender<UiCmd>,
        msg_rx: crossbeam_channel::Receiver<UiMsg>,
    ) -> Self {
        let folder = crossbeam_channel::unbounded();
        let look = load_look();
        Self {
            cmd_tx,
            msg_rx,
            sessions: Arc::new(Vec::new()),
            providers: Vec::new(),
            active: None,
            new_cwd: String::new(),
            new_title: String::new(),
            new_pair: None,
            wt_open: false,
            wt_branch: String::new(),
            wt_carry: true,
            move_open: false,
            move_sid: None,
            move_cwd: String::new(),
            move_request: None,
            new_branch: String::new(),
            new_carry: false,
            new_project: None,
            ask_waiting: std::collections::HashMap::new(),
            unviewed: HashSet::new(),
            header_right_w: 0.0,
            errors: HashSet::new(),
            branches: HashMap::new(),
            drafts: std::collections::HashMap::new(),
            hwnd: 0,
            sel_probe_prev: None,
            sel_probe_clip: None,
            p_name: String::new(),
            p_url: String::new(),
            p_key: String::new(),
            p_model: String::new(),
            p_window: AgentConfig::default().context_window.to_string(),
            p_editing: None,
            p_default: true,
            probed: Vec::new(),
            probing: false,
            error: None,
            composer_top: None,
            focus_input: false,
            open_at: None,
            wake: None,
            input_rect: None,
            compact_rect: None,
            retry_rect: None,
            retry_ready: false,
            context_bar_rect: None,
            dump_rect: None,
            actions_rect: None,
            move_rect: None,
            move_confirm_rect: None,
            snap_chat: false,
            cm_cache: CommonMarkCache::default(),
            renaming: None,
            rename_focus: false,
            was_focused: true,
            archive_wt: None,
            worktrees: Default::default(),
            p_editing_is_default: false,
            edit_user: None,
            settings_shown_once: false,
            settings_open: false,
            #[cfg(test)]
            landing_avail: None,
            logo_tex: None,
            edit_hashline: false,
            fold_algo: harness_core::compact::FoldAlgo::default(),
            proxy_enabled: false,
            proxy_host: String::new(),
            proxy_port: String::new(),
            font_px: look.font_px,
            theme: look.theme.clone(),
            theme_applied: look.theme,
            // Nothing highlighted yet: the first frame records the page, it does
            // not re-ask for a theme it has never painted.
            hl_dark: None,
            settings_section: 0,
            style_base: None,
            shot: std::env::var_os("SCA_SHOT").map(std::path::PathBuf::from),
            // SCA_NEW=1 opens the new-session modal immediately — the
            // screenshot seam for verifying the form end to end
            show_new: std::env::var("SCA_NEW").is_ok(),
            shot_every: std::env::var("SCA_SHOT_EVERY")
                .ok()
                .and_then(|v| v.parse().ok()),
            panel_w: 0.0,
            shot_frame: std::env::var("SCA_SHOT_FRAME")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(3),
            frames: 0,
            folder_tx: folder.0,
            folder_rx: folder.1,
            search: String::new(),
            search_hits: Vec::new(),
            session_list: SessionList::Active,
            project_expanded: None,
            project_roots: HashMap::new(),

            font_applied: None,
            subagent_sids: HashSet::new(),
        }
    }

    fn cmd(&self, c: UiCmd) {
        let _ = self.cmd_tx.send(c);
    }

    /// Send the session's view to the store when — and only when — it differs
    /// from what was last sent there. Runs every frame for the same reason the
    /// panels are re-read every boundary: the window can stop existing without
    /// running anything else.
    fn flush_view_state(&mut self) {
        // Decided while holding the session, sent after letting go: the command
        // channel belongs to `self` too.
        let mut changed = None;
        if let Some(a) = self.active.as_mut() {
            let v = ViewState::of(a);
            if a.last_saved_view.as_ref() != Some(&v) {
                a.last_saved_view = Some(v.clone());
                changed = Some((a.session.id, v));
            }
        }
        if let Some((sid, view)) = changed {
            self.cmd(UiCmd::SaveView { sid, view });
        }
    }

    /// Open the new-session modal from the panel's ＋ or the welcome pane: no
    /// project, so the working directory is the person's to pick (and the kept
    /// cwd draft survives — second sessions usually live in the same place).
    fn open_new_session(&mut self) {
        self.new_project = None;
        // carry uncommitted starts OFF on every open: copying the source's
        // uncommitted state is a deliberate choice, not a default.
        self.new_carry = false;
        self.preselect_pair();
        self.show_new = true;
    }

    /// Open the same modal from a project's ＋: the working directory is the
    /// project's root, filled in and locked (`new_project`), and a branch turns
    /// it into the worktree path. The draft cwd is replaced, because a session
    /// born here belongs to THIS project, not to whatever was typed last.
    fn open_new_session_in_project(&mut self, project: String) {
        self.new_cwd = project.clone();
        self.new_project = Some(project);
        self.new_carry = false;
        self.preselect_pair();
        self.show_new = true;
    }

    /// The new-session dialog is going away — created, cancelled, or dismissed.
    /// A working directory the PROJECT filled in is not a draft the person
    /// typed: it must not survive into the next plain open, where it would sit
    /// in the editable field as if they had picked it. A cwd they typed
    /// themselves does survive (see `open_new_session`).
    fn close_new_session(&mut self) {
        if self.new_project.is_some() {
            self.new_cwd.clear();
        }
        self.new_project = None;
        self.show_new = false;
    }

    /// Pre-select the model pair the new-session modal opens on: the default
    /// entry, or the first one alive. A dead leftover selection falls back too.
    fn preselect_pair(&mut self) {
        let alive = |id: &Uuid| self.providers.iter().any(|p| p.id == *id);
        self.new_pair = self
            .new_pair
            .filter(alive)
            .or_else(|| self.providers.iter().find(|p| p.is_default).map(|p| p.id))
            .or_else(|| self.providers.first().map(|p| p.id));
    }

    /// Our own window handle, found by title once and kept. Zero until the
    /// first search — and zero again when the window that search finds belongs
    /// to somebody else: `FindWindowW` matches on title whatever process drew
    /// it, so a headless test would otherwise take the app's window for its own.
    #[cfg_attr(not(windows), allow(dead_code))]
    fn window_hwnd(&mut self) -> isize {
        #[cfg(windows)]
        if self.hwnd == 0 {
            let title: Vec<u16> = "Simple Coding Agent"
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            let hwnd = unsafe { flash::FindWindowW(std::ptr::null(), title.as_ptr()) };
            if !hwnd.is_null() {
                let mut pid = 0u32;
                unsafe { flash::GetWindowThreadProcessId(hwnd, &mut pid) };
                if pid == unsafe { flash::GetCurrentProcessId() } {
                    self.hwnd = hwnd as isize;
                }
            }
        }
        self.hwnd
    }

    /// May this process announce anything out of window? On Windows, only the
    /// process that owns the window: a headless test runs the same drain, finds
    /// the app's window by title, and would put real toasts on the user's
    /// desktop for events that happened nowhere but in the test. Everywhere
    /// else there is no title lookup to get wrong.
    fn may_notify(&mut self) -> bool {
        #[cfg(windows)]
        {
            self.window_hwnd() != 0
        }
        #[cfg(not(windows))]
        {
            true
        }
    }

    /// Is anybody looking? Asked of the OS where there is an OS answer, because
    /// egui's own focus flag is a memory in the pass that matters: a minimized
    /// window receives no input at all, and the logic-only pass leaves the last
    /// real frame's input untouched.
    fn is_looking(&mut self, ctx: &egui::Context) -> bool {
        #[cfg(windows)]
        {
            let hwnd = self.window_hwnd();
            if hwnd != 0 {
                return unsafe { flash::GetForegroundWindow() } == hwnd as *mut core::ffi::c_void;
            }
        }
        ctx.input(|i| i.focused)
    }

    /// Out-of-window attention: a toast plus a taskbar blink. Callers fire
    /// it only while the window is unfocused; the blink still lands when
    /// the OS suppresses toasts (focus assist).
    fn notify_outside(&mut self, summary: &str, body: &str) {
        if !self.may_notify() {
            return;
        }
        let (s, b) = (summary.to_string(), body.to_string());
        std::thread::spawn(move || {
            // WinRT delivery can block for tens of ms — never on the UI loop
            let _ = notify_rust::Notification::new()
                .appname("Simple Coding Agent")
                .summary(&s)
                .body(&b)
                .show();
        });
        #[cfg(windows)]
        {
            self.window_hwnd();
            if self.hwnd != 0 {
                let mut fi = flash::FlashWindowInfo {
                    cb_size: std::mem::size_of::<flash::FlashWindowInfo>() as u32,
                    hwnd: self.hwnd as *mut core::ffi::c_void,
                    dw_flags: flash::FLASHW_ALL | flash::FLASHW_TIMER_NOFG,
                    u_count: 5,
                    dw_timeout: 0,
                };
                unsafe { flash::FlashWindowEx(&mut fi) };
            }
        }
    }

    /// One-line title for notifications: the session's title when known.
    fn session_name(&self, sid: Uuid) -> String {
        self.sessions
            .iter()
            .find(|r| r.session.id == sid)
            .map(|r| r.session.title.clone())
            .unwrap_or_else(|| "session".to_string())
    }
}

// A test can name its OWN settings file, and that choice is per THREAD, not
// process-wide. `SCA_GUI_SETTINGS` is process-wide, so a test that set it moved
// every test running beside it onto that path, and `save_look` — which reads the
// variable at the moment of a click — wrote one test's settings into another
// test's file. That is how a theme assert started failing in a test that never
// touched the theme ("clicking Light left the window dark"), and no amount of
// retaking the same temp path fixes a race over one shared variable.
thread_local! {
    static TEST_SETTINGS_PATH: std::cell::RefCell<Option<std::path::PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

// ---------------------------------------------------------------------------
// Headless render tests: drive App::render through egui::Context::run with
// synthetic input events — no window, no GPU.
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests;

#[cfg(test)]
mod worker_tests;

#[cfg(test)]
mod emoji_tests;

#[cfg(test)]
mod markdown_tests;

#[cfg(test)]
mod edit_mode_tests;

#[cfg(test)]
mod fold_algo_tests;

#[cfg(test)]
mod probe_answer_tests;
