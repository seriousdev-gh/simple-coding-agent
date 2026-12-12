//! Running one child: its session, its prompt, its restricted registry, its turn.
//!
//! A child is an ordinary session in the same store — visible in `daemon.db`,
//! reopenable, resumable — marked by one kv row so the list can hide it. The
//! registry it runs with is the PARENT'S minus `task`: that single subtraction is
//! the whole depth guard, so a child cannot build a grandchild even if its model
//! asks, and `depth_of` bounds the line of descent the marker describes.
//!
//! A failed child is not retried here. The report is the retry: the spawner reads
//! what the child said and decides, with the person's task still in its own
//! context, whether to send another.

use super::report::{brief, tokens};
use super::*;

/// Tools a child never gets, whatever its definition asks for. `ask` would park
/// on a question no person is watching; `task` would break depth 1; `jobs` would
/// let a child detach work whose result has nowhere to go — a notice is read by
/// whoever started the job, and a child reports to its spawner and then closes,
/// so it is never around to read one.
const CHILD_DENIED: &[&str] = &["ask", "task", "jobs"];

// ---------------------------------------------------------------------------
// The child's prompt and toolset
// ---------------------------------------------------------------------------

/// A child's system prompt. Deliberately NOT [`prompt::build_system_prompt`]:
/// a child has no user to ask, no work list of its own to keep honest, and its
/// parent's conversation to carry. What it does keep is the project's
/// `AGENTS.md` — standing rules like how to build and verify are exactly what
/// an unattended worker needs, and oh-my-pi's choice to withhold them does not
/// transfer to a harness whose rules file is short. Global memory and the
/// skill list are left out: they cost a few thousand tokens per child, and the
/// assignment text is where the caller puts what matters.
pub fn child_prompt(def: &AgentDef, cwd: &str, session_id: Uuid, context: Option<&str>) -> String {
    let mut p = String::new();
    p.push_str(
        "You are a SUBAGENT of Simple Coding Agent: one worker given one delegated assignment \
         by another agent. Nobody is reading along as you work, and the spawner reads ONLY \
         your final message, so that message has to carry the whole result.\n\n",
    );
    if let Some(ctx) = context {
        p.push_str("# Shared context from the spawner\n");
        p.push_str(ctx);
        p.push_str("\n\n");
    }
    p.push_str("# Your role\n");
    p.push_str(def.body.trim());
    p.push_str("\n\n");
    p.push_str(
        "# Working rules\n\
         - Take actions with tools; do not describe what you would do.\n\
         - Your final message is the deliverable, read by an agent, not a person: lead with \
         the answer, cite what you found or changed as `path:line`, say how you verified it, \
         and what you assumed. No tool transcripts, no filler.\n\
         - You cannot ask a human — there is nobody to answer. State the assumption instead.\n\
         - You cannot spawn subagents. Do the work yourself.\n\
         - Nothing here is verified until you run it: a claim about a test or a build needs \
         the command that proves it.\n\n",
    );
    p.push_str("# Environment\n");
    p.push_str(&format!("- Working directory: {cwd}\n"));
    p.push_str(&format!("- Session id: {session_id}\n"));
    p.push_str(&format!(
        "- Host: {} ({})\n",
        std::env::consts::OS,
        std::env::consts::ARCH
    ));
    p.push_str(&format!(
        "- Date: {}\n\n",
        chrono::Local::now().date_naive()
    ));
    if let Some(rules) = agents_md::prompt_block(Path::new(cwd)) {
        p.push_str(&rules);
        p.push('\n');
    }
    p
}

/// The child's registry: its definition's toolset, in the session's edit mode,
/// with its own hashline state and never `ask`/`task` (the loop refuses those
/// by registry membership, so a hallucinated call cannot park or nest).
/// The child's toolset. `ask` and `task` come out of it whatever the
/// definition lists: a child that could ask would park on a question no
/// person is watching (its session is not in the sidebar, so nobody sees the
/// card), and a child that could spawn would break depth 1. The loop checks
/// the same two names, but a check that reads the registry is only as good as
/// the registry — this is where the guarantee is actually made.
pub(super) fn child_registry(parent: &Registry, def: &AgentDef) -> Registry {
    let keep: Vec<&str> = match &def.tools {
        Some(list) => list
            .iter()
            .map(String::as_str)
            .filter(|t| !CHILD_DENIED.contains(t))
            .collect(),
        None => WORKER_TOOLS.to_vec(),
    };
    Registry::child_set(parent.edit_state().hashline_on(), &keep)
}

// ---------------------------------------------------------------------------
// Spawn / run / report
// ---------------------------------------------------------------------------

/// What the loop hands the spawner: the turn's own machinery, borrowed.
pub struct TaskCallEnv<'a> {
    pub deps: &'a Arc<AgentDeps>,
    pub client: &'a Arc<ProviderClient>,
    pub events: &'a mpsc::UnboundedSender<BusEvent>,
    pub cancel: &'a CancellationToken,
    /// The hold the children park on: cloned into every child's turn, so one
    /// gesture freezes the whole tree (see `agent::PauseGate`).
    pub gate: &'a PauseGate,
    pub parent: &'a Session,
    pub args: &'a Value,
    /// The tool-call id this call answers: the roster rows in the UI hang off
    /// it, so a chat with two `task` blocks keeps the two rosters apart.
    pub call_id: &'a str,
}

/// How one child ended. `status` is what the UI roster shows; `note` is the
/// reason, for the report the model reads.
pub(super) struct ChildOutcome {
    pub(super) agent: String,
    pub(super) session_id: Uuid,
    pub(super) status: &'static str,
    pub(super) text: String,
    pub(super) usage: Usage,
    pub(super) iterations: usize,
    pub(super) note: String,
}

fn setting_usize(store: &Store, key: &str, default: usize) -> usize {
    store
        .setting(key)
        .ok()
        .flatten()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(default)
}

fn setting_u64(store: &Store, key: &str, default: u64) -> u64 {
    store
        .setting(key)
        .ok()
        .flatten()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(default)
}

/// The depth of one session: 0 for a session the person talks to, N for a
/// child of a child.
pub fn depth_of(store: &Store, session_id: Uuid) -> u32 {
    store
        .kv_get(session_id, KV_DEPTH)
        .ok()
        .flatten()
        .and_then(|v| v.trim().parse::<u32>().ok())
        .unwrap_or(0)
}

/// Create the child's session row and its lineage keys. It inherits the
/// parent's provider, model, cwd and baseline: v1 has no per-agent model
/// routing, and a child that edits a different checkout than the one the
/// review panel shows would be worse than useless.
fn make_child_session(
    store: &Store,
    parent: &Session,
    def: &AgentDef,
    spawn: &Spawn,
    depth: u32,
    // Which `task` call is spawning (a `//` comment — rustc forbids doc
    // comments on parameters): stored on the child so the parent's chat can put
    // the child back on the tool block that made it, after a reload.
    call_id: &str,
) -> anyhow::Result<Session> {
    let now = chrono::Utc::now();
    let s = Session {
        id: Uuid::new_v4(),
        title: format!("{}: {}", def.name, brief(&spawn.task, 60)),
        cwd: parent.cwd.clone(),
        provider_id: parent.provider_id,
        model: parent.model.clone(),
        created_at: now,
        updated_at: now,
        last_activity_at: now,
        baseline_commit: parent.baseline_commit.clone(),
        archived: false,
        total_usage: Usage::default(),
        // No window to inherit: the child runs on the parent's model entry, and
        // that entry is where the window is read from.
    };
    store.create_session(&s)?;
    store.kv_set(s.id, Store::KV_SUBAGENT_OF, &parent.id.to_string())?;
    store.kv_set(s.id, KV_AGENT, &def.name)?;
    store.kv_set(s.id, KV_DEPTH, &(depth + 1).to_string())?;
    store.kv_set(s.id, Store::KV_SUBAGENT_CALL, call_id)?;
    Ok(s)
}

/// Drive one child to its report. Everything it needs is owned, so this runs
/// as its own task; the parent's cancellation token is the child's too.
#[allow(clippy::too_many_arguments)]
async fn child_job(
    sem: Arc<Semaphore>,
    agent: String,
    deps: Arc<AgentDeps>,
    client: Arc<ProviderClient>,
    events: mpsc::UnboundedSender<BusEvent>,
    cancel: CancellationToken,
    gate: PauseGate,
    parent_id: Uuid,
    call_id: String,
    child: Session,
    prompt: String,
    task: String,
    timeout: Duration,
) -> ChildOutcome {
    let _permit = match sem.acquire_owned().await {
        Ok(p) => p,
        Err(_) => {
            // The same record the finished paths leave: a child that never got
            // to start is still a child the panel has to account for.
            let _ = deps.store.kv_set(child.id, KV_END, "error");
            return ChildOutcome {
                agent,
                session_id: child.id,
                status: "error",
                text: String::new(),
                usage: Usage::default(),
                iterations: 0,
                note: "the spawn semaphore closed".to_string(),
            };
        }
    };
    if cancel.is_cancelled() {
        let _ = deps.store.kv_set(child.id, KV_END, "cancelled");
        return ChildOutcome {
            agent,
            session_id: child.id,
            status: "cancelled",
            text: String::new(),
            usage: Usage::default(),
            iterations: 0,
            note: "cancelled before it started".to_string(),
        };
    }
    // Kept next to the run rather than moved into it: when the deadline drops
    // the future there is no `RunOutcome` to take numbers from, and the only
    // place they exist is the child's own rows on disk.
    let store = deps.store.clone();
    // Taken before `deps` moves into the turn: this is how a turn reaches the
    // process's list of children at work (`Daemon::is_running` asks it, and a
    // child holds no `running` slot of its own — see `ChildRuns`).
    let child_runs = deps.child_runs.clone();
    let env = TurnEnv {
        deps,
        client,
        events: events.clone(),
        cancel: cancel.clone(),
        queue: Default::default(),
        asks: Default::default(),
        gate,
    };
    let child_id = child.id;
    let blocks = vec![ContentBlock::Text { text: task }];
    // Through `child_turn`, not the loop function itself: that signature is
    // where the `Send` bound this recursion cannot derive by itself is stated.
    let run = agent::child_turn(env, child, prompt, blocks, Uuid::new_v4());
    // One construction of the outcome, so no arm can forget a field: how the
    // child ended, and the one line the roster and the report both quote.
    //
    // A stopped child is not a silent one. Both unfinished arms go and read
    // what the transcript actually holds, because reporting zeros there once
    // read as "the child never reached its first model call"
    // when what had happened was the opposite — 74 answers and ~1M tokens in,
    // cut off by this deadline — and the zeros sent the looking in the wrong
    // direction for a whole session.
    // The child's running slot is claimed for exactly the span of its turn and
    // released by the closing brace of this statement — strictly before the
    // `SubagentProgress` below leaves this function, which is the moment a window
    // re-reads `is_running`. Held any longer and the panel would be handed a
    // child it has just been told ended, still marked as working.
    let ran = {
        let _working = child_runs.begin(child_id, &events);
        tokio::time::timeout(timeout, run).await
    };
    let (status, note, text, usage, iterations) = match ran {
        Err(_) => {
            let (turns, spent) = store.session_progress(child_id).unwrap_or_default();
            (
                "timeout",
                format!(
                    "cut off at its {}s deadline; the transcript it left holds {turns} \
                     answer(s) and {}",
                    timeout.as_secs(),
                    tokens(&spent)
                ),
                String::new(),
                spent,
                turns,
            )
        }
        Ok(Err(e)) => {
            let (turns, spent) = store.session_progress(child_id).unwrap_or_default();
            (
                "error",
                format!("{e:#} ({} answer(s) in its transcript)", turns),
                String::new(),
                spent,
                turns,
            )
        }
        Ok(Ok(RunOutcome {
            text,
            usage,
            capped,
            iterations,
        })) => {
            let note = if capped {
                format!("its budget of {iterations} iterations ran out before it answered")
            } else {
                tokens(&usage)
            };
            (
                if capped { "capped" } else { "ok" },
                note,
                text,
                usage,
                iterations,
            )
        }
    };
    let detail = if status == "ok" {
        format!("{iterations} iterations, {}", tokens(&usage))
    } else {
        note.clone()
    };
    // Written on the CHILD before the event goes out: the event only reaches a
    // window that is open right now, and this is what the Subagents panel reads
    // a week later, when nothing else remembers how a child ended.
    let _ = store.kv_set(child_id, KV_END, status);
    // Two ids matter here: the event rides the PARENT's session (that is the
    // chat whose tool block holds the roster) and names the CHILD, whose own
    // events carry the transcript the roster row links to.
    agent::emit(
        &events,
        parent_id,
        AgentEvent::SubagentProgress {
            call_id: call_id.clone(),
            child: child_id,
            agent: agent.clone(),
            status: status.to_string(),
            detail,
        },
    );
    ChildOutcome {
        agent,
        session_id: child_id,
        status,
        text,
        usage,
        iterations,
        note,
    }
}

/// Run one `task` call: parse, resolve agent types, create one session per
/// item, run them concurrently under the semaphore, and render the report the
/// spawner reads. Returns the loop's tool-result tuple.
pub async fn run_task_call(env: TaskCallEnv<'_>) -> (String, bool, bool, Vec<(String, String)>) {
    let TaskCallEnv {
        deps,
        client,
        events,
        cancel,
        gate,
        parent,
        args,
        call_id,
    } = env;
    let store = deps.store.clone();
    let spawns = match parse_spawns(args) {
        Ok(s) => s,
        Err(e) => return (e, false, false, Vec::new()),
    };
    let depth = depth_of(&store, parent.id);
    if depth >= MAX_DEPTH {
        return (SPAWN_DENIED.to_string(), false, false, Vec::new());
    }
    let defs = discover_agents(Path::new(&parent.cwd));
    let mut jobs: Vec<(&AgentDef, &Spawn)> = Vec::with_capacity(spawns.len());
    for sp in &spawns {
        let Some(def) = defs.iter().find(|d| d.name == sp.agent) else {
            let known = defs
                .iter()
                .map(|d| format!("{} ({})", d.name, d.scope))
                .collect::<Vec<_>>()
                .join(", ");
            return (
                format!(
                    "unknown agent `{}` for this task; available: {known}",
                    sp.agent
                ),
                false,
                false,
                Vec::new(),
            );
        };
        jobs.push((def, sp));
    }
    let concurrency = setting_usize(&store, S_CONCURRENCY, DEFAULT_CONCURRENCY).clamp(1, MAX_BATCH);
    let max_turns = setting_usize(&store, S_MAX_TURNS, DEFAULT_MAX_TURNS).max(1);
    let timeout = Duration::from_secs(setting_u64(&store, S_TIMEOUT, DEFAULT_TIMEOUT_SECS));
    let context = shared_context(args);

    let sem = Arc::new(Semaphore::new(concurrency));
    // `background: true` starts the same batch and answers with job ids instead
    // of reports. Every row is reserved BEFORE the first child session exists: a
    // child running with no row is a child nobody can list, wait for or stop, and
    // a refusal landing halfway through a batch would leave the first children
    // working while the model was told the call had failed.
    let background = tools::arg_bool(args, "background", false);
    let mut rows: Vec<(String, CancellationToken)> = Vec::new();
    if background {
        for (def, sp) in &jobs {
            match deps.jobs.start_session(
                parent.id,
                &format!("agent {}: {}", def.name, brief(&sp.task, 60)),
            ) {
                Ok(pair) => rows.push(pair),
                Err(e) => {
                    for (id, _) in &rows {
                        deps.jobs.abandon(id);
                    }
                    return (
                        format!("{e} — nothing was spawned"),
                        false,
                        false,
                        Vec::new(),
                    );
                }
            }
        }
    }
    let mut handles = Vec::with_capacity(jobs.len());
    let mut receipts: Vec<String> = Vec::new();
    for (i, (def, sp)) in jobs.iter().enumerate() {
        let child = match make_child_session(&store, parent, def, sp, depth, call_id) {
            Ok(c) => c,
            Err(e) => {
                for (id, _) in &rows {
                    deps.jobs.abandon(id);
                }
                return (
                    format!(
                        "could not create the child session for `{}`: {e:#}",
                        def.name
                    ),
                    false,
                    false,
                    Vec::new(),
                );
            }
        };
        let child_id = child.id;
        // The row learns which transcript holds its work before the work starts,
        // so `jobs` can name the child session while it is still running.
        if let Some((jid, _)) = rows.get(i) {
            deps.jobs.set_child(jid, child.id);
        }
        agent::emit(
            events,
            parent.id,
            AgentEvent::SubagentProgress {
                call_id: call_id.to_string(),
                child: child.id,
                agent: def.name.clone(),
                status: "running".to_string(),
                detail: brief(&sp.task, 80),
            },
        );
        let child_deps = Arc::new(AgentDeps {
            store: store.clone(),
            registry: Arc::new(child_registry(&deps.registry, def)),
            config: AgentConfig {
                max_turns: Some(max_turns),
                ..Default::default()
            },
            // The same list the daemon answers `is_running` from: a child's turn
            // has to reach it through its deps, since it is not a `run_turn`.
            child_runs: deps.child_runs.clone(),
            // An EMPTY one of its own rather than the process's. A child has no
            // `jobs` tool to look at a list with (`CHILD_DENIED` above), and
            // handing it the real registry would let `bash {background:true}`
            // inside a child add a row whose owner is a session that closes long
            // before any notice of its own could be read: an orphan with a log
            // nobody opens.
            jobs: crate::jobs::JobRegistry::default(),
        });
        let prompt = child_prompt(def, &parent.cwd, child.id, context);
        // Which token stops this child. A waited batch dies with the turn that
        // spawned it: Stop on the parent stops every child it called. A detached
        // batch cannot — this turn ENDS moments after the spawn, and "the parent
        // finished its sentence" is exactly the event that must not kill a
        // background child, so it carries the JOB's own token, cancelled only by
        // `jobs {op:"kill"}` or when the app closes.
        let token = match rows.get(i) {
            Some((_, t)) => t.clone(),
            None => cancel.clone(),
        };
        // No nesting: `child_turn` is where the recursion's `Send` bound is
        // stated, so the task here is just a plain detached child job. The batch
        // shares one semaphore either way, detached included: that setting bounds
        // what one call spends at the provider, not how long a person waits.
        let run = tokio::spawn(child_job(
            sem.clone(),
            def.name.clone(),
            child_deps,
            client.clone(),
            events.clone(),
            token,
            gate.clone(),
            parent.id,
            call_id.to_string(),
            child,
            prompt,
            sp.task.clone(),
            timeout,
        ));
        match rows.get(i) {
            None => handles.push(run),
            Some((jid, _)) => {
                let jid = jid.clone();
                let agent = def.name.clone();
                let watch = deps.jobs.clone();
                receipts.push(format!(
                    "{jid} `{agent}: {}` -> session {child_id}",
                    brief(&sp.task, 60)
                ));
                // Nobody is waiting on this handle, so the notice is written by a
                // task of its own. `child_job` has already left `subagent_end` on
                // the child and announced the roster event; the half only a
                // detached batch needs is handing the report to the session that
                // started it. A task that dies takes its `settle` with it and the
                // row stays running, which is what `jobs {op:"kill"}` is for.
                tokio::spawn(async move {
                    let out = match run.await {
                        Ok(o) => o,
                        Err(e) => ChildOutcome {
                            agent,
                            session_id: Uuid::nil(),
                            status: "error",
                            text: String::new(),
                            usage: Usage::default(),
                            iterations: 0,
                            note: format!("the child task died: {e}"),
                        },
                    };
                    let detail = if out.status == "ok" {
                        format!("{} iterations, {}", out.iterations, tokens(&out.usage))
                    } else {
                        out.note.clone()
                    };
                    watch.settle(&jid, out.status == "ok", detail, Some(&out.text));
                });
            }
        }
    }
    if background {
        // The receipt replaces the report. The answers do not exist yet, and a
        // result that read like a child's conclusion would have the model acting
        // on work it never read.
        let listed = receipts.join("\n");
        let n = receipts.len();
        return (
            format!(
                "Spawned {n} subagent(s) in the background:\n{listed}\n\
                 {}\n\
                 Each report is delivered to this session as a notice when its child ends, so \
                 there is nothing to poll. Block on one with jobs \
                 {{\"op\":\"wait\",\"ids\":[\"bg_1\"]}}; stop it with jobs \
                 {{\"op\":\"kill\",\"id\":\"bg_1\"}}. A child's transcript is its own session \
                 and is readable right now.",
                crate::jobs::NEVER_POLL
            ),
            true,
            false,
            Vec::new(),
        );
    }
    let mut outcomes = Vec::with_capacity(handles.len());
    for h in handles {
        outcomes.push(match h.await {
            Ok(o) => o,
            Err(e) => ChildOutcome {
                agent: "?".to_string(),
                session_id: Uuid::nil(),
                status: "error",
                text: String::new(),
                usage: Usage::default(),
                iterations: 0,
                note: format!("the child task died: {e}"),
            },
        });
    }
    let report = render_report(&outcomes);
    let (output, truncated) = tools::clamp_output(report);
    (output, true, truncated, Vec::new())
}
