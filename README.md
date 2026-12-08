# Pi GPUI

A native GUI for the [pi](https://github.com/earendil-works/pi) coding agent, written in Rust with [GPUI](https://www.gpui.rs), the UI framework behind Zed. No Electron, no webview. It runs the pi you already have over RPC, with the same models, extensions, skills and sessions you use in the terminal. For macOS and Linux.

The app is 16 MB, its window is up in about 0.4 s, and it uses about 75 MB of memory at idle. Electron clients for pi take 0.5 to 1.1 s and 190 to 430 MB. Measured on an M1 Pro with no projects open, counting each app's own processes ([method and script](docs/BENCHMARKS.md)).

[![macOS 13+, Apple silicon and Intel](https://img.shields.io/badge/macOS-13%2B%20Apple%20silicon%20%C2%B7%20Intel%20(beta)-111?logo=apple&logoColor=white)](#install)
[![Linux x86_64 and arm64](https://img.shields.io/badge/Linux-x86__64%20%C2%B7%20arm64%20(beta)-111?logo=linux&logoColor=white)](#install)
[![MIT](https://img.shields.io/badge/license-MIT-111)](LICENSE)

[Website](https://pi-gpui.dev) · [Download](https://github.com/bytesbay/pi-gpui/releases/latest) · [Plugins](docs/PLUGINS.md) · [中文](docs/README.zh-CN.md)

![Pi GPUI: sessions working in several projects, pi adding retries to a Rust client, and the change in the Changes panel](docs/demo.gif)

<sub>Model replies in this recording are scripted so the take is repeatable. The app, the file edits and the `cargo test` run are real.</sub>

## Install

**macOS** (Apple silicon and Intel, macOS 13 or newer)

```sh
brew install --cask bytesbay/tap/pi-gpui
```

Or download `Pi-GPUI-*-aarch64.zip` (Apple silicon) or `Pi-GPUI-*-x86_64.zip` (Intel) from [Releases](https://github.com/bytesbay/pi-gpui/releases) and move the app to Applications. Releases are signed with a Developer ID certificate and notarized by Apple.

The Intel build is new: it passes its tests on an Intel machine, but nobody has run the app on a real Intel Mac yet. If you have one, tell us how it goes in [#4](https://github.com/bytesbay/pi-gpui/issues/4).

**Linux** (x86_64 and arm64, beta)

```sh
curl -fsSL https://pi-gpui.dev/install.sh | sh
```

The [script](site/install.sh) puts the app in `~/.local/pi-gpui.app`, links `~/.local/bin/pi-gpui` and adds a launcher entry. It needs no root. Or unpack `pi-gpui-*-linux-*.tar.gz` from [Releases](https://github.com/bytesbay/pi-gpui/releases) yourself. It runs on X11 and Wayland and needs glibc 2.35 or newer (Ubuntu 22.04, Debian 12, Fedora 36) and a Vulkan driver. See [Linux](#linux) for what differs from the Mac app.

On both systems the app watches upstream ([bytesbay/pi-gpui](https://github.com/bytesbay/pi-gpui)) for new releases: when one comes out, a quiet `upstream x.y.z` marker appears in the title bar, and nothing is downloaded. Compare the changes on GitHub, then mark the release as reviewed to clear the marker. Windows isn't supported.

Needs pi 1.4 or newer within pi 1.x. The app finds pi in `PI_EXECUTABLE`, `PATH` or your login shell (so nvm installs work).

To move a session you started in the terminal into the app, add the `/gpui` command to pi:

```sh
pi install npm:pi-gpui
```

`/gpui` closes that pi and opens the same session in Pi GPUI. Other tools can do the same with a link: `open "pi-gpui://open?workspace=/path/to/project&session=/path/to/session.jsonl"` (the session is optional). On Linux pass the link to the app: `pi-gpui "pi-gpui://open?..."`, or just a folder: `pi-gpui /path/to/project`.

## It runs DOOM

Plugins can draw live views inside tool calls, in any language. [This one](examples/plugins/doom) gives pi a `doom` tool:

![DOOM running inside a pi tool call in Pi GPUI](docs/doom.gif)

## Features

- Projects and their pi sessions in a sidebar. Every open session runs its own pi, so switching never stops work.
- Slash commands: pi's extension commands, prompt templates and skills, plus `/compact`, `/tree`, `/fork`, `/clone`, `/btw` (a side question in a copy of the session, in its own tab), `/model`, `/new`, `/name`, `/session`, `/copy`, `/export`.
- Side panels like Zed's docks: projects on the left; the project's files (colored by git status), its git changes and an overview of the project with its scripts in a floating panel on the right. Scripts come from `package.json`, `Cargo.toml`, a `Makefile` and your own `.pi-gpui/actions.json` (`[{"name": "Deploy", "command": "./deploy.sh"}]`), and run in a terminal tab. Right-click a panel's tab to move it to the other side; drag a panel's edge to resize it.
- Session tree with keyboard navigation and branch summaries.
- A command palette (`⌘K`): type to find actions with their shortcuts, themes, projects, pi's sessions and this chat's permission mode. When nothing else matches, it searches the sessions' messages and opens one at the line.
- Search every session of every project (`⌘⇧F`), like Zed's project search: plain text or a regular expression, match case and whole words. Matching lines are grouped by session; `↩` or a click opens the session at that line. Your messages and pi's answers are searched, tool output is not.
- Paste or drop files and images into the message field. They show up as chips in the text (hover an image to preview it) and are sent as paths, like in pi's terminal: a pasted image is saved to `$TMPDIR/pi-clipboard-*.png`, a file gets a temporary link. Images in messages and tool results are shown in the transcript.
- Fork from any message, or go back to it in the same session: hover a message for both buttons. Going back to your message puts it in the message field to edit; going back to an answer continues after it. It is `/tree` in one click, and the branch you leave stays in the tree.
- A tool call that points to other pi sessions (a subagent's, for example) gets a button that opens them, if their project is in the sidebar; see [session links](docs/PLUGINS.md#session-links).
- Extension questions (`select`, `confirm`, `input`, `editor`) are asked inline in the transcript: pick with a click, digits or arrows, or type your own answer.
- Plugins in any language: buttons, keybindings and status, tools for pi, and live views inside tool calls. [It runs DOOM](examples/plugins/doom). See [docs/PLUGINS.md](docs/PLUGINS.md).
- Chat with pi from Telegram, Discord or Slack: the built-in Gateways plugin (Settings → Gateways) keeps each conversation as a real session. Only the user IDs you list are answered, and pi's permission questions arrive in the chat.
- An integrated terminal drawer (`⌘J`): your shell in the project's folder, one tab per project (`⌃⇧` opens another), theme colours, selection and copy/paste, and "Add to chat" (`⌘⇧A`) to send a selection to pi as a code block.
- Checkpoints: the project's files are snapshotted before every message. "Restore files to before this message" puts them back (ignored files stay), and the notice it leaves can undo it.
- Git without leaving the chat: write the commit message yourself or let pi write it from the diff; commit, commit & push, or commit, push & create a pull request; pull when the branch is behind; create a branch from the branch menu. "Last turn" in the Changes panel shows only what changed since your last message, and hovering a diff line adds a comment that goes out with your next message.
- Start a chat in its own `git worktree` (`⌘⇧N`), so its changes stay out of your checkout; closing it keeps a dirty worktree and removes a clean one.
- Mention any project file with `@` in the message field, recall earlier prompts with `↑`/`↓`, find in the chat (`⌘F`) and stash a draft (`⌘S`) to bring it back later.
- Messages sent while pi works wait in a queue above the message field (steer, edit or remove one); `⌘⏎` hands the message to the running turn instead.
- Three ways to run pi, picked in the composer or in Settings: classic pi as it ships, every day with a plan card, `/goal` and a live task list, or agentic with subagents whose runs appear as live cards. Each chat keeps its own experience, permission mode and autonomous mode.
- Permission modes per chat (`⇧Tab` cycles): ask before changes, accept edits, auto with a model that judges risky calls, plan only, or full access. Whatever pi is about to run, read-only commands never ask.
- A sidebar that says what is going on: a spinner on a working chat, an accent dot when pi waits for you, a green dot when a run finished while you were in another chat. Pin a session to keep it above its project.
- A detail level for the transcript: every tool call with its output open, one quiet line per step, or only the conversation; failed steps always stay.
- Per-session model and thinking level, without touching pi's defaults.
- Log pi in to model providers from the app: Settings → Model providers, or `/login` in a chat. pi's own `pi auth login` does the sign-in (browser, device code or API key) and keeps the credentials; the app shows its prompts and never reads them.
- Markdown answers styled after Zed's agent panel, with syntax-highlighted code; all transcript text is selectable.
- A context ring next to the model: context used and when pi compacts, prompt cache hit rate and expiry, subscription plan limits, and token totals for the session.
- Compaction shown in the transcript with token counts and the summary.
- Command output streams into the transcript while it runs; the log button opens the full output, live or once the command ends, even past pi's 2,000-line cut.
- Ayu Dark and Ayu Light themes, following the system's light or dark mode by default, plus your own themes (six colors are enough) and Zed themes.
- Sessions can be renamed, hidden, closed (⌘W stops their pi, the session stays) or deleted (to the Trash).
- Updates for pi and its extensions next to the pi version, applied with pi's own `pi update` when you click. The app itself only watches upstream: a newer release of [bytesbay/pi-gpui](https://github.com/bytesbay/pi-gpui) shows a quiet marker in the title bar with a compare link, and "Mark as reviewed" clears it. Nothing is downloaded: this build is a fork with its own features, so upstream changes are compared and decided on, not installed.

## Keys

| Keys | Action |
|---|---|
| `⌘N` | New session |
| `⌘,` | Settings |
| `⌘O` | Add project |
| `⌘1` … `⌘9` | Switch to the n-th open session tab (hold `⌘` to see numbers) |
| `⌘⇧R` | Reload all open sessions (fresh pi: picks up updated pi, extensions, skills and settings) |
| `⌘B` / `⌘R` | Show or hide the left / right panel |
| `⌘⇧T` | Session tree |
| `⌘K` | Command palette: actions, themes, projects, sessions, permission modes, and message search when nothing else matches |
| `⌘⇧F` | Search sessions (`⌥⌘C` match case, `⌥⌘W` whole words, `⌥⌘X` regex) |
| `⌘⇧C` | Compact the context (also the button next to the context ring) |
| `⌘⇧M` | Model and thinking level |
| `⌘⇧E` | Expand or collapse step details |
| `⌘E` | Open the project in the editor, the file manager or the terminal drawer you picked |
| `⌘J` | Show or hide the terminal drawer (`⌃⇧`) new tab, `⌘⇧A` send the selection to the chat) |
| `⌘/` | Every keyboard shortcut |
| `⌘⇧N` | New session in its own git worktree |
| `⌘F` | Find in the chat (`↵` next, `⇧↵` previous, `Esc` closes) |
| `⌘S` | Stash the draft |
| `⇧Tab` | Cycle the permission mode of this chat |
| `↩` / `⇧↩` | Send / new line (sending while pi works queues the message) |
| `⌘⏎` | Send the message to the running turn instead of the queue |
| `Esc` | Stop the run |
| `/` | Command menu |

In the tree: `↑↓` move, `←→` jump between branches, `↩` go there, `⌥↩` go there and summarize the branch you leave, `⌘↩` fork from your message.

On Linux `⌘` is `Ctrl` and `⌥` is `Alt`, with one exception: compact is `Ctrl+Alt+C`, because `Ctrl+Shift+C` copies the selection as it does in a terminal.

## Settings

`~/Library/Application Support/pi-gpui/settings.json` (on Linux `~/.config/pi-gpui/settings.json`) is the source of truth. The app applies it as soon as it is saved, so you or a pi agent can edit it directly; the Settings page (`⌘,`) writes the same file and keeps its comments.

```jsonc
{
  "theme": "system",              // or "Ayu Dark", "Ayu Light", or one of your themes
  "ui_font_family": ".SystemUIFont",
  "agent_font_size": 14,          // messages and answers
  "chat_width": 820,              // width of the chat column in pixels: at least half of the room it has, never more
  "buffer_font_family": "JetBrains Mono NL",  // code; bundled with the app
  "buffer_font_size": 12,
  "pi_experience": "classic",     // default for new chats: "classic", "everyday" (plan mode, /goal, task list) or "agentic" (+ subagents)
  "autopilot": false,             // default for new chats: agentic pi with a goal keeps going until it is met
  "permission_mode": "full",      // default for new chats: "full", "auto", "edits", "ask" or "plan" (read only)
  "auto_model": "",               // model that judges tool calls in auto mode, as "provider/model"
  "verbosity": "balanced",        // "everything" (every call open), "balanced" (one line per step) or "essentials" (conversation only)
  "open_in": "",                  // ⌘E: "zed", "cursor", "vscode", "sublime", "nova", "px0" (a code viewer), "files" or "terminal"; empty is the first editor found
  "agent_kind": "pi",             // "pi" or "acp": the backend new chats use
  "acp_profiles": [               // ACP services; new chats use acp_active
    { "name": "goose", "command": "goose", "args": "acp", "env": "" }
  ],
  "acp_active": "goose",          // name of the profile new chats use
  "acp_cwd": "workspace"          // session/new working directory
}
```

### Agents (ACP)

New chats can talk to an external [Agent Client Protocol](https://agentclientprotocol.com) agent instead of pi. Settings → Agent holds the switch and the keys above; the default stays `pi`.

For goose, configure it once in a terminal — this is goose's own setup, Pi GPUI never edits it:

```sh
goose configure
```

Then Settings → Agent → `ACP service`: the profile list has `goose` (command `goose`, args `acp`) with `Test connection` on each profile. `Add rpi preset` adds pi-rust's ACP profile (`rpi --acp`) with `PI_CODING_AGENT_DIR` prefilled; `Add profile` starts an empty one. The profile marked `Active` is what new chats spawn; existing chats keep the agent they were started with, and switching back to `pi` does not interrupt them. A profile's `env` adds `KEY=VALUE` lines to the child's environment, and `Test connection` reports the agent's version and capabilities.

The agent's own config owns providers and API keys. The chat header shows the agent badge and, when the agent reports them, the open session's `provider/model` (read-only; switching stays in the agent's config). If the agent has no provider, the chat shows `<agent> needs a provider` with an `Authenticate` action: for goose it opens the terminal drawer and runs the command from goose's auth method (`goose configure`). Configure it there and press `Reconnect`; nothing runs hidden or outside the project's terminal.

### Themes

A theme is a JSON file in the `themes` folder next to `settings.json`; "New theme" on the Settings page creates one and opens it. Six colors are enough, the rest is derived from them. `style` overrides single colors with [Zed's theme keys](https://zed.dev/docs/themes), and a Zed theme file dropped into the folder works as is. Changes apply on save.

```jsonc
{
  "name": "Midnight",
  "background": "#14161b",
  "text": "#e3e1db",
  "accent": "#7aa2f7",
  "added": "#9ece6a",
  "removed": "#f7768e",
  "warning": "#e0af68",
  "style": { "panel.background": "#101216", "syntax": { "keyword": "#bb9af7" } },
}
```

## Compatibility

The app has its own version and supports a range of pi versions (`MIN_PI` and `TESTED_PI` in `src/pi.rs`). pi minors newer than the tested one still run, marked "not tested yet". The app updates pi only when you click.

Tree navigation needs something pi's RPC lacks, so the app passes a small extension of its own (`extensions/pi-gpui-bridge.ts`) to the pi processes it starts. Nothing is installed.

## Linux

The Linux app is the same code as the Mac app. What differs:

- The window draws its own frame and buttons where the desktop lets it (GNOME, most Wayland compositors); otherwise the window manager's title bar is used.
- There is no menu bar. Settings, Check for Updates and Quit are under `…` in the title bar.
- Shortcuts use `Ctrl` (see [Keys](#keys)); text fields follow the usual Linux keys (`Ctrl+←/→` by word, `Home`/`End`, `Ctrl+Backspace`).
- Settings, projects and plugins live in `~/.config/pi-gpui` (or `$XDG_CONFIG_HOME/pi-gpui`).
- Deleted sessions go to the Trash through `gio`, `kioclient` or `trash-put`; without any of them nothing is deleted.
- Only one app runs per user: starting `pi-gpui` again, with a folder or a `pi-gpui://` link, hands it to the running app.
- A copy that was not installed into a `pi-gpui.app` folder (a distro package, a `cargo build`) watches upstream like any other copy.

So far it was tested on Ubuntu 24.04 on arm64 in a VM (GNOME on X11, and Wayland under Weston). Other desktops, real GPUs and the x86_64 build have not been tried yet, hence beta: please report what you see in [#5](https://github.com/bytesbay/pi-gpui/issues/5).

## Known limits

- A pi running in a terminal on the same session is not detected.
- Extension status lines, widgets and window titles (`setStatus`, `setWidget`, `setTitle`) are not shown yet. Extension questions (`select`, `confirm`, `input`, `editor`) work.

## Development

```sh
cargo run [-- /path/to/project]
cargo test && cargo clippy --all-targets
script/bundle.sh        # macOS: target/release/Pi GPUI.app
script/bundle-linux.sh  # Linux: target/release/pi-gpui.app and the release tarball
script/release.sh       # tag the Cargo.toml version; CI builds and publishes the release
```

Rust 1.90 (pinned). On macOS you need Xcode; shaders compile at startup, so the Metal Toolchain is not needed. On Debian and Ubuntu `script/linux-deps.sh` installs the libraries the build needs (xkbcommon, Wayland, XCB, fontconfig, freetype); other distributions have the same ones under their own names. The bundle scripts write `THIRD_PARTY_LICENSES.txt` with [cargo-about](https://github.com/EmbarkStudios/cargo-about) (`cargo install cargo-about --locked --features cli`); without it they skip that file outside CI.

Working on the Linux app from a Mac: [docs/LINUX_VM.md](docs/LINUX_VM.md) describes a local VM with a desktop that can be built in, clicked and screenshotted from the command line.

### Signing

Releases are signed with a Developer ID certificate and notarized, so Gatekeeper opens them without a warning. The release workflow needs these repository secrets:

| Secret | What |
| --- | --- |
| `MACOS_CERTIFICATE_P12` | Developer ID Application certificate with its private key, exported as .p12, base64 (`base64 -i cert.p12 \| pbcopy`) |
| `MACOS_CERTIFICATE_PASSWORD` | the password set when exporting the .p12 |
| `APPLE_API_KEY_P8` | App Store Connect API key (.p8 file contents), role Developer |
| `APPLE_API_KEY_ID` | that key's ID |
| `APPLE_API_ISSUER_ID` | the Issuer ID shown above the keys list |

To sign and notarize locally:

```sh
xcrun notarytool store-credentials pi-gpui   # once; asks for the API key or an app-specific password
SIGN_IDENTITY="Developer ID Application: Your Name (TEAMID)" script/bundle.sh
NOTARY_PROFILE=pi-gpui script/notarize.sh
```

Docs: [principles](docs/APP_PRINCIPLES.md), [GPUI practices](docs/GPUI_STYLE_GUIDE.md), [plugins](docs/PLUGINS.md).

The app bundles [JetBrains Mono](https://github.com/JetBrains/JetBrainsMono) (SIL Open Font License 1.1, `assets/fonts/OFL.txt`).

## Related projects

[docs/RELATED_PROJECTS.md](docs/RELATED_PROJECTS.md)

## License

MIT, see [LICENSE](LICENSE).
