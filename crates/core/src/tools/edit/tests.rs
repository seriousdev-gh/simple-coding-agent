use super::*;
use crate::tools::{Registry, read::ReadTool};
use std::sync::Arc;

#[test]
fn hashline_round_trip_through_the_tools() {
    let dir = crate::testing::tmp("hl-tools");
    std::fs::write(dir.join("t.txt"), "alpha\nbeta\ngamma\n").unwrap();

    let edits = Arc::new(EditState::new());
    let mut reg = Registry::with_edit_state(edits.clone());
    reg.register(Box::new(ReadTool::new(edits.clone())));
    let ctx = ToolCtx::new(&dir);

    // replace mode by default: old tool contract intact
    let (out, ok, _, _) = reg.execute(
        "edit",
        &serde_json::json!({"path": "t.txt", "old_string": "beta", "new_string": "B"}),
        &ctx,
    );
    assert!(ok, "{out}");
    std::fs::write(dir.join("t.txt"), "alpha\nbeta\ngamma\n").unwrap();

    // hashline mode: read carries the header, patch applies under it
    edits.set_hashline(true);
    let (text, ok, _, _) = reg.execute("read", &serde_json::json!({"path": "t.txt"}), &ctx);
    assert!(ok);
    let header = text.lines().next().unwrap().to_string();
    assert!(header.starts_with('[') && header.contains('#'), "{header}");
    assert!(text.contains("1: alpha"), "{text}");

    let patch = format!("{header}\nPUT 2.=2:\n+BETA\n");
    let (out, ok, _, _) = reg.execute("edit", &serde_json::json!({"input": patch}), &ctx);
    assert!(ok, "{out}");
    assert_eq!(
        std::fs::read_to_string(dir.join("t.txt")).unwrap(),
        "alpha\nBETA\ngamma\n"
    );
    assert!(out.starts_with('['), "{out}"); // fresh header in the result

    // the stale header from before the edit is now rejected
    let (_, ok, _, _) = reg.execute("edit", &serde_json::json!({"input": patch}), &ctx);
    assert!(!ok, "stale tag must be rejected");

    let _ = std::fs::remove_dir_all(&dir);
}
