use super::*;

/// A legacy (pre-pair) database: provider rows carry `kind`, sessions
/// may use several models of the same provider.
fn legacy_db() -> Connection {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(
            "CREATE TABLE providers (id TEXT PRIMARY KEY, name TEXT NOT NULL, kind TEXT NOT NULL,
                     base_url TEXT NOT NULL, api_key TEXT, created_at TEXT NOT NULL);
             CREATE TABLE sessions (id TEXT PRIMARY KEY, title TEXT NOT NULL, cwd TEXT NOT NULL,
                     provider_id TEXT NOT NULL, model TEXT NOT NULL, created_at TEXT NOT NULL,
                     updated_at TEXT NOT NULL, baseline_commit TEXT, archived INTEGER NOT NULL DEFAULT 0,
                     usage_in INTEGER NOT NULL DEFAULT 0, usage_out INTEGER NOT NULL DEFAULT 0);",
        )
        .unwrap();
    let pid = Uuid::new_v4().to_string();
    conn.execute(
            "INSERT INTO providers VALUES (?1,'p','mock','http://x/v1',NULL,'2026-01-01T00:00:00+00:00')",
            params![pid],
        )
        .unwrap();
    for (i, model) in ["m-a", "m-b", "m-a"].iter().enumerate() {
        conn.execute(
                "INSERT INTO sessions VALUES (?1,'t','.',?2,?3,'2026-01-01T00:00:00+00:00',?4,NULL,0,0,0)",
                params![
                    Uuid::new_v4().to_string(),
                    pid,
                    model,
                    format!("2026-02-0{i}T00:00:00+00:00")
                ],
            )
            .unwrap();
    }
    conn
}

#[test]
fn legacy_provider_splits_into_model_pairs() {
    let store = Store::from_conn_for_test(legacy_db());
    let providers = store.list_providers().unwrap();
    // The two distinct session models became two rows sharing the endpoint.
    let mut models: Vec<_> = providers.iter().map(|p| p.model.as_str()).collect();
    models.sort();
    assert_eq!(models, vec!["m-a", "m-b"]);
    assert!(providers.iter().all(|p| p.base_url == "http://x/v1"));
    // Exactly one default: the model of the most recently updated session (m-a).
    assert_eq!(providers.iter().filter(|p| p.is_default).count(), 1);
    assert!(providers.iter().any(|p| p.model == "m-a" && p.is_default));
}

#[test]
fn sessions_reattach_to_their_model_pair() {
    let store = Store::from_conn_for_test(legacy_db());
    let providers = store.list_providers().unwrap();
    assert_eq!(providers.len(), 2);
    for s in store.list_sessions().unwrap() {
        let p = store.get_provider(s.provider_id).unwrap().unwrap();
        assert_eq!(p.model, s.model, "session must point at its own model pair");
    }
}

/// The invariant the pair migration establishes and `agent` depends on: a
/// session's model IS its entry's. Editing the entry without re-pointing the
/// sessions on it left the composer's footer printing the old model — the one
/// that gets sent — beside a dropdown printing the new one, and the only way
/// back was to pick another entry and return.
#[test]
fn moving_a_model_entry_moves_the_sessions_on_it() {
    let store = Store::from_conn_for_test(legacy_db());
    let providers = store.list_providers().unwrap();
    let target = providers.iter().find(|p| p.model == "m-a").unwrap();
    let on_it: Vec<_> = store
        .list_sessions()
        .unwrap()
        .into_iter()
        .filter(|s| s.provider_id == target.id)
        .collect();
    assert!(!on_it.is_empty(), "the fixture has a session on that entry");

    // what saving the form does: the entry moves …
    let mut entry = store.get_provider(target.id).unwrap().unwrap();
    entry.model = "m-a-new".to_string();
    store.update_provider(&entry).unwrap();
    // … and the sessions on it follow, which is what was missing
    let moved = store.sync_sessions_model(target.id, "m-a-new").unwrap();
    assert_eq!(moved, on_it.len());
    for s in store.list_sessions().unwrap() {
        let p = store.get_provider(s.provider_id).unwrap().unwrap();
        assert_eq!(p.model, s.model, "session must point at its own model pair");
    }
}

/// A database from before the window lived on the model entry: the number is
/// still on each session row, one provider serves two models, and a session
/// whose probe answered nothing holds NULL.
fn legacy_window_db() -> Connection {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(
            "CREATE TABLE providers (id TEXT PRIMARY KEY, name TEXT NOT NULL, kind TEXT NOT NULL,
                     base_url TEXT NOT NULL, api_key TEXT, created_at TEXT NOT NULL);
             CREATE TABLE sessions (id TEXT PRIMARY KEY, title TEXT NOT NULL, cwd TEXT NOT NULL,
                     provider_id TEXT NOT NULL, model TEXT NOT NULL, created_at TEXT NOT NULL,
                     updated_at TEXT NOT NULL, baseline_commit TEXT, archived INTEGER NOT NULL DEFAULT 0,
                     usage_in INTEGER NOT NULL DEFAULT 0, usage_out INTEGER NOT NULL DEFAULT 0,
                     context_window INTEGER);",
        )
        .unwrap();
    let pid = Uuid::new_v4().to_string();
    conn.execute(
            "INSERT INTO providers VALUES (?1,'p','mock','http://x/v1',NULL,'2026-01-01T00:00:00+00:00')",
            params![pid],
        )
        .unwrap();
    // m-a: one session that never heard a window, one that knows 262144.
    // m-b: only a number under the believable floor - a server still booting.
    for (i, (model, win)) in [
        ("m-a", None),
        ("m-a", Some(262_144i64)),
        ("m-b", Some(1024)),
    ]
    .into_iter()
    .enumerate()
    {
        conn.execute(
                "INSERT INTO sessions VALUES (?1,'t','.',?2,?3,'2026-01-01T00:00:00+00:00',?4,NULL,0,0,0,?5)",
                params![
                    Uuid::new_v4().to_string(),
                    pid,
                    model,
                    format!("2026-02-0{i}T00:00:00+00:00"),
                    win
                ],
            )
            .unwrap();
    }
    conn
}

/// What the upgrade that moved the window has to keep: the number the sessions
/// already worked with lands on the entry of the SAME model, a number below
/// the believable floor seeds nothing, and the session's own copy - the one a
/// probe used to rewrite whenever a session was created - disappears.
#[test]
fn a_stored_session_window_moves_onto_its_own_model_entry() {
    let store = Store::from_conn_for_test(legacy_window_db());
    let providers = store.list_providers().unwrap();
    let win = |m: &str| {
        providers
            .iter()
            .find(|p| p.model == m)
            .unwrap()
            .context_window
    };
    assert_eq!(
        win("m-a"),
        262_144,
        "the window the sessions knew never reached the entry"
    );
    assert_eq!(
        win("m-b"),
        128_000,
        "a number below the believable floor was seeded as a window"
    );
    let conn = store.conn.lock().unwrap();
    let still_there: bool = conn
        .prepare("SELECT 1 FROM pragma_table_info('sessions') WHERE name='context_window'")
        .unwrap()
        .exists([])
        .unwrap();
    assert!(
        !still_there,
        "a session still carries a window nobody reads"
    );
}

/// Seeding belongs to the pass that ADDED the column and to no other: from
/// that day the number is the person's, and the stale belief of sessions old
/// as the upgrade must not spend it under their hand.
#[test]
fn a_second_start_does_not_reseed_a_window_somebody_set() {
    let conn = legacy_window_db();
    Store::setup(&conn).unwrap();
    conn.execute(
        "UPDATE providers SET context_window=65536 WHERE model='m-a'",
        [],
    )
    .unwrap();
    Store::setup(&conn).unwrap();
    let store = Store::from_conn_for_test(conn);
    let providers = store.list_providers().unwrap();
    assert_eq!(
        providers
            .iter()
            .find(|p| p.model == "m-a")
            .unwrap()
            .context_window,
        65_536,
        "a later start overwrote the window set in settings"
    );
}
/// The list is ordered by the session's own activity stamp — the moments that
/// mean something to the person (a message sent, a turn ended, a hold taken,
/// a question parked) — and nothing else moves it: the agent's chatter and a
/// compaction append rows all day without reordering the list under the hand.
#[test]
fn sessions_sort_by_the_activity_stamp_and_chatter_does_not_move_it() {
    let store = Store::open_in_memory().unwrap();
    let pid = Uuid::new_v4();
    store
        .add_provider(&Provider {
            context_window: 128_000,
            id: pid,
            name: "p".into(),
            base_url: "http://x/v1".into(),
            api_key: None,
            model: "m".into(),
            is_default: true,
            created_at: chrono::Utc::now(),
        })
        .unwrap();
    let day = |d: u32| {
        chrono::DateTime::parse_from_rfc3339(&format!("2026-03-{d:02}T00:00:00+00:00"))
            .unwrap()
            .with_timezone(&chrono::Utc)
    };
    let written = |sid: Uuid, role: Role, text: &str, when: chrono::DateTime<chrono::Utc>| {
        let mut m = Message::note(sid, role, text);
        m.created_at = when;
        m
    };

    let busy = Uuid::new_v4();
    let wrote = Uuid::new_v4();
    let fresh = Uuid::new_v4();
    store
        .create_session(&Session {
            created_at: day(1),
            updated_at: day(9),
            last_activity_at: day(4),
            ..sample_session(busy, pid)
        })
        .unwrap();
    store
        .create_session(&Session {
            created_at: day(1),
            updated_at: day(2),
            last_activity_at: day(9),
            ..sample_session(wrote, pid)
        })
        .unwrap();
    store
        .create_session(&Session {
            created_at: day(2),
            updated_at: day(2),
            last_activity_at: day(2),
            ..sample_session(fresh, pid)
        })
        .unwrap();

    // Chatter: rows of every kind at every hour of the story. The stamp is
    // not theirs to move.
    store
        .append_message(&written(busy, Role::User, "asked first", day(1)))
        .unwrap();
    store
        .append_message(&written(busy, Role::Assistant, "the agent worked", day(2)))
        .unwrap();
    // A fold is stored as a `user` row; it must not read as an activity.
    let mut fold = written(busy, Role::User, "summary of the old session", day(3));
    fold.is_compaction = true;
    store.append_message(&fold).unwrap();
    store
        .append_message(&written(wrote, Role::User, "asked last", day(4)))
        .unwrap();

    let order = |store: &Store| -> Vec<Uuid> {
        store
            .list_sessions()
            .unwrap()
            .iter()
            .map(|s| s.id)
            .collect()
    };
    assert_eq!(
        order(&store),
        vec![wrote, busy, fresh],
        "the stamp decides the order; rows written since do not move it"
    );

    // The stamp moves when a meaningful moment lands: `touch_activity` is
    // what the daemon calls at those moments.
    store.touch_activity(fresh).unwrap();
    assert_eq!(
        order(&store),
        vec![fresh, wrote, busy],
        "a stamped moment puts the session on top"
    );
}

#[test]
fn truncate_from_seq_drops_the_branch_and_message_lookup_works() {
    let store = Store::open_in_memory().unwrap();
    let sid = Uuid::new_v4();
    // sessions.provider_id is a FK: create the pair first
    let pid = Uuid::new_v4();
    store
        .add_provider(&Provider {
            context_window: 128_000,
            id: pid,
            name: "p".into(),
            base_url: "http://x/v1".into(),
            api_key: None,
            model: "m".into(),
            is_default: true,
            created_at: chrono::Utc::now(),
        })
        .unwrap();
    store.create_session(&sample_session(sid, pid)).unwrap();
    let u1 = rw_msg(sid, Role::User, "first");
    let a1 = rw_msg(sid, Role::Assistant, "answer");
    let u2 = rw_msg(sid, Role::User, "second");
    let a2 = rw_msg(sid, Role::Assistant, "answer2");
    for m in [&u1, &a1, &u2, &a2] {
        store.append_message(m).unwrap();
    }
    let got = store.message_by_id(u2.id).unwrap().expect("lookup by id");
    assert_eq!((got.seq, got.text().as_str()), (3, "second"));
    store.truncate_messages_from(sid, got.seq).unwrap();
    let rest: Vec<String> = store
        .list_messages(sid)
        .unwrap()
        .into_iter()
        .map(|m| m.text())
        .collect();
    assert_eq!(
        rest,
        vec!["first", "answer"],
        "the branch from the rewound message on is gone"
    );
    let edited = rw_msg(sid, Role::User, "second edited");
    store.append_message(&edited).unwrap();
    let seqs: Vec<i64> = store
        .list_messages(sid)
        .unwrap()
        .into_iter()
        .map(|m| m.seq)
        .collect();
    assert_eq!(seqs, vec![1, 2, 3]);
}

/// The windowed read is a faster path to the SAME rows, not a different
/// rule: what an older fold replaced stays in the table, and a fold whose
/// marker still sits inside the kept range is dropped exactly as
/// `compact::fold_window` always dropped it.
#[test]
fn reading_the_window_by_sql_leaves_the_window_unchanged() {
    let store = Store::open_in_memory().unwrap();
    let sid = Uuid::new_v4();
    let pid = Uuid::new_v4();
    store
        .add_provider(&Provider {
            context_window: 128_000,
            id: pid,
            name: "p".into(),
            base_url: "http://x/v1".into(),
            api_key: None,
            model: "m".into(),
            is_default: true,
            created_at: chrono::Utc::now(),
        })
        .unwrap();
    store.create_session(&sample_session(sid, pid)).unwrap();

    // Two turns, a fold that kept the second one, two more turns (one of
    // them a break note), and a SECOND fold reaching back far enough to see
    // the first marker inside its own range — the case a naive bound breaks.
    let mut old_fold = rw_msg(sid, Role::User, "fold one");
    old_fold.is_compaction = true;
    old_fold.first_kept_seq = Some(2);
    let mut note = rw_msg(sid, Role::Assistant, "a turn that broke");
    note.break_kind = BreakKind::Note;
    let mut new_fold = rw_msg(sid, Role::User, "fold two");
    new_fold.is_compaction = true;
    new_fold.first_kept_seq = Some(3);
    for m in [
        rw_msg(sid, Role::User, "one"),
        rw_msg(sid, Role::Assistant, "two"),
        old_fold,
        rw_msg(sid, Role::User, "three"),
        note,
        new_fold,
        rw_msg(sid, Role::User, "five"),
    ] {
        store.append_message(&m).unwrap();
    }

    let seqs = |v: Vec<Message>| v.into_iter().map(|m| m.seq).collect::<Vec<i64>>();
    let all = store.list_messages(sid).unwrap();
    let win = store.list_window_messages(sid).unwrap();
    assert_eq!(
        seqs(win.clone()),
        vec![3, 4, 5, 6, 7],
        "seq 1 and 2 are below the floor: the read is actually bounded"
    );
    assert_eq!(
        seqs(crate::compact::fold_window(all.clone())),
        seqs(crate::compact::fold_window(win.clone())),
        "the window SQL chose is the window fold_window would have kept"
    );
    assert_eq!(
        seqs(crate::compact::fold_window(win.clone())),
        vec![6, 4, 5, 7],
        "marker, kept turns, what came after — the old marker inside the \
             range dropped by the fold rule, as it always was"
    );
    assert_eq!(
        seqs(store.list_window_model_messages(sid).unwrap()),
        vec![3, 4, 6, 7],
        "the break note (seq 5) stays out of the model's view"
    );
    assert_eq!(all.len(), 7, "nothing was lost from the table itself");
}

#[test]
fn subagent_children_carry_their_type_and_the_call_that_made_them() {
    let store = Store::open_in_memory().unwrap();
    let pid = Uuid::new_v4();
    store
        .add_provider(&Provider {
            context_window: 128_000,
            id: pid,
            name: "p".into(),
            base_url: "http://x/v1".into(),
            api_key: None,
            model: "m".into(),
            is_default: true,
            created_at: chrono::Utc::now(),
        })
        .unwrap();
    let parent = Uuid::new_v4();
    store.create_session(&sample_session(parent, pid)).unwrap();
    let ordinary = Uuid::new_v4();
    store
        .create_session(&sample_session(ordinary, pid))
        .unwrap();
    // Two children of the parent, one of them from another call.
    let mut kids = Vec::new();
    for (i, agent) in ["scout", "worker"].iter().enumerate() {
        let kid = Uuid::new_v4();
        store.create_session(&sample_session(kid, pid)).unwrap();
        store
            .kv_set(kid, Store::KV_SUBAGENT_OF, &parent.to_string())
            .unwrap();
        store.kv_set(kid, crate::subagent::KV_AGENT, agent).unwrap();
        store
            .kv_set(kid, Store::KV_SUBAGENT_CALL, &format!("call-{i}"))
            .unwrap();
        kids.push(kid);
    }

    let found = store.subagent_children(parent).unwrap();
    let ids: Vec<Uuid> = found.iter().map(|(id, _, _)| *id).collect();
    assert_eq!(ids.len(), 2, "only the marked sessions: {found:?}");
    for kid in &kids {
        assert!(ids.contains(kid), "the child must answer: {kid}");
    }
    let mut agents: Vec<&str> = found.iter().map(|(_, a, _)| a.as_str()).collect();
    agents.sort();
    assert_eq!(agents, vec!["scout", "worker"]);
    let mut calls: Vec<&str> = found.iter().map(|(_, _, c)| c.as_str()).collect();
    calls.sort();
    assert_eq!(
        calls,
        vec!["call-0", "call-1"],
        "the call is what re-attaches a child to its tool block"
    );

    // A session nobody spawned has none, and the child stays invisible in
    // the sidebar while remaining readable by id.
    assert!(store.subagent_children(ordinary).unwrap().is_empty());
    assert!(
        !store
            .list_sessions()
            .unwrap()
            .iter()
            .any(|s| s.id == kids[0])
    );
    assert!(store.get_session(kids[0]).unwrap().is_some());
    // Deleting the spawner takes them with it (no FK here, see delete).
    store.delete_session(parent).unwrap();
    assert!(store.get_session(kids[0]).unwrap().is_none());
}

/// The Subagents panel reads its rows off disk, long after the roster of
/// the `task` call that made them is gone. So a row has to carry both how
/// far the child got and how it ended — and the count must be ANSWERS, not
/// rows: a break note rides the user role and a compaction summary is not
/// something the child said.
#[test]
fn the_roster_carries_type_progress_and_how_the_child_ended() {
    let store = Store::open_in_memory().unwrap();
    let pid = Uuid::new_v4();
    store
        .add_provider(&Provider {
            context_window: 128_000,
            id: pid,
            name: "p".into(),
            base_url: "http://x/v1".into(),
            api_key: None,
            model: "m".into(),
            is_default: true,
            created_at: chrono::Utc::now(),
        })
        .unwrap();
    let parent = Uuid::new_v4();
    store.create_session(&sample_session(parent, pid)).unwrap();
    let older = Uuid::new_v4();
    let younger = Uuid::new_v4();
    for (kid, days_ago) in [(older, 5), (younger, 1)] {
        let mut s = sample_session(kid, pid);
        s.created_at = chrono::Utc::now() - chrono::Duration::days(days_ago);
        store.create_session(&s).unwrap();
        store
            .kv_set(kid, Store::KV_SUBAGENT_OF, &parent.to_string())
            .unwrap();
        store
            .kv_set(kid, crate::subagent::KV_AGENT, "scout")
            .unwrap();
    }
    // The older child answered twice and spent tokens; the younger one was
    // cut off by its spawner with one answer in the transcript.
    store
        .append_message(&rw_msg(older, Role::Assistant, "one"))
        .unwrap();
    store
        .append_message(&rw_msg(older, Role::Assistant, "two"))
        .unwrap();
    let mut note = rw_msg(older, Role::User, "[harness note] something broke");
    note.break_kind = BreakKind::Note;
    store.append_message(&note).unwrap();
    store
        .add_usage(
            older,
            &Usage {
                input_tokens: 120,
                output_tokens: 7,
                cached_tokens: 0,
            },
        )
        .unwrap();
    store
        .append_message(&rw_msg(younger, Role::Assistant, "half an answer"))
        .unwrap();
    store
        .kv_set(younger, crate::subagent::KV_END, "timeout")
        .unwrap();
    // Somebody else's session must not turn up as this one's child.
    store
        .create_session(&sample_session(Uuid::new_v4(), pid))
        .unwrap();

    let rows = store.subagent_roster(parent).unwrap();
    assert_eq!(rows.len(), 2, "only the marked children: {rows:?}");
    assert_eq!(rows[0].id, older, "creation order, oldest first");
    assert_eq!(rows[0].turns, 2, "a break note is not an answer");
    assert_eq!(rows[0].usage.input_tokens, 120);
    assert_eq!(rows[0].agent, "scout");
    assert_eq!(rows[0].ended, None, "nothing was written about its end");
    assert_eq!(rows[1].id, younger);
    assert_eq!(rows[1].turns, 1);
    assert_eq!(
        rows[1].ended.as_deref(),
        Some("timeout"),
        "the end the spawner recorded is the row's state"
    );
}

/// A child stopped mid-work still has numbers on disk. This is what the
/// spawner reads so that its report says how far the child got, instead of
/// the zeros that once passed for "the child never started".
#[test]
fn progress_reads_the_transcript_a_stopped_child_left() {
    let store = Store::open_in_memory().unwrap();
    let pid = Uuid::new_v4();
    store
        .add_provider(&Provider {
            context_window: 128_000,
            id: pid,
            name: "p".into(),
            base_url: "http://x/v1".into(),
            api_key: None,
            model: "m".into(),
            is_default: true,
            created_at: chrono::Utc::now(),
        })
        .unwrap();
    let kid = Uuid::new_v4();
    store.create_session(&sample_session(kid, pid)).unwrap();
    store
        .append_message(&rw_msg(kid, Role::Assistant, "one"))
        .unwrap();
    store
        .append_message(&rw_msg(kid, Role::Assistant, "two"))
        .unwrap();
    store
        .append_message(&rw_msg(kid, Role::User, "the task"))
        .unwrap();
    store
        .add_usage(
            kid,
            &Usage {
                input_tokens: 900,
                output_tokens: 40,
                cached_tokens: 800,
            },
        )
        .unwrap();

    let (turns, usage) = store.session_progress(kid).unwrap();
    assert_eq!(turns, 2, "its own answers, not every row");
    assert_eq!((usage.input_tokens, usage.output_tokens), (900, 40));

    // A session that is not there answers "nothing" rather than failing:
    // the caller is describing a child it could not wait for, and that
    // description must not depend on the store agreeing.
    let (turns, usage) = store.session_progress(Uuid::new_v4()).unwrap();
    assert_eq!(turns, 0);
    assert_eq!(usage.input_tokens, 0);
}

fn rw_msg(sid: Uuid, role: Role, text: &str) -> Message {
    Message::note(sid, role, text)
}

fn sample_session(id: Uuid, provider_id: Uuid) -> Session {
    Session {
        id,
        title: "t".into(),
        cwd: ".".into(),
        provider_id,
        model: "m".into(),
        created_at: chrono::Utc::now(),
        updated_at: chrono::Utc::now(),
        last_activity_at: chrono::Utc::now(),
        baseline_commit: None,
        archived: false,
        total_usage: Usage::default(),
    }
}

/// The cache instrument has to survive the row: `cached_tokens` is the only
/// number that tells "the model is slow" apart from "we broke the prefix
/// cache", and a session's history is read off disk every turn. A row from
/// before the column reads 0 — which means "the server did not report it",
/// never "nothing was cached" (see `Usage::cached_tokens`).
#[test]
fn cached_tokens_survive_the_rows() {
    let store = Store::open_in_memory().unwrap();
    let pid = Uuid::new_v4();
    store
        .add_provider(&Provider {
            context_window: 128_000,
            id: pid,
            name: "p".into(),
            base_url: "http://x/v1".into(),
            api_key: None,
            model: "m".into(),
            is_default: true,
            created_at: chrono::Utc::now(),
        })
        .unwrap();
    let sid = Uuid::new_v4();
    store.create_session(&sample_session(sid, pid)).unwrap();

    let msg = Message {
        id: Uuid::new_v4(),
        session_id: sid,
        role: Role::Assistant,
        blocks: vec![ContentBlock::Text {
            text: "answer".into(),
        }],
        tool_call_id: None,
        created_at: chrono::Utc::now(),
        usage: Some(Usage {
            input_tokens: 100,
            output_tokens: 5,
            cached_tokens: 88,
        }),
        is_compaction: false,
        steering: false,
        truncated: false,
        seq: 0,
        first_kept_seq: None,
        break_kind: BreakKind::None,
    };
    store.append_message(&msg).unwrap();
    let from_list = store.list_messages(sid).unwrap().remove(0);
    let by_id = store.message_by_id(msg.id).unwrap().unwrap();
    for read in [from_list, by_id] {
        let u = read.usage.expect("the usage row must come back");
        assert_eq!(
            (u.input_tokens, u.output_tokens, u.cached_tokens),
            (100, 5, 88),
            "{u:?}"
        );
    }

    // A row written before this column existed (NULL) must read as "no
    // number reported", not as an error and not as a lie about caching.
    let legacy = Message {
        id: Uuid::new_v4(),
        ..msg.clone()
    };
    store.append_message(&legacy).unwrap();
    store
        .conn
        .lock()
        .unwrap()
        .execute(
            "UPDATE messages SET usage_cached = NULL WHERE id = ?1",
            params![legacy.id.to_string()],
        )
        .unwrap();
    let back = store.message_by_id(legacy.id).unwrap().unwrap();
    assert_eq!(
        back.usage.expect("usage").cached_tokens,
        0,
        "NULL reads as 0"
    );
}

#[test]
fn search_session_ids_matches_message_text() {
    let store = Store::open_in_memory().unwrap();
    let pid = Uuid::new_v4();
    let s1 = Uuid::new_v4();
    let s2 = Uuid::new_v4();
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
    store.create_session(&sample_session(s1, pid)).unwrap();
    store.create_session(&sample_session(s2, pid)).unwrap();
    let mk = |sid: Uuid, seq: i64, text: &str| Message {
        id: Uuid::new_v4(),
        session_id: sid,
        role: Role::User,
        blocks: vec![ContentBlock::Text { text: text.into() }],
        tool_call_id: None,
        created_at: chrono::Utc::now(),
        usage: None,
        is_compaction: false,
        steering: false,
        truncated: false,
        seq,
        first_kept_seq: None,
        break_kind: BreakKind::None,
    };
    store
        .append_message(&mk(s1, 0, "Рефакторинг модуля dispatch"))
        .unwrap();
    store
        .append_message(&mk(s2, 0, "plain english only"))
        .unwrap();

    // case-insensitive across scripts (SQLite LIKE would miss Cyrillic)
    assert_eq!(
        store.search_session_ids("РЕФАКТОРИНГ", 10).unwrap(),
        vec![s1]
    );
    assert_eq!(store.search_session_ids("english", 10).unwrap(), vec![s2]);
    assert_eq!(
        store.search_session_ids("", 10).unwrap(),
        Vec::<Uuid>::new()
    );
    assert_eq!(
        store.search_session_ids("nothing", 10).unwrap(),
        Vec::<Uuid>::new()
    );
}

/// A row whose cwd mixes the two separator styles reads back as one path:
/// the worktree paths written before `normalize_separators` existed are
/// already in the database, and the sessions panel shows this column all day.
#[test]
fn a_sessions_cwd_reads_back_in_one_separator_style() {
    let store = Store::open_in_memory().unwrap();
    let pid = uuid::Uuid::new_v4();
    let id = uuid::Uuid::new_v4();
    store
        .add_provider(&Provider {
            context_window: 128_000,
            id: pid,
            name: "p".into(),
            base_url: "http://x/v1".into(),
            api_key: None,
            model: "m".into(),
            is_default: true,
            created_at: chrono::Utc::now(),
        })
        .unwrap();
    store.create_session(&sample_session(id, pid)).unwrap();
    {
        let conn = store.conn.lock().unwrap();
        conn.execute(
            "UPDATE sessions SET cwd=?2 WHERE id=?1",
            params![
                id.to_string(),
                if cfg!(windows) {
                    "C:/Users/dev\\myharness-worktree-fix"
                } else {
                    "/home/dev//myharness//worktree-fix"
                }
            ],
        )
        .unwrap();
    }
    let got = store.get_session(id).unwrap().unwrap();
    if cfg!(windows) {
        // The platform separator is `\`; a `/` left anywhere means the row
        // still reads as two paths glued together.
        assert_eq!(
            got.cwd.chars().filter(|c| *c == '/').count(),
            0,
            "no second separator style survives the read: {}",
            got.cwd
        );
    } else {
        assert_eq!(
            got.cwd, "/home/dev/myharness/worktree-fix",
            "repeated separators collapse too"
        );
    }
    assert!(
        got.cwd.ends_with("worktree-fix"),
        "and still the same directory: {}",
        got.cwd
    );
}

/// A turn saves usage from a session it read before it started. That save
/// must not decide anything else about the session: a model entry switched
/// or a title renamed mid-turn used to be overwritten by the clone at the
/// next assistant step, so the change vanished a few seconds after it was
/// made and nothing said why.
#[test]
fn a_running_turns_usage_save_keeps_what_the_session_moved_to() {
    let store = Store::open_in_memory().unwrap();
    let first = uuid::Uuid::new_v4();
    let id = uuid::Uuid::new_v4();
    store
        .add_provider(&Provider {
            context_window: 128_000,
            id: first,
            name: "first".into(),
            base_url: "http://x/v1".into(),
            api_key: None,
            model: "m".into(),
            is_default: true,
            created_at: chrono::Utc::now(),
        })
        .unwrap();
    store.create_session(&sample_session(id, first)).unwrap();
    // What the turn holds: the row as it looked when the turn began.
    let turn_copy = store.get_session(id).unwrap().unwrap();
    // Meanwhile the author switches the model entry and renames the session.
    let second = uuid::Uuid::new_v4();
    store
        .add_provider(&Provider {
            context_window: 128_000,
            id: second,
            name: "second".into(),
            base_url: "http://y/v1".into(),
            api_key: None,
            model: "m2".into(),
            is_default: false,
            created_at: chrono::Utc::now(),
        })
        .unwrap();
    let mut now = store.get_session(id).unwrap().unwrap();
    now.provider_id = second;
    now.model = "m2".into();
    now.title = "renamed mid-turn".into();
    store.update_session(&now).unwrap();
    // The turn adds its step's usage, and only that.
    let mut used = turn_copy.clone();
    used.total_usage.input_tokens = 100;
    used.total_usage.output_tokens = 7;
    used.total_usage.cached_tokens = 3;
    store.add_usage(id, &used.total_usage).unwrap();
    let got = store.get_session(id).unwrap().unwrap();
    assert_eq!(
        got.total_usage.input_tokens, 100,
        "the usage total still lands"
    );
    assert_eq!(got.total_usage.cached_tokens, 3);
    assert_eq!(
        got.provider_id, second,
        "the model entry the session moved to survives"
    );
    assert_eq!(got.model, "m2", "the same name that went with it");
    assert_eq!(
        got.title, "renamed mid-turn",
        "and so does a rename the turn never knew about"
    );
}

#[test]
fn update_session_persists_all_mutable_fields() {
    let store = Store::open_in_memory().unwrap();
    let provider_id = Uuid::new_v4();
    store
        .add_provider(&Provider {
            id: provider_id,
            name: "p".into(),
            base_url: "http://x/v1".into(),
            api_key: None,
            model: "m".into(),
            context_window: 128_000,
            is_default: true,
            created_at: chrono::Utc::now(),
        })
        .unwrap();
    let id = Uuid::new_v4();
    store
        .create_session(&sample_session(id, provider_id))
        .unwrap();

    let mut s = store.get_session(id).unwrap().unwrap();
    s.title = "renamed".into();
    s.archived = true;
    s.total_usage = Usage {
        input_tokens: 11,
        output_tokens: 22,
        cached_tokens: 33,
    };
    store.update_session(&s).unwrap();

    let got = store.get_session(id).unwrap().unwrap();
    assert_eq!(got.title, "renamed");
    assert!(got.archived);
    assert_eq!(got.total_usage.input_tokens, 11);
    assert_eq!(got.total_usage.output_tokens, 22);
    assert_eq!(
        got.total_usage.cached_tokens, 33,
        "the cache total is the fix's instrument"
    );

    // A model entry IS an (endpoint, model) pair, so moving a session to
    // another entry moves it to another server. The UPDATE used to omit
    // provider_id: the name changed, the request went to the old endpoint,
    // and switching models in the dropdown did nothing at all.
    let other = uuid::Uuid::new_v4();
    store
        .add_provider(&Provider {
            id: other,
            name: "second".into(),
            base_url: "http://y/v1".into(),
            api_key: None,
            model: "m2".into(),
            context_window: 128_000,
            is_default: false,
            created_at: chrono::Utc::now(),
        })
        .unwrap();
    let mut moved = got.clone();
    moved.provider_id = other;
    moved.model = "m2".into();
    store.update_session(&moved).unwrap();
    let back = store.get_session(id).unwrap().unwrap();
    assert_eq!(back.provider_id, other, "the entry the session points at");
    assert_eq!(back.model, "m2", "and the model name that goes with it");
}

/// The window of a model used to be a column on the session, and this test
/// was that column's guard ("context_window was silently dropped by the
/// UPDATE"). It moved with the value: an entry is edited through
/// `update_provider`, and a field the UPDATE forgets is a number the person
/// typed in settings and watched disappear at the next start.
#[test]
fn a_models_window_survives_the_settings_write_and_reaches_every_session() {
    let store = Store::open_in_memory().unwrap();
    let pair = Provider {
        id: Uuid::new_v4(),
        name: "p".into(),
        base_url: "http://x/v1".into(),
        api_key: None,
        model: "m".into(),
        context_window: 128_000,
        is_default: true,
        created_at: chrono::Utc::now(),
    };
    store.add_provider(&pair).unwrap();
    assert_eq!(
        store.get_provider(pair.id).unwrap().unwrap().context_window,
        128_000,
        "an entry keeps the number it was created with"
    );

    let mut edited = store.get_provider(pair.id).unwrap().unwrap();
    edited.context_window = 262_144;
    edited.name = "renamed entry".into();
    store.update_provider(&edited).unwrap();
    let got = store.get_provider(pair.id).unwrap().unwrap();
    assert_eq!(
        got.context_window, 262_144,
        "the number typed in settings is what reads back"
    );
    assert_eq!(got.name, "renamed entry");

    // A session measures against its entry, and follows it.
    let id = Uuid::new_v4();
    store.create_session(&sample_session(id, pair.id)).unwrap();
    let sess = || store.get_session(id).unwrap().unwrap();
    assert_eq!(
        store.model_context_window(&sess()),
        Some(262_144),
        "read through the entry the session names, not stored on the session"
    );

    let mut lowered = got.clone();
    lowered.context_window = 32_768;
    store.update_provider(&lowered).unwrap();
    assert_eq!(
        store.model_context_window(&sess()),
        Some(32_768),
        "one edit moves every session on the model: no re-open, no restart"
    );
}

/// The move behind "move this session into a worktree" has to reach the row.
/// It went through `update_session`, which never carried `cwd`, so the toast,
/// the reopened session and the sidebar all spoke from the in-memory copy: the
/// move looked saved, and after a restart the session named the old checkout
/// again with the worktree and its branch already made. The second half is why
/// the write stays narrow — a session read before a turn must not be able to
/// write the directory back from that stale clone.
#[test]
fn a_moved_session_remembers_its_new_directory() {
    let store = Store::open_in_memory().unwrap();
    let pid = Uuid::new_v4();
    store
        .add_provider(&Provider {
            context_window: 128_000,
            id: pid,
            name: "p".into(),
            base_url: "http://x/v1".into(),
            api_key: None,
            model: "m".into(),
            is_default: true,
            created_at: chrono::Utc::now(),
        })
        .unwrap();
    let id = Uuid::new_v4();
    store.create_session(&sample_session(id, pid)).unwrap();
    // What `get_session` hands back has been through `normalize_separators`,
    // so the compares below are between paths, not strings: the same directory
    // reads with backslashes here, and text compares would have failed on the
    // separator instead of on the fact under test.
    let row_cwd = || std::path::PathBuf::from(store.get_session(id).unwrap().unwrap().cwd);
    let before = row_cwd();

    store.set_session_cwd(id, "/elsewhere/worktree").unwrap();
    assert_eq!(
        row_cwd(),
        std::path::Path::new("/elsewhere/worktree"),
        "the row moves, not only the object the click was holding"
    );

    // A save of something else, from a clone taken before the move, must not
    // put the session back: that is the class of bug `updated_at` and usage
    // were taken out of `update_session` for.
    let mut stale = store.get_session(id).unwrap().unwrap();
    store.set_session_cwd(id, "/third/place").unwrap();
    stale.title = "renamed while the move happened".into();
    store.update_session(&stale).unwrap();
    let after = store.get_session(id).unwrap().unwrap();
    assert_eq!(
        row_cwd(),
        std::path::Path::new("/third/place"),
        "a rename cannot move the session back"
    );
    assert_eq!(
        after.title, "renamed while the move happened",
        "and still saves what it was asked to"
    );
    assert_ne!(
        before,
        row_cwd(),
        "and the directory the session started in is gone"
    );
}

/// A break note is written for the person reading the window and for the
/// Retry button, not for the model: every later turn of a long session used
/// to pay tokens for an accident that had already happened and been read.
#[test]
fn break_notes_stay_in_the_chat_and_leave_the_prompt() {
    let store = Store::open_in_memory().unwrap();
    let pid = Uuid::new_v4();
    store
        .add_provider(&Provider {
            context_window: 128_000,
            id: pid,
            name: "p".into(),
            base_url: "http://x/v1".into(),
            api_key: None,
            model: "m".into(),
            is_default: true,
            created_at: chrono::Utc::now(),
        })
        .unwrap();
    let sid = Uuid::new_v4();
    store.create_session(&sample_session(sid, pid)).unwrap();

    store
        .append_message(&rw_msg(sid, Role::User, "do the thing"))
        .unwrap();
    store
        .append_message(&rw_msg(sid, Role::Assistant, "half an answer"))
        .unwrap();
    let mut note = rw_msg(
        sid,
        Role::User,
        "[harness note] The turn stopped here: boom",
    );
    note.break_kind = BreakKind::Note;
    store.append_message(&note).unwrap();

    let chat: Vec<String> = store
        .list_messages(sid)
        .unwrap()
        .iter()
        .map(|m| m.text())
        .collect();
    assert_eq!(chat.len(), 3, "the chat shows every row, note included");
    assert!(
        chat[2].contains("[harness note]"),
        "the note is there to read"
    );
    let prompt: Vec<String> = store
        .list_model_messages(sid)
        .unwrap()
        .iter()
        .map(|m| m.text())
        .collect();
    assert_eq!(
        prompt,
        vec!["do the thing", "half an answer"],
        "the model never sees it"
    );

    // An interrupted ANSWER is the other case: it IS what the model said,
    // and the next request continues from it.
    let mut cut = rw_msg(sid, Role::Assistant, "a sentence it never finished");
    cut.break_kind = BreakKind::Interrupted;
    store.append_message(&cut).unwrap();
    let prompt: Vec<String> = store
        .list_model_messages(sid)
        .unwrap()
        .iter()
        .map(|m| m.text())
        .collect();
    assert!(
        prompt.last().unwrap().contains("never finished"),
        "an interrupted answer stays in the prompt: {prompt:?}"
    );

    // `tail_broken` is what the composer's Retry asks.
    assert!(
        store.tail_broken(sid).unwrap(),
        "an interrupted answer is not finished"
    );
    store
        .append_message(&rw_msg(sid, Role::Assistant, "the real answer"))
        .unwrap();
    assert!(
        !store.tail_broken(sid).unwrap(),
        "a finished answer needs no retry"
    );

    // A tool result nobody answered is the shape a turn that died between
    // the tool and the next call leaves - and after a restart there is no
    // live event left to say so.
    let mut tool = rw_msg(sid, Role::Tool, "output");
    tool.tool_call_id = Some("c1".into());
    store.append_message(&tool).unwrap();
    assert!(
        store.tail_broken(sid).unwrap(),
        "an unanswered tool result reads as unfinished"
    );

    // Folding the history afterwards must not hide that fact.
    let mut marker = rw_msg(sid, Role::User, "[Context compaction — 5 summarized]");
    marker.is_compaction = true;
    store.append_message(&marker).unwrap();
    assert!(
        store.tail_broken(sid).unwrap(),
        "a fold after a break must not hide it"
    );
}

/// The proxy setting round-trips through the three `settings` rows, and a
/// fresh store answers "direct": the same default `ProxyConfig::default()`
/// gives, so nothing downstream has to ask whether a proxy was configured.
#[test]
fn proxy_config_round_trips_and_defaults_to_direct() {
    let store = Store::open_in_memory().unwrap();
    assert_eq!(store.proxy_config(), ProxyConfig::default());
    let cfg = ProxyConfig {
        enabled: true,
        host: " 127.0.0.1 ".into(),
        port: 2080,
    };
    store.set_proxy_config(&cfg).unwrap();
    // the host comes back trimmed: the URL is built from the stored value
    assert_eq!(
        store.proxy_config(),
        ProxyConfig {
            enabled: true,
            host: "127.0.0.1".into(),
            port: 2080
        }
    );
    assert_eq!(
        store.proxy_config().proxy_url().as_deref(),
        Some("http://127.0.0.1:2080")
    );
    // a mangled port row reads as 0 — and port 0 means direct, so the app
    // keeps talking instead of failing every request on a bad row
    store.set_setting("proxy_port", "oops").unwrap();
    let broken = store.proxy_config();
    assert_eq!(broken.port, 0);
    assert_eq!(broken.proxy_url(), None);
}
