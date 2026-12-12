// The settings window's page: the list of providers, the form that edits one, and
// the model list that an endpoint answers with.
//
// Every field of the form is a command away from the daemon, and nothing here
// waits: a probe answers when it answers, into `UiMsg::Probed`.

use super::*;

impl App {
    /// The provider/model entry management block; shared by the welcome pane
    /// and the settings window.
    pub(super) fn providers_ui(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            if ui.small_button("refresh").clicked() {
                self.cmd(UiCmd::RefreshProviders);
            }
        });
        settings_hint(
            ui,
            RichText::new("one entry = one endpoint + one model; duplicate the entry to add another model of the same server")
                .weak()
                .small(),
        );
        self.provider_rows(ui);

        ui.separator();
        ui.label(
            RichText::new(if self.p_editing.is_some() {
                "edit entry"
            } else {
                "add entry"
            })
            .strong(),
        );
        // The fields ASK for what they are worth and take what is left, rather
        // than being sized by `add_sized`: a fixed width inside a horizontal row
        // is that row's FLOOR, and the floors of these rows are what the settings
        // window is measured against when it decides how narrow it may open.
        ui.horizontal(|ui| {
            ui.add(
                TextEdit::singleline(&mut self.p_name)
                    .hint_text("name")
                    .min_size(egui::vec2(70.0, 24.0))
                    .desired_width(140.0),
            );
            ui.add(
                TextEdit::singleline(&mut self.p_key)
                    .hint_text("api key (opt)")
                    .password(true)
                    .min_size(egui::vec2(70.0, 24.0))
                    .desired_width(160.0),
            );
        });
        ui.horizontal(|ui| {
            ui.add(
                TextEdit::singleline(&mut self.p_url)
                    .hint_text("http://localhost:8000/v1")
                    .min_size(egui::vec2(110.0, 24.0))
                    // 240 + the "fetch models" button is what fits the ~366 px the
                    // page has in a 520-wide window: at 280 the row measured 380 and
                    // the settings window opened 534 px wide.
                    .desired_width(240.0),
            );
            let can_probe = !self.p_url.trim().is_empty() && !self.probing;
            if ui
                .add_enabled(
                    can_probe,
                    egui::Button::new(if self.probing { "…" } else { "fetch models" }),
                )
                .clicked()
            {
                self.probing = true;
                self.cmd(UiCmd::ProbeModels {
                    base_url: self.p_url.trim().to_string(),
                    api_key: Some(self.p_key.clone()).filter(|k| !k.trim().is_empty()),
                });
            }
        });
        // A model whose server states no window is a fact the form has to tell
        // out loud, so the row collects the warning and the code after the row
        // shows it (a `&mut self` call inside this closure would fight the
        // borrow of `self.probed` it iterates).
        if let Some(w) = self.model_combo_row(ui) {
            self.error = Some((w, ui.ctx().input(|i| i.time), false));
        }
        ui.horizontal(|ui| {
            ui.label(RichText::new("context window").weak());
            ui.add(
                TextEdit::singleline(&mut self.p_window)
                    .hint_text("tokens")
                    .min_size(egui::vec2(60.0, 24.0))
                    // A row of its own on purpose: every other row of this form is
                    // at the width the settings window is measured against, and a
                    // field squeezed next to the model combo would have widened the
                    // whole window (see the width notes above those rows).
                    .desired_width(78.0),
            );
            // Why the save button stays off is said beside the field rather than
            // left to be guessed: this is the one field a person usually does not
            // type by hand, and a greyed-out button with no reason reads as a
            // broken form.
            match self.p_window.trim().parse::<u64>() {
                Ok(w) if w < MIN_USABLE_WINDOW => ui.label(
                    RichText::new(format!("at least {} tokens", MIN_USABLE_WINDOW))
                        .small()
                        .color(Color32::LIGHT_RED),
                ),
                Err(_) => ui.label(
                    RichText::new("a number of tokens")
                        .small()
                        .color(Color32::LIGHT_RED),
                ),
                Ok(_) => ui.label(RichText::new("tokens, per session").weak().small()),
            }
        });
        self.save_row(ui);
    }

    /// The list of entries: one row per endpoint, its two lines, and the
    /// buttons beside the endpoint.
    fn provider_rows(&mut self, ui: &mut Ui) {
        let rows: Vec<(Uuid, bool, String, String, String)> = self
            .providers
            .iter()
            .map(|p| {
                (
                    p.id,
                    p.is_default,
                    p.name.clone(),
                    p.model.clone(),
                    p.base_url.clone(),
                )
            })
            .collect();
        for (pid, is_default, name, model, base_url) in rows {
            // One entry takes TWO lines: `name · model` above its endpoint, the
            // buttons beside the endpoint. On a single line this row asked for
            // 390 px of window - a model id and a base URL are each one
            // unbreakable word - and the settings window opens 520 wide, so the
            // row is what gives way. Nothing is elided: all of it stays readable.
            ui.horizontal(|ui| {
                let star = ui
                    .selectable_label(is_default, if is_default { "★" } else { "☆" })
                    .on_hover_text("set as default model");
                if star.clicked() {
                    self.cmd(UiCmd::SetDefaultProvider(pid));
                }
                ui.label(RichText::new(format!("{name} · {model}")).strong());
            });
            ui.horizontal(|ui| {
                ui.label(RichText::new(base_url).weak().small());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("×").clicked() {
                        self.cmd(UiCmd::DeleteProvider(pid));
                    }
                    if ui.small_button("edit").clicked() {
                        self.p_editing = Some(pid);
                        self.p_editing_is_default = is_default;
                        // full record (incl. key) only when editing starts
                        if let Some(p) = self.providers.iter().find(|q| q.id == pid) {
                            self.p_name = p.name.clone();
                            self.p_url = p.base_url.clone();
                            self.p_key = p.api_key.clone().unwrap_or_default();
                            self.p_model = p.model.clone();
                            self.p_default = p.is_default;
                            // What the entry carries NOW - not what some fetch
                            // said years ago: the form shows the stored number,
                            // and only an edit of this field changes it.
                            self.p_window = p.context_window.to_string();
                        }
                        self.probed.clear();
                    }
                    if ui.small_button("check").clicked() {
                        self.cmd(UiCmd::CheckProvider(pid));
                    }
                });
            });
        }
        if self.providers.is_empty() {
            settings_hint(
                ui,
                RichText::new("no model entries yet — add one below (self-hosted OpenAI-compatible endpoint: vLLM, …).")
                    .weak()
                    .italics(),
            );
        }
    }

    /// The model combo box and the model field: picking a model fills the
    /// window field from the probe; the warning it collects is returned and
    /// the caller shows it.
    fn model_combo_row(&mut self, ui: &mut Ui) -> Option<String> {
        let mut warn: Option<String> = None;
        ui.horizontal(|ui| {
            egui::ComboBox::from_id_salt("entry-model")
                // No fixed width here: `ComboBox::width` is the button's MINIMUM
                // width (`show_widget` hands it to `min_size`), so this one call
                // decided the narrowest the settings window could ever be - 300 px
                // of combo box plus the 160 px field beside it was the 468 px of
                // page that opened the window 622 wide on this tab alone.
                .selected_text(if self.p_model.is_empty() {
                    "— model (fetch or type below) —".to_string()
                } else {
                    self.p_model.clone()
                })
                .show_ui(ui, |ui| {
                    for m in &self.probed {
                        let label = match m.context_length {
                            Some(c) => format!("{} · {} ctx", m.id, c),
                            None => m.id.clone(),
                        };
                        if ui.selectable_label(self.p_model == m.id, label).clicked() {
                            // Picking the SAME model again is not a new decision.
                            // The field then holds the number this entry already
                            // carries - or one a person typed and meant - and a
                            // probe that has nothing to say does not get to spend
                            // it. Asked about, kept or filled: never silently.
                            let same_model = self.p_model == m.id;
                            self.p_model = m.id.clone();
                            // Choosing a model fills the window too, from the
                            // answer this very model came in with: this is the ONE
                            // moment a machine is allowed to write the number every
                            // later session on this entry is budgeted against, and
                            // it happens only because a person picked the model.
                            // Below the believable floor the server's number is not
                            // a small window but a reply about nothing.
                            let fallback = AgentConfig::default().context_window;
                            // The daemon's own answer to "did the server state a
                            // window worth believing": one definition, so this form
                            // and every other reader of a probe cannot disagree
                            // about what counts as an answer.
                            match Daemon::probed_window(&self.probed, &m.id) {
                                Some(w) => self.p_window = w.to_string(),
                                None => {
                                    let kept = self.p_window.clone();
                                    if !same_model {
                                        self.p_window = fallback.to_string();
                                    }
                                    warn = Some(if same_model {
                                        format!(
                                            "{} states no context window - keeping the {} tokens already on this entry",
                                            m.id, kept
                                        )
                                    } else {
                                        // Said out loud: a quiet 128000 beside a
                                        // model that really serves 262144 is the
                                        // mistake this field exists to prevent.
                                        format!(
                                            "{} states no context window - budgeting {} tokens until you change it",
                                            m.id, fallback
                                        )
                                    });
                                }
                            }
                        }
                    }
                    if self.probed.is_empty() {
                        ui.weak("no list yet — fetch first");
                    }
                });
            ui.add(
                TextEdit::singleline(&mut self.p_model)
                    .hint_text("model id")
                    .min_size(egui::vec2(70.0, 24.0))
                    // 130, not 160: this row (the model combo box plus this field)
                    // was the last one still wider than the page - 368 px of page
                    // opened the window 522 wide against its 520 floor.
                    .desired_width(130.0),
            );
        });
        warn
    }

    /// The default checkbox and the save/cancel pair.
    fn save_row(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            // One entry must always be default, so un-checking the current
            // default could only silently no-op — disable it instead.
            ui.add_enabled_ui(!self.p_editing_is_default, |ui| {
                ui.checkbox(&mut self.p_default, "default model for new sessions");
            });
            let window = self
                .p_window
                .trim()
                .parse::<u64>()
                .ok()
                .filter(|w| *w >= MIN_USABLE_WINDOW);
            let ok = !self.p_name.trim().is_empty()
                && !self.p_url.trim().is_empty()
                && !self.p_model.trim().is_empty()
                // A window under the believable floor is a mistake rather than a
                // preference, so the button stays off: the worker refuses the same
                // number, and a form that offered it would be a form that lies.
                && window.is_some();
            let save_label = if self.p_editing.is_some() {
                "save"
            } else {
                "add"
            };
            if ui.add_enabled(ok, egui::Button::new(save_label)).clicked() {
                // `ok` above is exactly this number existing; returning rather than
                // unwrapping keeps any path from storing a window of nothing.
                let Some(context_window) = window else { return };
                match self.p_editing {
                    Some(id) => self.cmd(UiCmd::UpdateProvider {
                        id,
                        name: self.p_name.trim().to_string(),
                        base_url: self.p_url.trim().to_string(),
                        api_key: Some(self.p_key.clone()).filter(|k| !k.trim().is_empty()),
                        model: self.p_model.trim().to_string(),
                        context_window,
                    }),
                    None => self.cmd(UiCmd::AddProvider {
                        name: self.p_name.trim().to_string(),
                        base_url: self.p_url.trim().to_string(),
                        api_key: Some(self.p_key.clone()).filter(|k| !k.trim().is_empty()),
                        model: self.p_model.trim().to_string(),
                        is_default: self.p_default,
                        context_window,
                    }),
                }
                if let Some(id) = self.p_editing
                    && self.p_default
                    && !self.p_editing_is_default
                {
                    self.cmd(UiCmd::SetDefaultProvider(id));
                }
                self.p_editing = None;
                self.p_editing_is_default = false;
                self.p_name.clear();
                self.p_url.clear();
                self.p_key.clear();
                self.p_model.clear();
                // The next entry starts at the default, not at the number the
                // previous one happened to carry.
                self.p_window = AgentConfig::default().context_window.to_string();
                self.p_default = false;
                self.probed.clear();
            }
            if self.p_editing.is_some() && ui.button("cancel").clicked() {
                self.p_editing = None;
                self.p_editing_is_default = false;
                self.p_name.clear();
                self.p_url.clear();
                self.p_key.clear();
                self.p_model.clear();
                self.p_window = AgentConfig::default().context_window.to_string();
                self.probed.clear();
            }
        });
    }
}
