# Catching up with opencode 2.7.0

[← Compatibility](COMPATIBILITY.md)

Status: under way (from 2026-12-31). ocd tracks opencode 2.6.7 ([UPGRADE-2.6.7.md](UPGRADE-2.6.7.md)), released as v0.6.2 and
v0.6.3 (main `497da60`). Upstream released 2.7.0 (`0bca64a`, Dec 29). As before, the trees were compared tag to tag
(`v2.6.7` is not an ancestor of `v2.7.0`); `packages/desktop` (except Rune Web), `packages/cli-rs`, `packages/ai-rs`
(the opencode-native previews) and `services/` are out of scope. In scope that is 1,048 changed files, about 37,000
added lines, most of them in `packages/core` (20,000) and `packages/ai` (10,000).

How it was planned: five read-only reviews of `v2.6.7..v2.7.0` (session core; tools, Code Mode and plugins;
providers and AI; server, MCP and config; TUI and CLI). Items two reviews found are counted once and given to one
batch. Opt-in features are ported, each off unless its flag is on, as in a release build.

## What changes upstream

- **Release**: nothing in the build changes (bun 1.4.4, OpenTUI 0.9.18, effect 4.1.0, MCP SDK 2.4.0, Rust 1.99.1,
  wasm-bindgen 0.2.129, `@opencode/pty` 0.6.1 with the same hashes) except psychoscript 0.20.0 → 0.22.0. Rune Web's
  archive shrinks from 286 to 270 files and only needs repacking; the plugin helper must be rebuilt at the new pin.
- **Database**: 80 → 81 migrations. `20261228052453_tool_state` adds the tables `tool_blob` and `tool_state`. It runs in
  every build, though only `tool_updates` uses the tables.
- **API**: 214 → 216 operations, 628 → 629 schemas: `experimental.session.side.{create,list,metadata}` are added (served
  whatever `side_threads` says) and `experimental.location.scratch` goes; `Model.ToolUpdate` is new; `Model.Compatibility`,
  `VoiceWebSocketTransport`, `Automation.Trigger` and `Config.InfoEncoded` change. No event type is added or removed
  (109). Out-of-range timestamps now fail decoding.
- **Flags**: 26 → 22. Graduated to always-on: `subagent_join`, `codemode_shell_timeout`, `opencode_api` (local-only
  before, so new to a release), `compaction_jobs`, `litellm_gateways`. Removed with its feature: `no_project` (scratch
  sessions can no longer be started; existing ones keep resolving). Added: `tool_updates`, `side_threads`. A leftover
  `experimental.<flag>` key is ignored. Each `experimental` flag is read from the highest-priority document that sets
  that key (#75956).
- **Projects**: Git project IDs are normalized (#75880, #77079): userless SCP remotes and mixed-case hosts on six major
  hosts share one ID. This is not a migration: the first persisting resolve of a repository moves its project
  metadata, saved permissions, artifacts, snapshots, sessions and automations from the old ID. Sessions in a folder
  without VCS send the project ID of the repository their tool calls touch (#75878).
- **Session**: `subagent_join` always on (reports held until the child's blocking work ends, no "still running" list);
  `compaction_jobs` always on, an interrupt stops background compaction (#76460), compaction sizing and checkpoint tag
  escaping fixes; resume after a location reload (#76358); a `tool-calls` finish without visible output is an empty
  response; the title waits for the primary model; automations move with their session (#72715); a fork stops before
  a staged revert; automation times are strict ISO 8601; prompt-cache warming only on explicit-cache models and
  stopped on failure, archive or move; signed out of Console means "no limits", not "unavailable".
- **Tools and Code Mode**: the standalone `webfetch` tool is removed and fetching is `fetch()` in Code Mode under the
  `webfetch` permission (#75741); `fetch("opencode:///api/...")` reaches 49 allowlisted API routes under the new
  `opencode_api` permission (#76688, #76081); `AbortController`, `AbortSignal` and `DOMException` in the interpreter;
  Code Mode shell commands time out after 10 minutes by default (`0` = never, #75726); session and worktree tools ask
  permissions (#77044, #77048, #77050); absolute-path rules match relative files (#75588); `explore` allows `execute`,
  `plan` denies `opencode_api`; the OpenCode skill gains an API section and 44 files; disk and MCP skills load before
  external plugins. Opt-in: `file(path)` and the removal of `path` in full Code Mode, new `llm()` failure texts,
  session search with `sort`/`since`/`until`, the `handoff` tool.
- **Providers and AI**: tool calls are finalised only on `stop` or `tool-calls`, unclosed ones are dropped (#75446,
  #75447); Anthropic and Bedrock request fixes (#76515, #76513, #71662); caller `headers` override auth and
  `content-type` (#76675); SSE events up to 64 MiB and a background drain for connection reuse (#76687, #76914); Gemini
  429 `RetryInfo` retries and continuation guards (#76761, #76258); models.dev KV `v11` with a new shape for unpriced
  models and a refreshed catalog; context caps (#76283, #77073); named LiteLLM gateways without a flag (#75096); Copilot
  Auto before the model list loads (#71639); ChatGPT/Codex sign-in order and labels; slow OAuth refreshes kept
  (#70441); seven changes to the local agent CLI provider. Opt-in: tool lists updated in place (`tool_updates`).
- **MCP and config**: MCP event polling for servers without push delivery (#75813), canonical tool schema key order,
  stdio negotiation recovery (#70483), pooled catalog refresh on reconnect (#76647), OAuth `invalid_client` handling
  (#76199), attached clients' MCP skills (#77016); single-pass `{env:}`/`{file:}` substitution, `~` expansion at every
  config site, agent `disabled` across layers, command arguments as text (#69806), frontmatter repairs, diagnostics
  that name the malformed field.
- **TUI and CLI**: `Revert (keep files)` (#76246); `/side` as an alias for `/btw`; `model.dialog.usage` unbound in favour
  of `/usage`; page and half-page scrolling (#69374); math in `/btw` answers and reasoning; `@skill-id` mentions; a guided
  sign-in for the local agent CLI in `/connect` (#76361); `api` without a trailing newline off a TTY; `models` and
  `debug agents` fail fast without plugins; `run --fork --title`; secret flag values redacted in logs; seven ACP fixes.
  No command, flag or help text changes (61 help and version cases checked on the 2.7.0 binary). Opt-in: `/btw` side
  threads (`side_threads`).

## Batches

Estimates are agent days. Run at most four at once. "After" means rebase onto that batch, or wait for it. Item codes
are the reviews' (`session-core`: P, M, S, C, L, R, V, F, W, A, U, G, I, X, T, SD, SS, CP, H; `tools`: T1–T21;
`providers`: P1–P22; `server`: F, A, D, M, C, R; `tui-cli`: T1–T17, C1–C10, A1–A7); the batch text names the review.

| Batch | Scope | Days | After |
|---|---|---|---|
| S0 | Foundation: this plan as docs/UPGRADE-2.7.0.md; pins (`UPSTREAM_COMMIT` 0bca64a in the release workflows, BUILDING.md) and the plugin helper rebuilt at the pin; migration 81 `tool_state`; flags: add `tool_updates` and `side_threads` (keys only), remove `no_project` with `Project.scratch` and the `experimental.location.scratch` route (existing scratch folders keep resolving), per-key flag priority (#75956); the OpenAPI document except the three side-thread operations (213 operations, 629 schemas), regenerated types; out-of-range timestamp decoding (#75521); a `foundation270` parity group. The five graduated flags stay until their batches. | 2.25 | — |
| S1 | Project IDs (session P1, P2 cold branch only, P4, X3): the remote parser, ID precedence, lazy adoption of the old ID's metadata, permissions, artifacts, snapshots, sessions and automations; the project fallback outside Git; nested-repository icons and `ENOTDIR` on restore. | 3.75 | — |
| S2 | Subagent join and shell timeout (session S1; tools T6): `subagent_join` and `codemode_shell_timeout` graduate and leave the registry; reports, shell, subagent and cancel texts; Code Mode shell `timeout` default 600000, `0` = none. | 1.75 | S0 |
| S3 | Compaction (session C1, C2, C3, L1): `compaction_jobs` graduates; interrupt cancels background compaction; sizing fixes; checkpoint tag escaping and message IDs. | 1.75 | S0 |
| S4 | Runner (session R1, R2, R3, X1, X2, G1, G2; providers P17): reload outcome and `tool.interrupted`; empty `tool-calls` response; title after model resolution; `Generate.text` output limit and `finish`; two texts. | 2.75 | — |
| S5 | Session odds and ends (session V1, V2, F1, A1, I1): automations move with their session; symlink-resolved move; fork before a staged revert; strict automation times; instruction discovery through symlinks. | 2.0 | — |
| S6 | Warming and usage limits (session W1, U1; providers P19): explicit-cache capability and TTL, late ping skipped, stop on failure/archive/move; signed out of Console. | 1.5 | S13 |
| S7 | Permissions and shells (tools T7, T8, T9; server C11; tui-cli C8, C9): absolute-path rules and managed policy matching aliases; permission checks in session and worktree tools; replies settle once; Windows env override case; default shell re-detection. | 2.75 | — |
| S8 | Interpreter (tools T3, T4, T14): `AbortController`, `AbortSignal`, `DOMException`, `fetch(url, { signal })`; the rest of psychoscript 0.20.0 → 0.22.0; scan and signature rendering fixes. | 3.0 | — |
| S9 | Web fetch (tools T1, T5, part of T11): remove the `webfetch` tool and its converter; `execute` texts with and without `fetch`; `explore` allows `execute`; old transcripts with `webfetch` calls checked side by side. | 1.25 | S8 |
| S10 | OpenCode API from Code Mode (tools T2, T11, T12; server A4; tui-cli T14): in-process dispatch with the server's credential, the 49-route allowlist and 403 gate, URL canonicalization, header stripping, directory checks, saved route patterns; `plan` denies `opencode_api`; the skill's API section and files; the permission prompt in TUI and Mini; `opencode_api` leaves the registry. | 3.75 | S7, S9 |
| S11 | Plugins, skills and small tools (tools T13 Rust side, T15, T16; server C3): location-aware host methods, symlinked plugin folders, skill plugins moved before external plugins; edit, artifact, automation, patch, write, read, grep/glob changes; Arcee prompt removed, identity and git diff prefix changes. | 3.0 | S0 |
| S12 | AI wire 1 (providers P1, P7, P8, P21): tool-call finalisation in seven protocols, error classification, Groq `reasoning_format`, no parsed `input` on `tool-input-delta`. | 3.0 | — |
| S13 | Catalog (providers P10, P11, P12; server C10): models.dev KV v11, unpriced models, `isFree`, default packages, snapshot and compiled catalog from 2.7.0; context caps; MiniMax effort variants; the config's provider/model overlay. | 3.75 | S0 |
| S14 | AI wire 2 (providers P2, P3, P4, P5, P6): Anthropic and Bedrock request fixes, header overrides, SSE cap and drain, Gemini retries and continuation guards. | 4.0 | S12 |
| S15 | LiteLLM gateways (providers P9): no flag, explicit `discovery` and TLS, `Name (id)` names; `litellm_gateways` leaves the registry. | 1.5 | S13 |
| S16 | Sign-in and bridge (providers P13, P14, P15, P16; server M9, M10): Copilot Auto and `/meta`; ChatGPT/Codex order and labels; refreshes that outlive the 30 s wait (providers and MCP); empty `error_description`; AI SDK bridge and package settings. | 3.5 | — |
| S17 | Local agent CLI (providers P18; tui-cli T11): synthetic replies, missing directory, catalog refresh, version check, idle eviction, checkpoint wording; the guided sign-in dialog. Stub CLI only. | 3.0 | — |
| S18 | MCP (server M1–M8, M11): event polling and `title`, canonical schema key order, early list changes, stdio recovery, pooled refresh, `invalid_client`, `resources/read` text, no App view without resources, attached clients' skills. | 4.0 | — |
| S19 | Config (server C1, C2, C4–C9; tools T10): substitution, `~` expansion, agent `disabled`, command arguments as text, frontmatter, diagnostics, watched symlink targets, v1 MCP layout. | 2.75 | — |
| S20 | TUI (tui-cli T1–T10, T12, T13, T15, T16): revert keeping files, fork dialog, stash titles, scrolling, `/side` and the keybind table, math, `@skill-id`, busy indicator, subagent summary, `/connect` search, usage texts, history trim, file-watcher switch. | 4.5 | — |
| S21 | CLI (tui-cli C1–C7): `api` output, fail-fast `models`/`debug agents`, `run --fork --title`, redaction, `stats` unit, plugin inventory, readiness timeout. | 1.75 | — |
| S22 | ACP (tui-cli A1–A7). | 3.0 | — |
| S23 | Conformance vectors and provider tests (providers P22). | 1.0 | S12, S14 |
| S24 | Opt-in `tool_updates` (session T1; providers P20): per-session tool baseline and change log, `Message.tools` markers; Anthropic, OpenAI Responses and Interactions updates. | 4.5 | S0, S3, S14 |
| S25 | Opt-in full Code Mode and agents (tools T17, T18, T19; session CP): `file(path)`, `path` removed, `Bun` read cap, job timeout cap, backgrounding, receipts; `llm()` failure texts. | 3.75 | S2, S9 |
| S26 | Opt-in session search (session SS; tools T20). | 1.75 | — |
| S27 | Side threads, core and server (session SD; server A3; tools T21): side forks, the hidden metadata key and the list filter (also with the flag off), the three routes (216 operations), the `handoff` tool. | 2.75 | S0 |
| S28 | Side threads in the TUI (tui-cli T17; opt-in `side_threads`). | 5.0 | S20, S27 |
| S29 | Release: workspace version 2.7.0 and goldens, web archive repack (270 files), parity re-baseline, registry check (22 flags), README, COMPATIBILITY, PARITY, BUILDING, STATE. | 2.0 | all |

Total about 85 days. First wave: S0, S1, S8, S12. Then a rolling queue: when a batch merges, the next one whose
"After" is met starts, preferring a batch in other crates than those still running.

## Decisions

- Standing (user, 2026-12-25): where upstream removes a feature or a flag, ocd removes it too. Here that covers the
  `webfetch` tool, scratch sessions and `no_project`, the `path` global of full Code Mode, and the five graduated
  flags' off switches. No notice is shown for a leftover flag key, as in 2.7.0.
- Standing: every opt-in is ported (`tool_updates`, `side_threads`, and the opt-in parts of `full_codemode`,
  `codemode_agents`, `sqlite_fts`, `mcp_apps`).
- Lead decisions:
  - Project IDs go in the first wave, so ocd is the older side on a shared database for as short a time as possible.
    A binary older than 2.7.0 (upstream or ocd) that opens a repository after a newer one files its new sessions
    under the old ID again; S29 says so in COMPATIBILITY.md.
  - Project resolution inside a connected remote workspace is not ported (ocd has no workspace connector); the
    disconnected branch is.
  - The decoded-history cache (#76317) is not ported: it changes nothing observable.
  - The side-thread routes are served whatever the flag says, as in 2.7.0, and the session list hides side threads
    even with the flag off (S27).
  - `opencode://` is ported in full (S10); a route ocd's server lacks is reported by S10 rather than dropped from the
    allowlist.
  - The `/connect` dialog for the local agent CLI copies 2.7.0's user-visible texts; identifiers, tests and commit
    messages keep calling it the local agent CLI.
  - The catalog is re-extracted from the 2.7.0 binary and the web archive repacked from the release's files, as for
    2.6.7.

## Checks

Batch entries are added here as they merge.

- **S0** (done): the foundation. This plan is committed as docs/UPGRADE-2.7.0.md and linked from COMPATIBILITY.md.
  `UPSTREAM_COMMIT` is `0bca64a` (tag `v2.7.0`) in both release workflows, BUILDING.md, STATE.md and the plugin crate's
  README (the plugin-host workflow reads the pin from release.yml). The workspace version stays 2.6.7.
  - Plugin helper: rebuilt from the pin with bun 1.4.4 (`scripts/build-plugin-host.sh`). Two builds give the same bytes
    (SHA-256 `ed2bbb8b…`, 2,821,642 bytes, 482 modules; the 2.6.7 bundle was `70190880…`, 2,810,841 bytes), and no new
    stub was needed. New in the bundle: 2.7.0's flag registry (`tool_updates` and `side_threads`; no `no_project`,
    `subagent_join`, `codemode_shell_timeout`, `opencode_api`, `compaction_jobs` or `litellm_gateways`, so a plugin
    reading config through the bundle no longer sees those six keys), the three `experimental.session.side.*` client
    calls (a plugin calling them gets ocd's unknown-route answer until S27), no `experimental.location.scratch`,
    `Model.ToolUpdate` and `supportsToolUpdates`, the voice token's `expiresAt`, the reworded automation trigger text,
    the "Tool returned non-JSON metadata" check, and paths resolved through `realpathSync` (T13's host side; its Rust
    side is S11's).
  - Migration 81 `20261228052453_tool_state` (`tool_blob`, and `tool_state` keyed by session with a cascade): the SQL
    file with upstream's exact text, the ID list (81) and schema.sql. It runs in every build and nothing writes to the
    tables yet (S24). The storage fixture is now `schema-2.7.0.txt`, dumped from a 2.1.4 database the 2.7.0 binary
    migrated; it differs from 2.6.7's by the migration row and the two tables only.
  - Flags: `tool_updates` (after `model_speeds`) and `side_threads` (last) are registered with 2.7.0's texts and
    accepted in config; nothing reads them yet (S24, and S27 with S28). `no_project` is gone with `Project.scratch` and
    `experimental.location.scratch` (#75716): the route is an unknown route's empty 404, a config naming the flag drops
    it like any unknown key, and the folders the experiment made keep resolving to their own hidden `scratch-<uuid>`
    projects as in 2.7.0 (`scratch_id`, `is_scratch` and the scratch root registration stay). #75956 is ported: each
    flag is read from the highest-priority document that sets that key, so a project's own `experimental` block hides
    only the flags it names. **The registry has 27 flags after S0**: 2.7.0's 22 in its order, plus the five 2.7.0
    graduates (`subagent_join`, `codemode_shell_timeout`, `opencode_api`, `compaction_jobs`, `litellm_gateways`), which
    keep 2.6.7's positions, texts and gates until S2 (the first two), S10, S3 and S15 remove them (26 − `no_project` +
    2 = 27). `ui` is [full_codemode, mcp_apps, sidebar_multi_select, side_threads]; the opt-in-only list is unchanged
    and the local-only list is still [opencode_api] (empty once S10 lands).
  - OpenAPI: `assets/openapi.json` is 2.7.0's document, text for text, except that the two side-thread path items
    (three operations) are left out until S27 and `Config.InfoEncoded` keeps the five graduating keys in ocd's
    registry order. That is **213 operations on 173 paths and 629 schemas** (the plan's 215 is a slip: 2.6.7's 214
    less the scratch route; 216 once S27 adds the three). `Model.ToolUpdate` is new; `Model.Compatibility` gets
    `supportsToolUpdates`, `VoiceWebSocketTransport` `expiresAt` (a type only: voice stays unavailable in ocd) and
    `Automation.Trigger` its new description. `generated.rs` was regenerated (1,124 types, 213 operations) and the
    backend's scratch handler removed.
  - Timestamps (#75521, item A5): a number decoded as a date fails with "Invalid DateTime input" and its path when it
    is more than 8,640,000,000,000,000 ms from the epoch. `session.view`'s `idle` is checked while the body decodes,
    so before the session lookup (400 even for a session that doesn't exist); a session import's `info.time.*` and each
    message's `time.*` (and a retry's `at`) answer 400 and import nothing (ocd stored the session's and the messages'
    times, and answered 500 for an `updated` of 1e16); a statistics `from` or `to` past the limits is 2.7.0's 500
    defect once the range itself is accepted (ocd answered 200). The check is a mark on the date properties of
    `Session.Info` and `Session.Message.*` in `oc_server::validate`, because the document exports these as plain
    numbers.
  - Tests: oc-config (registry order and the count with the reason, the two new texts, `ui`, release defaults, the
    port of flag.test.ts's per-key case, `v2_7_0_experimental_flag_keys`; the 2.6.4 key test no longer expects
    `no_project`); oc-storage (81 migrations everywhere, the 2.7.0 fixture,
    `a_2_6_7_database_gets_the_tool_state_tables`: columns, primary keys, the cascade, a blob outliving its
    session); oc-core `session_search` (the port of #75833: every migration prefix keeps or cleanly drops the search
    views and triggers); oc-server (213 operations,
    `dates_outside_the_date_range_fail_decoding`); oc-backend `v2_7_0.rs` (the flag route with `side_threads`, a
    project block hiding only its own flags, the scratch route gone, the port of 2.7.0's scratch.test.ts with folders
    made by hand, and the three date tests) with `v2_6_4.rs` and `v2_4_3.rs` updated and the three scratch-route tests
    removed.
    Full fenced suite (`cargo test --workspace --no-fail-fast`, CARGO_BUILD_JOBS=2, debug): exit 0, 346 test
    binaries, 5,460 passed, 0 failed, 15 ignored; nothing needed a rerun.
  - Side by side against the 2.7.0 binary (debug build): the new `foundation270` group is 7 of 7 identical: the
    operation list, event types, `experimental` config keys in order and the other schema changes; the flag route by
    default, per directory and under seven `OPENCODE_FLAGS` values (`all` always with `-machines`); the per-key
    priority; the config keys; a fresh database and one taken back to 2.6.7 and migrated again; the removed scratch
    route and scratch folders made by hand; and times outside the date range. Its two masks name their batches: the
    three `experimental.session.side.*` operations (S27) and the five graduating flag keys (`subagent_join` and
    `codemode_shell_timeout` S2, `compaction_jobs` S3, `opencode_api` S10, `litellm_gateways` S15). The first run
    differed only in the timestamps scenario, which found the import and statistics cases above. `foundation264` and
    `foundation267` against 2.7.0 differ only in what the masks name; `optin264_no_project_scratch` is retired
    (PARITY.md). The harness masks version 2.7.0, so every group can be run against the 2.7.0 binary while ocd still
    reports 2.6.7.
  - Not here: the graduated flags' behaviour, project IDs (S1), the workspace version, the web archive and the parity
    totals (S29), the models.dev cache version (S13).
  - Left for later: each batch that graduates a flag removes its key from the registry, `Experimental` and the
    OpenAPI document and its entry from `PENDING_FLAGS` in foundation270.py (S2, S3, S10, S15); S27 adds the three
    side-thread operations and empties `PENDING_OPERATIONS`; S24 uses migration 81's tables and `tool_updates`; S11
    brings `assets/automation/tools.json` the trigger text the document already has; S29 the version, the web archive
    (BUILDING.md still describes 2.6.7's) and the parity totals (648 scenarios now, PARITY.md's heading still says
    642); S13 moves `oc-ai/tests/catalog_models_dev_upstream.rs` and BUILDING.md's test checkout off `opencode-2.6.7`.
    One difference is not S0's and is in no batch: a number too large for a double (`1e400`) in any request body is
    400 "Expected a valid JSON body" in ocd, where 2.7.0 parses it to Infinity and names the field ("Expected a finite
    number").
