use super::*;

/// The chat's entry point with a scan of its own: these tests are about what
/// a bubble PAINTS; the mention scan has tests of its own (`file_links`).
fn show_md(ui: &mut Ui, cache: &mut CommonMarkCache, md: &str) {
    let mut links = FileLinks::default();
    let _ = chat_markdown(ui, cache, md, &mut links, ".");
}

/// egui_commonmark lays every markdown segment out as its own label,
/// bottom-aligned in a wrapping row (`Align::BOTTOM`). The probe measures
/// the painted baseline of inline-code glyphs against the body glyphs they
/// sit next to; a visible step means the monospace font's vertical metrics
/// disagree with the proportional ones.
#[test]
fn inline_code_baseline_matches_body() {
    use egui::Shape;
    let ctx = Context::default();
    ctx.set_pixels_per_point(1.0);
    setup_fonts(&ctx);

    let md = "aaaa `qz77` cc\n\n| table |\n|---|\n| body `qz88` tail |";
    let mut cache = CommonMarkCache::default();
    let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(700.0, 500.0));
    let mut ri = egui::RawInput {
        screen_rect: Some(rect),
        focused: true,
        ..Default::default()
    };
    let info = egui::ViewportInfo {
        inner_rect: Some(rect),
        ..Default::default()
    };
    ri.viewports.insert(egui::ViewportId::ROOT, info);
    let mut out = ctx.run_ui(ri, |ui| {
        egui::CentralPanel::default().show(ui, |ui| {
            CommonMarkViewer::new().show(ui, &mut cache, md);
        });
    });
    out.textures_delta.clear();

    // Absolute baselines per row: (y, monospace?, x).
    // setup_fonts registers no y-offset tweak — Iosevka answers text and
    // code alike, so there is no cross-face baseline to compensate for;
    // this probe fails the moment a divergent mono face or tweak returns.
    let mono_nudge = 0.0f32;
    let mut marks: Vec<(f32, bool)> = Vec::new();
    for cs in &out.shapes {
        if let Shape::Text(ts) = &cs.shape {
            for row in &ts.galley.rows {
                for g in &row.glyphs {
                    if g.chr == ' ' {
                        continue;
                    }
                    // 'q','z','7','8' occur only inside the inline-code spans
                    let mono = matches!(g.chr, 'q' | 'z' | '7' | '8');
                    marks.push((ts.pos.y + g.pos.y, mono));
                }
            }
        }
    }
    // Pair each monospace glyph with the body glyphs on its visual row.
    let mut worst = 0.0f32;
    for &(my, mono) in &marks {
        if !mono {
            continue;
        }
        for &(by, bmono) in &marks {
            if bmono || (my - by).abs() > 12.0 {
                continue;
            }
            worst = worst.max((my + mono_nudge - by).abs());
        }
    }
    assert!(
        marks.iter().any(|(_, m)| *m),
        "probe found no monospace glyphs — font setup broken?"
    );
    // Half a pixel is invisible even at 1x; a visible step is a regression.
    assert!(
        worst <= 0.5,
        "inline-code baseline drifted {worst:.2}px from body text"
    );
}

/// A table has to be read, not hunted for sideways. egui_commonmark puts its
/// `Grid` inside a horizontal `ScrollArea`, so a column takes the natural
/// width of its widest cell: one long inline-code name, or two columns of
/// prose, and the rest of the table waits to the right of the panel behind a
/// scrollbar nobody finds. The screenshot this came from was the skill list
/// at 600 px, where the whole second column was off-screen.
#[test]
fn a_markdown_table_stays_inside_the_panel() {
    use egui::Shape;
    fn show_once(ui: &mut Ui, cache: &mut CommonMarkCache, md: &str) {
        // The same frame, id scope and scroll area the chat builds, through
        // the one entry point the chat uses for a bubble's markdown.
        egui::Panel::right("chat")
            .default_size(600.0)
            .show(ui, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    ui.push_id(egui::Id::unique(("md", 0u64)), |ui| {
                        egui::Frame::group(ui.style()).show(ui, |ui| {
                            show_md(ui, cache, md);
                        });
                    });
                });
            });
    }
    let ctx = Context::default();
    ctx.set_pixels_per_point(2.0);
    setup_fonts(&ctx);
    let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(600.0, 900.0));
    let mut ri = egui::RawInput {
        screen_rect: Some(rect),
        focused: true,
        ..Default::default()
    };
    ri.viewports.insert(
        egui::ViewportId::ROOT,
        egui::ViewportInfo {
            inner_rect: Some(rect),
            ..Default::default()
        },
    );
    let md = include_str!("../../tests/table_repro.md");
    let mut cache = CommonMarkCache::default();
    let mut out = ctx.run_ui(ri.clone(), |ui| show_once(ui, &mut cache, md));
    // egui_commonmark lays out against the galley cache and settles over a
    // few frames, like the live app painting the same bubble every frame.
    for _ in 0..5 {
        out.textures_delta.clear();
        out = ctx.run_ui(ri.clone(), |ui| show_once(ui, &mut cache, md));
    }
    let mut worst = 0.0f32;
    let mut sample = String::new();
    for cs in &out.shapes {
        if let Shape::Text(ts) = &cs.shape {
            for row in &ts.galley.rows {
                for g in &row.glyphs {
                    let x1 = ts.pos.x + g.pos.x + 7.0;
                    if x1 > worst {
                        worst = x1;
                        sample = ts.galley.text().chars().take(50).collect();
                    }
                }
            }
        }
    }
    assert!(
        worst <= rect.right() - 4.0,
        "text painted up to x={worst:.0} inside a 600 px chat panel, so the \
             right columns are off-screen: {sample:?}"
    );
}

/// The other half of the same complaint: a table must FILL the chat area, not
/// sit in a ribbon of its own making. When the cell measurement wrapped at
/// ~14 px (the fourth argument of `LayoutJob::simple` is a WRAP WIDTH, not a
/// font size) every cell looked twenty pixels wide, every column landed on the
/// floor, and a 600 px panel carried a 150 px table - the ribbon in the
/// screenshot. The hairline under the header spans the width the columns were
/// handed, so that is what is measured here, for a table of short cells and
/// for one carrying a 90-character token.
#[test]
fn a_table_stretches_across_the_panel_it_is_drawn_in() {
    use egui::Shape;
    let ctx = Context::default();
    ctx.set_pixels_per_point(2.0);
    setup_fonts(&ctx);
    let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(600.0, 700.0));
    let mut ri = egui::RawInput {
        screen_rect: Some(rect),
        focused: true,
        ..Default::default()
    };
    ri.viewports.insert(
        egui::ViewportId::ROOT,
        egui::ViewportInfo {
            inner_rect: Some(rect),
            ..Default::default()
        },
    );
    let cases = [
        ("two short columns", "| a | b |\n|---|---|\n| 1 | 2 |\n"),
        (
            "a long unbroken token",
            "| name | ok |\n|---|---|\n| config/tokenizer/special_tokens_map.json?download=1&cache=bust&etag=abcdef0123456789abcdef0123456789 | ✅ |\n",
        ),
    ];
    let mut cache = CommonMarkCache::default();
    for (what, md) in cases {
        let show = |cache: &mut CommonMarkCache| -> egui::FullOutput {
            ctx.run_ui(ri.clone(), |ui| {
                egui::Panel::right("stretch")
                    .default_size(600.0)
                    .show(ui, |ui| {
                        egui::ScrollArea::vertical().show(ui, |ui| {
                            ui.push_id(egui::Id::unique(("stretch", what)), |ui| {
                                egui::Frame::group(ui.style()).show(ui, |ui| {
                                    show_md(ui, cache, md);
                                });
                            });
                        });
                    });
            })
        };
        let mut out = show(&mut cache);
        for _ in 0..4 {
            out.textures_delta.clear();
            out = show(&mut cache);
        }
        let mut span = 0.0f32;
        for cs in &out.shapes {
            // 0.37: `Shape::hline` builds a `LineSegment`, there is no HLine
            if let Shape::LineSegment { points, .. } = &cs.shape {
                let [a, b] = points;
                if (a.y - b.y).abs() < 0.5 {
                    span = span.max((b.x - a.x).abs());
                }
            }
        }
        assert!(
            span > 600.0 * 0.85,
            "{what}: the table is only {span:.0} px wide in a 600 px chat panel, \
                 so it is not stretching to the area it was given"
        );
    }
}
/// The columns of a table must be columns: one x per column for every row,
/// and the cells of one row on one line. What the author saw from the live
/// window on 2026-11-29 was the opposite - "the columns are not aligned, the
/// baseline is broken" - and the rendered numbers agreed: one header row
/// carried its two cells 3.2 px apart in y, and the second column started at
/// x=139 in one row and x=132.5 in the next. A flowed cell advances the
/// cursor by what it PAINTED, so every row had its own idea of where column
/// two begins, and a cell centred in a row that grew while the row was built
/// landed wherever the row had grown to by then.
#[test]
fn markdown_table_columns_line_up_in_every_row() {
    use egui::Shape;
    let ctx = Context::default();
    ctx.set_pixels_per_point(2.0);
    setup_fonts(&ctx);
    let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(600.0, 700.0));
    let mut ri = egui::RawInput {
        screen_rect: Some(rect),
        focused: true,
        ..Default::default()
    };
    ri.viewports.insert(
        egui::ViewportId::ROOT,
        egui::ViewportInfo {
            inner_rect: Some(rect),
            ..Default::default()
        },
    );
    // Two prose columns and one column whose cells are single words no
    // wrapper can break: the case that used to push a row's second column
    // sideways, because the unbreakable word painted past the width the
    // column was given.
    let md = "| Скилл | О чём |\n|---|---|\n| `multi-axis-code-review` | Многоосевой обзор перед мержем (свой/чужой/агентный код) |\n| `windows-dpi-screenshot-driver` | Скриншоты и клики по Windows-приложениям на высоком DPI: захват и координаты врут, нужен SetProcessDpiAwarenessContext(-4) |\n| `panel-infinity-width` | Resizable-панель раздувается каждый кадр, если внутри виджет с desired_width(INFINITY) |\n";
    let mut cache = CommonMarkCache::default();
    let show = |cache: &mut CommonMarkCache| -> egui::FullOutput {
        ctx.run_ui(ri.clone(), |ui| {
            egui::Panel::right("aligned")
                .default_size(600.0)
                .show(ui, |ui| {
                    egui::ScrollArea::vertical().show(ui, |ui| {
                        ui.push_id(egui::Id::unique("aligned"), |ui| {
                            show_md(ui, cache, md);
                        });
                    });
                });
        })
    };
    let mut out = show(&mut cache);
    for _ in 0..5 {
        out.textures_delta.clear();
        out = show(&mut cache);
    }
    // Where each painted line begins. A cell is one TextShape per markdown
    // segment, so every line of every cell is accounted for here.
    let mut lines: Vec<(f32, f32)> = Vec::new();
    for cs in &out.shapes {
        if let Shape::Text(ts) = &cs.shape {
            for r in &ts.galley.rows {
                let x0 = r
                    .glyphs
                    .iter()
                    .map(|g| ts.pos.x + g.pos.x)
                    .fold(f32::INFINITY, f32::min);
                if x0.is_finite() {
                    lines.push((ts.pos.y + r.pos.y, x0));
                }
            }
        }
    }
    assert!(
        lines.len() > 8,
        "only {} painted lines - the table never rendered",
        lines.len()
    );
    // 1. Every line begins at one of exactly two x positions, however many
    //    rows there are and however short the cells in them are.
    let mut cols: Vec<f32> = Vec::new();
    for (_, x) in &lines {
        if !cols.iter().any(|c| (c - x).abs() < 4.0) {
            cols.push(*x);
        }
    }
    assert_eq!(
        cols.len(),
        2,
        "a two-column table painted lines starting at {} different x positions {cols:?}: \
             the columns are not the same in every row",
        cols.len()
    );
    // 2. The cells of one row share a line. A band is one row of the table:
    //    lines 26 px apart or less belong together, and the first line of the
    //    band is where the row starts - each column's own first line has to
    //    be that line, not some pixel below it.
    lines.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
    let mut bands: Vec<Vec<(f32, f32)>> = vec![vec![lines[0]]];
    for l in &lines[1..] {
        if l.0 - bands.last().unwrap().last().unwrap().0 > 26.0 {
            bands.push(vec![]);
        }
        bands.last_mut().unwrap().push(*l);
    }
    for b in &bands {
        let top = b.iter().map(|(y, _)| *y).fold(f32::INFINITY, f32::min);
        for c in &cols {
            let own = b
                .iter()
                .filter(|(_, x)| (x - c).abs() < 4.0)
                .map(|(y, _)| *y)
                .fold(f32::INFINITY, f32::min);
            if !own.is_finite() {
                continue;
            }
            assert!(
                (own - top).abs() <= 1.0,
                "a row starting at y={top:.1} has the column at x={c:.0} starting its own \
                     first line at y={own:.1}: the cells of one row do not share a baseline"
            );
        }
    }
    // 3. Nothing is drawn outside the panel it was given.
    let right = lines.iter().map(|(_, x)| *x).fold(0.0f32, f32::max);
    assert!(
        right < rect.right() - 20.0,
        "a cell begins at x={right:.0} of a 600 px panel"
    );
    // 4. The border follows the table: the frame the table is drawn in spans
    //    the panel, not the width its cells happened to paint.
    let border = out
        .shapes
        .iter()
        .filter_map(|cs| match &cs.shape {
            Shape::Rect(r) if r.stroke.width > 0.0 && r.rect.height() > 40.0 => {
                Some(r.rect.width())
            }
            _ => None,
        })
        .fold(0.0f32, f32::max);
    assert!(
        border > 600.0 * 0.85,
        "the table's border is only {border:.0} px wide in a 600 px panel"
    );
}
/// A script that PRINTS a table is not a table. Cutting tables out of a
/// bubble must leave a fenced block whole: the `|---|` line inside it stays
/// painted text, exactly as the agent wrote it.
#[test]
fn a_fenced_table_stays_prose() {
    use egui::Shape;
    let ctx = Context::default();
    ctx.set_pixels_per_point(2.0);
    setup_fonts(&ctx);
    let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(600.0, 500.0));
    let mut ri = egui::RawInput {
        screen_rect: Some(rect),
        focused: true,
        ..Default::default()
    };
    ri.viewports.insert(
        egui::ViewportId::ROOT,
        egui::ViewportInfo {
            inner_rect: Some(rect),
            ..Default::default()
        },
    );
    let md = "the script prints:\n\n```text\n| a | b |\n|---|---|\n| 1 | 2 |\n```\n";
    let mut cache = CommonMarkCache::default();
    let mut show = || -> egui::FullOutput {
        ctx.run_ui(ri.clone(), |ui| {
            ui.push_id(egui::Id::unique(("md", 1u64)), |ui| {
                show_md(ui, &mut cache, md);
            });
        })
    };
    let mut out = show();
    for _ in 0..3 {
        out.textures_delta.clear();
        out = show();
    }
    let mut painted = String::new();
    for cs in &out.shapes {
        if let Shape::Text(ts) = &cs.shape {
            painted.push_str(ts.galley.text());
        }
    }
    assert!(
        painted.contains("|---|---|"),
        "the delimiter row was eaten by the table parser instead of painted \
             inside the code fence; painted: {painted:?}"
    );
}

/// Live repro of the skill-table overlap (user screenshot): inline-code
/// names in column 1 must never be painted on top of column 2 text.
#[test]
fn markdown_table_columns_do_not_overlap() {
    use egui::Shape;
    let ctx = Context::default();
    ctx.set_pixels_per_point(2.0);
    setup_fonts(&ctx);

    let md = include_str!("../../tests/table_repro.md");
    let mut cache = CommonMarkCache::default();
    // Narrow panel like the live chat (chat panel was ~600 logical px).
    let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(600.0, 900.0));
    let mut ri = egui::RawInput {
        screen_rect: Some(rect),
        focused: true,
        ..Default::default()
    };
    let info = egui::ViewportInfo {
        inner_rect: Some(rect),
        ..Default::default()
    };
    ri.viewports.insert(egui::ViewportId::ROOT, info);
    let render = |ui: &mut Ui, cache: &mut CommonMarkCache| {
        for (k, bubble) in [
            "Проверил, всё живо. Короткое сообщение.",
            md,
            "Ещё один markdown: вот `код` и **жирный**, конец.",
            md,
        ]
        .iter()
        .enumerate()
        {
            // Same per-message id scope the chat applies (see chat_body):
            // without it, egui_commonmark tables in different messages get
            // identical ("_table", n) ids and paint over each other.
            ui.push_id(egui::Id::unique(("md", k as u64)), |ui| {
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    CommonMarkViewer::new()
                        .syntax_theme_light("InspiredGitHub")
                        .show(ui, cache, bubble);
                });
            });
        }
    };
    let mut out = ctx.run_ui(ri.clone(), |ui| {
        egui::Panel::right("chat")
            .default_size(600.0)
            .show(ui, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    render(ui, &mut cache);
                });
            });
    });
    out.textures_delta.clear();
    // egui_commonmark lays out segments against the galley cache; the
    // live app re-renders the same bubble every frame. Match that: pump
    // until settled, then measure the final frame.
    for _ in 0..5 {
        out = ctx.run_ui(ri.clone(), |ui| {
            egui::Panel::right("chat")
                .default_size(600.0)
                .show(ui, |ui| {
                    egui::ScrollArea::vertical().show(ui, |ui| {
                        render(ui, &mut cache);
                    });
                });
        });
        out.textures_delta.clear();
    }

    // Painted truth = glyph positions (galley.rect cannot be trusted:
    // the markdown line mechanism keeps segments at one TextShape.pos and
    // offsets glyphs inside the galley — rects overlap while pixels don't).
    // One entry per TextShape: its glyph x-range per visual row.
    #[derive(Debug)]
    struct Painted {
        y: f32,
        x0: f32,
        x1: f32,
        text: String,
    }
    let mut painted: Vec<Painted> = Vec::new();
    for cs in &out.shapes {
        if let Shape::Text(ts) = &cs.shape {
            for row in &ts.galley.rows {
                let mut r = Painted {
                    y: ts.pos.y + row.pos.y,
                    x0: f32::MAX,
                    x1: f32::MIN,
                    text: ts.galley.text().chars().take(40).collect(),
                };
                for g in &row.glyphs {
                    r.x0 = r.x0.min(ts.pos.x + g.pos.x);
                    // right edge ≈ last glyph pos + a body-width proxy;
                    // enough to reject hairline touches, keeps real overlaps
                    r.x1 = r.x1.max(ts.pos.x + g.pos.x + 7.0);
                }
                if r.x1 > r.x0 {
                    painted.push(r);
                }
            }
        }
    }
    assert!(
        painted.len() > 10,
        "probe found too few painted rows ({}) — render broken?",
        painted.len()
    );

    let mut offenders: Vec<(&Painted, &Painted, f32)> = Vec::new();
    for i in 0..painted.len() {
        for j in (i + 1)..painted.len() {
            let (a, b) = (&painted[i], &painted[j]);
            let y_same = (a.y - b.y).abs() < 6.0;
            let x_over = (a.x1.min(b.x1) - a.x0.max(b.x0)).max(0.0);
            if y_same && x_over > 8.0 {
                offenders.push((a, b, x_over));
            }
        }
    }
    let worst_x = offenders.iter().fold(0.0f32, |m, o| m.max(o.2));
    for o in offenders.iter().take(15) {
        eprintln!(
            "OVERLAP {:.0}px y={:.0}\n  A [{:.0}..{:.0}] {:?}\n  B [{:.0}..{:.0}] {:?}",
            o.2, o.0.y, o.0.x0, o.0.x1, o.0.text, o.1.x0, o.1.x1, o.1.text
        );
    }
    assert!(
        offenders.is_empty(),
        "{} overlapping painted glyph rows, worst x-overlap {:.1}px:\n{}",
        offenders.len(),
        worst_x,
        offenders
            .iter()
            .take(6)
            .map(|o| format!(
                "{:.0}px y={:.0} [{:.0}..{:.0}] {:?} <-> [{:.0}..{:.0}] {:?}",
                o.2, o.0.y, o.0.x0, o.0.x1, o.0.text, o.1.x0, o.1.x1, o.1.text
            ))
            .collect::<Vec<_>>()
            .join("\n")
    );
}

/// What the author asked for on 2026-11-29: tables that LOOK like tables — a
/// rule at every column and row boundary, cells lighter than the panel, rows
/// alternating in colour, square corners. All of it is painted, so all of it
/// is measured on the painted shapes. Three columns and four rows means
/// exactly two inner vertical rules, exactly three inner horizontal ones and
/// exactly four row strips, so a missing rule shows up as a wrong number
/// rather than as a judgement call.
#[test]
fn a_table_is_drawn_with_rules_fills_and_square_corners() {
    use egui::Shape;
    let ctx = Context::default();
    ctx.set_pixels_per_point(2.0);
    setup_fonts(&ctx);
    let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(600.0, 700.0));
    let mut ri = egui::RawInput {
        screen_rect: Some(rect),
        focused: true,
        ..Default::default()
    };
    ri.viewports.insert(
        egui::ViewportId::ROOT,
        egui::ViewportInfo {
            inner_rect: Some(rect),
            ..Default::default()
        },
    );
    let mut panel = Color32::default();
    let md = "| name | ok | note |\n|---|---|---|\n\
                  | alpha | yes | first |\n| beta | no | a longer note that has to wrap |\n\
                  | gamma | yes | third |\n";
    let mut cache = CommonMarkCache::default();
    let mut show = |cache: &mut CommonMarkCache| -> egui::FullOutput {
        ctx.run_ui(ri.clone(), |ui| {
            egui::Panel::right("grid")
                .default_size(600.0)
                .show(ui, |ui| {
                    panel = ui.visuals().panel_fill;
                    egui::ScrollArea::vertical().show(ui, |ui| {
                        show_md(ui, cache, md);
                    });
                });
        })
    };
    let mut out = show(&mut cache);
    for _ in 0..4 {
        out.textures_delta.clear();
        out = show(&mut cache);
    }
    let lum = |c: Color32| c.r() as i32 + c.g() as i32 + c.b() as i32;
    let mut strips: Vec<(egui::Rect, Color32)> = Vec::new();
    let mut rules: Vec<[egui::Pos2; 2]> = Vec::new();
    let mut border: Option<egui::epaint::RectShape> = None;
    for cs in &out.shapes {
        match &cs.shape {
            Shape::LineSegment { points, stroke } if stroke.width > 0.0 => {
                rules.push(*points);
            }
            Shape::Rect(r) if r.rect.width() > 600.0 * 0.8 => {
                if r.stroke.width > 0.0 {
                    if border
                        .as_ref()
                        .is_none_or(|b| r.rect.area() > b.rect.area())
                    {
                        border = Some(r.clone());
                    }
                } else if r.fill != panel && r.fill != Color32::TRANSPARENT {
                    // The panel's own background is a wide filled rect too,
                    // and so is every invisible interaction rect in the scene.
                    strips.push((r.rect, r.fill));
                }
            }
            _ => {}
        }
    }
    let border = border.expect("the table paints a border around itself");
    // Only the rules inside that border belong to the table: the panel this
    // was drawn in paints a separator of its own down its whole height, and
    // counting it among the table's rules would let a missing column rule
    // hide behind it.
    let within = |p: &egui::Pos2| border.rect.expand(0.5).contains(*p);
    let mut vrules = 0usize;
    let mut hrules = 0usize;
    for points in &rules {
        let [a, b] = points;
        if !(within(a) && within(b)) {
            continue;
        }
        if (a.y - b.y).abs() < 0.5 {
            hrules += 1;
        } else if (a.x - b.x).abs() < 0.5 {
            vrules += 1;
        }
    }
    assert_eq!(
        vrules, 2,
        "a three-column table must stand on two inner vertical rules"
    );
    assert_eq!(
        hrules, 3,
        "a four-row table must be divided by three inner rules"
    );
    assert_eq!(
        strips.len(),
        4,
        "expected one filled strip per row, got {strips:?}"
    );
    strips.sort_by(|a, b| a.0.top().total_cmp(&b.0.top()));
    let dark = lum(panel) < 384;
    for (i, (r, fill)) in strips.iter().enumerate() {
        let d = lum(*fill) - lum(panel);
        assert!(
            dark == (d > 0) && d.abs() >= 6,
            "row {i} is filled {fill:?} against the panel's own {panel:?}: a cell that is \
                 not a different colour from what is behind it is not a cell"
        );
        assert!(
            (r.left() - border.rect.left()).abs() <= 1.0,
            "row {i}'s fill starts at x={:.1} while the border stands at {:.1}: the colour \
                 stops short of the table and leaves a gutter inside its own frame",
            r.left(),
            border.rect.left()
        );
    }
    let fills: Vec<Color32> = strips.iter().map(|(_, c)| *c).collect();
    for w in fills.windows(2) {
        assert_ne!(
            w[0], w[1],
            "two rows in a row carry the same fill — the rows do not alternate"
        );
    }
    assert_eq!(
        fills[1], fills[3],
        "the 2nd and the 4th row should carry the same fill (zebra), got {:?} / {:?}",
        fills[1], fills[3]
    );
    for w in strips.windows(2) {
        assert!(
            (w[0].0.bottom() - w[1].0.top()).abs() <= 1.5,
            "the row strips do not tile: one ends at y={:.1}, the next starts at {:.1}",
            w[0].0.bottom(),
            w[1].0.top()
        );
    }
    assert_eq!(
        border.corner_radius,
        egui::CornerRadius::ZERO,
        "the table's corners are rounded ({:?}) — it is a table, not a card",
        border.corner_radius
    );
}
