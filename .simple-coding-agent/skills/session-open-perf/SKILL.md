---
name: session-open-perf
description: "How to profile the GUI's click-to-screen path here (open_perf, snapshot copy, perf.log with queue/read/total split) and the four classes of cause it found: redundant loads, a held pump, a repaint tick, silent replies"
---

## How to measure a click

- `cargo test -p simple-coding-agent --release open_perf -- --ignored --nocapture`
  with `SCA_PERF_DB` at a **snapshot copy** of `daemon.db` and `SCA_PERF_SESSION` at
  one session id (empty = all sessions; the table over all of them is the useful
  view). Phases printed: `build_system_prompt`, `build_context`, `context_budget`,
  `list_messages` vs `list_window_messages`, `fold_window`, `map_history`,
  `Active::new + first frame`, next frames, syntect cost.
- Snapshot it, never open the live DB for a benchmark: the running app writes there
  (WAL), and a copy is what makes a number reproducible —
  `python -c "import sqlite3; a=sqlite3.connect('<data dir>/daemon.db');
  b=sqlite3.connect('<tmp>/daemon.db'); a.backup(b)"`.
- A python pass over the same query is a cheap upper bound before any Rust: fetching
  7966 rows = 51 ms there, `json.loads` all of them = 48 ms — anything the Rust side
  measures far above that is not «SQLite being slow».
- Live latency, when it is not reproducible on demand: `perf.log` in the data dir
  (`lifecycle::perf`). There is NO metrics module in this repo (no `open_wait_ms`, no
  `SCA_METRICS` file): a claim about one is a claim about code that does not exist.

## The four classes of cause on this path (all found and fixed 2026-11-30)

1. **Whole-session reads before the bound.** The click path read the WHOLE session
   three times (`build_context`, `context_budget`, `ActiveInit::build`) and only then
   let `fold_window` drop 99% of it: 144 ms of a 176 ms open on a 19 MB / 8138-row
   conversation that shows 52 rows. The bound now happens in SQL
   (`Store::window_floor` + `list_window_messages`) — `build_context` went 51.6 →
   2.7 ms. `fold_window` still runs over the result, so the rule lives in one place.
2. **A held pump.** The command pump (`worker` in `crates/gui/src/main.rs`) is ONE
   task that also reads the event bus; a branch that `.await`s inside the match holds
   everything — syntect measured 654 ms for one 10 601-line file, and a session open
   waiting behind a file tab sat for that long. Rule: no heavy `await` in a `UiCmd`
   branch — `tokio::spawn`/`spawn_blocking` and answer on the channel; the pump is
   the `worker` match in `crates/gui/src/main.rs` — it says what runs off and what stays inline.
3. **Deafness, not work.** The worker answers on a `crossbeam` channel, and a channel
   is not an event: `App::render` asks for one repaint per **1500 ms** while no turn
   runs, and an answer ready in 26 ms sat until the next tick. Symptom to remember:
   the slow numbers cluster at the tick interval (≈1500 ms) and are nearly the SAME
   for every session, large and small — real work would scale with the rows. The fix
   is a type, not a habit: `ToUi` wraps the sender and wakes the window inside its own
   `send`, because a fix of the shape «put the call in ONE place» has to be checked by
   reading where the value actually travels — ten helpers held the raw `Sender<UiMsg>`
   and answered silently even after the pump's closure woke the window. Rule for
   anything new that answers from a spawned task: it goes through `send`/`ToUi`, or it
   stays invisible for 1.5 s.
4. **Commands that hold the loop even off the tick.** `cmd <name> held the loop N ms`
   (perf.log, >100 ms) names them; found by grepping the log, not by reasoning:
   `GitHead` cost 363–630 ms of `git` from a windowless process (a shell measures the
   same call at 22 ms), `Files` 202 ms of `read_dir` with a stat per entry
   (`DirEntry::file_type()` already knows the answer). A click is a burst, not one
   command — `SessionOpened` triggers `GitHead` right away.

## perf.log: the three numbers per click

A tripwire that logs only slow opens teaches the reader «no row means it was fast» —
that is how 1500 ms survived a day of looking. Now every click-initiated open logs:

- `read sid=… queue A ms, read B ms` (pump): how long the command sat before the loop
  looked at it, and what the reading cost (`UiCmd::OpenSession` carries
  `clicked: Option<Instant>`);
- `open sid=… total N ms, K rows` (window, when it drains the answer):
  `total − queue − read` is the window's own share;
- `cmd <name> held the loop N ms` (any command over 100 ms) — what a queued open looks
  like from the other end; `measure_changes … took N ms` past 2 s is the same idea for
  the Changes panel.

«Opens slowly» becomes arithmetic: queue = the pump was held; read = the store;
`total − queue − read` = the window not noticing. When `perf.log` (wall) and
`open_perf` (work) disagree, the difference is scheduling — look at the event loop,
not at SQL.

## egui 0.37 repaint probes (what a test can actually see)

- `FullOutput` has NO `repaint` field. The probes are
  `Context::has_requested_repaint()` (`outstanding > 0 || repaint_delay < MAX`) and
  `Context::requested_repaint_last_pass()` — both noisy: a fresh `Context` starts with
  `outstanding = 1`, and `request_repaint_after(1500 ms)` also satisfies
  `has_requested_repaint`, so a frame that renders the app cannot be told apart from a
  wake. What worked: a DIFFERENTIAL test — two Contexts warmed identically, one
  registered with `install_wake_once`, one not — and asserting on the `Option<Context>`
  the App holds rather than counting frames.
- `TexturesDelta` asserts when dropped with unapplied deltas, and a frame uploads a
  font texture only once — so a test that drops `run_ui`'s output PASSES alone and
  FAILS inside the full suite. Clear it (`out.textures_delta.clear()`).
- A process-wide registry (static) makes a count assertion suite-order dependent:
  assert about the thing the test created, never about a global total.
- A mutation that deletes a call can break the build instead of failing the test
  (`field is never read`): mutate the BODY (make it do nothing) so the code stays used.

## Test and tooling traps met on the way

- A test inserted before the LAST `}` of `app.rs` lands in the last `mod`
  (`edit_mode_tests`), where `harness()`/`frame()`/`open_session()` are not in scope —
  the big render-test module is the one that starts near `fn harness()`.
- `Store` is not `Clone`; `Daemon::new(store)` takes it and `daemon.store()` gives the
  `Arc` back. `Session` has no `message_count` (that is `SessionSummary`).
- `let _ = tokio::task::spawn_blocking(...)` is a hard error here ("non-binding `let`
  on a future"); bind it (`let _handle = …`).
- `git status --porcelain -z --untracked-files=all` was NOT the suspect: the Changes
  panel is resolved off the pump already.
