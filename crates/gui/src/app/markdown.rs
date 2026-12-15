// Markdown as this app renders it: the table parser and the table painter.
//
// egui_commonmark draws a pipe table as one label per segment, which is why a
// table here is taken out of the markdown, measured, and laid out as cells with
// their own widths. Column widths come from measurement, never from a wrap
// width — handing a wrap width to a layout job made every table a ribbon.

use super::*;

/// The markdown of one assistant bubble. Everything that decides how a bubble
/// looks goes through here — the chat, and the headless tests that read what the
/// chat painted — so a fix cannot live on one side of that line only.
///
/// Returns the destinations of the FILE-MENTION links clicked this frame (see
/// `file_links`); the chat turns each into a tab. File mentions are rewritten
/// into markdown links under a private scheme before the viewer sees the text,
/// registered as link hooks, and their clicks read back off the hook table.
pub(crate) fn chat_markdown(
    ui: &mut Ui,
    cache: &mut CommonMarkCache,
    text: &str,
    links: &mut FileLinks,
    cwd: &str,
) -> Vec<String> {
    let (md, dests) = links.rewrite(text, cwd);
    for d in &dests {
        cache.add_link_hook(d);
    }
    let mut clicked: Vec<String> = Vec::new();
    // A file mention wears the mention colour, and a link widget paints in
    // the theme's `hyperlink_color` with no per-link colour to offer — so
    // the colour is scoped to the bubble that carries mentions: real web
    // links inside such a bubble wear it too (they stay web links), and a
    // bubble without mentions keeps the theme's own.
    let mentions = !dests.is_empty();
    let old_link = ui.style().visuals.hyperlink_color;
    if mentions {
        ui.style_mut().visuals.hyperlink_color = FILE_LINK_COLOR;
    }
    for chunk in split_tables(&md) {
        match chunk {
            MdChunk::Md(md) => {
                if !md.trim().is_empty() {
                    CommonMarkViewer::new()
                        .syntax_theme_light("InspiredGitHub")
                        .show(ui, cache, &md);
                    drain_link_clicks(cache, &mut clicked);
                }
            }
            MdChunk::Table(t) => md_table(ui, cache, &t, &mut clicked),
        }
    }
    if mentions {
        ui.style_mut().visuals.hyperlink_color = old_link;
    }
    clicked
}

/// Collect the mention links clicked since the last drain and put their hooks
/// back to "not clicked". Every `show` deactivates the whole hook table first
/// (`prepare_show`), so a click must be read after the `show` that painted it
/// — which is why this runs after every chunk AND after every table cell, not
/// only after the bubble.
fn drain_link_clicks(cache: &mut CommonMarkCache, out: &mut Vec<String>) {
    let hits: Vec<String> = cache
        .link_hooks()
        .iter()
        .filter(|(_, v)| **v)
        .map(|(k, _)| k.clone())
        .collect();
    if hits.is_empty() {
        return;
    }
    let hooks = cache.link_hooks_mut();
    for h in &hits {
        hooks.insert(h.clone(), false);
    }
    out.extend(hits);
}

/// A piece of a bubble: markdown for the viewer, or a table this crate lays out.
pub(super) enum MdChunk {
    Md(String),
    Table(MdTable),
}

/// One GFM table, already split into cells. Row 0 is the header; the `|---|`
/// line is gone, its colons became `align`.
pub(super) struct MdTable {
    rows: Vec<Vec<String>>,
    align: Vec<egui::Align>,
}

/// Is this the `| --- | :-: |` line that makes the line above it a header?
/// A pipe is required: a bare `---` is a thematic break, not a table.
pub(super) fn is_delim_row(line: &str) -> bool {
    let t = line.trim();
    t.contains('|') && t.contains('-') && t.chars().all(|c| matches!(c, '-' | ':' | '|' | ' '))
}

/// The alignment a delimiter row asks for each column.
pub(super) fn delim_align(line: &str) -> Vec<egui::Align> {
    table_cells(line)
        .iter()
        .map(|c| {
            let left = c.starts_with(':');
            let right = c.ends_with(':');
            match (left, right) {
                (true, true) => egui::Align::Center,
                (false, true) => egui::Align::Max,
                _ => egui::Align::Min,
            }
        })
        .collect()
}

/// Split a table row into cells at the pipes that are structure - not the ones
/// inside a backtick span (a command like `a | b` in a cell is the common case)
/// and not an escaped `\|`. The pipes that fence the row are not cells either.
pub(super) fn table_cells(line: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut tick = false;
    let mut esc = false;
    for ch in line.trim().chars() {
        if esc {
            cur.push(ch);
            esc = false;
        } else if ch == '\\' {
            cur.push(ch);
            esc = true;
        } else if ch == '`' {
            tick = !tick;
            cur.push(ch);
        } else if ch == '|' && !tick {
            out.push(std::mem::take(&mut cur));
        } else {
            cur.push(ch);
        }
    }
    out.push(cur);
    if out.first().is_some_and(|s| s.trim().is_empty()) {
        out.remove(0);
    }
    if out.last().is_some_and(|s| s.trim().is_empty()) {
        out.pop();
    }
    out.into_iter().map(|s| s.trim().to_string()).collect()
}

/// Cut a bubble's markdown at its tables. Everything else - prose, headings,
/// lists, and above all fenced code, whose contents can look exactly like a
/// table - keeps going to the viewer in order. Inside a fenced block no line is
/// ever a table, so a script that prints one stays a script.
pub(super) fn split_tables(text: &str) -> Vec<MdChunk> {
    let lines: Vec<&str> = text.split('\n').collect();
    let mut out: Vec<MdChunk> = Vec::new();
    let mut buf: Vec<&str> = Vec::new();
    let mut i = 0;
    let mut fence = false;
    while i < lines.len() {
        let line = lines[i];
        if line.trim_start().starts_with("```") || line.trim_start().starts_with("~~~") {
            fence = !fence;
        }
        let opens = !fence
            && line.contains('|')
            && i + 1 < lines.len()
            && is_delim_row(lines[i + 1])
            && !table_cells(line).is_empty();
        if !opens {
            buf.push(line);
            i += 1;
            continue;
        }
        out.push(MdChunk::Md(buf.join("\n")));
        buf.clear();
        let align = delim_align(lines[i + 1]);
        let mut rows = vec![table_cells(line)];
        i += 2;
        while i < lines.len() && !lines[i].trim().is_empty() && lines[i].contains('|') {
            rows.push(table_cells(lines[i]));
            i += 1;
        }
        out.push(MdChunk::Table(MdTable { rows, align }));
    }
    out.push(MdChunk::Md(buf.join("\n")));
    out
}

/// The narrowest column still worth wrapping into.
pub(super) const MIN_COL: f32 = 74.0;

/// The gap a table leaves between its border and its cells — and the reason the
/// fills and the rules are drawn `TBL_PAD_X`/`TBL_PAD_Y` OUTSIDE the cells: the
/// colour has to reach the border, or the table carries a dark gutter inside its
/// own frame.
pub(super) const TBL_PAD_X: f32 = 8.0;
pub(super) const TBL_PAD_Y: f32 = 6.0;

/// How wide this text would be on ONE unbroken line, in the font it will be
/// drawn in - what a table column wants to be, before anything wraps.
///
/// `LayoutJob::simple`'s fourth argument is a WRAP WIDTH, not a font size: handing
/// it `font.size` wrapped the measurement at ~14 px and handed back the width of
/// the widest two-character row as a cell's natural width. Every column then
/// landed on the floor, which is how every table in the chat went ribbon-thin.
/// `layout_no_wrap` is the same memoized galley path without the wrap.
pub(super) fn measure_one_line(ui: &Ui, s: &str, font: &egui::FontId) -> f32 {
    ui.fonts_mut(|f| {
        f.layout_no_wrap(s.to_owned(), font.clone(), ui.visuals().weak_text_color())
            .rect
            .width() // 0.37: a field, not a method
    })
}

/// A table that fits the width it was given. egui_commonmark lays its `Grid`
/// out inside a horizontal `ScrollArea`, so a column is as wide as the widest
/// cell wants to be and the rest of the table sits off the right edge of the
/// chat, behind a scrollbar nobody finds (measured on the skill list: text
/// painted to x=1395 in a 600 px panel).
///
/// The width rule is the one the author asked for: the table STRETCHES across the
/// area it was given - like an HTML table with `width:100%` - and words wrap only
/// when a column has been scaled down to what is left of that width. Both
/// directions are one proportional scale over the cells' natural widths, so a
/// three-column prose table and a two-column flag table share the panel the same
/// way, and the hairline under the header always spans the whole table.
///
/// The cost of taking tables out of the viewer: a table cannot sit inside a
/// list item or a blockquote any more (it is read as a block of its own, and the
/// list numbering around it restarts). That is the trade for the table being
/// readable, and in this chat tables are always blocks.
pub(super) fn md_table(
    ui: &mut Ui,
    cache: &mut CommonMarkCache,
    t: &MdTable,
    clicked: &mut Vec<String>,
) {
    let cols = t.rows.iter().map(|r| r.len()).max().unwrap_or(0);
    if cols == 0 {
        return;
    }
    let gap = ui.spacing().item_spacing.x.max(10.0);
    let body = ui.style().text_styles[&egui::TextStyle::Body].clone();
    // What each column would take if nothing in it wrapped, measured with the
    // font it will be drawn in. The markdown markers are dropped first: they are
    // not painted, so they must not buy a column any width.
    let bare = |s: &str| -> String {
        s.chars()
            .filter(|c| !matches!(c, '`' | '*' | '_'))
            .collect()
    };
    let align: Vec<egui::Align> = (0..cols)
        .map(|c| t.align.get(c).copied().unwrap_or(egui::Align::Min))
        .collect();
    let stroke = ui.visuals().widgets.noninteractive.bg_stroke;
    // The border, the fills and the rules are painted by hand below, so the frame
    // here is only a padding box: `Frame::new()` paints nothing and rounds nothing.
    // A `Frame::group` used to draw this table, and it rounded its corners and
    // measured its border on what was PAINTED inside it (`Frame::end` takes the
    // content's `min_rect`) — which is how a table whose cells painted 535 px of a
    // 600 px panel carried a 535 px border while its hairline ran to 576. What
    // still has to be placed at rects the row advance registers is the columns.
    egui::Frame::new()
        .inner_margin(egui::Margin::symmetric(TBL_PAD_X as i8, TBL_PAD_Y as i8))
        .show(ui, |ui| {
            let left = ui.cursor().min.x;
            let avail = ui.available_width();
            let room = (avail - gap * (cols - 1) as f32).max(MIN_COL);
            // Two measurements per column: the widest cell unwrapped, and the
            // longest thing in it that cannot be broken - a path, a URL, a
            // token. A column narrower than its longest word paints that word
            // over its neighbour, so the word gets a say in the width.
            let mut want = vec![1.0f32; cols];
            let mut floor = vec![1.0f32; cols];
            for row in &t.rows {
                for (c, cell) in row.iter().enumerate().take(cols) {
                    let s = bare(cell);
                    want[c] = want[c].max(measure_one_line(ui, &s, &body));
                    for w in s.split_whitespace() {
                        floor[c] = floor[c].max(measure_one_line(ui, w, &body));
                    }
                }
            }
            // The rule the author asked for: stretch across the area it was
            // given, and wrap only what does not fit - one proportional scale
            // over the natural widths, so a prose table and a flag table fill
            // the panel alike.
            let sum = want.iter().sum::<f32>().max(1.0);
            for w in &mut want {
                *w = (*w * (room / sum)).max(MIN_COL.min(room / cols as f32));
            }
            let total = want.iter().sum::<f32>().max(1.0);
            if total > room {
                for w in &mut want {
                    *w *= room / total;
                }
            }
            // No column narrower than the unbreakable word inside it, as long
            // as the table as a whole still fits: take from the columns that
            // have something to give, widest first.
            let share = room / cols as f32;
            for c in 0..cols {
                let cap = floor[c].min(share);
                if want[c] >= cap {
                    continue;
                }
                let mut owe = cap - want[c];
                for k in 0..cols {
                    if k == c {
                        continue;
                    }
                    let spare = (want[k] - cap.max(MIN_COL.min(share))).max(0.0);
                    let take = owe.min(spare);
                    want[k] -= take;
                    owe -= take;
                    want[c] += take;
                    if owe <= 0.0 {
                        break;
                    }
                }
            }
            let wide = want.iter().sum::<f32>() + gap * (cols - 1) as f32;
            // A row of cells sits on a colour of its own. A cell the same colour
            // as the panel behind it is a cell that is not there, so the fills are
            // the panel's own colour mixed away from itself: toward white in a
            // dark theme, where that is what makes a row read, and toward black in
            // a light one, where lifting a near-white panel buys nothing visible.
            let bg = ui.visuals().panel_fill;
            let away = if (bg.r() as i32 + bg.g() as i32 + bg.b() as i32) < 384 {
                Color32::WHITE
            } else {
                Color32::BLACK
            };
            let mix = |c: Color32, t: f32| -> Color32 {
                let m = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * t) as u8;
                Color32::from_rgb(m(c.r(), away.r()), m(c.g(), away.g()), m(c.b(), away.b()))
            };
            let row_fills = [mix(bg, 0.055), mix(bg, 0.02)];
            let head_fill = mix(bg, 0.09);
            let grid = egui::Stroke::new(1.0, mix(stroke.color, 0.2));
            let edge = egui::Stroke::new(1.0, mix(stroke.color, 0.32));
            // A fill belongs BEHIND the words it fills, and a row's height is not
            // known until its cells have been laid out. egui's answer is a
            // reserved slot in the paint list: `add(Shape::Noop)` takes the place
            // now and `set` puts the real shape in it later, so the fill keeps the
            // order of the moment it was reserved (what `PaintList::set`
            // documents). Reserving every slot before any cell is painted also
            // puts each rule above the fills it lies on.
            let painter = ui.painter().clone();
            let rows_n = t.rows.len();
            let row_slots: Vec<(egui::layers::ShapeIdx, egui::layers::ShapeIdx)> = t
                .rows
                .iter()
                .map(|_| {
                    (
                        painter.add(egui::Shape::Noop),
                        painter.add(egui::Shape::Noop),
                    )
                })
                .collect();
            let col_slots: Vec<egui::layers::ShapeIdx> =
                (1..cols).map(|_| painter.add(egui::Shape::Noop)).collect();
            let edge_slot = painter.add(egui::Shape::Noop);
            ui.spacing_mut().item_spacing.y = 2.0;
            let mut top = ui.cursor().min.y;
            let first_top = top;
            let mut last_bottom = top;
            for (i, row) in t.rows.iter().enumerate() {
                let header = i == 0;
                let mut x = left;
                let mut row_h = 0.0f32;
                for c in 0..cols {
                    let cell = row.get(c).map(|s| s.as_str()).unwrap_or("");
                    let text = if header {
                        format!("**{cell}**")
                    } else {
                        cell.to_string()
                    };
                    // Every cell is PLACED at its column's own x, at the row's
                    // own top. A flowed cell advances the cursor by what it
                    // PAINTED, so each row started its second column after that
                    // row's own longest line; and cells centred in a row that
                    // grew while it was being built shared no line at all.
                    // Measured in one rendered table: the two cells of one
                    // header row 3.2 px apart in y, and two rows carrying their
                    // second column at x=139 and x=132.5.
                    let placed = ui.scope_builder(
                        egui::UiBuilder::new()
                            .max_rect(egui::Rect::from_min_size(
                                egui::pos2(x, top),
                                egui::vec2(want[c], 0.0),
                            ))
                            .layout(egui::Layout::top_down(align[c])),
                        |ui| {
                            CommonMarkViewer::new()
                                .syntax_theme_light("InspiredGitHub")
                                .show(ui, cache, &text);
                        },
                    );
                    // A mention inside a cell is a hooked link like any other,
                    // and the next cell's `show` deactivates the hook table —
                    // so the click is read here, before it is lost.
                    drain_link_clicks(cache, clicked);
                    row_h = row_h.max(placed.response.rect.height());
                    x += want[c] + gap;
                }
                let bottom = top + row_h + if header { 10.0 } else { 0.0 };
                last_bottom = bottom;
                // The strip this row sits on: as wide as the columns plus the
                // padding, so its colour meets the border instead of leaving a
                // gutter inside it — and rows TILE, each strip ending where the
                // next begins, one rule drawn on that shared edge.
                let last = i + 1 == rows_n;
                let strip = egui::Rect::from_min_max(
                    egui::pos2(
                        left - TBL_PAD_X,
                        if i == 0 { top - TBL_PAD_Y } else { top - 1.0 },
                    ),
                    egui::pos2(
                        left + wide + TBL_PAD_X,
                        if last {
                            bottom + TBL_PAD_Y
                        } else {
                            bottom + 1.0
                        },
                    ),
                );
                painter.set(
                    row_slots[i].0,
                    egui::Shape::rect_filled(
                        strip,
                        0.0,
                        if header {
                            head_fill
                        } else {
                            row_fills[(i + 1) % 2]
                        },
                    ),
                );
                // A rule at every row boundary: the whole point of the author's
                // "make them look more like tables" is that the eye is asked to
                // read across columns, and the rules are what keep them in step.
                if !last {
                    painter.set(
                        row_slots[i].1,
                        egui::Shape::hline(strip.left()..=strip.right(), bottom + 1.0, grid),
                    );
                }
                // The one place the cursor moves for this row: by the widths the
                // columns were GIVEN, which is also what the rules and the border
                // are measured against.
                ui.advance_cursor_after_rect(egui::Rect::from_min_max(
                    egui::pos2(left, top),
                    egui::pos2(left + wide, bottom),
                ));
                top = bottom + ui.spacing().item_spacing.y;
            }
            // The vertical rules stand in the middle of the gaps between columns
            // and run the whole inner height — which is why they wait until the
            // last row's bottom is known.
            let mut x = left;
            for (k, slot) in col_slots.into_iter().enumerate() {
                painter.set(
                    slot,
                    egui::Shape::vline(
                        x + want[k] + gap * 0.5,
                        (first_top - TBL_PAD_Y)..=(last_bottom + TBL_PAD_Y),
                        grid,
                    ),
                );
                x += want[k] + gap;
            }
            // Square corners: this is a table of words and numbers, not a card.
            painter.set(
                edge_slot,
                egui::Shape::rect_stroke(
                    egui::Rect::from_min_max(
                        egui::pos2(left - TBL_PAD_X, first_top - TBL_PAD_Y),
                        egui::pos2(left + wide + TBL_PAD_X, last_bottom + TBL_PAD_Y),
                    ),
                    0.0,
                    edge,
                    egui::StrokeKind::Inside,
                ),
            );
        });
}
