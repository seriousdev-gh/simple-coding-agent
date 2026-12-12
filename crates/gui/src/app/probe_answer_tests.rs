//! The probe answers whenever it answers now that it no longer waits inside
//! the command pump, so its reply can land after the form moved on. Two things
//! have to hold: a reply for an endpoint the form no longer holds fills
//! nothing, and any reply — refusal included — ends the wait. Before this, the
//! refusal travelled as a toast, so `probing` stayed set and the button showed
//! "…" for the rest of the process.

use super::*;

fn form() -> (App, crossbeam_channel::Sender<UiMsg>, Context) {
    let (cmd_tx, _cmd_rx) = tokio::sync::mpsc::unbounded_channel::<UiCmd>();
    let (msg_tx, msg_rx) = crossbeam_channel::unbounded::<UiMsg>();
    let ctx = Context::default();
    ctx.set_pixels_per_point(1.0);
    (App::new(cmd_tx, msg_rx), msg_tx, ctx)
}

#[test]
fn a_late_probe_answer_fills_nothing_and_a_refusal_ends_the_wait() {
    let (mut app, msg_tx, ctx) = form();
    app.p_url = "http://127.0.0.1:9/v1".into();
    app.probing = true;

    msg_tx
        .send(UiMsg::Probed {
            base_url: "http://elsewhere/v1".into(),
            models: vec![ModelInfo {
                id: "ghost/model".into(),
                name: None,
                created: None,
                context_length: Some(1234),
            }],
            why: None,
        })
        .unwrap();
    assert_eq!(app.drain(&ctx), 1);
    assert!(
        app.probed.is_empty(),
        "models fetched for another endpoint filled this form"
    );
    assert!(
        !app.probing,
        "an answer must end the wait even when it is not the one asked for"
    );

    // The answer the form actually asked for is taken.
    app.probing = true;
    msg_tx
        .send(UiMsg::Probed {
            base_url: "http://127.0.0.1:9/v1".into(),
            models: vec![ModelInfo {
                id: "here/model".into(),
                name: None,
                created: None,
                context_length: Some(4096),
            }],
            why: None,
        })
        .unwrap();
    app.drain(&ctx);
    assert_eq!(
        app.probed.len(),
        1,
        "the list the form waited for was dropped"
    );

    // A refused probe: nothing to list, but the reason appears and the spinner
    // stops.
    app.probing = true;
    msg_tx
        .send(UiMsg::Probed {
            base_url: "http://127.0.0.1:9/v1".into(),
            models: Vec::new(),
            why: Some("operation timed out".into()),
        })
        .unwrap();
    app.drain(&ctx);
    assert!(!app.probing, "a refused probe left the button showing …");
    let shown = app.error.clone().map(|(m, _, _)| m).unwrap_or_default();
    assert!(
        shown.contains("operation timed out"),
        "the refusal left no reason behind: {shown:?}"
    );
}
