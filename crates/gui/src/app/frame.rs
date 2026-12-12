// One frame of the window: the order things are drawn in and what each region
// shows while the session is running, loading or broken.
//
// `render` is the whole painting pass. It reads state and never blocks: whatever
// is not on screen yet is asked for with a command and painted when it lands.

use super::*;

impl App {
    /// One full frame; separated from the eframe entry point so headless
    /// tests can drive it. `ui` is the root Ui (panels attach to it).
    /// The sections run in paint order; each region is a method of its own.
    pub(crate) fn render(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        let arrived = self.frame_start(ui, &ctx);
        self.apply_appearance(&ctx);
        self.header_panel(ui);
        let lpanel = egui::Panel::left("sessions")
            .default_size(270.0)
            .show(ui, |ui| {
                self.sessions_panel(ui);
            });
        self.panel_w = lpanel.response.rect.width();

        if self.active.is_some() {
            egui::Panel::right("side")
                .default_size(390.0)
                .show(ui, |ui| {
                    self.side_panel(ui);
                });
        }

        // Where the composer strip starts, measured fresh every frame — the toast
        // has to clear it, and the strip is painted only while the chat tab is
        // shown, so a stale answer would hang the toast in mid-air over a file.
        self.composer_top = None;
        self.central_panel(ui);
        self.settings_window(&ctx);
        self.new_session_modal(&ctx);
        self.move_session_modal(&ctx);
        self.worktree_modal(&ctx);
        self.archive_worktree_modal(&ctx);
        self.screenshot_pass(&ctx);
        self.toast_pass(&ctx);
        // The view is remembered here, not at exit: a window that is killed,
        // crashes or is closed by the restart helper has no exit that runs, and a
        // frame that only turned a spinner changes nothing to write (`flush_
        // view_state` compares before it sends).
        self.flush_view_state();

        // repaint cadence: fast while streaming, lazy otherwise
        if arrived > 0 {
            // something landed right after this frame's drain — don't make
            // it wait out the idle tick
            ctx.request_repaint();
        }
        if self.active.as_ref().map(|a| a.running).unwrap_or(false) {
            ctx.request_repaint_after(std::time::Duration::from_millis(80));
        } else {
            ctx.request_repaint_after(std::time::Duration::from_millis(1500));
        }
        self.sel_probe(&ctx);
    }

    /// The frame's intake: the worker's wake, the queue, the staleness
    /// re-read when the window is looked at, and the folder dialog's
    /// answer. Returns how many messages `drain` applied.
    fn frame_start(&mut self, ui: &mut Ui, ctx: &egui::Context) -> usize {
        // The worker can only wake a window that exists, and the Context is
        // here for the first time on this frame.
        self.install_wake_once(ctx);
        let arrived = self.drain(ctx);
        // A panel nobody re-reads goes stale quietly: while this window sits in
        // the background another instance can create, rename, archive or delete
        // a session, so the list is asked again the moment the window is looked
        // at. This is what replaces the refresh button in the list's header.
        let focused = ui.input(|i| i.focused);
        if focused && !self.was_focused {
            self.cmd(UiCmd::RefreshSessions);
            // The same staleness rule reaches the open chat: while the window
            // was in the background its transcript can have moved on — a turn
            // that ended, a notice written, another instance at work — so the
            // rows are asked for once, the way the list is.
            if let Some(a) = &self.active {
                let sid = a.session.id;
                self.cmd(UiCmd::RefreshChat(sid));
            }
        }
        self.was_focused = focused;
        if let Ok(dir) = self.folder_rx.try_recv() {
            // One dialog channel, two dialogs that can ask for a directory: the
            // move dialog wins while it is the one on screen.
            if self.move_open {
                self.move_cwd = dir;
            } else {
                self.new_cwd = dir;
            }
        }
        arrived
    }

    /// Appearance: the font scale, the theme, and keeping the highlighted
    /// tabs on the palette the page resolved to.
    fn apply_appearance(&mut self, ctx: &egui::Context) {
        // Appearance: capture the unscaled style once (after setup_fonts ran),
        // then apply the font scale whenever the user changed it. Scaling is
        // multiplicative from the captured base — rescaling the live style
        // would compound rounding every frame.
        if self.style_base.is_none() {
            self.style_base = Some((
                ctx.style_of(egui::Theme::Dark).as_ref().clone(),
                ctx.style_of(egui::Theme::Light).as_ref().clone(),
            ));
        }
        if self.font_applied != Some(self.font_px) {
            if let Some((dark, light)) = &self.style_base {
                let k = self.font_px / dark.text_styles[&egui::TextStyle::Body].size;
                for (theme, base) in [(egui::Theme::Dark, dark), (egui::Theme::Light, light)] {
                    let mut s = base.clone();
                    for fd in s.text_styles.values_mut() {
                        fd.size = (fd.size * k).round().max(6.0);
                    }
                    ctx.set_style_of(theme, s);
                }
            }
            self.font_applied = Some(self.font_px);
            save_look(&GuiLook {
                font_px: self.font_px,
                theme: self.theme.clone(),
            });
            ctx.request_repaint();
        }

        // A theme change is the settings page setting `self.theme`; everything
        // else happens here, so the click and a restart take the same path.
        if self.theme_applied != self.theme {
            apply_theme(ctx, &self.theme);
            self.theme_applied = self.theme.clone();
            save_look(&GuiLook {
                font_px: self.font_px,
                theme: self.theme.clone(),
            });
            ctx.request_repaint();
        }

        // …and the highlighted tabs have to follow it. This is the one place that
        // can notice BOTH ways the page changes colour: the settings page writing
        // `self.theme`, and `system` answering the OS at dusk with nobody having
        // clicked. It reads the RESOLVED `dark_mode`, not the preference, because
        // "system" is not a colour — and a tab holds lines syntect painted for ONE
        // palette, which on the other theme's page is 1.4:1 (see
        // `Active::retheme`). The first frame only records the page: the tabs that
        // ask for content will ask with this answer.
        let dark = ctx.global_style().visuals.dark_mode;
        match self.hl_dark {
            None => self.hl_dark = Some(dark),
            Some(painted) if painted != dark => {
                self.hl_dark = Some(dark);
                if let Some(a) = self.active.as_mut() {
                    let mut asks = Vec::new();
                    a.retheme(dark, &mut |c| asks.push(c));
                    for c in asks {
                        self.cmd(c);
                    }
                }
            }
            Some(_) => {}
        }
    }

    /// The header panel: identity and the turn's state, nothing else.
    fn header_panel(&mut self, ui: &mut Ui) {
        // The header only renders, so it borrows `self.active` immutably:
        // anything it changes is collected here and applied after the panel
        // (same pattern as the tab bar's activate/close).

        // The header carries identity and the turn's state, nothing else. The
        // session's title and directory used to be here (they are readable in
        // the session list), and so were the model picker, dump, compact and the
        // context bar — those moved down to the composer, because a turn is
        // started there and they are the instruments of a turn.
        egui::Panel::top("header").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.heading(
                    RichText::new("simple")
                        .color(Color32::from_rgb(74, 158, 255))
                        .strong(),
                );
                ui.heading(RichText::new("coding agent").strong());
                ui.separator();
                // No running-indicator up here: the session's row in the list
                // carries the spinner and the composer carries the Interrupt
                // button, and a third copy of the same state was just noise.
                if self.active.is_none() {
                    ui.label(RichText::new("self-hosted coding agent").weak().small());
                }
                // The open session's context, right of the wordmark: project,
                // title, path, branch — what the rows used to carry as captions
                // and the composer as a chip. Truncated to the space the
                // wordmark and the right cluster leave; the cluster (gear +
                // build stamp) is measured the frame before, because a
                // horizontal row hands a widget only what it asks for. Full
                // values on hover.
                if let Some(a) = self.active.as_ref() {
                    let cwd = a.session.cwd.clone();
                    let title = a.session.title.clone();
                    let branch = a.head.as_ref().map(|h| match &h.branch {
                        Some(b) => b.clone(),
                        None => format!("@{}", h.short),
                    });
                    let root = self.project_root_cached(&cwd);
                    let project = root
                        .as_ref()
                        .and_then(|p| p.file_name().map(|f| f.to_string_lossy().into_owned()));
                    let mut parts: Vec<String> = Vec::new();
                    if let Some(p) = &project {
                        parts.push(p.clone());
                    }
                    parts.push(title.clone());
                    parts.push(short_path(&cwd));
                    if let Some(b) = &branch {
                        parts.push(b.clone());
                    }
                    let mut tip: Vec<String> = Vec::new();
                    if let Some(p) = &project {
                        tip.push(p.clone());
                    }
                    tip.push(title);
                    tip.push(cwd.clone());
                    if let Some(b) = branch {
                        tip.push(b);
                    }
                    let w = (ui.available_width() - self.header_right_w - 12.0).max(120.0);
                    ui.add_sized(
                        egui::vec2(w, ui.available_height()),
                        egui::Label::new(RichText::new(parts.join("  ·  ")).weak().small())
                            .selectable(true),
                    )
                    .on_hover_text(tip.join("\n"));
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let gear = ui
                        .button("⚙")
                        .on_hover_text("settings: providers & models, font size");
                    if gear.clicked() {
                        self.settings_open = true;
                    }
                    // The build stamp, just left of the gear: «which version
                    // is this window?» answered where the eye already goes for
                    // settings. Weak and small — identity, not an instrument.
                    // The RTL block puts what is added second to the LEFT of
                    // the button, which is the side it was asked to sit on.
                    let stamp = ui
                        .label(RichText::new(crate::GIT_STAMP).monospace().weak().small())
                        .on_hover_text(format!(
                            "built from commit {} — a trailing * means tracked \
                             files had uncommitted changes when this binary was \
                             compiled",
                            crate::GIT_STAMP
                        ));
                    // The span the right cluster covers, for the context
                    // label's width next frame: gear + stamp, measured, not
                    // guessed — the stamp's length moves with the commit.
                    self.header_right_w = (stamp.rect.max.x - gear.rect.min.x).max(0.0) + 8.0;
                });
            });
        });
    }

    /// The central column: the tab bar, then the open tab's view — the
    /// chat and its composer, a file, a diff or a child.
    fn central_panel(&mut self, ui: &mut Ui) {
        egui::CentralPanel::default().show(ui, |ui| match &mut self.active {
            Some(a) => {
                let mut activate: Option<usize> = None;
                let mut close: Option<usize> = None;
                // The two things the tab's right-click menu can ask for that no
                // single × button can: keep this one and drop the rest, or drop
                // them all.
                let mut close_others: Option<usize> = None;
                let mut close_all = false;
                egui::ScrollArea::horizontal().show(ui, |ui| {
                    ui.horizontal(|ui| {
                        for (ix, t) in a.tabs.iter().enumerate() {
                            let label = match t {
                                CenterTab::Chat => "chat".to_string(),
                                CenterTab::Subagent(s) => {
                                    // The child's title is "scout: <assignment>".
                                    // The leading arrow reads as "a session of this
                                    // one"; the ellipsis while it runs is the honest
                                    // answer to "is it done yet".
                                    let mark = if s.chat.running { "…" } else { "" };
                                    format!(" > {}{mark}", ellipsize(&s.chat.session.title, 26))
                                }
                                CenterTab::File(f) => {
                                    let name = f.path.rsplit('/').next().unwrap_or(&f.path);
                                    name.to_string()
                                }
                                CenterTab::Changes(r) => {
                                    let name = r.path.rsplit('/').next().unwrap_or(&r.path);
                                    format!("{name} ±")
                                }
                            };
                            let hover = match t {
                                CenterTab::Subagent(sub) => Some(format!(
                                    "subagent `{}` · session {}",
                                    sub.agent,
                                    &sub.chat.session.id.to_string()[..8]
                                )),
                                _ => None,
                            };
                            let tab =
                                ui.selectable_label(a.tab_ix == ix, RichText::new(label).small());
                            let clicked = tab.clicked();
                            // Registered before the hover text, which consumes the
                            // response. The chat offers only "close all": it is the
                            // session itself, and it has no other tab to keep.
                            tab.context_menu(|ui| {
                                if ix != 0 && ui.button("close this tab").clicked() {
                                    close = Some(ix);
                                    ui.close();
                                }
                                if ix != 0
                                    && a.tabs.len() > 2
                                    && ui.button("close other tabs").clicked()
                                {
                                    close_others = Some(ix);
                                    ui.close();
                                }
                                if a.tabs.len() > 1 && ui.button("close all tabs").clicked() {
                                    close_all = true;
                                    ui.close();
                                }
                            });
                            if let Some(h) = hover {
                                tab.on_hover_text(h);
                            }
                            if clicked {
                                activate = Some(ix);
                            }
                            if ix != 0 {
                                let r = icon_button(ui, "×").on_hover_text("close tab");
                                if r.clicked() {
                                    close = Some(ix);
                                }
                            }
                        }
                    });
                });
                if let Some(ix) = activate {
                    a.tab_ix = ix;
                }
                if let Some(ix) = close {
                    a.close_tab(ix);
                }
                if let Some(keep) = close_others {
                    a.close_other_tabs(keep);
                }
                if close_all {
                    a.close_all_tabs();
                }
                ui.separator();
                let ix = a.tab_ix;
                if ix == 0 {
                    // The composer is its own bottom panel of the chat
                    // column, declared BEFORE the history ScrollArea so that
                    // it reserves its strip: the input field is then always on
                    // screen, whatever the history does above it, and a long
                    // draft grows upward by shrinking the history area (which
                    // is stuck to its own bottom, so the tail of the chat
                    // stays visible — same terminal-agent feel).
                    // Inside the ScrollArea the field was the LAST item, and
                    // egui silently drops `stick_to_bottom` on the frame a
                    // message is appended (the typing snap is an explicit
                    // scroll request), leaving the composer below the fold.
                    let focus_next = std::mem::take(&mut self.focus_input);
                    let tx = self.cmd_tx.clone();
                    // Only the display fields: the full Provider clone
                    // (api_key included) ran on every frame before.
                    let pairs: Vec<(Uuid, String, String)> = self
                        .providers
                        .iter()
                        .map(|p| (p.id, p.model.clone(), p.name.clone()))
                        .collect();
                    let comp = egui::Panel::bottom("composer").show(ui, |ui| {
                        composer_inline(
                            ui,
                            a,
                            &tx,
                            focus_next,
                            &mut self.input_rect,
                            &mut self.snap_chat,
                            &mut Tray {
                                providers: &pairs,
                                dump_rect: &mut self.dump_rect,
                                compact_rect: &mut self.compact_rect,
                                retry_rect: &mut self.retry_rect,
                                retry_ready: &mut self.retry_ready,
                                context_bar_rect: &mut self.context_bar_rect,
                                actions_rect: &mut self.actions_rect,
                                move_rect: &mut self.move_rect,
                                // The composer cannot open a modal (it does not own
                                // `App`), so it leaves the request here and the
                                // frame that made it applies it.
                                move_request: &mut self.move_request,
                            },
                        );
                    });
                    self.composer_top = Some(comp.response.rect.min.y);
                    ScrollArea::vertical()
                        // Salted with the session, because this id is the key egui
                        // stores the scroll offset under. Plain "chat" meant every
                        // session of the process shared ONE offset: scroll one
                        // transcript to its top and the next session opened at that
                        // same top - and coming back lost the place. A fresh state
                        // starts stuck to the end (`scroll_area.rs`: the default is
                        // `scroll_stuck_to_end: Vec2b::TRUE`), so a session seen for
                        // the first time opens at its bottom; and egui's memory is
                        // in-process only, so after a restart every session starts
                        // at its bottom again.
                        .id_salt(("chat", a.session.id))
                        .stick_to_bottom(true)
                        .auto_shrink([false, false])
                        .scroll_bar_visibility(
                            egui::scroll_area::ScrollBarVisibility::AlwaysVisible,
                        )
                        .show(ui, |ui| {
                            chat_body(ui, a, &mut self.cm_cache, &tx, &mut self.edit_user, false);
                            // A send must reveal the new row even when the
                            // user had scrolled up first. Instant (not
                            // animated): egui then counts the jump as "already
                            // at the end", so stickiness survives it.
                            if std::mem::take(&mut self.snap_chat) {
                                ui.scroll_to_cursor_animation(
                                    Some(egui::Align::BOTTOM),
                                    egui::style::ScrollAnimation::none(),
                                );
                            }
                        });
                } else {
                    match &a.tabs[ix] {
                        CenterTab::Changes(_) => Self::changes_view(ui, a, ix),
                        CenterTab::Subagent(_) => {
                            subagent_view(ui, a, ix, &mut self.cm_cache, &self.cmd_tx)
                        }
                        _ => Self::file_tab_view(ui, a, ix),
                    }
                }
            }
            None => self.welcome(ui),
        });
    }

    /// The settings window, when it is open.
    fn settings_window(&mut self, ctx: &egui::Context) {
        // Settings window: providers/models management + appearance.
        if self.settings_open {
            let mut open = true;
            let mut w = egui::Window::new("settings")
                .open(&mut open)
                .resizable(true)
                // Bounded in both directions, with a page inside that FILLS the
                // bounds - see `settings_page`, which carries the measured history
                // of what happens when the page instead shrinks to its content
                // (99 px, undraggable), caps them (568 px) or ignores them
                // (1052 px, off the bottom of this 1080-logical screen).
                .min_size(SETTINGS_MIN)
                .max_size(SETTINGS_MAX);
            if !self.settings_shown_once {
                // Opens AT its floor: 520x420 is what the author asked to open at
                // on 2026-11-29 (it had been opening 780 tall, "too tall" for the
                // page it shows), and it is the same number a drag may not go
                // below. `default_size` is only heard on the frame a window first
                // appears, which is why this is restated from app state and not
                // chained.
                w = w.default_pos([140.0, 90.0]).default_size(SETTINGS_MIN);
                self.settings_shown_once = true;
            }
            w.show(ctx, |ui| {
                // Pages on the left, their controls on the right, and both PLACED
                // at rects rather than flowed. `ui.horizontal` offers each child
                // only the height of its own row - `interact_size.y`, about 28 px -
                // and the page must be offered the window's height for the window
                // to keep it: flowed, it filled 28 px, the window measured the
                // page's floor, opened 468 px tall, and its scroll area had nothing
                // left to scroll. Everything used to be stacked in one scroll, and
                // finding the theme or the provider list meant reading the whole
                // window; that part is the tab column's job now.
                let avail = ui.available_rect_before_wrap();
                let nav_w = 132.0;
                let gutter = ui.spacing().item_spacing.x;
                let rule = ui.visuals().widgets.noninteractive.bg_stroke;
                let page_x = avail.min.x + nav_w + gutter;
                ui.scope_builder(
                    egui::UiBuilder::new()
                        .max_rect(egui::Rect::from_min_size(
                            avail.min,
                            egui::vec2(nav_w, avail.height()),
                        ))
                        .layout(egui::Layout::top_down(egui::Align::Min)),
                    |ui| {
                        ui.set_width(nav_w);
                        for (i, name) in
                            ["appearance", "tools", "providers & models", "proxy"].iter().enumerate()
                        {
                            if ui.selectable_label(self.settings_section == i, *name).clicked() {
                                self.settings_section = i;
                            }
                        }
                    },
                );
                // The rule between them, standing where the separator used to.
                ui.painter().vline(
                    page_x - gutter * 0.5,
                    avail.top()..=avail.bottom(),
                    rule,
                );
                ui.scope_builder(
                    egui::UiBuilder::new()
                        .max_rect(egui::Rect::from_min_size(
                            egui::pos2(page_x, avail.min.y),
                            egui::vec2((avail.max.x - page_x).max(40.0), avail.height()),
                        ))
                        .layout(egui::Layout::top_down(egui::Align::Min)),
                    |ui| {
                        // The floor, and the ceiling that is no longer there: both
                        // are the whole story of this window, and both live in
                        // `settings_page`.
                        settings_page().show(ui, |ui| match self.settings_section {
                            0 => {
                                ui.label(RichText::new("theme").strong().size(15.0));
                                ui.horizontal(|ui| {
                                    // The default first: this row is the only
                                    // place the choice is made, so its order is
                                    // part of what "system is the default" means.
                                    for (val, name) in [
                                        ("system", "system"),
                                        ("light", "light"),
                                        ("dark", "dark"),
                                    ] {
                                        if ui
                                            .selectable_label(self.theme == val, name)
                                            .clicked()
                                        {
                                            self.theme = val.to_string();
                                        }
                                    }
                                });
                                ui.label(
                                    RichText::new(
                                        "system follows the OS, including while the window is open",
                                    )
                                    .weak()
                                    .small(),
                                );
                                ui.add_space(12.0);
                                ui.label(RichText::new("font size").strong().size(15.0));
                                ui.add(egui::Slider::new(&mut self.font_px, 10.0..=28.0).suffix(" px"));
                                ui.label(
                                    RichText::new(
                                        "applied instantly to all text; saved across restarts",
                                    )
                                    .weak()
                                    .small(),
                                );
                            }
                            1 => {
                                ui.label(RichText::new("edit tool").strong().size(15.0));
                                let prev = self.edit_hashline;
                                egui::ComboBox::from_id_salt("edit-mode")
                                    .selected_text(if self.edit_hashline {
                                        "hashline"
                                    } else {
                                        "replace"
                                    })
                                    .show_ui(ui, |ui| {
                                        ui.selectable_value(
                                            &mut self.edit_hashline,
                                            false,
                                            "replace",
                                        );
                                        ui.selectable_value(
                                            &mut self.edit_hashline,
                                            true,
                                            "hashline",
                                        );
                                    });
                                if self.edit_hashline != prev {
                                    let on = self.edit_hashline;
                                    let _ = self.cmd_tx.send(UiCmd::SetEditMode(on));
                                }
                                settings_hint(
                                    ui,
                                    RichText::new(
                                        "hashline: read emits [path#TAG] + line numbers; edit applies \
                                         position-addressed patches (opt-in — smaller diffs for \
                                         models tuned on it)",
                                    )
                                    .weak()
                                    .small(),
                                );
                                ui.add_space(12.0);
                                ui.label(RichText::new("compaction").strong().size(15.0));
                                let prev_algo = self.fold_algo;
                                egui::ComboBox::from_id_salt("fold-algo")
                                    .selected_text(match self.fold_algo {
                                        harness_core::compact::FoldAlgo::Llm => "llm summary",
                                        harness_core::compact::FoldAlgo::Digest => "digest",
                                    })
                                    .show_ui(ui, |ui| {
                                        ui.selectable_value(
                                            &mut self.fold_algo,
                                            harness_core::compact::FoldAlgo::Llm,
                                            "llm summary",
                                        );
                                        ui.selectable_value(
                                            &mut self.fold_algo,
                                            harness_core::compact::FoldAlgo::Digest,
                                            "digest",
                                        );
                                    });
                                if self.fold_algo != prev_algo {
                                    let algo = self.fold_algo;
                                    let _ = self.cmd_tx.send(UiCmd::SetFoldAlgo(algo));
                                }
                                settings_hint(
                                    ui,
                                    RichText::new(
                                        "what writes the summary when the history is folded: a model \
                                         rewrites it (keeps the reasons, costs a request), or the \
                                         digest lifts files, commits, your own messages and a short \
                                         transcript out of the rows — no model call, same input, same \
                                         summary. Either way the folded rows stay in the database.",
                                    )
                                    .weak()
                                    .small(),
                                );
                            }
                            2 => self.providers_ui(ui),
                            _ => self.proxy_ui(ui),
                            });
                    },
                );
                // One advance for the whole window. The two columns are as tall as
                // the rect they were placed in, and that rect is the height the
                // window has to keep - the window measures this content, whatever
                // the bounds it was given (`settings_page`).
                ui.advance_cursor_after_rect(avail);
            });
            self.settings_open = open;
        }
    }

    /// The proxy page: the switch, the host and the port of the one global
    /// proxy every provider client is built with (daemon `build_client`), so
    /// a change here reaches the next turn without a restart.
    fn proxy_ui(&mut self, ui: &mut Ui) {
        ui.label(RichText::new("proxy").strong().size(15.0));
        let prev = self.proxy_enabled;
        ui.checkbox(
            &mut self.proxy_enabled,
            "send all provider traffic through it",
        );
        if self.proxy_enabled != prev {
            self.send_proxy();
        }
        ui.horizontal(|ui| {
            ui.add(
                TextEdit::singleline(&mut self.proxy_host)
                    .hint_text("host")
                    .min_size(egui::vec2(90.0, 24.0))
                    .desired_width(180.0),
            );
            ui.add(
                TextEdit::singleline(&mut self.proxy_port)
                    .hint_text("port")
                    .min_size(egui::vec2(50.0, 24.0))
                    .desired_width(64.0),
            );
        });
        // The port is the one field a person can get wrong silently, so the
        // reason the apply button stays off is said beside it — the same
        // rule the context-window field on the providers page follows.
        let port_ok = self.proxy_port.trim().parse::<u16>().is_ok();
        let host_ok = !self.proxy_host.trim().is_empty();
        ui.horizontal(|ui| {
            if ui
                .add_enabled(port_ok && host_ok, egui::Button::new("apply"))
                .clicked()
            {
                self.send_proxy();
            }
            if !port_ok && !self.proxy_port.trim().is_empty() {
                ui.label(
                    RichText::new("a port number")
                        .small()
                        .color(Color32::LIGHT_RED),
                );
            }
        });
        settings_hint(
            ui,
            RichText::new(
                "every request to a provider — a turn and the model list alike — goes through \
                 this HTTP proxy (CONNECT); with the switch off, or the fields empty, traffic \
                 goes direct. Saved daemon-wide: the next turn picks it up, no restart.",
            )
            .weak()
            .small(),
        );
    }

    /// One proxy form to the worker. A port that does not parse goes as 0,
    /// which `ProxyConfig::proxy_url` reads as "direct" — reachable only from
    /// the checkbox with a half-typed port, and the apply button (the path a
    /// typed port takes) refuses that shape.
    fn send_proxy(&self) {
        let _ = self.cmd_tx.send(UiCmd::SetProxy {
            enabled: self.proxy_enabled,
            host: self.proxy_host.trim().to_string(),
            port: self.proxy_port.trim().parse().unwrap_or(0),
        });
    }

    /// The new-session modal, when it is open.
    fn new_session_modal(&mut self, ctx: &egui::Context) {
        // New-session modal: name + working directory + model, so a session
        // can be born titled and on a non-default model.
        if self.show_new {
            let resp = egui::Modal::new(egui::Id::unique("new_session")).show(ctx, |ui| {
                ui.label(RichText::new("new session").strong().size(16.0));
                ui.add(
                    TextEdit::singleline(&mut self.new_title)
                        .desired_width(360.0)
                        .hint_text("name — optional, auto-named from the first message"),
                );
                // Working directory. In project mode it is the project's root —
                // or the worktree path once a valid branch is named — filled in
                // and locked: a session born here belongs to the project, not to
                // a directory the person picks. Elsewhere it is theirs to type
                // or browse to.
                let proj = self.new_project.clone();
                if let Some(proj) = proj {
                    let branch = self.new_branch.trim().to_string();
                    let effective = if !branch.is_empty()
                        && harness_core::git::validate_branch(&branch).is_ok()
                    {
                        worktree_preview(&proj, &branch)
                    } else {
                        proj
                    };
                    let mut locked = effective;
                    ui.add(
                        TextEdit::singleline(&mut locked)
                            .desired_width(316.0)
                            .interactive(false),
                    )
                    .on_hover_text("the session is born in this project's directory");
                } else {
                    ui.horizontal(|ui| {
                        ui.add(
                            TextEdit::singleline(&mut self.new_cwd)
                                .desired_width(316.0)
                                .hint_text("working directory — empty = temp scratch"),
                        );
                        // native folder dialog off the UI loop (see rfd note)
                        if ui.button("…").on_hover_text("choose a directory").clicked() {
                            let tx = self.folder_tx.clone();
                            let ctx = ui.ctx().clone();
                            std::thread::spawn(move || {
                                if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                                    let _ = tx.send(dir.to_string_lossy().into_owned());
                                }
                                ctx.request_repaint();
                            });
                        }
                    });
                }
                ui.horizontal(|ui| {
                    ui.add(
                        TextEdit::singleline(&mut self.new_branch)
                            .desired_width(204.0)
                            .hint_text("new branch, in a worktree — optional"),
                    );
                    ui.checkbox(&mut self.new_carry, "carry uncommitted")
                        .on_hover_text(
                            "copy the uncommitted changes and the untracked files into the new \
                         worktree; the source directory keeps its own copies",
                        );
                });
                let pending = self.new_branch.trim().to_string();
                if !pending.is_empty() {
                    // Project mode already shows the worktree path in the locked
                    // field above, so the line is only needed there for an
                    // invalid branch (to say why the directory stays the root).
                    let redundant = self.new_project.is_some()
                        && harness_core::git::validate_branch(&pending).is_ok();
                    if !redundant {
                        let line = match harness_core::git::validate_branch(&pending) {
                            Ok(()) => format!(
                                "worktree directory: {}",
                                worktree_preview(self.new_cwd.trim(), &pending)
                            ),
                            Err(e) => format!("{e}"),
                        };
                        ui.label(RichText::new(line).weak().small());
                    }
                }
                ui.horizontal(|ui| {
                    ui.label("model");
                    let current = self
                        .new_pair
                        .and_then(|id| {
                            self.providers
                                .iter()
                                .find(|p| p.id == id)
                                .map(|p| format!("{} · {}", p.name, p.model))
                        })
                        .unwrap_or_else(|| "default model".to_string());
                    egui::ComboBox::from_id_salt("new_pair")
                        .width(320.0)
                        .selected_text(current)
                        .show_ui(ui, |ui| {
                            for p in &self.providers {
                                let label = format!("{} · {}", p.name, p.model);
                                ui.selectable_value(&mut self.new_pair, Some(p.id), label);
                            }
                        });
                });
                if self.providers.is_empty() {
                    ui.label(
                        RichText::new("no model configured — add one in settings first")
                            .weak()
                            .small()
                            .color(egui::Color32::from_rgb(210, 153, 34)),
                    );
                }
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    let ready = self.new_pair.is_some();
                    if ui
                        .add_enabled(ready, egui::Button::new("start session"))
                        .clicked()
                    {
                        self.cmd(UiCmd::CreateSession {
                            cwd: self.new_cwd.trim().to_string(),
                            title: self.new_title.trim().to_string(),
                            pair_id: self.new_pair,
                            branch: self.new_branch.trim().to_string(),
                            carry: self.new_carry,
                        });
                        self.new_title.clear();
                        self.new_cwd.clear();
                        self.new_branch.clear();
                        self.new_project = None;
                        self.show_new = false;
                    }
                    if ui.button("cancel").clicked() {
                        self.close_new_session();
                    }
                });
            });
            if resp.should_close() {
                self.close_new_session();
            }
        }
    }

    /// The move-session dialog, and the composer request that opens it.
    fn move_session_modal(&mut self, ctx: &egui::Context) {
        // A `move to` pressed in the composer tray. The composer painter borrows
        // fields of the app and cannot open a modal, so it leaves the request and
        // this frame turns it into the dialog — in the same frame, so the press
        // and the dialog appear together.
        if let Some((sid, cwd)) = self.move_request.take() {
            self.move_open = true;
            self.move_sid = Some(sid);
            self.move_cwd = cwd;
        }

        // The move dialog. Changing a session's directory IS changing its branch:
        // the chip in the header reads HEAD of wherever the session works. So the
        // dialog names what lives where before the click — the target's branch,
        // that it is another worktree of the same repository, that there is no
        // repository to name — instead of letting a path typed by hand speak for
        // itself. The worker still refuses what this cannot check.
        if self.move_open {
            let from = self
                .active
                .as_ref()
                .filter(|a| Some(a.session.id) == self.move_sid)
                .map(|a| a.session.cwd.clone())
                .unwrap_or_default();
            let resp = egui::Modal::new(egui::Id::unique("move_session")).show(ctx, |ui| {
                ui.label(RichText::new("move this session").strong().size(16.0));
                if !from.is_empty() {
                    ui.label(format!("working directory now:\n{from}"));
                }
                ui.horizontal(|ui| {
                    ui.add(
                        TextEdit::singleline(&mut self.move_cwd)
                            .desired_width(360.0)
                            .hint_text("directory to work in"),
                    );
                    // native folder dialog off the UI loop (see rfd note)
                    if ui.button("…").on_hover_text("choose a directory").clicked() {
                        let tx = self.folder_tx.clone();
                        let ctx = ui.ctx().clone();
                        std::thread::spawn(move || {
                            if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                                let _ = tx.send(dir.to_string_lossy().into_owned());
                            }
                            ctx.request_repaint();
                        });
                    }
                });
                // Read AFTER the edit: the line and the button speak of the path
                // as it stands in this frame, not of the one before the keystroke.
                let target = self.move_cwd.trim().to_string();
                let (line, can) = describe_move(&from, &target);
                ui.label(
                    RichText::new(line)
                        .weak()
                        .small()
                        .color(egui::Color32::from_rgb(210, 153, 34)),
                );
                ui.label(
                    "the conversation, its history and its model stay as they are; the \
                     branch chip follows the new directory. Files already open in tabs \
                     keep the paths they were opened by.",
                );
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    let go = ui.add_enabled(can, egui::Button::new("move"));
                    if self.move_confirm_rect != Some(go.rect) {
                        self.move_confirm_rect = Some(go.rect);
                        ui.ctx().request_repaint();
                    }
                    if go.clicked() {
                        if let Some(sid) = self.move_sid {
                            self.cmd(UiCmd::MoveSession { sid, cwd: target });
                        }
                        self.move_open = false;
                    }
                    if ui.button("cancel").clicked() {
                        self.move_open = false;
                    }
                });
            });
            if resp.should_close() {
                self.move_open = false;
            }
        }
    }

    /// The new-worktree dialog, when it is open.
    fn worktree_modal(&mut self, ctx: &egui::Context) {
        // The worktree dialog: a branch name, one checkbox, and the two ways to
        // use the result. The directory it will create is shown before the click —
        // a path chosen by a rule nobody can see is a surprise waiting to fire.
        if self.wt_open {
            let here = self
                .active
                .as_ref()
                .map(|a| a.session.cwd.clone())
                .unwrap_or_default();
            let resp = egui::Modal::new(egui::Id::unique("new_worktree")).show(ctx, |ui| {
                ui.label(RichText::new("new worktree").strong().size(16.0));
                let branch = self.wt_branch.trim().to_string();
                ui.add(
                    TextEdit::singleline(&mut self.wt_branch)
                        .desired_width(300.0)
                        .hint_text("branch to cut from HEAD"),
                );
                ui.checkbox(&mut self.wt_carry, "carry uncommitted changes")
                    .on_hover_text(
                        "copy the uncommitted work and the untracked files in; the source \
                     directory keeps its own copies",
                    );
                let valid =
                    !branch.is_empty() && harness_core::git::validate_branch(&branch).is_ok();
                if !branch.is_empty() {
                    let line = match harness_core::git::validate_branch(&branch) {
                        Ok(()) => format!("directory: {}", worktree_preview(&here, &branch)),
                        Err(e) => format!("{e}"),
                    };
                    ui.label(
                        RichText::new(line)
                            .weak()
                            .small()
                            .color(egui::Color32::from_rgb(210, 153, 34)),
                    );
                }
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    let fire = |me: &mut App, relocate: bool| {
                        if let Some(a) = &me.active {
                            me.cmd(UiCmd::CreateWorktree {
                                sid: a.session.id,
                                branch: branch.clone(),
                                carry: me.wt_carry,
                                relocate,
                            });
                        }
                        me.wt_open = false;
                    };
                    if ui
                        .add_enabled(valid, egui::Button::new("create · move this session"))
                        .on_hover_text("this conversation goes on inside the worktree")
                        .clicked()
                    {
                        fire(self, true);
                    }
                    if ui
                        .add_enabled(valid, egui::Button::new("create · new session"))
                        .on_hover_text("this session stays put; a new one opens in the worktree")
                        .clicked()
                    {
                        fire(self, false);
                    }
                    if ui.button("cancel").clicked() {
                        self.wt_open = false;
                    }
                });
            });
            if resp.should_close() {
                self.wt_open = false;
            }
        }
    }

    /// The worktree-deletion confirmation, when one waits.
    fn archive_worktree_modal(&mut self, ctx: &egui::Context) {
        // The confirmation of the one row action that loses something OUTSIDE the
        // session: a worktree's directory. It spells out the directory, the branch
        // and what cannot be recovered — the menu word is "delete", and a word
        // that is harmless for an ordinary session must not be the whole
        // disclosure of a directory being erased.
        if let Some(ask) = self.archive_wt.clone() {
            let resp = egui::Modal::new(egui::Id::unique("archive_worktree")).show(ctx, |ui| {
                ui.label(
                    RichText::new("delete this session and its worktree")
                        .strong()
                        .size(16.0),
                );
                ui.label(format!("directory to delete:\n{}", ask.path));
                match &ask.branch {
                    Some(b) => ui.label(format!(
                        "the branch {b} and its commits stay. The conversation stays too: a \
                         deleted session is still readable, and restore puts it back in \
                         the active list."
                    )),
                    None => ui.label(
                        "head here is detached, so no branch names what was committed in \
                         it: commit or branch it first, or those commits go with the \
                         directory. The conversation stays — a deleted session is still \
                         readable.",
                    ),
                };
                ui.label(
                    RichText::new(
                        "anything uncommitted inside that directory is deleted with it. \
                         This cannot be undone from here.",
                    )
                    .color(egui::Color32::from_rgb(248, 81, 73)),
                );
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if ui.button("delete").clicked() {
                        self.cmd(UiCmd::ArchiveWorktree { sid: ask.sid });
                        // A chat whose directory is being deleted would keep
                        // pointing its file tabs and Review at files that are
                        // gone; the row itself stays in the list.
                        if self.active.as_ref().map(|a| a.session.id) == Some(ask.sid) {
                            self.active = None;
                        }
                        self.worktrees.remove(&ask.sid);
                        self.archive_wt = None;
                    }
                    if ui.button("cancel").clicked() {
                        self.archive_wt = None;
                    }
                });
            });
            if resp.should_close() {
                self.archive_wt = None;
            }
        }
    }

    /// The SCA_SHOT pass: write the frame when a screenshot was asked for.
    fn screenshot_pass(&mut self, ctx: &egui::Context) {
        self.frames += 1;
        let shot_path = if self.frames >= self.shot_frame {
            match (&mut self.shot, self.shot_every) {
                (Some(base), Some(every)) => {
                    if (self.frames - self.shot_frame).is_multiple_of(every) {
                        eprintln!("SHOT f={} panel_w={:.0}", self.frames, self.panel_w);
                        let mut p = base.clone();
                        p.set_extension(format!("f{}", self.frames));
                        Some(p)
                    } else {
                        None
                    }
                }
                (slot @ Some(_), None) => slot.take(),
                (None, _) => None,
            }
        } else {
            None
        };
        if let Some(path) = shot_path {
            {
                ctx.request_screenshot(move |img| {
                    let w = img.width() as u32;
                    let h = img.height() as u32;
                    let buf = img.as_raw().to_vec(); // RGBA (premultiplied)
                    let job = move || -> anyhow::Result<()> {
                        use image::ImageEncoder as _;
                        let enc = image::codecs::png::PngEncoder::new(std::io::BufWriter::new(
                            std::fs::File::create(&path)?,
                        ));
                        enc.write_image(&buf, w, h, image::ExtendedColorType::Rgba8)?;
                        eprintln!("SCA_SHOT: wrote {path:?}");
                        Ok(())
                    };
                    if let Err(e) = job() {
                        eprintln!("SCA_SHOT: {e}");
                    }
                });
            }
        }
    }

    /// The toast: a notification that stays 30 s, hung above the composer.
    fn toast_pass(&mut self, ctx: &egui::Context) {
        // A notification stays 30 s. Five seconds was gone before a person looked
        // back at the window, and the operations that end quietly — a session
        // deleted, a background job finished — left nothing readable behind. It
        // carries its own × so the long time costs nothing to clear, and it hangs
        // above the composer strip, whose controls would otherwise sit under its
        // paint for half a minute.
        let toast = self.error.clone();
        if let Some((msg, t, ok)) = toast {
            let now = ctx.input(|i| i.time);
            if now - t >= TOAST_SECS {
                self.error = None;
            } else {
                // The second net: error sources cut response bodies to a readable
                // excerpt, but a long message would still paint whole here — a
                // probe of a mistyped URL once carried a 5.6 KB HTML page, and
                // the toast outgrew the window.
                let msg = if msg.chars().count() > TOAST_MSG_MAX {
                    let head: String = msg.chars().take(TOAST_MSG_MAX).collect();
                    format!("{head}…")
                } else {
                    msg
                };
                let color = if ok {
                    Color32::from_rgb(70, 200, 120)
                } else {
                    Color32::LIGHT_RED
                };
                let lift = self
                    .composer_top
                    .map(|top| (ctx.input(|i| i.content_rect().max.y) - top).max(0.0) + 12.0)
                    .unwrap_or(12.0);
                let mut dismissed = false;
                egui::Area::new(egui::Id::unique("toast"))
                    .anchor(egui::Align2::RIGHT_BOTTOM, [-12.0, -lift])
                    .constrain(true)
                    .show(ctx, |ui| {
                        egui::Frame::popup(ui.style()).show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(msg).color(color));
                                if ui.small_button("×").on_hover_text("dismiss").clicked() {
                                    dismissed = true;
                                }
                            });
                        });
                    });
                if dismissed {
                    self.error = None;
                } else {
                    // One wake-up at the moment it retires, not a repaint every
                    // frame for the whole half minute.
                    ctx.request_repaint_after(std::time::Duration::from_secs_f64(
                        TOAST_SECS - (now - t),
                    ));
                }
            }
        }
    }

    /// Diagnostics for the 2026-12-08 copy and scroll reports. The selection
    /// state lives inside egui's label-selection plugin with no public handle
    /// to its contents, so the window watches it from outside: one line per
    /// appearance and disappearance in perf.log, plus the clipboard text
    /// whenever it changes while a selection was alive a frame ago. A
    /// selection that vanishes on scroll, or a copy carrying more than the
    /// highlight, leaves a trace here instead of a theory in a chat.
    fn sel_probe(&mut self, ctx: &egui::Context) {
        if cfg!(test) {
            // Headless tests render this same `render`; the probe is for the
            // live window, and its log belongs to the live window.
            return;
        }
        let has = ctx
            .plugin_opt::<egui::text_selection::LabelSelectionState>()
            .map(|h| h.lock().has_selection())
            .unwrap_or(false);
        match (self.sel_probe_prev, has) {
            (Some(false), true) => {
                let (msgs, running) = self
                    .active
                    .as_ref()
                    .map(|a| (a.msgs.len(), a.running))
                    .unwrap_or((0, false));
                crate::lifecycle::perf(&format!(
                    "sel-probe: selection appeared (msgs={msgs} running={running})"
                ));
            }
            (Some(true), false) => {
                let (msgs, running) = self
                    .active
                    .as_ref()
                    .map(|a| (a.msgs.len(), a.running))
                    .unwrap_or((0, false));
                crate::lifecycle::perf(&format!(
                    "sel-probe: selection GONE (msgs={msgs} running={running})"
                ));
            }
            _ => {}
        }
        // During a drag with a live selection: the pointer per frame. The T3
        // report (highlight right, copy wrong) can only be decoded by knowing
        // whether the "back" movement reached the app at all and where it
        // landed — so the pointer is written for every pointer-down frame of
        // such a drag. Gated to those frames; ordinary scrolling leaves none.
        if has
            && ctx.input(|i| i.pointer.any_down())
            && let Some(pos) = ctx.input(|i| i.pointer.interact_pos())
        {
            crate::lifecycle::perf(&format!(
                "sel-probe: drag frame ptr=({:.0},{:.0})",
                pos.x, pos.y
            ));
        }
        if (has || self.sel_probe_prev == Some(true))
            && let Some(text) = clipboard_text()
            && self.sel_probe_clip.as_deref() != Some(text.as_str())
        {
            let head: String = text.chars().take(120).collect();
            crate::lifecycle::perf(&format!("sel-probe: clipboard now {head:?}"));
            self.sel_probe_clip = Some(text);
        }
        self.sel_probe_prev = Some(has);
    }
}

/// The OS clipboard as text, best effort: a failed read is silence, not a line.
/// `~/...` when the path lives under the home directory, the path itself
/// otherwise: the header has little room and the home prefix is the part
/// every line repeats.
fn short_path(cwd: &str) -> String {
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .map(std::path::PathBuf::from);
    if let Some(home) = home
        && let Ok(rel) = std::path::Path::new(cwd).strip_prefix(&home)
    {
        return format!("~/{}", rel.to_string_lossy());
    }
    cwd.to_string()
}

fn clipboard_text() -> Option<String> {
    arboard::Clipboard::new().ok()?.get_text().ok()
}

impl eframe::App for App {
    /// The window is covered or minimized: eframe runs THIS pass and no `ui`
    /// pass, so the queue has to be applied here. Without it a turn that ends
    /// while nobody can see the window waits, unannounced, until the window is
    /// looked at again — the worker's wake brings the event loop around, and
    /// this was the pass that was not listening.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.drain(ctx);
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        self.render(ui);
    }
}
