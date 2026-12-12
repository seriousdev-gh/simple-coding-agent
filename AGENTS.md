This project is **Simple Coding Agent**: a minimalist coding-agent harness, vibe-coded in Rust as a native GUI application for personal use — it carries only the features its author needs.

## Standing rules

- Verify before the commit, not after: `cargo fmt --all`, `cargo test --workspace` green,
  `cargo clippy --workspace --all-targets` at ZERO warnings, and a Linux release build
  whenever core changed — `cargo zigbuild --release --target
  x86_64-unknown-linux-gnu.2.31 -p simple-coding-agent`; zig on PATH, once per machine
  `rustup target add x86_64-unknown-linux-gnu`. The tree is rustfmt-formatted with the
  DEFAULTS (no `rustfmt.toml`), so `cargo fmt --all -- --check` is the gate; a commit that
  skips formatting hands the next `cargo fmt` run a rewrap job and its diff burrows under
  yours.
- A claim is not evidence; what the repo wrote about itself — a fold summary, a relaunch
  notice, a past turn's prose — gets re-derived from `git log` / `git ls-files` / mtimes
  before anything is built on it. What this session's own tools returned IS evidence: a
  green `cargo test`, a script's exit code, a file just read — trust it until something
  contradicts it, and never patch from remembered line numbers.
- A GUI claim needs a headless `ctx.run_ui` test or the in-app `SCA_SHOT`; an external capture of this window reports white while the UI renders fine.
- A turn that breaks leaves a FACT in the history (a `[harness note]` row), not a red line in a closed UI. There is no `tracing` and no `log` subscriber here — never add `tracing::*` "for diagnostics", it is thrown away.
- The release app owns no console, so every child process goes through `proc::NoWindow` with stdin nulled, or a terminal window flashes per tool call.
- Panels lie quietly if nobody re-reads them: whatever a panel shows must be re-fetched at turn boundaries, and a new panel needs the same.
- An oddity of the agent itself is a bug in this harness and must be written down the moment it is noticed: a tool call that failed or returned something wrong, an important fact that vanished from context, something a reply stated that no tool ever produced, behaviour nobody designed. Write what was observed — what was asked, what came back, which session — not a theory, and never work around it in silence: a strange turn that leaves no trace is a bug that stays.
- Where things are: data dir `~/.simple-coding-agent/` (`daemon.db`, global `MEMORY.md`, `skills/`, `memories/`, `lifecycle.log`, `relaunch.json`); project agent files in `.simple-coding-agent/{skills,memories}/`; what really happened in a session is in `daemon.db` (`messages.blocks` — a `tool` row is an observed output, an `assistant` row is only the agent's own words).
- Everything written INTO this repository is in English — memory notes, skills, code comments, docs. Two classes stay in the language they were observed in: evidence quotes (a Russian turn, tool output, session title a note cites) and test fixtures (Russian strings a test feeds to a parser or a painter).

## You may improve this codebase, including the harness you run on

- This app is dogfooded: the agent works on the harness FROM the harness. Changing the harness's own code — the loop, the tools, the provider client, the UI, even the code that runs you — is the intended work, not a forbidden zone.
- To see a change in the live window, the project skill **go-run-yourself** rebuilds the
  binary and starts the successor on the same session; it starts a turn of its own ONLY
  when the request said the AGENT wanted the restart (`"actor": "agent"`). It terminates
  the process you are running in: run it only once the work is committed and tests are
  green, and never as a substitute for a test.

## References: `_refs/` (not in git)

- `_refs/oh-my-pi/` is the source tree of [oh-my-pi](https://github.com/can1357/oh-my-pi), another coding agent. It is the reference for new features and the authority for any claim about how a feature this harness borrowed is supposed to work — read its code and docs there before designing something that already exists there, and before asserting how something works.
- `_refs/` is gitignored, so the `grep`/`glob` tools skip it: reach it with an explicit path through `read`, or `grep -r` in bash.
- A name from the conversation is either in this repo (including `_refs/`) or you ask the user. Searching `~`, `%LOCALAPPDATA%` or sibling projects for it is wasted turns.