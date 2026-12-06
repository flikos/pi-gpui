# A testable state machine, then smaller files

Status: plan, 2026-12-06. Steps 1–5 done: the transcript reducer and its
`Effect`s (`src/chat/transcript.rs`), extension tests with a CI job, fmt and
clippy in CI, and the `hub`/`chat` splits. Step 6 waits for a measured
complaint, as the plan says.

The point is not to "apply patterns". Three things cost us now: the pi → rows
mapping cannot be tested without a window, the two god types own everything,
and CI checks less than `CONTRIBUTING.md` asks for. Each step below is done
only if the one before it proved it is worth the change.

## What is measured today

- 42k lines of Rust. `src/hub.rs` 6,547 and `src/chat.rs` 5,153 — 28% of the
  project in two files, one type each (`HubView`, `ChatView`).
- 146 `#[test]`, but `src/chat.rs` has 9 and `src/hub.rs` has 0. The tested
  parts are helpers (`tool_detail`, blocks, durations), not the protocol.
- The protocol lives in `ChatView`: `apply_batch` (1,309), `apply_record`
  (1,376), `apply_response` (1,590), the `tool_execution_update|end` branch,
  `apply_message_update` (2,660), `apply_assistant_end` (2,682),
  `finish_streaming`, `running_summary`/`finish_summary`, `push_notice` — about
  500 lines that turn pi's RPC events into rows.
- Inside that region `cx` appears 6 times (3 `emit`, clipboard,
  `open_with_system`, `notify`). The entanglement is not the context: it is the
  helper calls (`plugins`, `request_stats`, `send_all`, `open_plugin_view`,
  `finish_summary`).
- CI runs `cargo test --locked` and the bundle on Linux and macOS.
  `cargo fmt --check` and `cargo clippy` run only if a person remembers
  (`CONTRIBUTING.md` asks for both locally).
- `extensions/pi-gpui-agent.ts` holds 534 lines of rules the app depends on
  (permission modes, plan mode, `/goal`, `isReadOnlyCommand`) and no test.
- No coverage measurement. `docs/BENCHMARKS.md` covers startup and memory, not
  frames or streaming.

## Not doing

- No DI containers, repositories, or traits that exist for a future caller.
- No rewrite towards "clean architecture": 14 `impl Render` in the whole app
  means the layering is not the bottleneck, the two 5k-line types are.
- No moving files before tests exist: a mechanical split without tests only
  hides where behaviour changed.

## Steps

### 1. Pure record functions with fixture tests (~1–2 h)

New `src/chat/records.rs` (later folded into `transcript.rs`): no `gpui`, no
plugin registry, functions that take `&mut [Row]` (or `&mut Vec<Row>`) and a
record:

| Function | Moved from |
|---|---|
| `start_assistant` | the `message_start` branch's row push |
| `update_assistant` | `ChatView::apply_message_update` |
| `end_assistant` | `ChatView::apply_assistant_end` |
| `finish_streaming` | `ChatView::finish_streaming` |
| `start_tool` | the `tool_execution_start` row push (links passed in) |
| `apply_tool_result` | the `tool_execution_update\|end` row mutation (link rules and "is the log viewer on this row" passed in) |
| `start_compaction`, `running_summary`, `finish_summary` | the compaction branches |
| `notice` | `ChatView::push_notice` |

`ChatView` keeps three-line wrappers, so behaviour is unchanged and the plugin
and `cx` parts stay where they are. Tests build rows from record shapes pi
documents (`message_update` with `assistantMessageEvent`, `tool_execution_*`,
`message_end`, `compaction_*`).

Done when: `cargo test records::` covers text and thinking deltas, `message_end`
replacing deltas and reporting `stopReason`, tool preview vs. newest lines
(`bash` and not), the log file and images, `Done`/`Failed`, a compaction row
finishing once, and blank notices; plus one manual run with a tool call and a
compaction.

### 2. Pull the reducer out of `ChatView` (~0.5–1 day)

`records::*` become methods of a `Transcript` struct that owns `rows`,
`active_assistant`, `tool_rows`, `running`, `pending_prompt`, `compacting`.
Side effects return an `Effect` value instead of taking `cx`:
`RequestStats`, `SendAll(Vec<Value>)`, `OpenPluginView`, `PluginToolStarted`,
`EmitChanged`, `DialogClosed`.

Done when the module imports neither `gpui` nor `crate::plugins`, the fixtures
run through `Transcript` alone, and `ChatView` only applies the effects it gets
back. This is also the piece the TUI analysis called the blocker: the same
reducer is what a headless client would drive.

### 3. Tests for the app's extension (~2 h)

`node --test` (no new dependencies) over `extensions/pi-gpui-agent.ts`:
`isReadOnlyCommand` on the commands that matter, permission mode resolution
(chat modes file → environment → settings), plan mode on/off, goal state. Add a
CI job that runs it.

### 4. Make CI check what `CONTRIBUTING.md` asks (~15 min)

`cargo fmt --check` and `cargo clippy --all-targets -- -D warnings` in
`.github/workflows/ci.yml` and `ci-macos.yml`, after fixing whatever they
report once.

### 5. Split the two god files, mechanically (~1 day, after 1–4)

`hub.rs` → `hub/{sessions,workspaces,title_bar,settings_page,commands,updater}.rs`,
`chat.rs` → `chat/{render,composer,input}.rs`. Moves only, no signature changes;
the tests from steps 1–2 are what makes this safe.

### 6. Measure before optimising (when there is a complaint)

A benchmark for what actually stutters: time to paint N streamed deltas,
scrolling a long tool output, plugin frames. `docs/GPUI_STYLE_GUIDE.md` records
one measured case (a spinner costing 25–33% of a core), so measure the path
first and fix only what the numbers point at.

## Order and why

1 → 2 → 3 → 4 → 5 → 6. Tests before moves, reducer before splits, CI before
the split so a mechanical move cannot quietly break something, and no
performance work until something is measured to be slow.

## Risks

- **Fixtures are shapes, not a recording.** They come from pi's RPC docs and
  from what the code expects, so an edge case pi actually sends can be missing.
  Mitigation: capture one real `pi --mode rpc` stream as a fixture once step 1
  works, and keep it.
- **Step 2 touches the render path**, because rendering reads `rows` everywhere.
  Mitigation: `Transcript` exposes its rows read-only; do the move in one
  commit, guarded by step 1's tests.
- **Step 2 may take twice as long** if `log_viewer`/`log_finished`, the dialog
  queue and the plugin views resist the `Effect` split. If so, stop after step 1
  and keep the tests: they stand alone.
- **Effort estimates are by reading headers and metrics**, not by having done
  the refactor once.