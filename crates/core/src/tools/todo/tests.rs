use super::*;

fn item(id: u32, content: &str, older: chrono::Duration) -> TodoItem {
    TodoItem {
        id,
        content: content.into(),
        status: TodoStatus::Pending,
        updated_at: (Utc::now() - older).to_rfc3339(),
    }
}

fn ctx(store: &std::sync::Arc<Store>, sid: uuid::Uuid) -> ToolCtx {
    ToolCtx::for_session(std::env::temp_dir(), sid, store.clone(), None)
}

#[test]
fn the_prompt_block_names_the_age() {
    let fresh = prompt_block_for(&[item(1, "a", chrono::Duration::minutes(5))]).unwrap();
    assert!(fresh.contains("[ ] 1: a"), "{fresh}");
    assert!(fresh.contains("last updated 5 min ago"), "{fresh}");
    assert!(
        !fresh.contains("This list is old"),
        "fresh must not nag:\n{fresh}"
    );
    // the newest touch wins: one item edited long ago, one just now
    let mixed = prompt_block_for(&[
        item(1, "old", chrono::Duration::days(2)),
        item(2, "new", chrono::Duration::minutes(1)),
    ])
    .unwrap();
    assert!(mixed.contains("last updated 1 min ago"), "{mixed}");
}

#[test]
fn an_abandoned_list_says_so() {
    let stale = prompt_block_for(&[item(1, "a", chrono::Duration::hours(30))]).unwrap();
    assert!(stale.contains("last updated 1 d ago"), "{stale}");
    assert!(stale.contains("This list is old"), "{stale}");
    assert!(prompt_block_for(&[]).is_none(), "no list, no section");
}

#[test]
fn a_warning_reaches_the_prompt_even_with_no_list_to_show() {
    let bare = merge_warning(None, None);
    assert_eq!(bare, None, "no list and no problem: no section at all");
    let only_warn = merge_warning(None, Some("store said no".into())).unwrap();
    assert!(only_warn.contains("(no todo list)"), "{only_warn}");
    assert!(only_warn.contains("store said no"), "{only_warn}");
    assert!(
        only_warn.contains("`init` a new one"),
        "must say what to do:\n{only_warn}"
    );
    let with_list = merge_warning(
        prompt_block_for(&[item(1, "a", chrono::Duration::minutes(1))]),
        Some("x".into()),
    )
    .unwrap();
    assert!(
        with_list.contains("[ ] 1: a") && with_list.contains("(harness note) x"),
        "{with_list}"
    );
}

/// A store holding one session: `session_kv` hangs off a real session row
/// (FK), so every list test needs the pair.
fn seeded_session() -> (std::sync::Arc<Store>, uuid::Uuid) {
    use crate::types::{Provider, Session};
    let store = std::sync::Arc::new(Store::open_in_memory().unwrap());
    let sid = uuid::Uuid::new_v4();
    let pid = uuid::Uuid::new_v4();
    store
        .add_provider(&Provider {
            context_window: 128_000,
            id: pid,
            name: "p".into(),
            base_url: "http://x/v1".into(),
            api_key: None,
            model: "m".into(),
            is_default: false,
            created_at: chrono::Utc::now(),
        })
        .unwrap();
    store
        .create_session(&Session {
            id: sid,
            title: "t".into(),
            cwd: ".".into(),
            provider_id: pid,
            model: "m".into(),
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
            last_activity_at: chrono::Utc::now(),
            baseline_commit: None,
            archived: false,
            total_usage: Default::default(),
        })
        .unwrap();
    (store, sid)
}

fn put_list(store: &Store, sid: uuid::Uuid, items: &[TodoItem]) {
    store
        .kv_set(sid, KV_KEY, &serde_json::to_string(items).unwrap())
        .unwrap();
}

fn assistant_call(name: &str) -> Message {
    use crate::types::{ContentBlock, Role, ToolCall};
    Message {
        id: uuid::Uuid::new_v4(),
        session_id: uuid::Uuid::nil(),
        role: Role::Assistant,
        blocks: vec![ContentBlock::ToolCall {
            call: ToolCall {
                id: "c1".into(),
                name: name.into(),
                arguments: json!({}),
                repaired: false,
                args_cut: None,
            },
        }],
        tool_call_id: None,
        created_at: Utc::now(),
        usage: None,
        is_compaction: false,
        steering: false,
        truncated: false,
        seq: 1,
        first_kept_seq: None,
        break_kind: crate::types::BreakKind::None,
    }
}

/// The silent-reset bug: a corrupt or unreadable list came back as "empty"
/// with nothing said, so the agent believed it had never planned. Both the
/// tool result and the restatement have to name the failure.
#[test]
fn an_unreadable_list_says_so_instead_of_looking_empty() {
    let (store, sid) = seeded_session();
    store.kv_set(sid, KV_KEY, "{not json").unwrap();

    let restated =
        plan_restatement(&store, sid, &[]).expect("a failed read is still worth reporting");
    assert!(restated.contains("unreadable"), "{restated}");

    let ctx = ToolCtx::for_session(std::env::temp_dir(), sid, store.clone(), None);
    let out = TodoTool.execute(&json!({"op": "view"}), &ctx);
    assert!(out.ok, "{}", out.output);
    assert!(
        out.output.contains("unreadable"),
        "tool result hides it: {}",
        out.output
    );
}

/// The plan is restated only when the history being sent no longer shows it.
/// A row every turn would grow the transcript to re-say what the `todo`
/// result already carries — and appending is also the ONLY edit the engine's
/// prefix cache survives, which is why this rides at the tail at all.
#[test]
fn the_plan_restates_only_when_the_history_lost_it() {
    let (store, sid) = seeded_session();
    put_list(&store, sid, &[item(1, "one", chrono::Duration::minutes(2))]);

    let restated = plan_restatement(&store, sid, &[])
        .expect("a list with no trace in the history must be restated");
    assert!(restated.starts_with(PLAN_NOTICE), "{restated}");
    assert!(restated.contains("[ ] 1: one"), "{restated}");

    assert!(
        plan_restatement(&store, sid, &[assistant_call("todo")]).is_none(),
        "the `todo` call and its result are still in the window"
    );
    assert!(
        plan_restatement(&store, sid, &[assistant_call("bash")]).is_some(),
        "someone else's tool call is not the plan"
    );
    assert!(
        plan_restatement(
            &store,
            sid,
            &[Message::note(
                sid,
                crate::types::Role::User,
                restated.clone()
            )]
        )
        .is_none(),
        "one restatement per lost trace, not one per turn"
    );

    put_list(&store, sid, &[]);
    assert!(
        plan_restatement(&store, sid, &[]).is_none(),
        "no list, nothing to restate"
    );
}

/// An item left switched on is announced once per SET of open items: work
/// that stays open across turns must not gain a row every turn.
#[test]
fn an_open_item_is_announced_once_per_set() {
    let (store, sid) = seeded_session();
    let mut open = item(1, "one", chrono::Duration::minutes(1));
    open.status = TodoStatus::InProgress;
    put_list(&store, sid, &[open.clone()]);

    let note = open_items_note(&store, sid, &[]).expect("an open item at the end of a turn");
    assert!(
        note.starts_with("[harness note]") && note.contains("1: one"),
        "the note names what is open, by the number it is addressed by:\n{note}"
    );
    assert!(
        open_items_note(
            &store,
            sid,
            &[Message::note(sid, crate::types::Role::User, note.clone())]
        )
        .is_none(),
        "the same set is never announced twice"
    );

    let mut closed = open;
    closed.status = TodoStatus::Done;
    put_list(&store, sid, &[closed]);
    assert!(
        open_items_note(&store, sid, &[]).is_none(),
        "nothing open, nothing to say"
    );
}
/// The failure this replaces: an item whose stored text ends in `] ` cannot be
/// retyped from `view` — the marker's own bracket and any trailing space are
/// invisible there — so `done` missed it three times and only the number got
/// through. The number is printed, and the text still
/// works whenever it is exact.
#[test]
fn an_item_is_addressed_by_the_number_it_is_printed_with() {
    let (store, sid) = seeded_session();
    let awkward = "the task text] ";
    put_list(
        &store,
        sid,
        &[item(1, awkward, chrono::Duration::minutes(1))],
    );

    let seen = TodoTool.execute(&json!({ "op": "view" }), &ctx(&store, sid));
    assert!(
        seen.ok && seen.output.contains("[ ] 1: the task text]"),
        "{}",
        seen.output
    );

    let by_id = TodoTool.execute(&json!({ "op": "done", "task": "1" }), &ctx(&store, sid));
    assert!(by_id.ok, "{}", by_id.output);
    assert!(
        by_id.output.contains("[x] 1: the task text]"),
        "{}",
        by_id.output
    );

    let by_text = TodoTool.execute(
        &json!({ "op": "start", "task": awkward }),
        &ctx(&store, sid),
    );
    assert!(
        by_text.ok,
        "an exact text still addresses its item: {}",
        by_text.output
    );

    // The text as READ BACK is not the text stored — the trailing space is
    // invisible in the printed line — and it must still address the item. That
    // is the whole point of trimming both sides: the address the model can see
    // is the one that works.
    let as_read = TodoTool.execute(
        &json!({ "op": "done", "task": "the task text]" }),
        &ctx(&store, sid),
    );
    assert!(
        as_read.ok,
        "an invisible trailing space must not break the address: {}",
        as_read.output
    );

    // A text that is not on the list at all is refused, and the refusal says
    // what is addressable instead of just "no".
    let missing = TodoTool.execute(
        &json!({ "op": "done", "task": "a text nobody wrote" }),
        &ctx(&store, sid),
    );
    assert!(
        !missing.ok,
        "an unknown text must not match: {}",
        missing.output
    );
    assert!(
        missing.output.contains("no item with id or text")
            && missing.output.contains("[x] <id>: <text>"),
        "the refusal names the two ways to address an item:\n{}",
        missing.output
    );
}

/// A list written before ids existed has to stay usable: the rows load, the
/// numbers appear on the way in, and the first one is addressable.
#[test]
fn a_list_written_before_ids_keeps_working() {
    let (store, sid) = seeded_session();
    let legacy = json!([
        { "content": "old row", "status": "pending",
          "updated_at": (Utc::now() - chrono::Duration::minutes(3)).to_rfc3339() }
    ]);
    store.kv_set(sid, KV_KEY, &legacy.to_string()).unwrap();

    let seen = TodoTool.execute(&json!({ "op": "view" }), &ctx(&store, sid));
    assert!(
        seen.ok && seen.output.contains("[ ] 1: old row"),
        "{}",
        seen.output
    );
    let closed = TodoTool.execute(&json!({ "op": "done", "task": "1" }), &ctx(&store, sid));
    assert!(
        closed.ok && closed.output.contains("[x] 1: old row"),
        "{}",
        closed.output
    );
}

/// Numbers are handed out above the highest one in use and never come back, so
/// a stale `done 2` after `rm 2` cannot complete a different item.
#[test]
fn an_id_is_never_reused_after_rm() {
    let (store, sid) = seeded_session();
    let c = &ctx(&store, sid);
    let seeded = TodoTool.execute(&json!({ "op": "init", "items": ["a", "b", "c"] }), c);
    assert!(seeded.ok, "{}", seeded.output);
    let removed = TodoTool.execute(&json!({ "op": "rm", "task": "2" }), c);
    assert!(removed.ok, "{}", removed.output);

    let seen = TodoTool.execute(&json!({ "op": "view" }), c);
    assert!(
        seen.output.contains("1: a") && seen.output.contains("3: c"),
        "{}",
        seen.output
    );
    assert!(
        !seen.output.contains("2:"),
        "the removed number is gone: {}",
        seen.output
    );

    let added = TodoTool.execute(&json!({ "op": "append", "items": ["d"] }), c);
    assert!(added.ok, "{}", added.output);
    let after = TodoTool.execute(&json!({ "op": "view" }), c);
    assert!(
        after.output.contains("4: d"),
        "a new item takes the next number: {}",
        after.output
    );
    assert!(
        !after.output.contains("2:"),
        "and never the freed one: {}",
        after.output
    );
}

/// A trailing space is invisible in the printed list, so it must not survive
/// the write — and a text already on the list is not added twice, with the skip
/// said out loud instead of dropped quietly.
#[test]
fn an_item_is_trimmed_on_the_way_in_and_a_duplicate_is_said_to_be_skipped() {
    let (store, sid) = seeded_session();
    let c = &ctx(&store, sid);
    let first = TodoTool.execute(&json!({ "op": "append", "items": ["  spaced  "] }), c);
    assert!(first.ok, "{}", first.output);
    assert!(
        first.output.contains("1: spaced\n"),
        "the text is stored trimmed: {}",
        first.output
    );
    assert!(!first.output.contains("spaced  "), "{}", first.output);

    let again = TodoTool.execute(
        &json!({ "op": "append", "items": ["spaced", "brand new"] }),
        c,
    );
    assert!(again.ok, "{}", again.output);
    assert!(again.output.contains("brand new"), "{}", again.output);
    assert!(
        again
            .output
            .contains("1 item(s) were already on the list or empty"),
        "a skipped item is reported, not swallowed:\n{}",
        again.output
    );
    assert_eq!(
        again.output.matches("1: spaced").count(),
        1,
        "{}",
        again.output
    );
}
/// `block` parks an item without erasing it and `abandon` records a decision;
/// `rm` is for an item that should never have been on the list. A parked item
/// still counts as open work at the end of a turn, a dropped one does not.
#[test]
fn a_parked_item_stays_on_the_list_and_a_dropped_one_is_a_decision() {
    let (store, sid) = seeded_session();
    let c = &ctx(&store, sid);
    let seeded = TodoTool.execute(
        &json!({ "op": "init", "items": ["first", "second", "third"] }),
        c,
    );
    assert!(seeded.ok, "{}", seeded.output);

    // Parking the item that was moving hands the turn to the next pending one.
    let parked = TodoTool.execute(&json!({ "op": "block", "task": "1" }), c);
    assert!(parked.ok, "{}", parked.output);
    assert!(parked.output.contains("[!] 1: first"), "{}", parked.output);
    assert!(
        parked.output.contains("[~] 2: second"),
        "the turn moves on while one is parked: {}",
        parked.output
    );
    assert!(parked.output.contains("blocked 1"), "{}", parked.output);

    // A parked item can be taken back — `block` is not a one-way door.
    let back = TodoTool.execute(&json!({ "op": "start", "task": "1" }), c);
    assert!(
        back.output.contains("[~] 1: first"),
        "a parked item is not lost: {}",
        back.output
    );

    // Abandon keeps the row as the decision it is; `rm` erases it.
    let dropped = TodoTool.execute(&json!({ "op": "abandon", "task": "3" }), c);
    assert!(
        dropped.output.contains("[-] 3: third"),
        "{}",
        dropped.output
    );
    assert!(dropped.output.contains("abandoned 1"), "{}", dropped.output);
    let removed = TodoTool.execute(&json!({ "op": "rm", "task": "2" }), c);
    assert!(!removed.output.contains("2: second"), "{}", removed.output);

    // Open work at the end of a turn: the parked one, not the decided one.
    let note = open_items_note(&store, sid, &[]).expect("an open item ends the turn");
    assert!(note.contains("1: first"), "{note}");
    assert!(
        !note.contains("third"),
        "a decision is written down already, not nagged about: {note}"
    );
}

/// A list written before these statuses existed keeps loading: the marks are
/// additions, and a list with nothing parked or dropped grows no zeroes.
#[test]
fn a_parked_or_dropped_item_is_counted_only_when_there_is_one() {
    let (store, sid) = seeded_session();
    let c = &ctx(&store, sid);
    let seeded = TodoTool.execute(&json!({ "op": "init", "items": ["one", "two"] }), c);
    assert!(seeded.ok, "{}", seeded.output);
    assert!(
        !seeded.output.contains("blocked") && !seeded.output.contains("abandoned"),
        "an ordinary list says only what it has: {}",
        seeded.output
    );
}
