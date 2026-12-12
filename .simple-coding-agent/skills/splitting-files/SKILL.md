---
name: splitting-files
description: "How a large Rust file gets split here: rebuild the original from HEAD instead of repairing it, what a move silently breaks, and how to prove nothing was lost"
---

## Splitting one large file into modules (learned on `crates/gui/src/app.rs`, 2026-12-03)

`app.rs` went 7 104 → 540 lines into 16 modules under `crates/gui/src/app/`. The
mechanics that mattered, all measured in that session:

- **Never repair the source file after a bulk move — rebuild it from HEAD.** Take
  `git show HEAD:<file>`, delete the items that moved, write the rest back. Doc
  comments, attributes and field comments come along for free, and nothing has to
  be retyped. The failed alternative: one pass that looked for `///` runs with no
  item under them and called them orphans deleted **59 real doc blocks** — a doc
  separated from its item by `#[derive]`/`#[cfg(test)]`, and every doc on a STRUCT
  FIELD, looks exactly like an orphan.
- **Text between items is content, not spacing.** The file header, the `use` block
  and `thread_local!` sit in the gap before the first item; when an item is
  dropped, still emit the gap that preceded it, or the imports leave with it
  (that mistake produced 93 × `cannot find type RichText`).
- **Match methods per impl target.** `impl Active` moved with its `new`, while
  `impl App::new` stayed; deleting methods by bare name would have deleted both.
- **Paths inside a moved item re-resolve.** `include_bytes!("../assets/…")` needs a
  second `../` once the file is one directory deeper; `include_str!` in a moved
  test file the same way.
- **Visibility: `pub(super)` is the whole answer.** Rust scopes a private item to
  the module that defines it, so moved code needs promoting; `pub(super)` restores
  exactly the reach it had inside the old single file, and nothing new leaks out of
  the `app` tree. In `app.rs` a module is re-exported with `pub(crate) use m::*;`
  only when it hands names to the rest of the crate; modules that only serve the
  `app` tree get a plain `use m::*;`, and the ones whose content is only `impl App`
  methods (center, providers, side_panel, drain, frame) get no import at all —
  a glob for them is an *unused import*, and `#![deny(warnings)]` in `main.rs`
  makes that a build error.
- **Prove nothing was lost with a multiset diff**, not with a glance: normalize
  both sides (trim, drop blanks, strip `pub(..)` keywords since that is the only
  thing a split legitimately rewrites) and compare `HEAD` against the union of the
  file and its modules. Expected residue: long signatures rustfmt rewrapped once
  `pub(super) ` pushed them past the width limit, `include_*!` paths, and the
  banner comments of sections that moved. Anything else is a real loss.

## Tool traps hit while doing it

- bash `/tmp` is `C:\Users\<user>\AppData\Local\Temp`; Python's `/tmp/...` is
  `C:\tmp\...`. A script that gets a bash `/tmp` path fails with FileNotFoundError
  — hand scripts the `C:/Users/...` form.
- `re.sub` replacement strings only expand `\1` in a raw string: `re.sub(pat,
  '    pub(super) \\1', s)` in a *plain* string writes `\x01` into the source,
  which rustc reports as `unknown start of token: \u{1}`.
- A doc-comment walk-up that swallows blank lines must stop at the first
  non-comment line, or the item's start runs to the top of the file.

## Moving the tests file along with its module

When a module file is created out of a crate-root file, its test file follows
(`src/foo_tests.rs` -> `src/foo/tests.rs`, declared `#[cfg(test)] mod tests;` in
`foo.rs`). The test file stays a CHILD of the same code, so `use super::{...}`
keeps its meaning and no visibility has to be widened for the test's sake; only
the names that stayed in the crate root need a second import — `use crate::*;`
brings the root's private items and its private `use` lines, which is exactly
what `super::*` used to mean. Drop that glob when the compiler says it is unused.

- `git mv` does not create the target directory: it reports "renaming X failed:
  No such file or directory" for the missing DESTINATION, which reads like a
  missing source. `mkdir -p` first.
- A move script must write the TARGET before it rewrites the source. A crash in
  the other order leaves the source emptied and the moved text nowhere on disk
  (it happened twice; recovering meant `git checkout --` and starting over).
- Watch the doc comments when items that sit next to each other move apart: a doc
  block whose blank-line neighbour also moved can end up attached to the wrong
  item, and the item it described arrives with no comment at all. Read the pair
  after the move — here `publish_running` arrived comment-less because its
  paragraph had drifted onto the function below it.

## Splitting a big `impl` block and a big test file (agent.rs, git.rs, store.rs,
## daemon.rs, provider.rs, subagent.rs, 2026-12-03)

`impl Store` was 1 044 lines, `impl Daemon` 748, `impl ProviderClient` 546. A type
may have as many `impl` blocks as there are subjects, so the block — not the type —
was the thing that had grown. Moving whole items works the same way; three things
differ:

- **Methods need no re-export.** They are inherent, so `store.list_sessions` is
  unchanged wherever the `impl` block that defines it lives. Only free items
  (`fn`, `struct`, `const`) that other modules name need `pub use m::*;`.
- **`pub(super)`, not `pub(crate)`, for a shared helper.** Private means "the module
  that defines it and its descendants", so two SIBLING files cannot see each other's
  private items even though the old single file could: `daemon::compaction` calling
  `daemon::models::client_for` needs `pub(super)`, which is exactly the reach the
  single file gave and leaks nothing upward.
- **`impl` blocks are addressed by their target.** The move script's item tuples are
  `(name, impl_target, start, end)`: `impl Comparison` is selected by `Comparison`
  (both the enum and its impl move, which is what you want), and an invented name
  like `TaskToolImpl` reports "not found" — inventing a name is how a move silently
  moves less than planned.

A test file splits the same way and stays one module deeper: `daemon/tests.rs` keeps
the harness (the scripted provider, the builders, the waiters) and `daemon/tests/*.rs`
are topic files, each a CHILD of the test module, so `use super::*` still chains
through the harness to the code's private items. A test that had to use the public API
instead would be testing less than it did. Count the tests before and after: 218 and
132 both matched, which is the only evidence that no test quietly stopped existing.

## Two ways to destroy code while doing this

- **A brace scan that is not the one the tooling already trusts.** To move
  `impl Tool for TaskTool` a hand-written depth scan was used; a brace inside a
  character literal made the depth never return to zero, so the scan "ended" at EOF
  and the move swallowed the rest of the file (942 lines into 137). Recovered with
  `git checkout HEAD -- <file>` and redone with the itemizer's spans. Lesson: if a
  scan can only stop by finding its own close, it must be the parser the rest of the
  work already verified; and the recovery that worked was possible only because the
  file was committed.
- **A blanket visibility edit.** One regex meant to open a few private fields rewrote
  every `pub` field of the touched structs to `pub(super)`, which broke readers in two
  other modules (`ToolSpec`, `StreamFail`). It compiled the FIRST time only because
  the same run also downgraded their readers' expectations. The multiset census caught
  it: `pub` and `pub(super)` normalize to the same text, so a downgrade cannot hide —
  run the census BEFORE the gate, not after the commit.

## A gate behind a pipe is not a gate

`cargo test --workspace 2>&1 | grep "^test result" && git commit` commits a red suite:
`&&` sees grep's exit code, and grep is happy when it printed `FAILED`. The one commit
made that way here was green in every later run (7 runs), so no damage is known — but
the check never gated anything. Run the gate bare (or `set -o pipefail`) and read its
exit code; with a filter, keep `--no-fail-fast` and the `failures:` block, or the name
of what failed is not in the history either.
