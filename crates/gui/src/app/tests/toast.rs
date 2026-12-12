use super::*;

/// One frame at a given clock, and the words it left on the screen. A
/// notification is timed by `Context`'s own time, so the test turns that dial
/// rather than waiting for anything.
fn frame_at(app: &mut App, ctx: &Context, t: f64) -> Vec<String> {
    let mut raw = raw_input(vec![]);
    raw.time = Some(t);
    let out = ctx.run_ui(raw, |ui| app.render(ui));
    let texts = painted_text(&out);
    out.drop_without_applying_deltas();
    texts
}

/// A notification used to be gone after five seconds — before a person who had
/// looked away came back, which is precisely when a finished operation has
/// anything to say. It stays half a minute now, and only the clock retires it.
#[test]
fn a_notification_lives_half_a_minute() {
    let (mut app, _rx, ctx) = harness();
    app.error = Some(("session deleted".into(), 0.0, true));
    // The frame an Area first appears in measures it and paints nothing, so the
    // first words worth reading are the second frame's.
    frame_at(&mut app, &ctx, 0.0);
    assert!(
        frame_at(&mut app, &ctx, 0.0)
            .iter()
            .any(|t| t == "session deleted"),
        "the card is painted while it is on screen"
    );
    assert!(
        frame_at(&mut app, &ctx, 5.0)
            .iter()
            .any(|t| t == "session deleted"),
        "five seconds is no longer the end of it"
    );
    assert!(
        frame_at(&mut app, &ctx, TOAST_SECS - 1.0)
            .iter()
            .any(|t| t == "session deleted"),
        "it is there at the end of its stay"
    );
    assert!(
        frame_at(&mut app, &ctx, TOAST_SECS + 1.0)
            .iter()
            .all(|t| t != "session deleted"),
        "and gone once the time has passed"
    );
    assert!(
        app.error.is_none(),
        "the frame that hides it also drops it, so nothing repaints for it"
    );
}

/// A card that stays half a minute has to be gettable out of the way: it carries
/// a ×, and pressing that ends the notification and nothing else.
#[test]
fn the_cross_takes_a_notification_off_the_screen() {
    let (mut app, _rx, ctx) = harness();
    app.error = Some(("background job finished".into(), 0.0, true));
    frame_at(&mut app, &ctx, 0.0);
    // The frame a popup first appears in is a sizing pass, where a widget is
    // measured but cannot be pressed: press the rect the NEXT frame laid out.
    let out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
    let rects = text_rects(&out, "\u{d7}");
    out.drop_without_applying_deltas();
    assert_eq!(rects.len(), 1, "the card carries one ×");
    click_at(&mut app, &ctx, rects[0].center());
    assert!(app.error.is_none(), "pressing × ends the notification");
    assert!(
        frame_at(&mut app, &ctx, 1.0)
            .iter()
            .all(|t| t != "background job finished"),
        "and it is not painted again"
    );
}

/// The card hangs ABOVE the composer strip instead of at the window's bottom
/// edge: parked there for half a minute it would sit on the tray's controls —
/// the model picker, the session's actions — and hide what it is not about.
#[test]
fn a_notification_hangs_above_the_composer() {
    let (mut app, _rx, ctx) = harness();
    open_session(&mut app, &ctx, Uuid::new_v4(), vec![], false);
    settle_composer(&mut app, &ctx);
    app.error = Some(("job finished".into(), 0.0, true));
    frame_at(&mut app, &ctx, 0.0);
    let out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
    let mark = text_rects(&out, "\u{d7}").first().copied();
    let texts = painted_text(&out);
    out.drop_without_applying_deltas();
    assert!(
        texts.iter().any(|t| t == "job finished"),
        "the card is painted over an open session"
    );
    let mark = mark.expect("the card carries its ×");
    let strip = app
        .active
        .as_ref()
        .unwrap()
        .composer_rect
        .expect("the composer strip was laid out");
    assert!(
        mark.max.y <= strip.min.y,
        "the card {mark:?} has to clear the strip that starts at {}",
        strip.min.y
    );
}

/// A message longer than the toast cap is cut with an ellipsis before it is
/// painted: the card must never outgrow the window. A probe of a mistyped
/// provider URL once carried a 5.6 KB HTML error page into the toast, and
/// the notification came out bigger than the layout.
#[test]
fn a_huge_notification_is_cut_to_fit() {
    let (mut app, _rx, ctx) = harness();
    let long = "x".repeat(TOAST_MSG_MAX + 100);
    app.error = Some((long.clone(), 0.0, false));
    frame_at(&mut app, &ctx, 0.0);
    let texts = frame_at(&mut app, &ctx, 1.0);
    let head: String = long.chars().take(TOAST_MSG_MAX).collect();
    assert!(
        texts.iter().any(|t| t == &format!("{head}…")),
        "the painted toast carries the cut message"
    );
    assert!(
        !texts.iter().any(|t| t.chars().count() > TOAST_MSG_MAX + 1),
        "no painted text outgrows the cap: {:?}",
        texts.iter().map(|t| t.chars().count()).max()
    );
}
