# Agent protocol switch: pi RPC or an external ACP agent

Status: implemented, 2026-12-07. Reference agent: goose 1.61.1 (`goose acp`),
verified against `initialize`, `session/list`, prompt streaming, permissions
and replay on this machine. All nine tickets in [ACP_TICKETS.md](ACP_TICKETS.md)
are done; their branches are stacked and await the merge to `main`.

The app talks to pi over `pi --mode rpc` (`src/pi.rs:469`). The goal is a
settings switch that keeps pi as the default and lets a new chat talk to an
external agent over the Agent Client Protocol (ACP v1, JSON-RPC 2.0 over
stdio). The first target is goose; the setting is a command, so any ACP agent
that starts on stdio fits the same path.

## Goals

- Settings → Agent: choose `pi` or an ACP service (command, args, env, name).
- After the switch, new chats spawn the chosen ACP agent and speak ACP v1
  (`initialize`, `session/new|load|list|prompt|cancel`, `session/update`,
  `session/request_permission`).
- goose works end to end: prompt streaming, tool calls, permission prompts,
  session list, session load with replay, cancel.
- The pi path is unchanged: plugins with UI, fork/clone, HTML export, pi auth
  and updates stay as they are when `agent_kind` is `pi`.
- A running chat keeps the protocol it was started with; the switch applies to
  new chats and to the session list.

## Non-goals (this iteration)

- Replacing pi's plugin UI (`view.open`, `extension_ui_request`) for ACP
  chats; those controls are hidden, not emulated.
- fork/clone, HTML export and pi's `get_*` commands for ACP chats.
- ACP over HTTP/WebSocket (`goose serve`), fs delegation (`fs/*`) and terminal
  delegation (`terminal/*`); the client advertises both as unsupported.
- More than one configured ACP service at a time.
- Full-text search inside ACP sessions; the first version searches titles
  from `session/list`.

## Current state (measured)

- Transport: `src/jsonl.rs` (198 lines) spawns a child, reads NDJSON on
  stdout on a thread, queues up to 1024 records, keeps a 40-line stderr tail.
- pi commands sent: `prompt`, `abort`, `set_model`, `set_thinking_level`,
  `compact`, `fork`, `clone`, `set_session_name`, `get_state`,
  `get_messages`, `get_entries`, `get_session_stats`,
  `get_last_assistant_text`, `get_fork_messages`, `get_commands`,
  `get_available_models`, `get_available_thinking_levels`, `export_html`.
- pi records consumed: `message_start|update|end`, `text_delta`,
  `thinking_*`, `toolcall_delta`, `tool_execution_start|update|end`,
  `agent_start`, `agent_settled`, `compaction_start|end`, `model_change`,
  `session_info`, `response`, `extension_ui_request`.
- The reducer is already window-free: `Transcript::apply_record`
  (`src/chat/transcript.rs:295`) returns `Effect`s; `ChatView::apply_effect`
  (`src/chat.rs:1315`) does the window-side work.
- Sessions are read from pi's session directories (`src/sessions.rs:32`,
  `session_directories` at `src/sessions.rs:72`); the sidebar, session links
  and session search all assume pi JSONL files.
- Settings are a flat serde struct (`src/settings.rs:99`), saved as JSONC with
  snake_case keys in `~/Library/Application Support/pi-gpui/settings.json`
  (`src/settings.rs:383`). Settings sections are an enum
  (`src/hub.rs:328`): Providers, Appearance, Notifications, Fonts, plugins.
- pi version gating lives in `src/pi.rs` (`MIN_PI`, `TESTED_PI`).

## Reference agent: goose (verified 2026-12-07)

- `goose 1.61.1`; `goose acp` is "Run goose as an ACP agent server on stdio".
- `initialize` with `protocolVersion: 1` returns
  `agentCapabilities.loadSession = true`,
  `promptCapabilities.image = true`, `embeddedContext = true`,
  `mcpCapabilities.http = true`,
  `sessionCapabilities: { list, delete, close }`, and
  `agentInfo: { name: "goose", version: "1.61.1" }`.
- `session/list` returns `sessionId`, `cwd`, `title`, `updatedAt`, and
  `_meta` with `messageCount`, `createdAt`, `providerId`, `modelId`.
- Sessions live in SQLite (`~/.local/share/goose/sessions/sessions.db`), but
  the client never reads it: list and load go through ACP.
- Config and auth live in `~/.config/goose` (`config.yaml`,
  `permission.yaml`); `authMethods` advertises a terminal flow
  (`goose configure`).
- Goose-specific methods are `_goose/unstable/*` (providers, recipes, skills,
  session export). The first version uses none of them.

## User stories

1. In Settings, choose ACP, set name `goose`, command `goose`, args `acp`,
   press Test: the app reports `goose 1.61.1` and the negotiated capabilities.
2. Start a chat: the prompt streams, tool calls appear with status, a tool
   that needs approval asks, Stop cancels the turn.
3. The sidebar lists goose sessions with title and age; opening one replays
   its history and continues.
4. Switch back to pi: new chats use `pi --mode rpc` again; pi features
   (plugins, fork, export) are back.
5. A chat started before the switch keeps working on its own protocol.

## Settings

New keys in `Settings` (`src/settings.rs`), written and parsed as JSONC:

| Key | Type | Default | Meaning |
|---|---|---|---|
| `agent_kind` | `"pi" \| "acp"` | `"pi"` | Which backend new chats use |
| `acp_profiles` | array of objects | one goose profile | ACP services: `name` (label), `command`, `args`, `env` |
| `acp_active` | string | `"goose"` | Label of the profile new chats use; falls back to the first profile |
| `acp_cwd` | `"workspace"` | `"workspace"` | Working directory for `session/new`; later values may name a setting |

Validation: `agent_kind = "acp"` requires at least one profile with a non-empty
`command`; a missing executable or a failed `initialize` shows the connection
error banner with the stderr tail, the same way a missing pi does today.
Settings files written before profiles existed (`acp_name`, `acp_command`,
`acp_args`, `acp_env`) are read as one profile.

UI (Settings → Agent, first section after Providers):

- Two options, `pi` and `ACP service`.
- When ACP: the profile list (cards with name, command, args, env), one marked
  `Active`, `Add profile`, `Add rpi preset` (pi-rust's `rpi --acp`, with
  `PI_CODING_AGENT_DIR` prefilled), and a per-profile `Test connection` that
  spawns the command, sends `initialize`, and shows `agentInfo`, the protocol
  version and the capability summary; the child is killed afterwards.
- A short note: "Sessions and permissions are managed by the agent; the
  agent's own config (for goose, `goose configure`) sets providers and keys."

## Design

### Backend seam

New module `src/agent/`:

```text
AgentEvent   turn_started/ended, assistant_started/update/ended,
             tool_started/updated/ended, retry_started/ended,
             compaction_started/ended, extension_error, response,
             ui_request, other, malformed, exited
AgentBackend { send(command), forwards_records() }

spawn(profile, workspace, session) ->
    (Box<dyn AgentBackend>, Receiver<AgentEvent>)
```

- `PiBackend` wraps today's `spawn_pi` and `JsonlProcess`, translating pi
  records into `AgentEvent`; transcript events carry the app's record shapes
  (`message`, `tool_execution_*`), which the row builder and the plugin bridge
  already read, and an ACP client maps its updates into the same shapes.
- `AcpBackend` is the new client.
- `ChatView` owns a backend and turns `AgentEvent`s into the rows and effects
  it already produces; the transcript reducer keeps its behavior, with the
  translation moved behind the backend.
- `JsonlProcess::spawn_mapped` runs the mapping on the reader thread, so the
  UI channel carries `AgentEvent`s and pi's wire format stays byte-identical.
  ACP request ids live in the ACP client (ACP-3), not in pi's transport.

### ACP client

- Framing: NDJSON, one JSON-RPC 2.0 message per line, ids for requests,
  notifications without ids (ACP transports spec, stdio).
- Client capabilities advertised: `fs.readTextFile: false`,
  `fs.writeTextFile: false`, `terminal: false`. From the initialize response we
  use `loadSession`, `promptCapabilities.image`/`embeddedContext` (attachments
  are already sent to pi), and `sessionCapabilities.list/close`.
- Flows: `initialize` → `session/list` (sidebar) → `session/new` or
  `session/load` (replay) → `session/prompt` → updates → response with
  `stopReason` → optional `session/close` on tab close; `session/cancel` from
  Stop.
- The `session/prompt` response ends the turn: settled, queue advance and
  "finished" notifications hang off it, like `agent_settled` does today.
- Prompts are content blocks: text, image (from `attachments.rs`), resource
  links for @-mentions.
- Unknown `session/update` variants are ignored with a debug line, never a
  notice storm.

### Update mapping

| ACP `session/update` | Rows / effects |
|---|---|
| `user_message_chunk` | user row (replay only) |
| `agent_message_chunk` | assistant text delta |
| `agent_thought_chunk` | thinking block |
| `tool_call` | tool row start (title, kind, locations, rawInput) |
| `tool_call_update` | status, output, diff content, locations |
| `plan` | plan row (the existing plan block) |
| `available_commands_update` | slash menu |
| `current_mode_update` | thinking/mode chip, if the agent exposes modes |
| `usage_update` | context usage in the composer footer |
| compaction update | the existing compaction rows |
| notice | notice row (Tone by level) |

### Permissions

`session/request_permission` is answered by a dialog (`src/chat/dialog.rs`
style) with the supplied options: allow once, allow always, reject once,
reject always (labels from the request). The dialog queues per session; a
turn cannot finish while a request is unanswered. `esc` rejects once.

### Sessions

`SessionSource` trait with two implementations:

- pi: the current directory scan (`src/sessions.rs`) and JSONL metadata.
- ACP: `session/list` results, `title`/`updatedAt`; open via `session/load`,
  which replays `session/update`s into rows before the call returns.

The sidebar shows the source of the selected `agent_kind`. A chat records its
backend and session id, so a pi chat stays a pi chat after a switch. Session
links (`session_links.rs`) and search stay pi-only; ACP search is titles only.

### UI by capability

| Control | pi | ACP |
|---|---|---|
| Model picker | pi's models | hidden in v1 (agent config owns it) |
| Thinking level | pi's levels | hidden unless the agent sends modes |
| Plugins sidebar/settings | shown | hidden |
| fork/clone/export | shown | hidden |
| Session search | files | titles from `session/list` |
| Agent badge | "pi" | `acp_name` |

## Acceptance criteria

1. Settings → Agent exists; `pi` is the default and nothing changes for it.
2. With `agent_kind = "acp"`, `goose`, `acp`, Test shows `goose 1.61.1`,
   protocol version 1 and `loadSession`, `session.list`, `session.close`.
3. A new chat spawns `goose acp`, streams an answer, renders tool calls,
   answers a permission request, and Stop sends `session/cancel`.
4. The sidebar lists goose sessions; opening one replays history and a
   follow-up prompt keeps the same ACP session id.
5. Switching back to `pi` makes new chats spawn `pi --mode rpc`; plugins,
   fork/clone and export work again.
6. A chat started before the switch is not interrupted by it.
7. JSON-RPC errors, a killed agent and stderr output surface as the current
   connection states (banner, notice, exit), not panics.
8. `cargo fmt --check`, `cargo clippy --all-targets`, `cargo test` pass; the
   installed bundle drives goose through the automation harness
   (`docs/MAC_UI_CHECKS.md`).

## Test plan

- Unit: NDJSON framing and id correlation; `session/update` mapping fixtures
  for every row type; settings parsing/defaults; command line parsing
  (whitespace args, `K=V` env).
- Integration: a fake ACP agent in `tests/` (a small JSON-RPC loop over
  pipes) covering initialize, new, prompt, cancel, permission, load replay,
  error responses, and a killed process.
- End to end: `goose acp` in the automation harness — Test connection, new
  session, prompt with one tool call, permission dialog, session list, load.
- Regression: the pi path is checked with the existing 158 tests plus one
  automation run of a pi chat.

## Rollout and risks

- Default stays `pi`; ACP is opt-in and documented in README settings.
- Risks: ACP is young — the client must tolerate unknown updates and
  capabilities; goose's `_goose/unstable/*` may change, so v1 uses none of
  them; permission requests block a turn, so the dialog ships with the first
  prompt turn, not after; pi's plugin UI has no ACP equivalent and is hidden,
  not emulated.