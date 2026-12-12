// The context-budget bar: the small instrument in the composer tray that says how
// much of the model window the session has used, and what it costs to shrink it.

use super::*;

/// How full the model's context window is, with a tick where the automatic
/// compaction triggers. Every number comes from core (`ContextBudget`), so the
/// bar cannot disagree with the trigger that folds the history, and the user
/// sees the fold coming instead of reading about it after the fact.
pub(super) struct ContextBar {
    pub(super) budget: ContextBudget,
    pub(super) width: f32,
}

/// The filled part and the fold tick inside `rect`, mapped through the budget's
/// own fractions. Split out from painting so a test can pin the mapping.
pub(super) fn context_bar_geometry(
    rect: egui::Rect,
    b: &ContextBudget,
) -> (egui::Rect, Option<f32>) {
    let fill =
        egui::Rect::from_min_size(rect.min, egui::vec2(rect.width() * b.fill(), rect.height()));
    // No window means no scale: the bar shows "unknown", not an empty 0%.
    let tick = (b.window > 0).then(|| rect.min.x + rect.width() * b.threshold_pos());
    (fill, tick)
}

impl egui::Widget for ContextBar {
    fn ui(self, ui: &mut egui::Ui) -> egui::Response {
        let Self { budget, width } = self;
        let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, 8.0), egui::Sense::hover());
        if ui.is_rect_visible(rect) {
            let p = ui.painter();
            p.rect_filled(rect, 3.0, Color32::from_gray(58));
            let (fill, tick) = context_bar_geometry(rect, &budget);
            // Warm up before the trigger: most of the way there is already worth
            // noticing, because a fold costs a model request.
            let color = if budget.over() {
                Color32::from_rgb(226, 118, 86)
            } else if budget.fill() > budget.threshold_pos() * 0.8 {
                Color32::from_rgb(223, 185, 106)
            } else {
                Color32::from_rgb(94, 168, 122)
            };
            if fill.width() > 0.5 {
                p.rect_filled(fill, 3.0, color);
            }
            match tick {
                Some(x) => p.line_segment(
                    [
                        egui::pos2(x, rect.min.y - 1.0),
                        egui::pos2(x, rect.max.y + 1.0),
                    ],
                    egui::Stroke::new(1.0, Color32::from_gray(170)),
                ),
                None => p.line_segment(
                    [rect.left_top(), rect.right_bottom()],
                    egui::Stroke::new(1.0, Color32::from_gray(110)),
                ),
            };
        }
        let hover = if budget.window == 0 {
            "context: this model reported no window, so there is nothing to scale against"
                .to_string()
        } else {
            // The scale names where its number comes from. The bar used to
            // report a window the session had picked up from a network probe at
            // creation time - a figure nobody could see or set, so "why does it
            // fold at a third of what this model serves?" had no answer.
            format!(
                "context ~{} of {} tokens ({:.0}%)
 auto-compaction at ~{} tokens{}
 the window is the one set on this model's entry in settings",
                budget.est_tokens,
                budget.window,
                budget.fill() * 100.0,
                budget.threshold,
                if budget.over() { " - folding next" } else { "" }
            )
        };
        resp.on_hover_text(hover)
    }
}
