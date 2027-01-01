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
- **S12** (done): the AI wire's tool-call finalisation, error classification, Groq and the delta payload (providers P1, P7, P8, P21; #75446 #75447 #74440 #75907 #71775 #76511), all in `crates/oc-ai`.
  - **What changed.** A tool call is finalised and sent only when the response finishes with `stop` or `tool-calls` (`shared::can_finalize_tools`).
    - Anthropic Messages and Bedrock Converse hold a completed call (`tool-input-end` still goes out at the block's end) and send its `tool-call` when the next block starts or when the stop reason confirms it; the call is dropped on any other stop reason, on Anthropic's `pause_turn`, and when a `fallback` block follows it. A block Anthropic closes with `incomplete: true` is discarded (tool call, server tool call or compaction) or closed without its signature (text, thinking). `message_stop` no longer finishes calls whose block never closed, whatever the stop reason. Bedrock's `stop` to `tool-calls` promotion now counts only calls that were sent (or failed to parse).
    - OpenAI Chat and Mistral finish pending calls (and raise the missing id or name error) only on `stop` or `tool-calls`; Cohere and Google Interactions drop calls still open at `message-end` / `interaction.completed`, and an open Interactions call no longer makes a completed interaction read as `tool-calls`; Open Responses recovers calls from `response.completed`'s output and finishes open ones only when `incomplete_details` has no reason or `reasoning_deadline_exceeded` (which, without calls, now finishes as `stop`: a 2.6.7 mapping ocd had missed).
    - OpenAI Chat closes its text before the tool calls at the finish.
    - Google Interactions reasoning and tool-call events carry provider metadata only when the step has a signature.
    - `tool-input-delta` no longer carries a parsed `input`; the partial-JSON parser that fed it is removed.
    - Errors: `Input tokens (N) exceed the model context limit`, `…, which exceeds the model context limit` and `model context limit N tokens exceeded` are context overflows; a message that is exactly `Input is too long.` (Bedrock Responses' request cap) is a payload too large, while `Input is too long for the requested model.` stays an overflow and `Input is too long for field 'name'.` an invalid request. An OpenAI Chat stream `error` that is a string, or an object without a message (`OpenAI Chat stream error`), is classified like any other, and its numeric `code` counts as an HTTP status only from 100 to 599 (a provider's own code such as 1261 no longer hides `context_length_exceeded`).
    - Groq leaves `reasoning_format` out for `allam-2-*` and `meta-llama/llama-prompt-guard-*` (GPT-OSS as before).
  - **User-visible.** A reply that is refused, truncated or paused after the model wrote a complete tool call no longer runs that call; the three new overflow texts and Bedrock Responses' cap compact the session instead of failing the turn; string and message-less Chat stream errors are retried or compacted by their class; Groq's Prompt Guard and ALLaM models are no longer sent `reasoning_format`.
  - **Tests.** `crates/oc-ai/tests/ai_wire_2_7_0.rs` (22 tests) ports the 2.7.0 cases of upstream's `anthropic-messages`, `bedrock-converse`, `openai-chat`, `openai-compatible-chat`, `mistral-chat`, `cohere`, `open-responses-finals`, `google-interactions`, `provider-error`, `groq` and `tool-stream` tests, plus cases for each block type that releases a held Anthropic call, Bedrock's release at `messageStop` and before reasoning, the reasoning deadline, and the line anchoring of `Input is too long.`; two unit tests in `protocols/tool_stream.rs`; `tests/openai_chat.rs` updated for the text-end order. No recorded stream fixture changed between the tags. The full fenced suite (`cargo test --workspace --no-fail-fast`) ran twice on the batch's last code: 5,473 passed, 1 failed, 15 ignored each time, a different timing test each run and neither in `oc-ai` (`oc-backend`'s `discovered_providers_are_listed_and_announced`, which counted one extra `integration.updated`, then `oc-tui`'s `perf_frame_cost_independent_of_transcript_length`, 70 ms against a 40 ms budget); each passed in the other run and when rerun alone.
  - **Side by side** (debug build against the official 2.7.0 binary, mock providers only): the new `ai270` group is **15 of 15 identical** — Anthropic calls dropped on `refusal`, `max_tokens`, `pause_turn` and after a `fallback` block and run on `end_turn`; two Anthropic calls with `tool_use` (both run), `max_tokens` (first runs) and an `incomplete` block; Bedrock Converse calls dropped on `content_filtered` and `max_tokens`, the first of two run before `guardrail_intervened`, one run on `end_turn` (step ends as `tool-calls`); Chat Completions text closed before its call, and calls dropped on `paused`, `length` and `content_filter`; string, message-less, numeric-code overflow and normal Chat stream errors; the three overflow texts and `Input is too long.` compacting, the field variant failing the turn; Groq's `reasoning_format` for six models; Responses at `max_output_tokens` with an open call; Mistral `paused`; Cohere and Interactions calls left open. Each call writes a file, and the files written match. Left out of the comparison: `session.created`, the instruction hashes and the write tool's `metadata.files` (S11). The mock gained AWS event streams (`aws` turns) and `raw` turns on Responses. Rerun against 2.7.0: `ai267_schema_enforcement` and `ai267_parallel_index` identical; `stop_finish_reasons` and `stop_anthropic_finish` differ only in the version, an instruction hash and the `webfetch` tool in the tool list.
  - **Left for later.**
    - S4 (runner, session R2): what the runner now receives. (a) An Anthropic or Bedrock `tool-call` arrives when the next block starts or with the confirming stop reason, not at the block's end, so the tool starts later. (b) A closed call in a reply that ends with any reason but `stop`/`tool-calls`, with `pause_turn`, or before a `fallback` block arrives as `tool-input-start`, deltas and `tool-input-end` with no `tool-call`. (c) A call still open at the end of the stream arrives with neither `tool-input-end` nor `tool-call` nor `tool-input-error` (Anthropic `message_stop` even with `tool_use`, Cohere, Interactions, Responses at an incomplete reason, Chat and Mistral on any other finish), so a `tool-calls` or `stop` finish can now come with no tool call and no visible output: the empty response R2 covers. (d) Chat's `text-end` precedes `tool-input-end`/`tool-call`. (e) `tool-input-delta` has no `input`. In the `ai270` runs the runner already settles (b) and (c) as 2.7.0 does: the call is stored as failed and not executed, with the step's own error, the output-limit text or `tool.input-incomplete`.
    - S14: the Anthropic and Bedrock request fixes, header overrides, SSE cap and drain, Gemini retries and the Responses continuation comparison are untouched. In the shared parsers S12 added only `Parser::pending_tool_call` (Anthropic and Bedrock, with Bedrock's `release_pending_tool_call`/`settle_pending_tool_call`), `ToolStream::discard`/`clear`, and `shared::can_finalize_tools`.
    - S23: the conformance vectors (`error-classification.json` covers the same texts).
    - Not portable: upstream's `ai.loop` test for stopping without running tool calls (ocd has no library loop; the runner dispatches calls itself) and the capability half of the Groq test (a model built from its package path carries no `reasoning.supported`; the model ID decides, as in upstream's fallback, and the side-by-side run agrees).
    - Seen and not S12's: against 2.7.0 `ai251_chat_refusal` shows one more `session.usage.updated` (10/5 more session tokens) upstream, and the title's `session.renamed` at another position.
- **S1** (done): normalized Git project IDs and what hangs off them (#75880 #77079), the disconnected-workspace project lookup, the `x-opencode-project` fallback outside Git (#75878), nested repositories' icons (#77254) and `ENOTDIR` on restore (#76194).
  - **Project IDs (P1).** `oc-core/src/project.rs` has 2.7.0's remote parser and precedence: `origin` first, then the ID a 1.x release cached in `.git/opencode`, then the root commit (asked for only without an origin or beside a userless SCP remote). A remote without a user (`github.com:owner/repo`) is a remote; on `github.com`, `gitlab.com`, `bitbucket.org`, `dev.azure.com`, `ssh.dev.azure.com` and `vs-ssh.visualstudio.com` the path is lower-cased and `.git` dropped in any case; `file:` in any case, local, relative and drive paths are still no remote. A resolved project carries the ID a release before 2.7.0 gave it (`Resolved.legacy`: the mixed-case remote, or the root commit beside a userless SCP remote).
  - **Adoption.** The first persisting resolve of a repository recorded under its old ID moves it, each step with upstream's guard: name, icon, icon override, color, commands, sandboxes and the three times, only when the new row is first made (the two JSON columns written again in short form, as upstream's read-and-write does); saved permissions with `UPDATE OR IGNORE` then `DELETE` (a rule the new ID has wins, a revoked one does not come back) and artifacts (`time_updated` kept), on every resolve while the old row exists, never from `global`; per directory first resolved under the new ID, the snapshot store (`<data>/snapshot/<old>/<sha1(dir)>` renamed unless the new ID has one) and, through `worktree.resolved` (previous: the old row's ID; adopted: the cached 1.x ID and the directory's own ID where they exist), its sessions and automations; then the old row is archived (`project.updated`, `time_updated` kept). The data folder comes from the database's blob folder, so no new plumbing.
  - **Found on the way, fixed:** a new project row's `time_active` was 0 until its first activity; upstream's insert default is the time the row is made (seen side by side on a project nobody activates).
  - **Disconnected workspaces (P2).** `project::resolve_location` is what `Session.create` and session import now call: a location on this host resolves as before; one with a workspace takes 2.7.0's cold branch, without asking this host's Git (`resolve_remote`: the project of the workspace's newest session in that directory that is not the directory's own ID, `global` or a scratch folder, the project's directory worked back from the session's subpath; else the directory's own ID) and `persist_remote` (`local: false`: insert or leave the row alone, unarchive, re-file the workspace's sessions under the input's and root's directory IDs and `global` that lie in the project, archive directory projects left empty and without VCS). The connected probe (`remoteDiscover`) is not ported, as decided: a doc comment on `resolve_remote` says where a connector's probe would go first. The public API cannot name a workspace (both binaries drop `workspaceID` from a location, checked side by side), so this branch is reached only from inside (Console workspace sessions, import) and is covered by Rust tests.
  - **`x-opencode-project` outside Git (P4).** New `oc-core/src/project_fallback.rs` (a `Resolver` per Location, off when the Location has VCS): the request's messages grouped by turn; in the newest turn that names a repository, the last folder written to (`edit`, `write`, `patch` files, a move's destination first, `shell`/`bash` `workdir`, `cd`) wins over the last one read (`read`, `grep`, `glob`, `file:` attachments and media); carried forward through turns that name none; OpenCode's own data, config, cache, state, tmp, bin, log and repos folders (also through a link), other machines' paths, URLs and folders that are no repository (or have neither commit nor remote) do not count; caches of 512 folders and 256 sessions, a per-session cursor that rescans after a rewind, a 2 s lookup limit with a 30 s failure memory, 32 folders per scan. Called before the hooks of the primary, generate, compaction and title requests (`Engine::project_header`); Code Mode's `llm()` keeps its parent's project, as upstream.
  - **X3.** The icon walk skips a folder below the project root that holds `.git` (folder or file); `Git::remove_path` treats "not a directory" as already gone, so restoring a file that had become a directory finishes: the file comes back and the files inside count as removed.
  - **User-visible:** every spelling of a remote on those six hosts is one project, and `host:owner/repo` remotes are projects by remote instead of by root commit; a repository opened after the update shows up once, under its new ID, with its name, icon, sessions, permissions, artifacts and automations; the old row stays in the database, archived. Several clones that only differed in case merge into one project (the first one resolved brings the metadata; each brings its sessions, artifacts, automations and snapshot store; of two equal saved permissions one is kept). Sessions in a plain folder send the repository they work in as `x-opencode-project`.
  - **Mixed versions (review question 4), run in isolated state with the 2.6.7-level ocd (built from main), the new ocd and the official 2.7.0 binary, on 38 directories (the 34 remote shapes, a repository with a subfolder and a linked worktree, a plain folder):** a database the 2.6.7-level binary wrote (real project, worktree and session rows; a saved permission, artifact, automation and snapshot store added per project) is adopted identically by the official binary and by ocd (22 of the 38 directories change ID; every row and snapshot folder equal, as is a second resolve). **A binary older than 2.7.0 run afterwards** resolves the old ID again: the old project comes back into the list (unarchived, with its old name and icon, beside the new one), new sessions are filed under it, and it does not see what moved: the earlier sessions, saved permissions (so it would ask again), artifacts, automations and the snapshot store stay under the new ID. **Back on 2.7.0** the old project is archived again and permissions and artifacts saved meanwhile move over, but the sessions (and automations, and a snapshot store) made under the old ID during the downgrade stay under the archived old ID, because the directory is already recorded under the new one: the official binary does exactly the same. Nothing is lost from the database in either direction. Suggested release note: do not go back to a release before 2.7.0 on the same data once 2.7.0 has opened a repository whose remote is mixed-case on a large host or written as `host:owner/repo`; sessions made there after going back stay filed under the archived old project.
  - **Tests:** `oc-core` unit tests for the parser (upstream's SCP, mixed-case and local-path cases, each of the six hosts, the earlier remote table at 2.7.0's results) and the icon walk (`project-icon.test.ts`'s nested repository); `oc-backend/tests/project_ids_270.rs` (11: upstream's 2.7.0 cases of `project.test.ts` for SCP remotes, mixed case, legacy adoption with snapshot move, archived legacy with permissions and artifacts, cached plus legacy plus unborn, userless SCP adoption, the cold workspace cases, plus a kept snapshot store, a linked worktree, JSON short form and `time_active`); `oc-core/tests/project_fallback_270.rs` (8: every case of `session-project-fallback.test.ts` that needs no connected workspace, plus the 32-folder limit and a kept project during a failing lookup; the timeout case on paused time); `oc-git/tests/services.rs` (`snapshot.test.ts`'s restore of a file that had become a directory; the earlier case that expected a failure on Unix now succeeds, as upstream's does).
  - **Side by side (`project270`, against the official 2.7.0 binary): 6 of 6 identical** (`project270_ids`, 34 remote shapes; `project270_adopt`; `project270_cached`; `project270_fallback`; `project270_nested_icon`; `project270_public_location`). The first run differed in two places, both fixed (the adopted `commands` spelling and `time_active`).
  - **Suite:** the full fenced `cargo test --workspace --no-fail-fast`, once: 347 test binaries, 5475 passed, 0 failed, 15 ignored.
  - **Left:** the connected remote probe for workspaces (not ported by decision; needs a workspace connector); Location loading and `vcs.init` are still keyed by directory only, so a workspace's Location itself is resolved on this host (as before this batch). `Project.scratch` and `no_project` are S0's (the scratch early return in `persist` is untouched); automations moving on `session.moved` and symlink resolution on session move are S5's. The parity harness's version patterns do not know 2.7.0 yet (not needed by this group).
- **S8** (done): Code Mode's interpreter (`crates/oc-codemode`) follows psychoscript 0.22.0 (T3, T4, T14).
  - **Abort signals (T3).** `DOMException`, `AbortController` and `AbortSignal` are globals of every script and
    session cell (`stdlib/abort.rs`): the 25 legacy names and codes, subclasses, `structuredClone`; listeners in order
    with `once`, `signal` and `handleEvent`, `onabort`, `throwIfAborted`, and exactly 0.22.0's static helpers
    (`abort`, `any`, `timeout`). A listener that throws is a warning of the run. A script that waits on nothing but a
    timeout's listener sleeps until it fires; one nothing can wake is still refused as stalled.
    `fetch(url, { signal })` gives up a request in flight, at any redirect hop and while its body arrives, with the
    signal's reason; it has no 30-second limit of its own; a signal that already aborted sends nothing (after the
    permission was asked); anything else as `signal` is refused first (`fetch signal must be an AbortSignal.`), also
    for `opencode:` and `file:` URLs. A signal crosses to host functions as a `HostSignal`, a tool gets `{}`.
  - **User-visible changes besides the new globals.** Without a signal the 30-second `fetch` limit now rejects with a
    `DOMException` `TimeoutError` (an `Error` before). A `file:` URL, credentials in the URL and an `opencode:` URL
    with no API behind it are refused before an object body is (2.7.0's order). A non-callable tag is no longer named (`The called value is not a function.`),
    and a template literal that an unescaped backtick closed early gets one of the two new messages. Saved
    `codemode_repl` sessions and suspended scripts of older releases are not resumed (snapshot build id `session-4`;
    upstream moved its snapshot format on too).
  - **Resume by replay.** Upstream snapshots its VM with its clock; ocd re-runs the script from its recording, so the
    recording now keeps every turn of the clock that let a timeout pass, with the wall-clock time it saw and its
    place in the program (the count of interpreter steps). A timeout that fired before the restart fires again at the
    same step, not from the wall clock; one that had not fired keeps its deadline; a re-run that cannot reach a
    recorded turn is reported lost. The journal records a request the script gave up, so a re-run does not send it
    again (a POST included). Documented differences (crate README, "Timeouts and resume by replay"): the clock is
    looked at every 256 steps instead of after each millisecond slice; a session's cells share one clock; step places
    belong to the build that recorded them.
  - **Language (T4).** TypeScript parsing as 0.22.0: `"use strict"` after erased declarations counts, property access
    no longer follows an instantiation expression, `asserts` predicates, stricter type-only namespaces, `export
    default interface`, class member modifiers at a line break. Values crossing: DOMException in and out, signals out
    only, controllers refused.
  - **Scan and signatures (T14).** A `switch`'s cases are one scope, a class static block is its own (tool calls
    inside one are found); a nullable field takes the description of its one non-null alternative, and an
    `anyOf`/`oneOf` whose members only carry `required` no longer hides the properties beside it.
  - **Tests.** New: `psychoscript_0_22_0.rs` (276 programs recorded from 2.7.0, all identical), `fetch_signal.rs` (8),
    `replay_timers.rs` (7), `signatures.rs` cases from 2.7.0, 20 + 6 scan records, a snapshot test for saved signals,
    two core journal tests (a request given up, a timeout across a re-run) and the journal round trip. Parser corpus
    re-recorded from 0.22.0 (3 114 programs, 414 new). Re-recorded because 0.22.0 changed the output: 8 of the 2 700
    older parser records, and two `fetch` programs (a `file:` and an `opencode:` URL with an object body, check order). Every other corpus
    re-run through 2.7.0 gave the results already recorded.
  - **Suite.** `cargo test --workspace --no-fail-fast` (fenced, once): 5 473 passed, 2 failed, 15 ignored over 352
    targets. The two failures are in crates this batch does not touch and pass when rerun alone:
    `oc-ai --test catalog_models_dev` (`serves_the_bundled_catalog_and_repairs_a_malformed_row_despite_fresh_metadata`,
    61 of 61 alone) and `oc-git --test services` (`captures_concurrently_from_independent_services`, 20 of 20 alone).
  - **Side by side.** New group `language270` (5 scenarios) against the official 2.7.0 binary: every program gives the
    same output, warnings, events, progress rows and requests; each scenario still differs by one line, the `webfetch`
    tool in the list of tools sent to the model, which S9 removes.
  - **Left for other batches.** S9: the `execute` description and catalog texts, removal of `webfetch` (turns the
    five scenarios identical). S10: `fetch("opencode:///api/...")`, with the signal passed on and that URL's own
    checks (`auth_token`, the method, the allowed paths) in 2.7.0's order. S2: the shell `timeout`.
    S25: `file()` and `path`, the body refusal's new text, `CodeModeFile.streamBody`. After the merge: add
    `language270` to the group list on line 36 of `docs/PARITY.md` and count its 5 scenarios in the totals (left
    alone here to keep clear of S0's edits to the same lines).
- **S20** (done): the terminal UI's small 2.7.0 changes (review items T1–T10, T12, T13, T15, T16), in `crates/oc-tui`, with the keybind table of `crates/oc-config`.
  - **What changed.**
    - T1 (#76246): the message dialog lists `Revert (keep files)` third, described "undo messages only"; it stages the revert with `files: false` and puts the prompt back as the draft. While a staged revert still has files to restore (a snapshot and at least one file), the row reads "file revert pending" and choosing it shows the warning "Replacing the pending revert would restore files. Send a message or run /redo first." and sends nothing. Plain `Revert` still sends no `files` key.
    - T2 (#71885): the fork dialog lists only the prompts before a staged revert (the dialog only; the server half is S5's). "Full session" carries the current mark `▪`, as it does upstream.
    - T3 (#67988): a stash entry is titled by its first line that isn't blank, cut to 50 characters.
    - T4 (#69374): page keys move the transcript by its height and half-page keys by half of it. On an odd height a half page up is the smaller half and a half page down the larger one, because upstream's scroll position rounds a half up (found side by side).
    - T5 (#76909, #69819, #69799): `/side` is an alias of `/btw`; the description is "Ask about the session in a side thread, without adding to the conversation"; while a question is out the prompt footer shows a `/btw` chip in the info colour, before the usage and hints (`/btw 2` from two questions; a spinner, or `⋯` with animations off; only in a session). Review question 3: ocd had neither 2.6.7's chip nor 2.7.0's, so it is added as 2.7.0 has it. `model.dialog.usage` defaults to `none` with the text "Deprecated: usage moved to /usage". `session.side.back` (escape) is in the keybind table and **does nothing yet**: no command list names it until S28 builds side threads. Review question 2: the `oc-config` table is now 2.7.0's 254 names verbatim; besides the names the review listed (`model.dialog.usage`, `usage.show`, `composer.script.up|down|cancel`, `session.side.back`) it lacked `session.media.view` and `media.pip.toggle|expand|close`, and had three stale defaults (`command.palette.show`, `session.message.user.next|previous`). The TUI's own table still leaves out the four `rich_media` names on purpose.
    - T6 (#71493): reasoning and `/btw` answers draw inline and display math like an answer does (source mode keeps the Markdown; with `opencode.latex` off math stays text).
    - T7 (#71331): a skill typed as `@skill-id` without the popup is sent, and kept in history, like one picked from it (a trailing `. , ; : ! ? ) ] } ' "` is not part of the name; names that are unknown, already attached, or inside a file or agent mention are left alone).
    - T8 (#73288): the tab's busy mark ignores a queued input that is not newer than the session's last idle (a run that failed before taking it).
    - T9 (#71540): a finished `subagent` call whose session is still running keeps its activity group active ("Running subagent…") and is not counted as done.
    - T10 (#75797): `/connect` finds the Google AI Ultra plan by `antigravity`, `agy` and `gemini`.
    - T12: the `/usage` dialog's placeholder is "Search limits" and the Go notice's title "Free usage limit reached" (the core error text is S4's).
    - T13 (#76153): appending to a full prompt history reads the file under its lock and keeps its last 50 entries, so prompts another terminal saved after this one loaded are not lost.
    - T15 (#69915): `OPENCODE_EXPERIMENTAL_DISABLE_FILEWATCHER` is a third name that turns file watching off, in the TUI's config watch and in the server's watchers (`oc_config::discovery`); the first of the three names that is set decides.
    - T16 (#68405, #70395): no behaviour change was needed; the tests are ported. Mini's file lookup is now keyed by the path without its line range, as upstream's is.
    - Found side by side and fixed, beyond the review: (a) the slash popup, the `@` popup and every select dialog ranked rows with an approximation, so rows after the first few came in another order than upstream's; they now make upstream's `fuzzysort` call through the port in `mini/fuzzysort.rs`, which gained `scoreFn`, `threshold` and `limit`. (b) `/btw` in a session no prompt had reached failed with "Instruction state not found during assembly"; `session.generate` now previews the instruction baseline without storing it, as upstream's `InstructionState.preview` does (`crates/oc-core`).
  - **Tests.** New `crates/oc-tui/src/app/catchup270_tests.rs` (23 tests), ported from `session-revert-keep-files.test.tsx`, `stash-preview.test.ts`, `session-page-scroll.test.tsx`, `reasoning-body.test.tsx`, `mention.test.ts`, `session-tabs.test.tsx`, `session-verbosity.test.ts`, `dialog-integration.test.tsx` and `watch.test.ts`, plus the fork dialog, `/side` and the chip, the slash ranking and the fuzzysort options; `keybind.test.ts` in `keymap/mod.rs`; `history-provider.test.tsx` in `state/mod.rs`; the queued config saves in `config.rs`; Mini's line range in `mini/footer_golden.rs`; the keybind table and the three file-watcher names in `oc-config`; `/btw` in an unprompted session in `oc-core/tests/session_generate.rs`. Full fenced suite (`cargo test --workspace --no-fail-fast`, 349 result lines): 5488 passed, 3 failed, 15 ignored; `oc-tui`'s library 854 passed, 0 failed, 5 ignored. The three failures are outside this batch's files and each passes when run alone (the machine was under load from other builds): `oc-ai --test catalog_models_dev` (`serves_the_bundled_catalog_and_repairs_a_malformed_row_despite_fresh_metadata`), `oc-core --test automation_event` (`moves_an_open_watchs_expiry_when_it_is_updated_without_reopening_its_stream`; 22 of 22 alone) and `oc-core --test mcp_identity` (`retries_a_server_waiting_for_sign_in_when_its_identity_changes`, a 60-second command timeout; 9 of 9 alone).
  - **Side by side.** New parity group `tui270` (`scripts/parity/tui270.py`, 9 scenarios driving both programs in a pty, waiting for screen text and never for a fixed time): **9 of 9 identical** against the official 2.7.0 binary. It covers T1, T2, T3, T4, T5 (`/si`, chip, answer), T6, T7, T10 and T13. T8, T9, T12 (needs a Console sign-in), T15 and T16 are covered by the ported tests only. `scripts/tui_capture.py` gained `--git` and folders in `--file` names.
  - **Left, and for which batch.**
    - S28: `/btw` side threads behind `side_threads`, the chip's click and thread picker, and what `session.side.back` does. S28 rebases onto this batch.
    - S4: the core error text "Free usage limit reached…". S5: the server half of forking after a staged revert. S17: the guided sign-in dialog (T11). S10: the `opencode_api` permission prompt (T14). S21: CLI items C1–C7. S22: ACP. S9: the `webfetch` tool is still offered to the model (seen in the typed-skill scenario's request, which therefore records the messages only).
    - Not owned by a batch yet, both older than 2.7.0 and seen in the pty runs: (1) upstream shows the unread dot `•` on the current tab until the terminal is known to be focused and the view is acknowledged, while ocd never marks the current tab; (2) in a terminal much taller than the transcript, after reverting the message the timeline had scrolled to, ocd keeps the transcript one to three rows higher than upstream (the scenario reads the toast from its own border, so those rows don't count).
- **S14** (done): the AI wire's requests, caller headers, SSE framing and drain, and Gemini retries (providers P2 to P6; #76515 #76513 #71662 #76675 #76687 #76914 #76761 #76258), all in `crates/oc-ai`.
  - **What changed.**
    - Anthropic Messages (P2). An effort reset (a session going back from an effort variant to the default) sends the model's own default instead of always `high`: `medium` for Opus and Haiku from 5.5 and Sonnet from 5.6, `high` otherwise (`shared::default_claude_effort`). `thinking.display: "updates"` adds the `thinking-display-updates-2026-08-18` beta. A top-level `cache_control` (either spelling) takes one of the four cache breakpoints, so tools, system and messages share three. A tool call stored without an input goes out with `input: {}` (`tool_use` and `server_tool_use`). `reasoningTokens` falls back to the top-level `output_tokens_details.thinking_tokens` when no iteration reports any. `iterations: null` and a server tool result without `content` were already read as upstream reads them (tests added).
    - Bedrock Converse (P3). The same beta in `additionalModelRequestFields.anthropic_beta` (after the binding and titles betas), `{}` for a missing tool input, and the route's cache capability: `bedrock_converse::cache_supported(model_id)` is upstream's `BedrockCache.supported`, and the cache policy now places no marker at all on a Converse model outside it (before, markers were placed and dropped when lowered: the wire is the same).
    - Caller headers (P4). `AuthInput` carries the caller's headers (`AuthInput::new(..).with_caller(..)`); a credential auth (`bearer`, `header`, `scheme`, the ADC token) still loads its credential first, so a missing one fails as before, and then leaves a header the caller set alone. `content-type` is `application/json` only when the caller set none (`transport::default_json_content_type`: JSON posts, the WebSocket fallback, SigV4, media JSON bodies). SigV4 signs with the caller's `content-type` and still writes its own `authorization`, `x-amz-date` and `x-amz-security-token`; Azure still removes `authorization`; multipart keeps its boundary. Upstream's same change to `experimental/realtime.ts` has no counterpart: ocd has no realtime client.
    - SSE framing (P5). `MAX_SSE_EVENT_SIZE` is 64 MiB. 2.6.7's limit was 10 MiB (the default of effect's `Sse.makeParser`, which the review could not read); ocd had none. The limit is counted as effect counts it: after each read, the unterminated line plus the data lines read so far (one more per line), in UTF-16 units; an event that starts and ends inside one read is never counted. Past it the stream fails as `InvalidOutput` on route `sse` with `Pending SSE event exceeded the maximum size of 67108864` and the read's text as the body. The decoder is now `TextDecoder`'s streaming behaviour: every invalid sequence is one U+FFFD and a character split between reads is kept. ocd's old decoder had a bug there: an invalid byte and the first bytes of a character in the same read turned the character into U+FFFD too. A byte order mark is dropped at the decoder as well as in the parser (two in a row both go, as upstream).
    - Drain (P5). `transport::Drainable` wraps every response body. Once the stream reached its terminal frame (`[DONE]` and the other protocols' terminal events on the plain HTTP stream, `interaction.completed` on Google Interactions, the Responses channel's HTTP fallback), dropping the body reads it on in a detached task for up to 1 s and 64 KiB so the HTTP/1.1 connection goes back to the pool; the caller never waits. A body dropped before its terminal frame (abort, error) or already ended closes at once, as before. Gemini has no terminal frame and reads to the end.
    - Google (P6). `googleErrorDetails` is ported into `classify_provider_failure`: a 429 with quota wording is a `RateLimit` when every `QuotaFailure` violation is a per-minute or per-second quota with no zero `quotaValue` and the body has no `limit: 0`, and `RetryInfo.retryDelay` (`12.345s`, `500ms`) is the wait when no `Retry-After` header gives one (also on `QuotaExceeded` and internal errors). The Gemini transport keeps a resume record: an empty `continuationToken` is none, a `CONTINUATION` that repeats the token its request was sent with fails as an incomplete stream (`Gemini continued the response with a repeated token`), and more than three reconnects without a new token fail with the last disconnect's message or `Gemini stream ended without advancing its continuation token`.
  - **User-visible.** Going back to the default effort on Claude Opus 5.5+, Haiku 5.5+ and Sonnet 5.6+ now asks for `medium`, not `high`. Headers set on a provider (`headers`) now replace `Authorization`, `x-api-key`, `api-key` and `Content-Type` instead of being overwritten. A provider that ends its chunked body after `[DONE]` no longer costs a new connection per request. A stream event over 64 MiB fails the step (`provider.invalid-output`) instead of growing without limit. Gemini's per-minute "quota exceeded" 429s are retried after the delay Google names instead of ending the turn; a Gemini response that keeps continuing with the same token, or keeps reconnecting without progress, fails (and is retried as an incomplete stream) instead of looping.
  - **Tests.** `crates/oc-ai/tests/ai_wire_2_7_0_requests.rs` (22 tests) ports the 2.7.0 cases of upstream's `effort-updates`, `anthropic-thinking-binding`, `anthropic-messages`, `missing-tool-input`, `bedrock-converse-thinking-binding`, `bedrock-converse-cache`, `auth` ("caller http.headers precedence", all six), `schema` (the three SSE cases) and the eight Gemini vectors of `fixtures/conformance/error-classification.json`, plus cases for how the SSE limit is counted, the decoder (invalid byte beside a split character, truncated sequences, a split byte order mark) and the edges of the Google details. `tests/sse_drain.rs` (6 tests) ports `sse-drain.test.ts` over real loopback connections: five requests share one connection when `0\r\n\r\n` follows `[DONE]` or `interaction.completed`, the reply returns at once and the connection closes after the drain timeout when it never arrives, an abort before the terminal frame drains nothing, and the drain stops after four 16 KiB chunks. `tests/gemini_continuation.rs` gains the five continuation cases and the unmodeled `usageMetadata` case of `gemini.test.ts`. `tests/ai_wire_2_6_7.rs` updated (`updates` now has a beta). The full fenced suite (`cargo test --workspace --no-fail-fast`) ran once on the batch's last code: 5,517 passed, 0 failed, 15 ignored; `tests/sse_drain.rs` also ran 25 times in a row under load without a failure.
  - **Side by side** (debug build against the official 2.7.0 binary, mock providers only): the `ai270` group is **25 of 25 identical**, S12's fifteen and ten new ones — the effort reset on four models (`medium` on Opus 5.6 and Haiku 5.5, `high` on Sonnet 5.5 and Opus 5) with its betas; the `updates` beta on Anthropic and Bedrock, a top-level `cache_control` in both spellings leaving three markers, and Bedrock cache points on the supported model only (none for Claude 3 Haiku, Llama, Nova); a tool call left open at the output limit replayed as `input: {}` on Anthropic and Bedrock; the thinking-token fallback (4, 2 and 3 reasoning tokens); provider `headers` winning over `Authorization`, `Content-Type`, `X-Api-Key` (with `Anthropic-Beta` merged) on Chat, Responses, Anthropic and Bedrock; eight streams that are not clean UTF-8, each giving the same text (`A\ufffdB\ufffd\ufffdC`, a split character put together, `\ufffd` followed by the character when both arrive in one read, one `\ufffd` for a truncated character, one and two byte order marks, CR and split CRLF); an 11 MiB event read whole and a 66 MiB one failing with the same message, type and no retry; four prompts on one connection when the body ends 50 ms after `[DONE]`, and the connection closed about a second after `[DONE]` when it never ends; Gemini's per-minute and per-second 429s retried after `retryDelay` (3 s and 2500 ms), the per-day, `limit: 0` and zero-`quotaValue` ones failing as `provider.quota`; and the continuation guards (requests sent with tokens `null, tok-same, null`; five then a retry; nine for the reset case; one for the empty token). Run against a build without this batch, nine of the ten differ, each where it should: `high` for the two `medium` resets, no updates beta, four cache markers, the thinking tokens counted as output, the provider's own headers, no text for the stream with two byte order marks and four U+FFFD for the invalid byte beside a split character, the 66 MiB event read whole, four connections and a close within 20 ms, the quota 429s ending the turn, and a repeated or empty token sent again; `ai270_open_tool_call_replay` was already identical (the session stores an open call with an empty input). The mock gained `wire` turns (raw bytes with pauses) and `linger` turns (an HTTP/1.1 chunked body that outlives its `[DONE]`, with the client ports and the time to close recorded). `ai267` rerun: all eight identical.
  - **Left for later.**
    - S6 (cache warming): `oc_ai::protocols::bedrock_converse::cache_supported(model_id)` is the Converse half of upstream's `capabilities.cache.explicit`; ocd's `LanguageModel` still has no `capabilities`, so warming has to derive the rest from the route and `compatibility.cache_format` as the cache policy does.
    - S24 (`tool_updates`): rebases onto `AuthInput::new(..).with_caller(..)`, `SseParser::push`/`finish` returning `Result`, and `body_stream` returning the body with its `transport::Terminal`.
    - S23: the conformance vectors (the eight Gemini ones are already a test here).
    - Not portable: the `capabilities.reasoning.default` half of the effort-reset test and Bedrock's `capabilities.cache === false`. Both are read from a library model definition, which a package-path model never has (`provider.ts`: "the bundled one is never read"); the library catalog's own defaults for Claude all equal the version rule. Upstream's embedding case of the header test runs here on an image generation request (ocd has no embedding entry point).
    - Known difference: upstream tells a tool call whose input is absent (`{}` on the wire) from one whose input is an explicit `null` (sent as `null`); ocd's `ToolCallPart.input` reads both as null and sends `{}` for both, as it already did on the Chat, Mistral and Cohere routes. No session produces an explicit `null` input.
    - Not done, not in P2 to P6: `webSearches` in Anthropic usage (library cost only, the review's "No action"), and the review's open question 3 (the local file error text names `Media.file(path)`, 2.7.0 says `ai.media.file(path)`).
    - `docs/UPGRADE-2.7.0.md` on main lost its plan: the commit "Record S12" replaced the whole file with S12's entry (18 lines added, 211 removed). This batch worked from the S0 version (`git show 5d2d3e2:docs/UPGRADE-2.7.0.md`) and did not touch the file.
- **S7** (done): permissions, session tools and process environment (tools T7, T8, T9; server C11; tui-cli C8, C9). **Path rules (T8, C11, #75588):** a `read` or `edit` rule, and a `tool.use`, `experimental.tool.auto` or `experimental.permission.save` policy statement, that names an absolute path now matches a file asked for by its path relative to the project. The request keeps the relative resource; the absolute form is an alias used only for matching (configured, saved and unattended rules, the three policy actions; save patterns are matched as written). File tools pass the exact alias of each target (`file_access::aliases`: read, edit, write, patch, the machine tools, image and video generation, artifacts, `Bun` file globals, `worktree_create`/`worktree_remove`); other callers get the resource resolved against the request's directory (a session's working directory, a plugin's location) or the session's location (`PermissionContext::location`, `permission::path_alias`), with nothing resolved for `*`, a URI, an absolute or drive-relative path or, with `machines` on, another environment's path; `skill://` reads and automation code patterns are matched as written. The path rules are data (`windows`, `cross_environment`), so upstream's POSIX, workspace-sandbox and Windows cases all run on every platform. **Replies (T9, #75987):** ocd already settled a request once (it leaves the pending set and its reply is published under one lock, and publishing cannot fail, so upstream's two "publishing fails" cases have no counterpart) and its save path could not leave a tool waiting (a failed save was swallowed). Two real gaps are fixed: a pending request is evaluated again with the save patterns and aliases it was asked with (it used the request's, which `experimental.permission.save` may have dropped), and an "Allow always" whose rules can't be saved now fails the reply (a 500) after releasing the tool. **Session and worktree tools (T7, #77044, #77048, #77050):** `opencode.session.rename`, `move`, `create`, `prompt` and `interrupt` ask under `opencode_session_rename` and so on, with the session or directory as the resource, `*` to save and the call's input as metadata; `create` asks `external_directory` first for a folder outside the project (worktrees of the project exempt) and reports a missing folder after the ask; `worktree_create` asks `edit` for the project directory and is hidden with `worktree_remove` when `edit` is denied. The built-in `build` agent allows what it has no rule for, so these ask or are refused only where a rule says so; a denied action takes its tool out of the Code Mode catalog (both as 2.7.0). **Windows environment names (C8, #76133):** `oc_util::env` (`overlay`, `set`, `settle_added`) sets a name over a whole-environment map after removing its other spellings where names ignore case; used for the shell tool's fixed variables (`non_interactive`, `AGENT`, `OPENCODE`, …), the names a `shell.create.before` hook adds and the local agent CLI's environment. Environments set on top of the inherited one already compared names without case (`std::process::Command`), and the PTY builder does too. The logic takes the rule as an argument, so it is tested on every platform, plus a `cfg(windows)` test that starts a child. **Default shell (C9, #75515, #75525, #75526):** the cached default shell is reused only while the bin directory, `SHELL` and (on Windows) `COMSPEC` are unchanged and its file still exists; `select::reset()` is gone, as upstream's `resolve.reset`. **Tests:** `oc-core` `permission_path_tests.rs` (12: upstream's "Permission path rules" cases, `path_alias`, exact aliases, "settles a request once when two replies arrive together", "releases the tool when an always reply can't be saved"), `tests/permission_paths.rs` (rules and policies from a project's config through the real service), `tests/cross_session.rs` and `tests/cancel_tool.rs` (request shapes, order and refusals of create, prompt and interrupt); `oc-config` policy aliases (policy.test.ts); `oc-tools` `file_access::aliases`, the rename/move/worktree asks, the shell cache (3); `oc-util` `env` (6, one Windows-only). Full fenced suite: 5,506 passed, 1 failed, 15 ignored; the failure, `oc-backend` `local_providers` (it counts update events after a fixed wait), passes alone. **Side by side:** new group `permission270`, 12 of 12 identical against the 2.7.0 binary (absolute rules and policy statements against relative tool paths; the six session-tool requests, their failures before and after the ask, denied and default rules, "Allow always"; `external_directory` before `opencode_session_create`; `worktree_create` asked, hidden and denied by an absolute rule; a second reply's 404). Not observable there, covered by ocd's own tests: a failing save, racing replies, Windows rules and names, `SHELL` changing under a running server. Older scenarios that use these tools or reply to permissions still differ from 2.7.0 only in what other batches port (the `webfetch` tool, an instruction hash, the "tool calls already ran" wording). **Left:** (1) found by the group's first draft, not in any batch yet: in 2.7.0 a permission declined (without feedback) for a tool a Code Mode program calls reaches the program as `Error: Permission.DeclinedError`, caught or not the `execute` call completes with that text and the turn goes on; ocd fails the call with "The user declined this tool call" and interrupts the turn (`crates/oc-core/src/codemode.rs`, the `Stopper`); for a Code Mode batch. (2) The `opencode_api` permission and `fetch("opencode:///api/...")` are S10, which can rely on the aliases here. (3) Side-thread refusals and the `handoff` action in upstream's permission code are S27. (4) The plugin permission-location test and `FileWrite.authorize` for several targets are S11. (5) An older deviation kept as it is: a POSIX file name containing `\` has it shown as `/` in its permission resource (`util::slash` in `file_access.rs`; upstream only does that on Windows).
- **S9** (done): the standalone `webfetch` tool is gone and `execute` carries 2.7.0's texts (T1, T5, the `explore`
  half of T11, review question 4).
  - **`webfetch` removed (T1).** The tool, its plugin `opencode.tool.webfetch` (115 built-in plugins, was 116), its
    schema and the HTML-to-Markdown converter with its tests and fixtures are deleted (`crates/oc-tools/src/html/`,
    `tools/webfetch.rs`). Fetching is `fetch()` inside `execute`, still under the `webfetch` permission: the key, its
    config handling, the "Allow always" site rule and the prompts are unchanged. Where every `webfetch` resource is
    denied, `execute`'s description says so (`Snapshot.fetch`). A model that still calls `webfetch` gets the
    unknown-tool failure (`No tool named "webfetch" is currently available. ...`); a config that still turns the
    plugin off loads as before.
  - **`execute` texts (T5).** The description in its eight variants (full or not, REPL or not, `fetch` allowed or
    denied), the catalog header (`Everything below and `search` is a JS API for `execute`, not a direct tool; direct
    calls fail. ...`), `## Runtime API`, the "already ran" header (`The following tool calls already ran before the
    script failed:`), the hint for a script that reads `inputs` without an input block, and input-block parsing (a
    closing tag with trailing blanks, an opener never closed after code refused with the commented-tag hint, tags
    inside a multi-line template literal or block comment left as text) are 2.7.0's, byte for byte against texts
    generated from its source and against its binary.
  - **`explore` (T11).** The built-in `explore` agent allows `execute` by default, at upstream's place in its rules
    (before `subagent * deny`): it is offered `execute` with `fetch` and `search`, and `glob`, `grep`, `read`, `shell`
    and `websearch` directly.
  - **Declined asks inside `execute` (found side by side; not in the release notes).** In the 2.7.0 binary an ask the
    user rejects inside a script no longer ends the turn: the script gets an error it may catch and the model gets the
    script's result. ocd now does the same: `fetch`, a full Code Mode file read or write (`Bun.file`, `Bun.write`)
    and an agent the script starts (`agent()`, `agent.start()`) reject with an `Error` without a message, which reads
    `Error: ` when left uncaught and `Error` as a string; a Code Mode tool (`tools.shell` in full Code Mode) fails
    with `Permission.DeclinedError`. A reject with a message is unchanged, a dismissed question still ends the
    execution, and a direct tool call's rejected ask still ends the turn.
  - **Old transcripts (question 4).** A session recorded with `webfetch` calls reads, exports, replays to the model,
    forks, reverts and is drawn the same by both binaries; nothing needed changing (the clients still draw a stored
    `webfetch` call, as upstream's do). Checked twice: the imported session of `webfetch270_old_transcript`, and a
    real database written by the S8-level binary (six `webfetch` calls and one `fetch`) opened by the 2.7.0 binary and
    by ocd: list, get, messages, context, export, a new prompt, a fork and its replay, and a re-import of the export
    are identical apart from the two media tools named below.
  - **Tests.** New: `oc-codemode/tests/execute_texts_2_7_0.rs` with `fixtures/execute-texts-2.7.0.json` (the eight
    descriptions, the hint, the headers, input-block cases, all generated from 2.7.0's source);
    `agent::tests::explore_allows_execute_before_denying_subagents`;
    `codemode_bun::a_declined_permission_reaches_the_program_and_the_run_goes_on`. Updated: the catalog golden
    (regenerated from 2.7.0), `oc-core/tests/codemode.rs` (headers, the hint with the error's own lines and a
    script's own `ReferenceError`), `codemode_225.rs` (a declined `fetch` caught, thrown again and uncaught),
    `full_codemode.rs` (what `explore` is offered, no `webfetch`), `todo.rs`, `codemode_repl_session.rs`, the tool
    registry tests in `oc-tools`. Deleted with the tool: its unit tests and the converter's fixtures.
  - **Suite.** `cargo test --workspace --no-fail-fast` (fenced, once): 5 524 passed, 4 failed, 15 ignored over 353
    targets. Two failures were this batch's and are fixed, both a count of built-in plugins that the removed plugin
    lowers (`oc-backend --test plugins` `no_sidecar_without_plugins`, 33 of 33 after the fix; `oc-core --test
    openai_sign_in` `registers_the_context_caps_plugin_after_the_openai_plugin`, 9 of 9). The other two are in code
    this batch does not touch and pass when rerun alone: `oc-backend --test local_providers`
    (`discovered_providers_are_listed_and_announced`, 1 of 1 alone) and `oc-tui --lib`
    (`app::perf::perf_frame_cost_independent_of_transcript_length`, a 40 ms frame budget missed at 45.97 ms while a
    side-by-side run shared the machine; 2 of 2 perf tests alone).
  - **Side by side.** New group `webfetch270` (11 scenarios; every URL is the mock's, on loopback) against the
    official 2.7.0 binary: 11 of 11 identical (tools offered, the `execute` definition, catalog header, script
    outputs, stored calls, durable events, the requests the mock saw). `language270` rerun: 5 of 5 identical, with
    nothing left out any more. Older scenarios of the removed tool are retired (`tools22_webfetch_redirects`,
    `tools227_webfetch`, `s243_webfetch_always`) or changed (`loop_trace_headers` fetches its page through
    `execute`, `errors267_fetch_skill` lost its three `webfetch` calls; both identical against 2.7.0). The older groups that list tools, against 2.7.0:
    `optin264_media_blob_store`, `tools22_command_dollar_zero` and `s243_agents_and_git` identical;
    `stop_finish_reasons`, `stop_anthropic_finish` and seven more differ only in the hash of the Code Mode
    instructions; the rest is listed below by owner.
  - **Left for other batches.** S13: 2.7.0's bundled catalog gives the free OpenCode provider no image or video
    model, so 2.7.0 does not offer `generate_image` and `generate_video` without credentials and ocd still does (the
    only difference in the default system prompt; `webfetch270` leaves the two names out of its tool lists until
    then). S11: the `edit` tool's description. S7: the `shell` tool's description and `persistent` input. S2: the
    `subagent` tool's text about when the parent hears from the child, the shell `timeout`. S10:
    `fetch("opencode:///api/...")`, the `opencode_api` rule in plan's rules, `api/` and `api.md` in the OpenCode
    skill. S18: an MCP tool's schema keys in sorted order. S25: `file(path)` and its instruction section, the `path`
    global and `node:path` import removed, the system prompt's new first Code Mode line, the "was moved to the
    background" receipt. No owner yet: when a shell or script job finishes, 2.7.0 sends the step's
    `session.usage.updated` before the job's last `experimental.job.updated`, ocd the other way round
    (`tools22_repair_builtin`, `tools227_shell`, `fcm231_*`). After the merge: add `webfetch270` to the group list on
    line 36 of `docs/PARITY.md` and fix the totals (11 new scenarios, 3 retired).
