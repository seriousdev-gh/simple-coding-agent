use super::*;

/// The Todo panel prints an item with the number it is addressed by — the same
/// handle the tool puts in front of its own lines — so "what is item 3?" has an
/// answer while the panel is open. A row written before numbers existed shows
/// its text alone rather than growing a `0:` in front of it.
#[test]
fn the_todo_panel_prints_the_number_an_item_is_addressed_by() {
    let (mut app, _cmd_rx, ctx) = harness();
    let sid = Uuid::new_v4();
    app.active = Some(active_running(sid, false));
    let a = app.active.as_mut().unwrap();
    a.tab = SideTab::Todo;
    a.todo = vec![
        serde_json::json!({ "id": 3, "content": "third thing", "status": "pending" }),
        serde_json::json!({ "id": 1, "content": "first thing", "status": "done" }),
        serde_json::json!({ "id": 4, "content": "parked thing", "status": "blocked" }),
        serde_json::json!({ "id": 5, "content": "dropped thing", "status": "abandoned" }),
        serde_json::json!({ "content": "a row with no number", "status": "pending" }),
    ];

    let mut out = ctx.run_ui(raw_input(vec![]), |ui| app.render(ui));
    let painted = painted_text(&out);
    out.textures_delta.clear();
    let all = painted.join(" | ");
    assert!(
        painted.iter().any(|t| t.contains("[ ] 3: third thing")),
        "the number is printed with the text: {all}"
    );
    assert!(
        painted.iter().any(|t| t.contains("[x] 1: first thing")),
        "a finished item keeps its number: {all}"
    );
    assert!(
        painted
            .iter()
            .any(|t| t.contains("[ ] a row with no number")),
        "a row written before numbers existed must not grow one: {all}"
    );
    assert!(
        painted.iter().any(|t| t.contains("[!] 4: parked thing")),
        "a parked item says it is parked: {all}"
    );
    assert!(
        painted.iter().any(|t| t.contains("[-] 5: dropped thing")),
        "a dropped item keeps its line: {all}"
    );
}
