# ACP switch: tickets

Status: tickets, 2026-12-07. Spec: [ACP_SPEC.md](ACP_SPEC.md).
One branch and one Conventional Commit per ticket; merge to `main` when asked.
Every ticket ends with `cargo fmt --check`, `cargo clippy --all-targets`,
`cargo test`, and the checks its acceptance names.

Order: ACP-1 → ACP-2 → ACP-3 → ACP-4 → ACP-6 → ACP-5 → ACP-7 → ACP-8;
ACP-9 runs in parallel from ACP-4 and closes the epic.

```text
ACP-1 ─ ACP-2 ─ ACP-3 ─ ACP-4 ─┬─ ACP-6 ─┐
                               └─ ACP-5 ─┴─ ACP-7 ─ ACP-8
                                          ACP-9 (fake agent, E2E, regression)
```

---

## ACP-1: Feed the transcript from one agent event stream

**Labels:** refactor, chat, protocol
**Depends on:** —
**Estimate:** 1 week
**Branch:** `feat/acp-backend-seam`

**Status:** done, 2026-12-07. `cargo fmt`, `cargo clippy --all-targets`,
`cargo test` (160 passed).

### Context

pi records were applied in `ChatView::apply_record` (`src/chat.rs`) and
the reducer returns `Effect`s (`src/chat/transcript.rs:295`). ACP delivers
different shapes for the same rows, so the chat needs one event vocabulary
before a second backend exists.

### Scope

- New `src/agent/mod.rs`: `AgentEvent` (turn, assistant stream, tool calls,
  retries, compaction, extension errors, responses, UI requests, exits) and
  `AgentBackend` (`send`, `forwards_records`).
- `PiBackend` in `src/agent/pi.rs`: wraps `spawn_pi` (`src/pi.rs:469`) and
  `JsonlProcess` (`src/jsonl.rs`), translates pi records into `AgentEvent`.
- `ChatView` owns a `Box<dyn AgentBackend>`; `apply_batch`/`apply_event` keep
  behavior through the translation, and the plugin bridge still receives the
  raw records.
- `JsonlProcess::spawn_mapped` maps on the reader thread, so the UI channel
  carries `AgentEvent`s and pi's wire format stays byte-identical. ACP request
  ids belong to the ACP client (ACP-3).

### Out of scope

ACP itself, settings, sessions, UI.

### Acceptance

- A pi chat behaves exactly as before: streaming, tool rows, plugins, fork,
  export, stats.
- A unit test maps recorded pi records to events and drives the reducer to the
  rows the record path produced, including the records plugins still receive.
- No settings or UI change is visible.

---

## ACP-2: Add the Agent settings section and profile keys

**Labels:** feat, settings
**Depends on:** ACP-1
**Estimate:** 0.5 week
**Branch:** `feat/acp-settings`

**Status:** done, 2026-12-07. `cargo fmt --check`, `cargo clippy --all-targets`,
`cargo test` (164 passed); checked in the UI harness: the section, the ACP
fields, and the empty-command and bad-env errors.

### Context

Settings are flat (`src/settings.rs:99`) and the page lists sections from
`SettingsSection` (`src/hub.rs:328`). The switch needs persisted fields and a
place to edit them.

### Scope

- Settings keys: `agent_kind` (`pi`/`acp`, default `pi`), `acp_name`
  (`goose`), `acp_command` (`goose`), `acp_args` (`acp`), `acp_env` (empty),
  `acp_cwd` (`workspace`). JSONC, snake_case, defaults written on first save.
- `SettingsSection::Agent`, first after Providers: radio `pi` / `ACP service`,
  name, command, args, env fields; help text that the agent's own config owns
  providers and keys (for goose: `goose configure`).
- Validation: ACP needs a non-empty command; invalid env lines are reported in
  the field, not ignored.
- Editing the section does not respawn existing chats.

### Out of scope

Test connection (ACP-3), any spawn change (ACP-7).

### Acceptance

- Choosing ACP, entering `goose`/`acp`, saving and reopening Settings shows the
  same values; the file contains the new keys.
- With `agent_kind = "pi"` nothing in the app changes; smoke test on a pi chat.
- Args split on whitespace and `K=V` env lines have unit tests.

---

## ACP-3: ACP transport, handshake and Test connection

**Labels:** feat, protocol
**Depends on:** ACP-2
**Estimate:** 1 week
**Branch:** `feat/acp-handshake`

**Status:** done, 2026-12-07. `cargo fmt --check`, `cargo clippy --all-targets`,
`cargo test` (176 passed, 1 ignored live test); the live test and the UI
`Test connection` report `goose 1.61.1`, protocol 1, `loadSession`, sessions
`list/delete/close`; bad command, non-zero exit with stderr, timeout and page
close were checked; the child is reaped on every path.

### Context

ACP stdio is NDJSON JSON-RPC 2.0: requests carry ids, notifications do not,
and the agent may send requests to the client. The first user-visible signal
of a working connection is the Test button.

### Scope

- `src/agent/acp/transport.rs`: NDJSON reader/writer, id allocation, pending
  requests with timeouts, server-to-client request dispatch (unknown methods
  answered with `-32601`), stderr tail.
- `src/agent/acp/client.rs`: `initialize` with `protocolVersion: 1` and
  client capabilities `fs.*: false`, `terminal: false`; parse `agentInfo`,
  `authMethods`, `loadSession`, `promptCapabilities` (image, embedded context)
  and `sessionCapabilities` (list, close) from the response.
- Test connection button: spawn the configured command in the foreground (no
  chat), initialize, show agent name/version, negotiated version and a
  capability summary; kill and reap the child.
- Failures (missing executable, non-zero exit, `initialize` error, timeout)
  render as the existing connection banner with the stderr tail.

### Out of scope

Sessions and prompts.

### Acceptance

- Test with `goose`, `acp` shows `goose 1.61.1`, protocol version 1,
  `loadSession` and sessions `list/delete/close`.
- Test with a bad command reports the OS error; an `initialize` error object
  is shown verbatim in the banner.
- The child process is gone after Test (checked with `pgrep`).

---

## ACP-4: Prompt turn with streaming updates

**Labels:** feat, protocol, chat
**Depends on:** ACP-3
**Estimate:** 1.5 weeks
**Branch:** `feat/acp-prompt`

**Status:** done, 2026-12-07. `cargo fmt --check`, `cargo clippy --all-targets`,
`cargo test` (194 passed, 2 ignored live tests). Live `goose acp` prompt
streamed `ok` and settled (`stopReason=end_turn`); the UI harness checked a
streaming answer, a shell tool row, Esc cancel (`Run stopped.`), a SIGKILL exit
banner, respawn, and a prompt error shown as a notice.

### Context

The chat's core is the prompt turn: send content, render updates, end on the
response's `stopReason`, cancel on Stop.

### Scope

- `session/prompt`: text blocks from the composer, image blocks from
  `attachments.rs`, resource links for @-mentions (absolute paths).
- `session/update` mapping into `AgentEvent` → rows: user/agent message
  chunks, thought chunks, `tool_call`/`tool_call_update`, plan, compaction,
  notices, `available_commands_update`, `usage_update`.
- Turn end on the `session/prompt` response (settled, "finished", queue
  advance); `session/cancel` from Stop; errors as notices.
- Unknown update variants ignored with a debug line.
- A chat opened with `agent_kind = acp` spawns the configured command and
  creates a session (`session/new` with `cwd` = workspace, `mcpServers: []`).

### Out of scope

Permission dialogs (ACP-6), session list/load (ACP-5), model pickers.

### Acceptance

- A goose prompt streams text; a tool call shows as a row and updates status.
- Stop sends `session/cancel` and the turn ends without a stuck spinner.
- A controller that exits mid-turn surfaces as an exit banner; a new prompt is
  possible after respawn.
- Fixture tests cover every mapped update and an unknown variant.

---

## ACP-5: ACP session list, load and close

**Labels:** feat, protocol, sessions
**Depends on:** ACP-4
**Estimate:** 1 week
**Branch:** `feat/acp-sessions`

**Status:** done, 2026-12-07. `cargo fmt --check`, `cargo clippy --all-targets`,
`cargo test` (210 passed, 4 ignored). Live `session/list` returned 10 goose
sessions; one was loaded read-only with 76 replay events and no prompt. The UI
harness showed the ACP sidebar with titles, ages and metadata, reopening a
session with its history, while pi sessions stayed unchanged.

### Context

The sidebar, session links and search assume pi's JSONL directories
(`src/sessions.rs:32`). ACP exposes its own list and replay.

### Scope

- `SessionSource` trait; `PiSessions` keeps the current scan; `AcpSessions`
  uses `session/list` (title, `updatedAt`, `_meta.providerId/modelId`).
- Sidebar reads the source of the selected `agent_kind`; a chat stores its
  backend and session id.
- Open a goose session: `session/load` and replay updates into rows before
  the call returns; a follow-up prompt keeps the session id.
- `session/close` when a tab with an ACP chat closes; `session/delete` stays
  out (no UI yet).
- Search for ACP: titles only; the pi file search is unchanged.

### Out of scope

Migrating pi sessions into goose or the reverse.

### Acceptance

- The sidebar lists goose sessions with titles and ages; opening one shows
  history and continues the same session.
- pi sessions are still listed when `agent_kind = "pi"`; switching does not
  delete or rewrite either store.
- A session load that fails (unknown id) shows a notice and leaves a usable
  empty chat.

---

## ACP-6: Permission dialog for tool approvals

**Labels:** feat, chat, security
**Depends on:** ACP-4
**Estimate:** 0.5 week
**Branch:** `feat/acp-permissions`

**Status:** done, 2026-12-07. `cargo fmt --check`, `cargo clippy --all-targets`,
`cargo test` (199 passed, 2 ignored). A scripted ACP child through the UI
harness showed Allow, Reject (`Rejected by the user.`), a queued second request,
Stop with `Cancelled.`, exactly one reply per request and no leaked child.

### Context

ACP agents call `session/request_permission` from the agent side and block the
turn until the client answers. Without it, a tool-first turn hangs.

### Scope

- Answer `session/request_permission` with the options the request supplies
  (allow once/always, reject once/always; labels from the request).
- Dialog in the `src/chat/dialog.rs` family; one request per session at a
  time, later ones queued; `esc` = reject once; the turn cannot settle while a
  request is open.
- Allowed/denied outcomes render as a tool row status change, not a notice.

### Acceptance

- A goose turn with an approval-required tool shows the dialog; Allow runs the
  tool, Reject ends the tool call as rejected and the turn continues.
- Closing the app or cancelling the turn rejects the pending request.
- Unit test: request → queue → answer mapping, including cancel.

---

## ACP-7: Switch protocols per chat

**Labels:** feat, chat, settings
**Depends on:** ACP-5, ACP-6
**Estimate:** 1 week
**Branch:** `feat/acp-switch`

**Status:** done, 2026-12-07. `cargo fmt --check`, `cargo clippy --all-targets`,
`cargo test` (215 passed, 4 ignored). The UI harness showed a pi chat and a
goose chat side by side across a setting switch: badges, `Message goose…`, no
model/thinking/compact/plugin controls or pi-only shortcuts in the ACP chat,
and a pi chat restarted while the setting was ACP stayed pi.

### Context

The setting must change what new chats do without breaking chats that are
already running.

### Scope

- `spawn_agent(profile, workspace, session)` chooses `PiBackend` or
  `AcpBackend`; new chats read `agent_kind` at creation.
- Each chat keeps its backend and session id; the sidebar opens pi sessions
  with pi and ACP sessions with ACP.
- Agent badge in the chat header (`pi` or `acp_name`); connection banner
  names the agent.
- Capability-based UI: hide model picker/thinking unless the agent exposes
  modes; hide plugin views, fork/clone and export for ACP chats.
- Switching the setting while a chat runs leaves it running; a notice on the
  Settings page says the change applies to new chats.

### Acceptance

- Toggle pi → goose → pi; new chats follow the setting, the running chat is
  untouched, and no chat loses its history.
- ACP chats hide pi-only controls; pi chats show them.
- Automation run: two chats, one per backend, side by side.

---

## ACP-8: goose profile and first-run flow

**Labels:** feat, settings
**Depends on:** ACP-7
**Estimate:** 0.5 week
**Branch:** `feat/acp-goose`

**Status:** done, 2026-12-07. `cargo fmt --check`, `cargo clippy --all-targets`,
`cargo test` (227 passed, 4 ignored). A live goose prompt returned `ok`; the
header showed `openai/deepseek-v4.1-flash-1017`; with an isolated unconfigured
HOME the chat showed `goose needs a provider` and Authenticate opened a terminal
on `goose configure`; goose's advertised `/compact` appeared live. README covers
the keys and setup.

### Scope

- Defaults: `goose`, `acp`, `cwd = workspace`.
- Auth: when `initialize` returns `authMethods`, an "Authenticate" action runs
  the advertised terminal flow (`goose configure`) in the integrated terminal
  and reconnects.
- Show `providerId/modelId` from `session/list` `_meta` in the chat header;
  no model switching in v1.
- Slash commands from `available_commands_update`; `/compact` works if the
  agent advertises it.
- README: settings keys and the goose setup note.

### Acceptance

- Fresh machine with goose configured: Test, new chat, prompt, tool approval,
  session reload all work without manual edits to pi-gpui settings.
- Without a provider, the app shows the agent's auth banner and the action
  opens a terminal running `goose configure`.

---

## ACP-9: Fake agent, end-to-end and regression tests

**Labels:** test, protocol
**Depends on:** ACP-4 (starts there, closes after ACP-8)
**Estimate:** 1 week
**Branch:** `feat/acp-tests`

**Status:** done, 2026-12-07. `cargo fmt --check`, `cargo clippy --all-targets`
with `-D warnings`, `cargo test` (241 passed, 4 ignored) and all four ignored
live tests pass. The fixture is `tests/fake_acp.py` plus the in-crate
`src/agent/acp/fake.rs` (18 scenarios, exactly-once replies, no leaked
children). E2E: goose Test connection; scripted allow/reject/cancel; scripted
list/load with zero prompts; read-only real goose list/load with an unchanged
session DB; one pi prompt in an isolated HOME streamed normally. No
`_goose/unstable` method is used.

### Scope

- `tests/fake_acp.rs`: a scripted ACP agent over pipes — initialize, new,
  prompt with chunks and tool calls, permission request, cancel, load replay,
  error responses, exit mid-turn.
- Integration tests for the client against the fake agent; settings parsing
  and command-line/env parsing tests.
- Automation runs (`docs/MAC_UI_CHECKS.md`): Test connection against
  `goose acp`, a prompt with one tool call and a permission, session list and
  load; one pi chat as a regression.
- Docs: `ACP_SPEC.md` status updated, `README.md` settings table, changelog
  subject `feat(chat): talk to ACP agents such as goose`.

### Acceptance

- `cargo test` covers the fake-agent matrix; no test needs a network or a
  configured model.
- The automation checklist passes on macOS with goose installed; the pi
  regression run is attached to the ticket.

---

## Epic definition of done

Status: all nine tickets are done (2026-12-07); the branches are stacked on
`feat/acp-tests` and wait for the merge to `main`.

- Spec acceptance criteria 1–8 all observed on the installed bundle.
- pi remains the default; a user who never opens the Agent section sees no
  change.
- No `_goose/unstable/*` method is required for the v1 path.
- Every ticket is one Conventional Commit and its branch is merged to `main`
  after the checks pass.