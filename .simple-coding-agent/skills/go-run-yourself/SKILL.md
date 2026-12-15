---
name: go-run-yourself
description: "restart this app onto a freshly built binary from inside it: rebuild, close the running instance, install it over run/, start the new instance with the same session; refused while another session is mid-turn or other instances are running, and say whether the agent or the user asked for the restart. Also runnable with no request file at all: double-clicked in Explorer it rebuilds and reopens whatever session the window shows"
---

# GO_RUN_URSELF: relaunching the app you are running in

The agent lives INSIDE this app. Restarting the app kills the agent's own
process mid-turn, so the restart must be handed to a detached helper that
outlives it and tells the next instance what happened — and nothing more.

The helper is **`crates/relauncher`**, a Rust binary in the workspace: the one
`cargo build --release` that builds the app builds it too, so a restart never
depends on a helper script somebody forgot. (It replaces
`scripts/go_run_yourself.ps1`; the binary is `target/release/go_run_yourself.exe`.)

Not a substitute for tests. Feature work is still verified with
`cargo test --workspace` (headless `ctx.run_ui` for GUI); relaunch is for
what only a live window can show (real fonts, GPU frame, feel of a layout).

## Hard preconditions (the helper enforces #2 and builds the app itself)

1. Tests green: `cargo test --workspace`.
2. Close every verification instance YOU started (SCA_SHOT runs, debug
   builds). Launch with `Start-Process -PassThru`, remember the pid, then
   `Stop-Process -Id <pid>`. Never leave them running, never kill the user's
   own instance: the helper only touches processes whose image path equals
   `run/simple-coding-agent.exe`, matched in full, not by file name — and when
   more than one instance runs from that one binary it refuses (exit 6) instead
   of closing all of them.
3. Commit the work. Uncommitted edits survive on disk, but a restart that
   dies halfway should not be able to lose a task.
4. The helper runs `cargo build --release --offline -p simple-coding-agent`
   and refuses to restart when cargo refuses (exit 3, nothing destroyed). That
   gate cannot be an mtime comparison: cargo leaves an unchanged binary
   untouched, so a timestamp rule can demand a rebuild that changes nothing and
   answer "stale" forever. `"skip_build": true` in the request is for the case
   where you built by hand and cargo is unreachable.
5. Say what you are doing in your reply first: after step 3 below this turn
   is gone.

## Procedure

1. Your session id is in the system prompt (`- Session id: <uuid>`). Write this
   JSON to `target/go_run_request.json` in the repo - NOT to `relaunch.json`,
   which is the PLAN the helper writes into `~/.simple-coding-agent/` for the app
   to consume. The request is one-shot: a successful restart deletes it, so every
   restart the agent fires needs a freshly written one, and the log line prints its
   mtime.

   **The request file is how the agent asks; a person does not write one.** Run the
   helper with no request file - double-click it in Explorer, or run it from any
   directory - and it reads the restart off the live window instead: the session from
   the `open` field of `running.json`, `actor: "user"` (the successor gets no turn of
   its own), `skip_build: false` (a press asks for the current code), `force` left
   false. Nothing published yet (`open` empty) still restarts the app: the successor
   opens its own session list rather than a conversation nobody is looking at, and
   the log says `(none published)`.

   A double-click also arrives with no idea where the repo is - Explorer sets the
   working directory to the exe's own folder - so when the current directory is not
   this layout, the repo is taken from the binary's own path:
   `<repo>/target/release/go_run_yourself.exe`. Both `Cargo.toml` and `run/` must be
    there, so a `target/release` from some other checkout answers nothing. Started
    this way the helper owns its console: on success it prints "done" and closes on
    its own (the restarted window is the real feedback); on failure it waits for
    Enter, because the reason is why that window opened. A spawn from the app has no
    console and never waits.
   ```json
   {
     "session_id": "<uuid from the system prompt>",
     "actor": "agent",
     "skip_build": false
   }
   ```
   `release_exe` / `run_exe` may override the paths, relative to `--repo`; an
   empty string means "use the default". The defaults are
   `target/release/simple-coding-agent.exe` and `run/simple-coding-agent.exe`
   (the running instance lives in `run/` at the repo root since 2026-11-28; it
   used to be `target/run`).

   `"force": true` is the author's field, not yours: it restarts over a session
   that is mid-turn and over other running windows. Writing it on your own
   judgement destroys work that never asked to be destroyed — see the refusal.

   `"actor"` is the only judgement in the request, and it decides what the
   successor does on its own; write it from who actually wanted the restart:
   - `"agent"` — YOU wanted the new binary to keep working (your change needs a
     live window). The successor gets one turn: continue the task.
   - `"user"` — the person asked for it ("рестарт", "restart"). The successor
     gets NO turn: the session is reopened, the notice says what happened, and
     the next message comes from the person. Omitting `actor` means `"user"`,
     which is why a helper run by hand stays quiet too.

   There is **no note field**, on purpose. The transcript of the session already
   holds every commit, test run and tool output the predecessor saw, so a note
   can only be trusted blind or audited. Measured twice, both directions:
   2026-11-26 a note listing five commits made the successor spend its first turn
   on `git log`/`git status`/sqlite; 2026-11-27 the notice's own "verify the
   state" line made one grep the built .exe for UI strings to prove the binary
   was fresh. Both were the successor's busywork, bought with prose.

2. Optional check (kills nothing, builds nothing, prints the verdict: request
   sane? which pid would be closed? would the guard below refuse?). It prints the
   refusal instead of acting on it, so a check is also how you find out whether a
   restart is possible right now:

   ```
   target/release/go_run_yourself.exe --repo . --check
   ```

   **The guard.** A restart closes the whole window, and from the helper's side
   that is invisible: a second session mid-turn in the same window has its turn
   aborted and whatever it had not written lost; several windows running from the
   same binary all get closed. So the helper refuses (exit 6) — before the build,
   before the handover file, with nothing touched — when
   `~/.simple-coding-agent/running.json` names a busy session other than the one
   asking, or when more than one instance runs from `run/`. The app writes that
   file at turn boundaries (`publish_running` in `crates/gui/src/main.rs`), with its
   pid, the titles of the busy sessions and the session the window shows, which is
   what makes the refusal readable. A pressed helper is refused by the same rule: a
   double-click is not a decision to interrupt somebody's turn, and there is no
   request file to carry `force`. When it fires: finish or interrupt the other
   session, close the other window, or tell the author and let THEM decide whether
   to `force` it.
   Do not answer a refusal by forcing; answer it by asking.

3. Fire it detached. `Win32_Process.Create` parents the helper to the WMI
   provider host, so it survives the app:

   ```
   powershell -NoProfile -Command "Invoke-CimMethod -ClassName Win32_Process -MethodName Create -Arguments @{CommandLine='<repo>\target\release\go_run_yourself.exe --repo <repo>'}"
   ```

   `ReturnValue : 0` plus a `ProcessId` means it is running. Do NOT wait for
   it and do not run it with a plain `bash` call: this process dies during the
   helper's close step.

What the helper does: refusal check, build gate, write the handover file, close
the running instance (its window first, then a hard stop after 10 s), copy
`target/release/…exe` over `run/…exe`, start it, verify it lives 4 s, then
consume the request. Log: `target/go_run_yourself.log`. Exit codes: 0 relaunched,
2 bad request, 3 the build refused (nothing touched), 4 no handover file (nothing
touched), 5 copy/start failed (the old instance is already closed - start the app
by hand, the session note was written), 6 refused: another session was mid-turn or
several instances were running (nothing touched).

## What the new instance does (crates/gui/src/main.rs, RelaunchPlan)

`~/.simple-coding-agent/relaunch.json` (consumed once, deleted on read):

- a System message is appended to that session, and it stops there: previous pid,
  this pid, the build mtime, the session id — measurements the helper made, no
  prose, no first steps, nothing to go and re-establish;
- the session is reopened;
- a turn is started automatically ONLY when the request said `"actor": "agent"`,
  and its whole text is "continue the task you were doing". A restart the person
  asked for leaves the agent idle with the notice as its only trace, so expect a
  model call you did not type in the agent case only.

Say plainly in the turn that follows that the session was restarted, so the user
is not surprised by the auto-continuation.

## Gotchas

- A start WITHOUT the handover file must stay empty: a stale `relaunch.json`
  would reopen a session and burn a model call on every launch (that is why
  `consume()` deletes it; regression test
  `plan_parses_tolerantly_and_is_consumed_once`).
- A restart driven by a LEFTOVER request file is a restart nobody asked for. The
  request lives at `target/go_run_request.json` (gitignored, so `git status` never
  warns about one sitting there); the helper consumes it on success, which is what
  makes a stale request impossible. Field case 2026-11-27: a fresh request was
  written to `relaunch.json` — the app's PLAN path, which the helper does not read —
  the old one stayed, and the successor was handed a 58-minute-old handover.
- The relaunched window has no `Active` until the worker answers `OpenSession`
  - both commands are queued before the first frame, so the ordering is
  already right; do not "fix" it with a sleep.
- **A double-click in a checkout that has no `run/` yet used to restart the
  WRONG path** (field cases 2026-12-04, and 2026-12-15 in a fresh worktree):
  the exe-path fallback demanded `Cargo.toml` AND `run/`, declined without
  `run/`, and `--repo` stayed what Explorer set — the exe's own folder. Cargo
  still built (it walks UP to the real workspace) and answered success, then
  the helper reported «cargo reported success but … is missing» (exit 3,
  nothing destroyed). FIXED 2026-12-15: the fallback demands the manifest
  only, and `run/` is created at install time (step 0, before the build), so
  every checkout grows it on the first press; a helper run from a subdirectory
  with a copied exe walks up from the cwd as the last resort. What remains: an
  exe copied OUT of the repo's `target/release`, run from a directory that is
  not under the repo — pass `--repo`.
- **A pressed helper restarts the session a LIVE window published.** The app writes
  `open: null` when it exits (`publish_running(&daemon, None)`, `gui/src/main.rs:299`),
  so double-clicking AFTER closing the window prints `(none published)` and the
  successor opens its own session list. That is by design (no window, nothing
  published), but it silently compounds with the item above: press a healthy helper
  with the window closed and the only sign is those two lines.

- `git diff` after the restart may show `target/` junk - `target/` is ignored.
- SQLite: the old instance gets a window close first, so WAL checkpoints
  cleanly; a hard stop is still safe (crash recovery on open).
- Linux has no `run/` layout: the helper refuses there (it compiles, and
  its tests run - that is what a Linux release build proves).
- The helper looks for cargo at `~/.cargo/bin/cargo.exe` before plain `cargo`,
  because a WMI-spawned child does not always inherit an interactive PATH. It
  also starts the successor with `CREATE_BREAKAWAY_FROM_JOB` when the job allows
  it, so a job that kills its children on exit cannot take the new window down.
- A 10 s close timeout is NOT proof the window ignores `CloseRequested`:
  `WM_CLOSE` runs synchronously in the wndproc, so an observer that sends the
  message itself (or polls a window handle) can time out while the window is
  fine. Measured counter-example: the native close path took 141 ms mid-turn and
  the process exited by itself. Before "fixing" a hang, read
  `~/.simple-coding-agent/lifecycle.log`: `exit forced` = the helper had to kill
  it, `abort`/`panic` = the process died on its own, a `start` with no `exit`
  = an external kill.
- `~/.simple-coding-agent/SCA_CRASH_LOG.md` (written by the panic hook and on
  forced exit) is deleted when a later instance starts healthy: read it BEFORE
  restarting, and expect the `lifecycle.log` entry to survive either way.
- The handover's `prev_pid` must be the app instance the helper is about to
  close, measured before that close. Naming the helper's own process id instead
  made one notice accuse a WMI-spawned shell of being the application.

## Which instance is really running (measured 2026-12-04)

- The agent inside the app CANNOT see a restart happen: nothing in its context carries
  the running build or its start time, and `build_stamp()` (`crates/gui/src/main.rs`)
  is only the exe's mtime rendered for the UI. So never claim «you are still on the
  old binary» — check, in this order:
  - `powershell -NoProfile -Command "Get-Process simple-coding-agent | Select Id,StartTime,Path"`
    → the Path names the WORKTREE the binary was built from, StartTime the moment it
    launched;
  - `stat -c %y <that exe>` against `git log -1 --format=%cd` of the commit in
    question: built after the commit ⇒ the change is in;
  - `~/.simple-coding-agent/running.json` (pid, open session, per-turn titles) agrees
    with the pid; it is rewritten on every turn, so it is also the freshest proof the
    instance is alive.
- Observed case: the author rebuilt and relaunched nine minutes after the fix was
  committed; the agent asserted the opposite from nothing and was wrong.
