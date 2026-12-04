# Spec: integrated terminal drawer

Status: implemented in 0.2.15 (see the three `feat(terminal)` commits)
Source: ported from the `windows` branch of `pyoid/crust` (MIT, same copyright
holder as this repo). The fork's terminal engine is lifted with its tests; the
drawer UI is adapted to this app's style. See the provenance note at the end.

## Problem Statement

While working with pi in the app, the user constantly needs a shell: run tests,
inspect git state, build, poke at files. Today that means leaving the app for an
external terminal, losing the chat context, and copying output back by hand.
pi's own tool steps are not an interactive shell, and there is no way to run a
command yourself in the project without switching windows.

## Solution

An integrated terminal in a drawer below the chat, toggled with ⌘J (Ctrl+J on
Linux). It runs the user's real shell in the project's folder, keeps one set of
terminal tabs per project, paints in the app's theme, and lets the user send a
terminal selection into the chat composer as a fenced code block. The VT
parsing, grid state and PTY come from `alacritty_terminal` (the same crate Zed
embeds); the grid is painted with gpui's text system, so the terminal looks and
behaves like the rest of the app. No new settings keys: the terminal uses the
existing code font settings.

## User Stories

1. As an app user, I want to toggle a terminal below the chat with ⌘J, so that I can run shell commands without leaving the app.
2. As an app user, I want the terminal to open in the current chat's project folder, so that commands run against the right code.
3. As an app user, I want the terminal to run my own shell ($SHELL), so that my aliases, prompt and environment work as usual.
4. As an app user, I want opening the terminal to focus it, and closing it to return focus to the chat composer, so that I can keep typing in the right place.
5. As an app user, I want Ctrl+letter keys (Ctrl+R, Ctrl+W, …) to reach the shell instead of triggering app shortcuts, so that shell keybindings work normally inside the terminal.
6. As an app user, I want ⌘ shortcuts to keep working while the terminal is focused, so that I can still toggle the drawer or open the palette from the terminal.
7. As an app user, I want to copy a selection with ⌘C (Ctrl+Shift+C on Linux) and paste with ⌘V (Ctrl+Shift+V on Linux), so that clipboard habits from other terminals carry over.
8. As an app user, I want Ctrl+C to copy when there is a selection and interrupt the running program when there is none, so that both habits work as in Windows Terminal.
9. As an app user, I want right-click to copy the selection, or paste when nothing is selected, so that mouse-only clipboard use works.
10. As an app user, I want double-click to select a word and triple-click to select a line, so that I can grab output quickly.
11. As an app user, I want pasted text to arrive with carriage-return line ends and bracketed-paste markers when the program asks for them, so that multiline pastes behave correctly in shells and editors.
12. As an app user, I want a pasted end-marker inside the text to be stripped, so that a paste cannot be terminated early by its own content.
13. As an app user, I want the mouse wheel to scroll the terminal's history, so that I can read earlier output.
14. As an app user, I want the wheel to send arrow keys instead when a full-screen program (vim, less) is running, so that those programs scroll themselves.
15. As an app user, I want to drag the drawer's top edge to resize it, so that I can give the terminal more or less room.
16. As an app user, I want the drawer height to survive an app restart, so that my layout is kept.
17. As an app user, I want the drawer to never grow past three quarters of the window and never shrink below a usable minimum, so that the chat stays visible and the terminal stays usable.
18. As an app user, I want to open several terminal tabs per project (⌃⇧`), so that I can run a build in one and a shell in another.
19. As an app user, I want each tab to show the shell's name and a close button, so that I can tell tabs apart and close them individually.
20. As an app user, I want a tab to close itself when its shell exits, with focus moving to the next tab or back to the chat, so that dead tabs do not pile up.
21. As an app user, I want the same terminals to stay open when I switch between chats of the same project, so that long-running commands are not interrupted by chat navigation.
22. As an app user, I want the drawer to show (and start, if needed) the other project's terminals when I switch to a chat of another project while it is open, so that the terminal always matches the project I am looking at.
23. As an app user, I want an "Add to chat" button (⌘⇧A) to appear when I have a selection, so that I can send terminal output to pi as a fenced code block without retyping it.
24. As an app user, I want the inserted block to use a longer fence when the output itself contains triple backticks, so that nested code fences do not break the message.
25. As an app user, I want focus to return to the composer after "Add to chat", so that I can immediately write the question about the output.
26. As an app user, I want the terminal's colors to follow the active theme, light or dark, so that it matches the rest of the app and stays readable.
27. As an app user, I want programs that redefine colors (OSC 4) or query them to get correct answers, so that themed CLI tools render as intended.
28. As an app user, I want the full 256-color table and truecolor to work, so that colorful output (ls, git, cargo) looks right.
29. As an app user, I want bold, italic, underline (including wavy), strikethrough, dim and inverse text to render, so that formatted output is not lost.
30. As an app user, I want wide characters (CJK, emoji) to occupy two columns without misaligning the rest of the row, so that international output stays aligned.
31. As an app user, I want the cursor to show as block, beam or underline as the program asks, and as a hollow block when the terminal is unfocused, so that I can see where input goes and whether the terminal has focus.
32. As an app user, I want typing or pasting to jump back to the bottom and drop the selection, so that I always see the prompt when I input.
33. As an app user, I want fast output (e.g. `yes` or a big build log) to repaint at most once per frame, so that the app stays responsive under load.
34. As an app user, I want the terminal to resize its grid when the drawer or window changes size, so that programs see the correct dimensions.
35. As an app user, I want a clear notice when a shell cannot be started, so that I know why the drawer stayed closed instead of seeing nothing happen.
36. As an app user, I want shells to be terminated when their tab closes or the app quits, so that no orphan processes linger.
37. As an app user, I want the drawer hidden while the settings or search page is open, so that it belongs to the chat view only.
38. As an app user, I want the terminal unavailable when no chat is open, so that there is always a well-defined project folder behind it.
39. As a Linux user, I want the same features with Ctrl-based shortcuts translated by the app's existing key convention, so that the terminal feels native on Linux too.
40. As a developer using the app, I want to run a quick command (git status, a test) mid-conversation and keep the output visible while pi works, so that I can verify pi's claims myself.

## Implementation Decisions

- **Engine: `alacritty_terminal` 0.26, default features off.** Pure Rust, on
  crates.io, provides VT parsing, grid, selection, scrollback, PTY and the
  event loop. Ghostty was evaluated and rejected: its embeddable core
  (`libghostty-vt`) is a Zig library with an alpha C API, no PTY layer, no Rust
  bindings, and would force a rewrite of the whole engine plus a Zig toolchain
  in CI. The fork's engine is written against alacritty's API and is lifted
  with its tests.
- **Lift, don't rewrite, the engine module.** It is self-contained: depends
  only on the crate, the UI prelude/theme colors, the key-binding helper and
  the code-font settings, all of which already exist here with the same names.
  The Windows-only shell selection (pwsh/powershell) is dropped; `$SHELL` with
  a `/bin/sh` fallback stays. The non-macOS guard that binds Ctrl+letters to
  no-action inside the terminal context is kept (it applies to Linux too);
  j/k/v remain excluded so drawer toggle, palette and paste still work.
- **Drawer, not a dock panel.** The terminal lives in a resizable drawer below
  the chat in the main column. The dock keeps its existing panels (Sessions,
  Files, Changes); no panel kind is added. "Drawer" is the canonical term for
  this surface, distinct from "panel".
- **Terminal tabs are per project, in memory, for the app's lifetime.** A map
  from workspace path to a tab set; switching chats of the same project keeps
  the terminals; switching projects with the drawer open starts that project's
  terminal if needed. Tabs are not persisted across restarts.
- **Drawer height persists** as an additive field in the existing hub state
  JSON (state version unchanged; old files load fine). Minimum height 120px,
  default 280px, capped at 75% of the window.
- **Keybindings through the existing key convention** (macOS-style in code,
  translated on Linux): ⌘J toggle, ⌃⇧` new tab, ⌘⇧A add selection to chat;
  copy/paste bound in a dedicated Terminal key context. All three chords are
  currently free in the app.
- **Rendering stays gpui's.** One shaped line per screen row in the code font;
  cell width from the font's 'm' advance, cell height = font size × 1.4. The
  16 ANSI colors are derived from the active theme (dark detected from the
  editor background lightness), so every theme, including user JSON themes,
  colors the terminal automatically. Grid resize happens in canvas prepaint
  and is forwarded to the PTY.
- **Output coalescing:** terminal events are batched and repaint at most once
  per 16ms frame. Typing/pasting scrolls to bottom and clears the selection.
  Drop of the view sends shutdown to the event loop, ending the shell.
- **"Add to chat" uses the existing plugin composer-insert path** (the same
  event plugins use), wrapping the selection in a fenced block with a longer
  fence when the text contains triple backticks. A small read accessor for the
  composer text is added to the chat view — the only API gap found.
- **No new settings keys.** Font family/size come from the existing buffer
  font settings; TERM=xterm-256color and COLORTERM=truecolor are set for the
  shell.
- **Delivery in three small commits** (Conventional Commits per AGENTS.md):
  (a) engine + single-terminal drawer with toggle, resize and height
  persistence; (b) tabs per project with new/close/exit handling;
  (c) "Add to chat". Each compiles, tests and runs on its own.
- **Attribution:** the fork is MIT under the same copyright holder; ported
  code keeps the license, and commit bodies mention `pyoid/crust` as the
  source.

## Testing Decisions

- **Good tests here assert external behavior** (bytes a key sends, text a
  paste produces, block a selection becomes, what the app does on a chord),
  not internal structure. No PTY mocking and no trait abstraction over the
  engine — the engine is proven by its pure-function tests plus real runs.
- **Seam 1 — the existing automation driver** (debug-build UI checks: key,
  type, click, scroll, wait, screenshot; see the macOS UI checks doc).
  Behavior scenarios: toggle with ⌘J and focus lands in the terminal; type a
  command and see output; `exit` closes the tab and returns focus to the chat;
  resize the drawer, restart, height is kept; switch projects with the drawer
  open; select output and "Add to chat" inserts a fenced block into the
  composer. This is the highest seam and the only behavior seam.
- **Seam 2 — unit tests inside the modules**, the repo's existing convention
  (74 tests today, e.g. diff parsing and settings round-trips). Ported from
  the fork: key-to-xterm-sequence mapping (~50 assertions incl. modifiers,
  app-cursor mode, AltGr/typed characters), paste bytes (CR ends, bracketed
  markers, end-marker stripping), and fenced-block wrapping (plain, after
  existing text, nested fences).
- `cargo test` and clippy must stay clean; the new dependency must build on
  the pinned toolchain (the fork used the same one).

## Out of Scope

- Windows support of any kind (ConPTY, pwsh selection, Win32 toast/plumbing).
- Ghostty or any alternative engine; GPU terminal rendering.
- Running project scripts from an Overview panel (the fork's scripts feature).
- Terminal as a dock panel; persisting tabs or sessions across restarts.
- Scrollback search, shell-integration marks (OSC 133), tmux integration,
  ligatures, terminal-specific settings UI.
- The rest of the crust port (checkpoints, worktrees, composer powers,
  notifications, palette, gateways) — separate specs/blocks.

## Further Notes

- Provenance: engine ~800 lines + drawer ~290 lines from `pyoid/crust`
  (branch `windows`, based on upstream v0.2.11). Compatibility was checked
  line by line against this repo: gpui version, toolchain, theme color fields,
  terminal icon, key helper, hub state, chat composer-insert path — all
  present; the composer-text accessor is the only addition needed.
- Risk: the engine has only three unit tests; rendering and PTY behavior are
  verified through the automation seam and real runs, not units.
- Risk: `alacritty_terminal` pulls a few dozen transitive crates; build time
  grows. Accepted — same trade Zed makes.
- "Add to chat" sends the selection to pi without a confirmation step, as in
  the fork; the user sees the inserted block in the composer before sending.
- A terminal gives the shell full filesystem access by design; that is the
  feature, not a leak.
