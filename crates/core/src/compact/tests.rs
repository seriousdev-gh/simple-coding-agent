use super::*;

fn msg(role: Role, text: &str) -> Message {
    Message {
        id: Uuid::new_v4(),
        session_id: Uuid::new_v4(),
        role,
        blocks: vec![ContentBlock::Text {
            text: text.to_string(),
        }],
        tool_call_id: None,
        created_at: Utc::now(),
        usage: None,
        is_compaction: false,
        steering: false,
        truncated: false,
        seq: 0,
        first_kept_seq: None,
        break_kind: BreakKind::None,
    }
}

/// Two folds: the newest marker wins, and an older fold's marker is not shown
/// as well. (Neither marker here retained a tail, so there is nothing before
/// it to show - the shape a fold that kept nothing leaves.)
#[test]
fn the_window_starts_at_the_newest_compaction_marker() {
    let mut one = msg(Role::User, "fold one");
    one.is_compaction = true;
    let mut two = msg(Role::User, "fold two");
    two.is_compaction = true;
    let msgs = vec![
        msg(Role::User, "first ask"),
        one,
        msg(Role::Assistant, "after the first fold"),
        two,
        msg(Role::User, "the newest ask"),
    ];
    let shown: Vec<String> = fold_window(msgs).iter().map(|m| m.text()).collect();
    assert_eq!(
        shown,
        vec!["fold two".to_string(), "the newest ask".to_string()]
    );
}

/// After a fold the chat shows the history FROM THE CUT-OFF: the summary, the
/// turns the fold kept verbatim, and everything after - not only the message
/// that happened to trigger it. The kept turns live before the marker, which
/// is exactly where a window cut at the marker used to lose them.
#[test]
fn a_fold_leaves_the_history_after_the_cut_off_on_screen() {
    let mut folded = msg(Role::User, "folded away");
    folded.seq = 1;
    let mut tail1 = msg(Role::User, "the ask still in the window");
    tail1.seq = 2;
    let mut tail2 = msg(Role::Assistant, "its answer, verbatim");
    tail2.seq = 3;
    let mut marker = msg(Role::User, "[summary]");
    marker.is_compaction = true;
    marker.seq = 4;
    marker.first_kept_seq = Some(2);
    let mut after = msg(Role::User, "the next ask");
    after.seq = 5;
    // history order: the fold's summary really is the last row
    let msgs = vec![folded, tail1, tail2, marker, after];
    let shown: Vec<String> = fold_window(msgs).iter().map(|m| m.text()).collect();
    assert_eq!(
        shown,
        vec![
            "[summary]".to_string(),
            "the ask still in the window".to_string(),
            "its answer, verbatim".to_string(),
            "the next ask".to_string(),
        ],
        "what a fold keeps in play must be on screen, and what it folded away must not be"
    );
}

/// A session that never folded has nothing to hide behind: it shows all of
/// itself.
#[test]
fn a_session_without_compaction_shows_everything_it_has() {
    let msgs = vec![msg(Role::User, "a"), msg(Role::Assistant, "b")];
    assert_eq!(fold_window(msgs).len(), 2);
}

#[test]
fn tail_never_starts_on_orphan_tool_result() {
    // Budget overflow at w[4] breaks the walk with fold == 5, exactly on
    // a Tool result whose assistant call is on the summarize side; the
    // boundary must back up to the User.
    let mut w = vec![
        msg(Role::User, "goal"),
        msg(Role::Assistant, "a"),
        msg(Role::Assistant, "b"),
        msg(Role::Assistant, "c"),
        msg(Role::User, &"x".repeat(200_000)), // blows the 20k-token tail budget
        msg(Role::Tool, "tool result 1"),
        msg(Role::Tool, "tool result 2"),
        msg(Role::Assistant, "ans"),
        msg(Role::Assistant, "next"),
        msg(Role::User, "followup"),
        msg(Role::Assistant, "done"),
    ];
    let fold = fold_boundary(&w, KEEP_RECENT_TOKENS_FLOOR).expect("window is compactable");
    assert_eq!(fold, 4, "boundary must back up off the orphan Tool rows");
    assert_ne!(w[fold].role, Role::Tool);
    w[4] = msg(Role::User, &"x".repeat(80_001)); // sanity: still over budget
    assert_eq!(fold_boundary(&w, KEEP_RECENT_TOKENS_FLOOR), Some(4));
}

#[test]
fn small_windows_need_no_compaction() {
    let w = vec![
        msg(Role::User, "a"),
        msg(Role::Assistant, "b"),
        msg(Role::User, "c"),
        msg(Role::Assistant, "d"),
    ];
    assert_eq!(fold_boundary(&w, KEEP_RECENT_TOKENS_FLOOR), None);
}

#[test]
fn tiny_history_folds_only_the_floor() {
    // All messages fit the budget: fold rests at the KEEP_TAIL_MIN floor,
    // keeping the newest majority verbatim.
    let w: Vec<Message> = (0..20).map(|i| msg(Role::User, &format!("m{i}"))).collect();
    assert_eq!(
        fold_boundary(&w, KEEP_RECENT_TOKENS_FLOOR),
        Some(KEEP_TAIL_MIN)
    );
}

#[test]
fn the_retained_tail_scales_with_the_window() {
    // A third of the window, and never less than the old fixed budget.
    assert_eq!(keep_recent_tokens(120_000), 40_000);
    assert_eq!(keep_recent_tokens(30_000), 20_000);
    // The same history folds further with the bigger budget: five heavy
    // rows (~9k tokens each) overflow the floor budget after two of them,
    // and a 120k-window budget after three — the boundary breaks later, so
    // the larger window keeps more verbatim.
    let heavy = &"x".repeat(36_000);
    let w = vec![
        msg(Role::User, "goal"),
        msg(Role::Assistant, "a"),
        msg(Role::Assistant, "b"),
        msg(Role::Assistant, "c"),
        msg(Role::Assistant, "d"),
        msg(Role::User, heavy),
        msg(Role::User, heavy),
        msg(Role::User, heavy),
        msg(Role::User, heavy),
        msg(Role::User, heavy),
    ];
    let small = fold_boundary(&w, KEEP_RECENT_TOKENS_FLOOR).expect("compactable");
    let big = fold_boundary(&w, keep_recent_tokens(120_000)).expect("compactable");
    assert!(
        big < small,
        "a larger window keeps more verbatim: fold {big} vs {small}"
    );
}

#[test]
fn summary_budget_follows_the_reserve() {
    // oh-my-pi's formula: 80% of the reserve, clamped to [1k, 16k].
    assert_eq!(summary_token_budget(1_000), SUMMARY_TOKEN_MIN);
    assert_eq!(summary_token_budget(2_048), 1_638);
    assert_eq!(summary_token_budget(16_384), 13_107);
    assert_eq!(summary_token_budget(1_000_000), SUMMARY_TOKEN_CAP);
}

#[test]
fn summary_budget_never_outruns_the_reserve_it_borrows_from() {
    let cfg = AgentConfig::default();
    for window in [
        crate::agent::MIN_USABLE_WINDOW,
        32_768,
        128_000,
        262_144,
        1_048_576,
    ] {
        let reserve = window - cfg.compact_threshold(window);
        assert!(
            summary_token_budget(reserve) <= reserve,
            "window {window}: summary budget would exceed the whole reserve"
        );
    }
}
/// The summarizer must be shown what the model is shown. A break note is a
/// `Role::User` row the model never sees, and handed to the fold engine as
/// `USER: [harness note] … Re-read the state on disk` it comes back as an order
/// attributed to the person — the channel by which a harness note reaches a
/// model as a prompt injection.
#[test]
fn the_excerpt_leaves_break_notes_out() {
    let mut note = msg(
        Role::User,
        "[harness note] The turn stopped here: boom. Re-read the state on disk",
    );
    note.break_kind = BreakKind::Note;
    let rows = vec![
        msg(Role::User, "do the thing"),
        note,
        msg(Role::Assistant, "started"),
    ];
    let excerpt = excerpt_of(&rows);
    assert!(excerpt.contains("USER: do the thing"), "{excerpt}");
    assert!(excerpt.contains("ASSISTANT: started"), "{excerpt}");
    assert!(
        !excerpt.contains("harness note") && !excerpt.contains("Re-read the state"),
        "a note the model never sees must not reach the summarizer: {excerpt}"
    );
}

/// Only the FLAGGED rows are left out. A `[harness note]` without the flag is a
/// row the model does see (the open-items note, the job notices), and the fold
/// engine needs it: a summary that forgot the plan was restated forgets the plan.
#[test]
fn the_excerpt_keeps_every_row_the_model_is_shown() {
    let rows = vec![
        msg(Role::System, "the standing prompt"),
        msg(Role::User, "[harness note] still open: one"),
        msg(Role::Tool, "tool output"),
    ];
    let excerpt = excerpt_of(&rows);
    assert!(excerpt.contains("SYSTEM: the standing prompt"), "{excerpt}");
    assert!(excerpt.contains("harness note"), "{excerpt}");
    assert!(excerpt.contains("TOOL_RESULT: tool output"), "{excerpt}");
}

/// Moving the serializer out of `compact` kept the tool-call line: the fold
/// engine needs the calls, not only the prose.
#[test]
fn the_excerpt_names_the_tool_calls() {
    let mut m = msg(Role::Assistant, "");
    m.blocks.push(ContentBlock::ToolCall {
        call: ToolCall {
            id: "c1".into(),
            name: "bash".into(),
            arguments: serde_json::json!({ "command": "ls" }),
            repaired: false,
            args_cut: None,
        },
    });
    let excerpt = excerpt_of(&[m]);
    assert!(excerpt.contains("[tool_call bash "), "{excerpt}");
}
