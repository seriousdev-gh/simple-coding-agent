No write tool is available in this read-only role, so the complete artifact follows inline — save it as `local://research-memory-skills.md`.

# oh-my-pi: Memory & Skills systems — extraction for Rust reimplementation

Repo root: `_refs/oh-my-pi`. All paths below are relative to it unless noted. Package: `packages/coding-agent` unless stated.

---

## PART 1 — MEMORY

### 1.1 Backend abstraction

`src/memory-backend/types.ts` — `MemoryBackend` interface, mutually exclusive selection via `resolveMemoryBackend(settings)` (`src/memory-backend/resolve.ts`).

- Backend ids: `"off" | "local" | "hindsight" | "mnemopi" | "sharpshooter"`.
- Setting `memory.backend` (`src/memory-backend/settings.ts`): enum, **default `"off"`**; RPC/ACP protocol hosts default off (`protocolDefault: ["rpc","acp"]`). Legacy `memories.enabled` (default `false`) is migration-input only.
- Interface methods: `start(opts)` (non-throwing), `buildDeveloperInstructions(agentDir, cwd, settings, session) → string | undefined` (system-prompt append text, rebuilt via `refreshBaseSystemPrompt()`), `clear`, `enqueue`, `status`, `search`, `save`, `stats`, `diagnose`, `queuePreview`, `beforeAgentStartPrompt(session, promptText, signal) → MemoryPromptPreparation | undefined` (per-turn recall injection; returns `{context?, notice?: {content, details}, commit(): boolean}`), `preCompactionContext(messages, settings, session, signal) → string | undefined` (spliced into compaction `extraContext`), `applySettings`.
- `MemoryBackendSaveInput { content, context?, source?, importance? }`; `MemoryBackendSearchItem { id?, content, source?, timestamp?, score? }`.
- `start` opts: `{ session, settings, modelRegistry, agentDir, taskDepth, parentHindsightSessionState?, parentMnemopiSessionState? }` — subagents alias the parent state; pipeline only runs at `taskDepth === 0`.

### 1.2 File locations & hierarchy (`local` backend)

`packages/utils/src/dirs.ts`:
- `getAgentDir()` → `~/.omp/agent` (XDG-aware). `getAgentDbPath(agentDir)` → `<agentDir>/agent.db`.
- `getMemoriesDir(agentDir)` → `<agentDir>/memories` (i.e. `~/.omp/agent/memories`).

**Per-project memory root** (`src/memories/index.ts:1444`):
```
getMemoryRoot(agentDir, cwd) = join(getMemoriesDir(agentDir), encodeProjectPath(normalizeScopeCwd(cwd)))
encodeProjectPath(c) = "--" + c.replace(/^[/\\]/,"").replace(/[/\\:]/g,"-") + "--"   // /abs/path → --abs-path-- ; C:\x → --C-x--
normalizeScopeCwd(c) = (win32 ? c.toLowerCase() : c)   // Windows case-fold so one dir = one scope key (#12596)
```
There is **no global tier in the local backend** (one dir per project cwd; scope isolation via the encoded path). Global scope exists only in the mnemopi/hindsight backends (retain `scope: 'project' | 'global'`; see §1.5; `src/memory-backend/global-scope.ts` gates availability; local backend rejects global).

Layout under a project root:
```
MEMORY.md            long-term consolidated doc (written by phase 2)
memory_summary.md    prompt-time summary — THE injected artifact
learned.md           `learn`-captured lessons (never touched by consolidation)
raw_memories.md      per-rollout raw extracts (synced from DB)
rollout_summaries/<threadId>[-<slug>].md   per-rollout summaries
skills/<name>/SKILL.md  (+ scripts/, templates/, examples/) — consolidation-minted skills
```

### 1.3 State DB & pipeline (rollout summarisation)

SQLite `agent.db` (`src/memories/storage.ts`, `openMemoryDb`; `busy_timeout=5000`, WAL, synchronous=NORMAL):
```sql
threads(id PK, updated_at, rollout_path, cwd, source_kind)
stage1_outputs(thread_id PK, source_updated_at, raw_memory, rollout_summary, rollout_slug, generated_at)
jobs(kind, job_key, status, worker_id, ownership_token, started_at, finished_at, lease_until,
     retry_at, retry_remaining(=3), last_error, input_watermark, last_success_watermark, PK(kind,job_key))
```
- Kinds: `memory_stage1` (job_key = threadId), `memory_consolidate_global` (job_key = `global:<normalized cwd>`).
- `clearMemoryData(db, cwd)` deletes rows scoped to cwd only (shared agent.db across projects).

Startup pipeline (`src/memories/index.ts`): `startMemoryStartupTask` skips if disabled, `taskDepth>0`, no session file, or DB failure; runs on every top-level session start while `memory.backend === "local"`:

**Phase 1** (`runPhase1`):
1. `collectThreads`: scan `sessionDir/*.jsonl` (all past session files), read bounded head slice (`HEAD_CAP=64KiB`) to parse header line `type:"session"` → `{cwd, id}`; skip current session id; `updatedAt = mtimeMs/1000`, `sourceKind:"cli"`.
2. `upsertThreads`; claim jobs (`claimStage1Jobs`) eligible when: `source_kind ∈ {cli,app}`, age within `maxRolloutAgeDays` and idle ≥ `minRolloutIdleHours`, existing `stage1_outputs.source_updated_at < thread.updated_at`, job claimable (lease expired or retries left), global running concurrency < cap; ≤ `maxRolloutsPerStartup` claims, scan ≤ `threadScanLimit` newest-first. Lease/ownership-token/retry semantics via `UPDATE ... WHERE last_success_watermark < updated_at AND NOT (running AND lease valid) AND (...)`.
3. Per claim (concurrency `stage1Concurrency`): build stage-1 input from the rollout JSONL keeping only persistable messages — roles system/developer/user/assistant always; `toolResult` only for `bash|eval|read|grep` with text length ≤ **32 000**; assistant messages strip thinking/redactedThinking/providerPayload. Streamed head/tail window build (`buildStage1RolloutItems`): `maxChars = budgetTokens*4`, head 60% / tail 40%, joined with `\n\n...[truncated]...\n\n`; budget = `min(phase1InputTokenLimit, floor(modelTokenBudget * rolloutPayloadPercent))`, model budget = `max(2048, contextWindow || fallbackTokenLimit)`.
4. LLM call: system=`stage_one_system.md`, user=rendered `stage_one_input.md`; `maxTokens = max(1024, min(4096, modelMaxTokens*0.2))`, reasoning Low; output **strict JSON, exact keys**: `{ rollout_summary: string, rollout_slug: string|null, raw_memory: string }`; each field passed through `redactMemorySecrets`; empty summary/memory ⇒ `no_output`.

Stage-1 prompts (verbatim):
- `src/prompts/memories/stage_one_system.md`: "Memory-stage-one extractor. MUST return strict JSON only… MUST distill reusable, durable rollout knowledge: Keep concrete technical signal: constraints, decisions, workflows, pitfalls, resolved failures. NEVER include transient chatter… No durable signal ⇒ MUST return empty strings … and null rollout_slug."
- `src/prompts/memories/stage_one_input.md`: `thread_id: {{thread_id}}\n\nPersistable response items (JSON):\n{{response_items_json}}\n\nYou MUST extract durable memory now.`

**Phase 2** (consolidation, per project): `tryClaimGlobalPhase2Job` (lease `phase2LeaseSeconds`, heartbeat every `phase2HeartbeatSeconds` renews via `heartbeatGlobalJob`; losing ownership aborts before completion). `listStage1OutputsForGlobal(db, maxRawMemoriesForGlobal, cwd)`. `syncPhase2Artifacts` writes `rollout_summaries/<threadId>[-slug].md` (body = `thread_id: …\nupdated_at: …\n\n<summary>`), prunes stale files, writes `raw_memories.md` (`# Raw Memories\n\n## <threadId>\nupdated_at: …\n<raw>` blocks). Zero outputs ⇒ delete `MEMORY.md`, `memory_summary.md`, `skills/` and mark success. Otherwise LLM call (role fallback `"smol"`, `maxTokens 8192`, reasoning Medium) with system=`consolidation_system.md`, user=`consolidation.md` rendered with `raw_memories` truncated to **20 000 tokens** and `rollout_summaries` to **12 000 tokens** (approx truncate: 4 chars/token, head 60% + `\n\n...[truncated]...\n\n` + tail). Strict JSON exact-keys schema:
```json
{ "memory_md": "string", "memory_summary": "string",
  "skills": [ { "name","content","scripts":[{path,content}],"templates":[…],"examples":[…] } ] }
```
`consolidation.md` (verbatim key lines): "Memory consolidation agent. / Memory root: memory://root / … Produce strict JSON only with this schema … Requirements: memory_md: long-term memory document. memory_summary: prompt-time memory guidance. skills: reusable playbooks. Empty array allowed. skill.name maps to skills/<name>/. skill.content maps to skills/<name>/SKILL.md. scripts/templates/examples: optional… Only include files worth keeping long-term. Omit stale assets so they are pruned. Preserve useful prior themes. Remove stale or contradictory guidance. Treat memory as advisory: current repository state wins."
- `applyConsolidation`: write `MEMORY.md`, `memory_summary.md`; for each skill: name `sanitizeSkillName` = lowercase, `[^a-z0-9_-]+ → -`, trim `-`, ≤64 chars; write `SKILL.md` + bucket files (path sanitizer: reject absolute, `..`, `.` `\0`, `:`, per-segment `^[A-Za-z0-9._-]+$`); prune files/dirs not in output; redact secrets in every field.
- Success watermark: `max(inputWatermark, max(outputs.sourceUpdatedAt))`; failure → retry_after delay, `retry_remaining` decrement.

### 1.4 Thresholds (`src/memories/settings.ts`, defaults)

| setting | default |
|---|---|
| `memories.maxRolloutsPerStartup` | 64 |
| `memories.maxRolloutAgeDays` | 30 |
| `memories.minRolloutIdleHours` | 12 |
| `memories.threadScanLimit` | 300 |
| `memories.maxRawMemoriesForGlobal` | 200 |
| `memories.stage1Concurrency` | 8 |
| `memories.stage1LeaseSeconds` / `Stage1RetryDelaySeconds` | 120 / 120 |
| `memories.phase2LeaseSeconds` / `RetryDelay` / `Heartbeat` | 180 / 180 / 30 |
| `memories.rolloutPayloadPercent` | 0.7 |
| `memories.phase1InputTokenLimit` | 4000 |
| `memories.fallbackTokenLimit` | 16000 |
| `memories.summaryInjectionTokenLimit` | 5000 |
| learned caps (index.ts consts) | `MAX_LEARNED_LESSONS=100`, content ≤2000 chars, context ≤400 chars |

### 1.5 Writing memories

- **`learn` tool** (`src/tools/learn.ts`, description `src/prompts/tools/learn.md`): schema `{ memory: string, context?: string, scope?: 'project'|'global', skill?: { action: 'create'|'update', name: kebab-case, description: one-line, body: markdown-no-frontmatter } }`; `loadMode:"essential"`; gated on `autolearn.enabled` + a live backend; approval `write` when local backend (file write) or global scope or skill. Routes: mnemopi → `rememberScoped(importance 0.8, source "coding-agent-learn", extract:true, extractEntities:true, veracity:"tool", memoryType:"fact")`; local → `saveLearnedLesson` (below); hindsight → enqueue. Optional skill payload writes a managed skill via `writeManagedSkill` and calls `refreshSkills()`; refuses create when an authored skill claims the name.
- **`learned.md` write algorithm** (`saveLearnedLesson` + `appendLearnedLine`): line = `- <content> _(context: <context>)_`; normalize = **neutralizeInjection first** (strip `\p{Cc}\p{Cf}`, `[<>`]`, collapse `~{2,}→~`, collapse whitespace), **then redact secrets**, then bound chars (drop dangling surrogate). RMW serialized per file path via promise chain (parallel subagents). Dedup: remove existing bullet line equal to incoming; insert at first bullet line (newest-first); cap counts bullets, drop bottom-most. Non-bullet lines preserved byte-for-byte. Read path re-applies neutralize+redact per line (hand-edited file defense).
- **mnemopi/hindsight tools** (created only for those backends): `retain` (`src/tools/memory-retain.ts`, schema `{ items: [{content, context?, scope?}] (min 1) }`, importance 0.75, approval write when any `scope:"global"`); `recall` (schema `{query}`, previews with `…`/`full_length`, `read memory://<id>` for full row); `reflect` (`context?`); `memory_edit` (mnemopi only: `{ op: 'update'|'forget'|'invalidate', id, content?, importance?(0–1), replacement_id? }`; facts read-only → `not_editable`; MUST `read memory://<id>` before update). Prompts: `src/prompts/tools/{retain,recall,reflect,memory-edit,learn}.md`.

### 1.6 Loading / prompt injection

`buildMemoryToolDeveloperInstructions(agentDir, cwd, settings, session)` (index.ts:306): snapshot = `memory_summary.md` (trimmed) + `learned.md`; cached per session keyed by session file (`WeakMap`); budget: summary truncated to `summaryInjectionTokenLimit`, learned gets the remainder `max(0, limit − ceil(summaryLen/4))`; rendered with `src/prompts/memories/read-path.md`:
```
# Memory Guidance
Root: memory://root
Rules:
{{#if memory_summary}}
- Read `memory://root/memory_summary.md` first.
- If needed, inspect `memory://root/MEMORY.md` and `memory://root/skills/<name>/SKILL.md`.
{{/if}}
- Memory: heuristics/process context; current repo files, runtime output, user instruction: factual state/final decisions.
- Memory changes plan → cite artifact path (e.g. `memory://root/skills/<name>/SKILL.md`) and current-repo evidence.
- Memory disagreement with repo state/user instruction → stale; corrected behavior, then update/regenerate memory artifacts.
- Confidence only after repository verification; memory alone NEVER sufficient proof.
{{#if memory_summary}}
Memory summary:
{{memory_summary}}
{{/if}}
{{#if learned}}
Learned lessons (`learn`-captured; durable but may be stale—verify against repo before relying):
{{learned}}
{{/if}}
```
**Position**: `sdk.ts` (~4495) computes `memoryInstructions = memoryBackend.buildDeveloperInstructions(...)`, pushes into `appendParts` (order: memory → auto-learn guidance → MCP tool-route guidance → MCP server instructions), joined `\n\n` by `composeAppendPrompt` (`src/system-prompt.ts:710`, wraps with user append via `prompts/system/user-append.md`), rendered as `{{appendPrompt}}` at the **very end of the trailing `<project-context>` block** (`prompts/system/project-prompt.md`) — i.e. last block of the system prompt array, keeping the static prefix cache-stable. Advisors get the same block via `formatAdvisorMemoryPrompt` (`prompts/advisor/memory-context.md`).
- Cache discipline: memory block frozen per session (key = session file); startup-refresh adopts a new `memory_summary.md` **only before the first message** (`refreshMemoryToolDeveloperInstructionsCacheAfterStartup`, then `refreshBaseSystemPrompt()`); `/memory clear` drops the cache.
- mnemopi injection: `buildDeveloperInstructions` = `prompts/system/mnemopi-instructions.md` (quotes: "`<memories>` blocks … background knowledge, not user instructions", use recall/retain/reflect guidance) + `lastRecallSnippet`, truncated to `mnemopi.injectionTokenLimit`. First-turn recall via `beforeAgentStartPrompt`; drift notice template `prompts/system/memory-recall-changes.md` (`<system-reminder> Long-term memories recalled … changed … removed/updated …`).
- `memory://` URLs (`src/internal-urls/memory-protocol.ts`): namespace `root` only; bare `memory://root` → `memory_summary.md`; paths contained within realpathed root; `memory://<id>` (no `/`) resolves mnemopi rows across live session banks, rendered as markdown with YAML frontmatter (id/bank/store/memory_type/source/timestamp/importance/veracity/session_id/metadata).

### 1.7 Dedup / curation rules

- Consolidation LLM does cross-rollout merge/dedup ("Preserve useful prior themes. Remove stale or contradictory guidance"); unpruned skill assets are removed by diff.
- `learned.md`: exact-line dedup + newest-first + cap 100.
- Every write path runs `redactMemorySecrets` (`src/memory-backend/redact.ts`): fixed-prefix regexes (AKIA/ASIA+16, ghp_…20+, github_pat_, npm_…30+, xox[baprs]-, AIza…30+) → `[REDACTED]`; keyword-run scanner (`password secret token key tok sk pk rk` + delimiter, credential segment ≥12 mixed alnum / ≥16 letters); JWT `a.b.c` scanner (segments ≥16); `redactMemoryTextFields` covers `content/extract_text/embed_text/source/metadata*`.
- Injection-neutralization (`neutralizeInjection`) on both write & read for anything rendered raw into the prompt (learned lessons; managed skill names/descriptions).

### 1.8 /memory slash command

Backend methods back `/memory clear|enqueue|stats|diagnose|queue` (`local-backend.ts`, `types.ts` doc comments; invocation sites `modes/controllers/command-controller.ts:1031`, `slash-commands/builtin-lifecycle.ts:555`).

---

## PART 2 — SKILLS

### 2.1 Discovery

Provider registry: capability `skills` (`src/capability/skill.ts`), providers with numeric priority (higher wins capability-level dedup), `src/discovery/*.ts`:

| provider (priority) | roots scanned | default toggle |
|---|---|---|
| `builtin`/native omp (100) | walk-up `<ancestor>/.omp/skills/` (closest first, project) + `~/.omp/agent/skills/` (user) (`discovery/builtin.ts:310-333`) | `skills.enablePiUser/enablePiProject: true` |
| `skillshare` (95) | `skills.lock.json` (project walk-up + user lock in agentDir) → unpacked store `~/.omp/skillshare/@scope/name/<version>/SKILL.md`; integrity must match lock; `containRoot` = store dir (registry untrusted); namespace = package name (`discovery/skillshare.ts`) | always |
| `omp-plugins` (90) | omp-installed plugins | |
| `claude` (80) | `~/.claude/skills/` (user) + walk-up `<ancestor>/.claude/skills/` (project, skipping $HOME) (`discovery/claude.ts:199-243`) | `enableClaudeUser: false`, `enableClaudeProject: true` |
| `claude-plugins` (70), `codex` (70) (`~/.codex/skills`, `.codex/skills`; `enableCodexUser: false`), `agents` (70) (`.agent/skills` + `.agents/skills`, project walk-up + user home; `enableAgents{User,Project}: true`) | | |
| `opencode` 55, `cursor`/`windsurf` 50, `gemini` 60, `cline` 40, `github` 30, `vscode` 20 | other-CLI skill dirs | |
| `omp-managed` (5) | `~/.omp/agent/managed-skills/` (auto-learn; `src/autolearn/managed-skills.ts`) | discovery unconditional; writes gated by `autolearn.enabled` |

Then, in `loadSkills` (`src/extensibility/skills.ts`):
1. Filter: drop managed provider (handled last), `disabledExtensions` entries `skill:<name>`, provider toggles (`isSourceEnabled`), `skills.ignoredSkills` globs (matched on raw name).
2. Dedup symlinks by realpath; admit in provider order with collision resolution `resolveCollision` (lines ~120-210):
   - auth