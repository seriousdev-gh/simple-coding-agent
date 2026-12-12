// The two copies of one file, painted as ONE sequence of aligned rows.
//
// Everything about the review grid lives here: how a row is numbered on each
// side, how unchanged runs are folded and revealed, and what a half looks like
// when its copy never arrived (a void band, never a lie about the line number).

use super::*;

/// What one half of a comparison paints, top to bottom: a row of the aligned
/// grid, or one strip standing for every unchanged line the view hides. Built
/// once per frame for BOTH halves — its length is the height of the view, and one
/// list shared by the halves is what keeps them at the same height.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaneItem {
    Row(usize),
    Fold { start: usize, end: usize },
}

/// The item list of one comparison: every changed run plus its context, the
/// stretches the reader revealed (`open`), and a fold strip wherever that leaves
/// unchanged text out. See [`harness_core::diff::bands`].
pub fn changes_items(
    rows: &[harness_core::diff::AlignedRow],
    open: &[(usize, usize)],
) -> Vec<PaneItem> {
    use harness_core::diff::Band;
    let mut out = Vec::with_capacity(rows.len());
    for band in harness_core::diff::bands(rows, open) {
        match band {
            Band::Rows { start, end } => out.extend((start..end).map(PaneItem::Row)),
            Band::Fold { start, end } => out.push(PaneItem::Fold { start, end }),
        }
    }
    out
}

/// Which half of a comparison a pane paints.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum PaneSide {
    Left,
    Right,
}

/// What one half needs, in one place: `side` alone decides which copy its `lines`
/// are and which colors a changed row gets, and the call site stays readable.
pub(super) struct Pane<'a> {
    pub(super) side: PaneSide,
    pub(super) path: &'a str,
    pub(super) items: &'a [PaneItem],
    pub(super) rows: &'a [harness_core::diff::AlignedRow],
    pub(super) lines: &'a [crate::highlight::Line],
    pub(super) follow_y: Option<f32>,
}

/// One half of a comparison: one copy of the file, its own line numbers, its own
/// horizontal scrollbar, inside a half exactly as wide as the other.
///
/// It paints the SAME `items` as its sibling — one item per painted line, plus
/// the fold strips — so item k sits at the same y in both halves. That is the
/// whole alignment: where the copies differ in length, an item carries a line for
/// one side only and the other side shows a void band, which is what keeps every
/// row below still facing its counterpart. A vertical drift would end the
/// comparison, so one shared vertical offset is what `follow_y` carries;
/// horizontal is deliberately NOT shared, because hiding the same number of
/// characters on both sides serves neither copy.
pub(super) fn paint_pane(ui: &mut Ui, pane: Pane<'_>, reveal: &mut Vec<(usize, usize)>) -> f32 {
    let Pane {
        side,
        path,
        items,
        rows,
        lines,
        follow_y,
    } = pane;
    let line_height = 20.0;
    let font = FontId::monospace(13.5);
    let on_right = side == PaneSide::Right;
    // The band a changed line sits on, and the sign in its gutter: the SAME two
    // colours `crate::highlight` composites when it decides what a syntax colour
    // has to stay readable against, so a palette tuned to this page reads here
    // too. The alpha is low enough to read syntax colours through.
    let (tint, mark, mark_fg) = if on_right {
        (crate::highlight::ADDED_TINT, "+", crate::highlight::ADDED)
    } else {
        (
            crate::highlight::REMOVED_TINT,
            "-",
            crate::highlight::REMOVED,
        )
    };
    // A row this copy has no line for. The band is deliberately neutral and
    // carries a dot: an empty stretch of nothing reads as a load failure or as an
    // empty line of the file, and neither is what happened — the other side has a
    // line here and this one does not.
    let void_bg = Color32::from_rgba_unmultiplied(128, 128, 128, 22);
    let mut area = ScrollArea::both()
        .id_salt((
            "changes-side",
            path,
            if on_right { "right" } else { "left" },
        ))
        .auto_shrink([false, false]);
    if let Some(y) = follow_y {
        area = area.vertical_scroll_offset(y);
    }
    area.show_rows(ui, line_height, items.len(), |ui, range| {
        for item in &items[range] {
            if let PaneItem::Fold { start, end } = *item {
                fold_strip(ui, start, end, reveal);
                continue;
            }
            let row = &rows[match item {
                PaneItem::Row(no) => *no,
                _ => continue,
            }];
            let mut job = LayoutJob::default();
            let text = match if on_right { row.right } else { row.left } {
                None => {
                    job.append(
                        "      ·",
                        0.0,
                        egui::TextFormat {
                            font_id: font.clone(),
                            color: Color32::from_gray(90),
                            background: void_bg,
                            ..Default::default()
                        },
                    );
                    job.append(
                        " ",
                        0.0,
                        egui::TextFormat {
                            font_id: font.clone(),
                            color: Color32::TRANSPARENT,
                            background: void_bg,
                            ..Default::default()
                        },
                    );
                    None
                }
                Some(no) => {
                    let hit = row.changed;
                    let bg = if hit { tint } else { Color32::TRANSPARENT };
                    // The gutter carries the number and, on a changed line, the
                    // sign git wrote. The marker is what makes a changed EMPTY line
                    // findable: with nothing on it, a band alone is easy to scroll
                    // past.
                    job.append(
                        &format!("{:>5} {} ", no + 1, if hit { mark } else { " " }),
                        0.0,
                        egui::TextFormat {
                            font_id: font.clone(),
                            color: if hit {
                                mark_fg
                            } else {
                                Color32::from_gray(100)
                            },
                            background: bg,
                            ..Default::default()
                        },
                    );
                    let line = lines.get(no).map(|l| l.as_slice()).unwrap_or_default();
                    if line.is_empty() {
                        // A job with no glyph has no mesh for a background to live
                        // in, so a blank changed line would show no band at all.
                        job.append(
                            " ",
                            0.0,
                            egui::TextFormat {
                                font_id: font.clone(),
                                color: Color32::TRANSPARENT,
                                background: bg,
                                ..Default::default()
                            },
                        );
                    }
                    for span in line {
                        job.append(
                            &span.text,
                            0.0,
                            egui::TextFormat {
                                font_id: font.clone(),
                                color: span.color,
                                background: bg,
                                ..Default::default()
                            },
                        );
                    }
                    Some(no)
                }
            };
            // Extend: never wrap, never truncate. A wrapped line is a different
            // shape than the line facing it in the other half, and comparing those
            // two is the whole point — what does not fit is clipped by this half
            // and reached with this half's horizontal scrollbar. The wrap mode has
            // to be said HERE because `Ui::columns` justifies, and a justified
            // layout wraps text whatever the scroll area offers.
            // Being in the flow is what makes it left-aligned: `Ui::put`, how this
            // view used to place its lines, lays out CENTERED — the table-of-
            // floating-code look that was the bug, not the row grid.
            ui.add(
                egui::Label::new(job)
                    .selectable(text.is_some())
                    .wrap_mode(egui::TextWrapMode::Extend),
            );
        }
    })
    .state
    .clamped_offset()
    .y
}

/// The strip standing for hidden unchanged lines, and the two clicks that open it
/// from either edge — GitLab's, because a reader who wants to see the function
/// above a change is not asking for the whole four hundred lines under it.
///
/// The click is pushed onto `reveal` rather than applied: the sibling half is
/// painting the same item list this frame and must not fall a click behind.
pub(super) fn fold_strip(ui: &mut Ui, start: usize, end: usize, reveal: &mut Vec<(usize, usize)>) {
    use harness_core::diff::LOAD_STEP;
    let hidden = end - start;
    let bg = Color32::from_rgba_unmultiplied(128, 128, 128, 16);
    let mut job = LayoutJob::default();
    let text = format!(
        "  … {hidden} unchanged {} ",
        if hidden == 1 { "line" } else { "lines" }
    );
    job.append(
        &text,
        0.0,
        egui::TextFormat {
            font_id: FontId::monospace(12.0),
            color: Color32::from_gray(130),
            background: bg,
            ..Default::default()
        },
    );
    ui.horizontal(|ui| {
        let button = |text: &str| {
            egui::Button::new(
                RichText::new(text)
                    .size(11.0)
                    .color(Color32::from_gray(150)),
            )
            .min_size(egui::vec2(0.0, 15.0))
        };
        // The buttons are laid out FIRST, before the label. An `Extend` label
        // asked for every pixel of width this half has and the buttons were
        // placed past the clip: a fold whose buttons are off-screen is a fold
        // that hides the file.
        if hidden <= LOAD_STEP {
            // A fold this short fits one step, so it gets one honest button.
            if ui.add(button("⌄ show all")).clicked() {
                reveal.push((start, end));
            }
        } else {
            // The chevrons say which edge of the gap opens: ⌃ reveals the ten
            // lines just above the change below, ⌄ the ten just below the change
            // above — GitLab's pair, in the order the reader reaches for them.
            if ui.add(button("⌃ 10 lines above")).clicked() {
                reveal.push(harness_core::diff::reveal_bottom((start, end)));
            }
            if ui.add(button("⌄ 10 lines below")).clicked() {
                reveal.push(harness_core::diff::reveal_top((start, end)));
            }
        }
        ui.add(egui::Label::new(job).selectable(false));
    });
}

/// What the Changes panel compares, in its own header. A diff read against the
/// wrong base is worse than no diff, so the comparison is never left for the
/// reviewer to guess — and when the comparison IS a commit, the header is that
/// commit's own subject.
pub(super) fn changes_subtitle(a: &Active) -> String {
    let Some(l) = &a.changes else {
        return match &a.changes_note {
            Some(why) => format!("cannot measure: {why}"),
            None => "measuring…".to_string(),
        };
    };
    // Each file row already carries its own +N −M; the header needs the total,
    // because the first question a reviewer asks is how much of this there is to
    // read, and counting rows answers the wrong one.
    let mut adds = 0usize;
    let mut dels = 0usize;
    for f in &l.files {
        adds += f.adds;
        dels += f.dels;
    }
    let n = l.files.len();
    format!(
        "{} · {} {} · +{adds} −{dels}",
        l.header(),
        n,
        if n == 1 { "file" } else { "files" }
    )
}

/// Whether the Changes panel still waits on git.
///
/// Two states used to spin: an answer naming a different question than the panel
/// holds (which the subtitle below admits is stale), and no answer at all — but
/// the second included the case where git had REFUSED and `changes_note` said so
/// in words. A refusal is an answer, and the spinner over it promised work nobody
/// was doing while the ⟳ button was the only real way out.
pub(super) fn changes_waiting(a: &Active) -> bool {
    match &a.changes {
        Some(l) => l.pick != a.changes_pick,
        None => a.changes_note.is_none(),
    }
}
