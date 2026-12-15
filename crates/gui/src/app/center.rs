// What the center of the window paints for a document tab: one file, or the two
// copies of a file facing each other.
//
// Both shapes share the tab strip's state (which tab, which comparison) and both
// ask for their content with the same command, so their loading and refusal
// sentences sit here together.

use super::*;

/// The line a mention jump landed on flashes for this long: a hold at full
/// tint, then a fade to nothing. Long enough to answer "where did I land?",
/// short enough to be gone by the time the reader starts.
const FLASH_TOTAL: f64 = 1.6;
/// The hold at full tint, before the fade starts.
const FLASH_HOLD: f64 = 0.4;
/// The flash's peak tint — translucent, so the line stays readable through it.
const FLASH_PEAK: u8 = 96;

/// The band colour `age` seconds into the flash, and `None` once it is over.
/// The tint is the mention colour's family: the flash and the link that
/// caused it read as one thing.
pub(super) fn flash_color(age: f64) -> Option<Color32> {
    if !(0.0..FLASH_TOTAL).contains(&age) {
        return None;
    }
    let a = if age <= FLASH_HOLD {
        FLASH_PEAK
    } else {
        let k = 1.0 - (age - FLASH_HOLD) / (FLASH_TOTAL - FLASH_HOLD);
        (FLASH_PEAK as f64 * k).round() as u8
    };
    Some(Color32::from_rgba_unmultiplied(
        FILE_LINK_COLOR.r(),
        FILE_LINK_COLOR.g(),
        FILE_LINK_COLOR.b(),
        a,
    ))
}

impl App {
    pub(super) fn file_tab_view(ui: &mut Ui, a: &mut Active, ix: usize) {
        let (rows, path, loading, status) = match &a.tabs[ix] {
            CenterTab::File(f) => (f.lines.len(), f.path.clone(), f.loading, f.status.clone()),
            _ => return,
        };
        ui.label(RichText::new(&path).weak().small());
        if loading {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(RichText::new("loading…").weak().italics());
            });
            return;
        }
        if let Some(status) = &status {
            ui.label(RichText::new(status.clone()).weak().italics());
            return;
        }
        let line_height = 20.0;
        let now = ui.input(|i| i.time);
        // A mention jump: the line it landed on flashes from THIS frame —
        // the first frame that can paint already carries the band — and
        // fades a moment later. Bookkept after the loading gate: a jump
        // whose content is still on its way must not burn the flash unseen.
        if let CenterTab::File(f) = &mut a.tabs[ix] {
            if let Some(line) = f.goto {
                f.flash = Some((line, now));
            }
            if f.flash
                .is_some_and(|(_, started)| now - started >= FLASH_TOTAL)
            {
                f.flash = None;
            }
        }
        let band: Option<(usize, Color32)> = match &a.tabs[ix] {
            CenterTab::File(f) => f
                .flash
                .and_then(|(line, started)| flash_color(now - started).map(|c| (line, c))),
            _ => None,
        };
        if band.is_some() {
            // The fade is an animation: without this the window would only
            // repaint when something else asks it to, and the band would
            // freeze mid-fade.
            ui.ctx().request_repaint();
        }
        let CenterTab::File(f) = &a.tabs[ix] else {
            return;
        };
        // A mention that named a line: centre on it for the one frame it is
        // painted, then consume it — the scroll after that frame is the
        // reader's own, not a command re-issuing itself.
        let goto_y = f.goto.map(|n| {
            let visible = (ui.available_height() / line_height).max(1.0);
            ((n.saturating_sub(1) as f32) * line_height - visible * line_height * 0.5
                + line_height * 0.5)
                .max(0.0)
        });
        let mut area = ScrollArea::both()
            .id_salt(("filetab", path.clone()))
            .auto_shrink([false, false]);
        if let Some(y) = goto_y {
            area = area.vertical_scroll_offset(y);
        }
        area.show_rows(ui, line_height, rows, |ui, range| {
            let font = FontId::monospace(13.5);
            let start = range.start;
            for (n, line) in f.lines[range].iter().enumerate() {
                let no = start + n + 1;
                // The flashed line of a mention jump wears its tint; every
                // other line the default transparent.
                let bg = band
                    .and_then(|(fl, c)| (fl == no).then_some(c))
                    .unwrap_or(Color32::TRANSPARENT);
                let mut job = LayoutJob::default();
                let num = format!("{:>5}  ", no);
                job.append(
                    &num,
                    0.0,
                    egui::TextFormat {
                        font_id: font.clone(),
                        color: Color32::from_gray(100),
                        background: bg,
                        ..Default::default()
                    },
                );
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
                // A flashed EMPTY line has no glyph of its own for the band
                // to live behind (the changes view paints the same trick):
                // one transparent space carries the tint across the gutter.
                if line.is_empty() && bg != Color32::TRANSPARENT {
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
                ui.add(egui::Label::new(job).selectable(true));
            }
        });
        if goto_y.is_some()
            && let CenterTab::File(f) = &mut a.tabs[ix]
        {
            f.goto = None;
        }
    }

    /// One file, two panes: the base copy on the left, the new copy on the right.
    /// Each half is a viewer in its own right — its own line numbers, its own
    /// scrollbars — and each gets exactly half the width, so both copies are on
    /// screen together.
    ///
    /// Only the hunks are painted: each change brings [`HUNK_CONTEXT`] lines of
    /// its own, and everything else is one fold strip that opens from either edge
    /// on request. A 4 000-line file with a two-line change shows ten lines, not
    /// four thousand.
    ///
    /// A line wider than its half is NOT wrapped: a wrapped line is a different
    /// shape than the line opposite it, and comparing the two is the entire
    /// point. It is clipped and reached with THAT half's horizontal scrollbar, so
    /// reading the left copy's tail leaves the right copy where it was. Vertical
    /// scroll IS shared — a diff is read across, and two copies drifting apart
    /// vertically stop being a comparison — with the half under the pointer
    /// leading, so either half's scrollbar works.
    ///
    /// Syntax highlighting is syntect's, per copy; on top of it a changed line
    /// gets a tinted band and a `-` / `+` in its gutter, red left, green right.
    pub(super) fn changes_view(ui: &mut Ui, a: &mut Active, ix: usize) {
        let CenterTab::Changes(r) = &mut a.tabs[ix] else {
            return;
        };
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(format!("{} · {}", r.path, r.cmp.label()))
                    .weak()
                    .small(),
            );
            if let Some(note) = &r.note {
                ui.label(RichText::new(note.clone()).weak().italics().small());
            }
        });
        if r.loading {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(RichText::new("reading both copies…").weak().italics());
            });
            return;
        }
        // …and nothing to paint. Both halves empty means no copy reached the tab
        // at all — a file over the cap, or binary content whose diff still
        // produced rows — and painting the grid anyway leaves line numbers and
        // change marks facing an empty page. The header note already names the
        // reason whenever the worker knows it; this line is only for the case
        // where nobody does.
        if !r.has_text() {
            if r.note.is_none() {
                ui.label(
                    RichText::new(format!(
                        "nothing to show — neither copy came back (a file over {} is not \
                         painted, and binary content never is)",
                        changes_max_label()
                    ))
                    .weak()
                    .italics(),
                );
            }
            return;
        }
        if r.rows.is_empty() {
            ui.label(
                RichText::new(
                    "nothing to show — the diff came back empty, and no side had lines of its own",
                )
                .weak()
                .italics(),
            );
            return;
        }
        // What to paint, decided ONCE for both halves: the item list IS the
        // alignment. Rows and fold strips share one sequence, so row k sits at the
        // same height in each half and a fold opens identically in both.
        let items = changes_items(&r.rows, &r.open);
        let path = r.path.clone();
        let (left, right, rows) = (&r.left, &r.right, &r.rows);
        // A reveal is COLLECTED, not applied on the spot: both halves have to
        // paint from the same item list this frame, and the one under the pointer
        // would otherwise be one click ahead of its sibling for a frame.
        let mut reveal: Vec<(usize, usize)> = Vec::new();
        // One builder for both halves: they differ only in which side they are and
        // whose vertical offset they follow, and building both from one place is
        // what keeps that the ONLY difference between them.
        let pane = |side: PaneSide, follow_y: Option<f32>| Pane {
            side,
            path: &path,
            items: &items,
            rows,
            lines: if side == PaneSide::Right { right } else { left },
            follow_y,
        };
        ui.columns(2, |cols| {
            // Where the halves meet. Their rects exist only here, and the line is
            // painted before either half is built.
            let (lrect, rrect) = (cols[0].max_rect(), cols[1].max_rect());
            let stroke = cols[0].style().noninteractive().bg_stroke;
            let x = (lrect.max.x + rrect.min.x) * 0.5;
            cols[0].painter().vline(x, lrect.y_range(), stroke);
            // Both halves paint the SAME sequence, so one shared vertical offset is
            // the alignment — including the voids, which is what lets a change at
            // the bottom of the file still face its counterpart after an expansion
            // at the top. Whichever half the pointer is over owns that offset this
            // frame; the follower has to be TOLD it while it is being built, so the
            // order is settled before either half exists.
            let lead_right = cols[1].rect_contains_pointer(cols[1].max_rect());
            if lead_right {
                let y = paint_pane(&mut cols[1], pane(PaneSide::Right, None), &mut reveal);
                paint_pane(&mut cols[0], pane(PaneSide::Left, Some(y)), &mut reveal);
            } else {
                let y = paint_pane(&mut cols[0], pane(PaneSide::Left, None), &mut reveal);
                paint_pane(&mut cols[1], pane(PaneSide::Right, Some(y)), &mut reveal);
            }
        });
        for (start, end) in reveal {
            harness_core::diff::open_range(&mut r.open, (start, end));
        }
    }
}

#[cfg(test)]
mod flash_tests {
    use super::*;

    /// The flash's shape: a hold at the peak, a fade, and nothing after.
    #[test]
    fn the_flash_holds_then_fades_then_stops() {
        let peak = flash_color(0.0).unwrap();
        assert_eq!(peak.a(), FLASH_PEAK);
        assert_eq!(flash_color(FLASH_HOLD).unwrap(), peak, "the hold is flat");
        let mid = flash_color((FLASH_HOLD + FLASH_TOTAL) * 0.5).unwrap();
        assert!(mid.a() < peak.a() && mid.a() > 0, "fading: {mid:?}");
        assert_eq!(flash_color(FLASH_TOTAL), None, "gone at the end");
        assert_eq!(flash_color(FLASH_TOTAL + 1.0), None);
    }
}
