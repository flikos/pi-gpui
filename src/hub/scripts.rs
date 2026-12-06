//! Scripts found in the project (`package.json`, `Cargo.toml`, `Makefile` and
//! your own in `.pi-gpui/actions.json`), run in a new terminal tab of that
//! project. Ported from pyoid/crust's `src/hub/scripts.rs`.

use std::fs;
use std::path::Path;

use gpui::{Context, Window};
use serde_json::Value;

use super::HubView;
use super::drawer::TerminalTabs;
use crate::dock::PanelKind;

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Script {
    pub name: String,
    pub command: String,
}

fn script(name: impl Into<String>, command: impl Into<String>) -> Script {
    Script {
        name: name.into(),
        command: command.into(),
    }
}

/// Every script of the project, yours first. Reads a few small files: call it
/// on demand.
pub(super) fn detect(root: &Path) -> Vec<Script> {
    let read = |name: &str| fs::read_to_string(root.join(name)).ok();
    let mut scripts = read(".pi-gpui/actions.json")
        .map(|text| custom(&text))
        .unwrap_or_default();
    if let Some(text) = read("package.json") {
        let manager = if root.join("bun.lockb").exists() || root.join("bun.lock").exists() {
            "bun"
        } else if root.join("pnpm-lock.yaml").exists() {
            "pnpm"
        } else if root.join("yarn.lock").exists() {
            "yarn"
        } else {
            "npm"
        };
        scripts.extend(package_scripts(&text, manager));
    }
    if root.join("Cargo.toml").exists() {
        scripts.extend([
            script("cargo run", "cargo run"),
            script("cargo test", "cargo test"),
        ]);
    }
    if let Some(text) = read("Makefile").or_else(|| read("makefile")) {
        scripts.extend(
            make_targets(&text)
                .into_iter()
                .map(|target| script(format!("make {target}"), format!("make {target}"))),
        );
    }
    scripts
}

/// `[{"name": "Deploy", "command": "./deploy.sh"}]`; bad entries are skipped.
/// The file lives in the project, so whoever can edit it can already run the
/// command by hand: it is trusted the same way a Makefile is.
fn custom(text: &str) -> Vec<Script> {
    serde_json::from_str::<Value>(text)
        .ok()
        .and_then(|value| value.as_array().cloned())
        .unwrap_or_default()
        .iter()
        .filter_map(|item| {
            let name = item["name"].as_str()?.trim();
            let command = item["command"].as_str()?.trim();
            (!name.is_empty() && !command.is_empty()).then(|| script(name, command))
        })
        .collect()
}

fn package_scripts(text: &str, manager: &str) -> Vec<Script> {
    let Ok(value) = serde_json::from_str::<Value>(text) else {
        return Vec::new();
    };
    value["scripts"]
        .as_object()
        .into_iter()
        .flatten()
        // The name is typed into a shell: a repo must not smuggle `; other command` in.
        .filter(|(name, _)| {
            name.chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_:.@/".contains(c))
        })
        .map(|(name, _)| script(name.as_str(), format!("{manager} run {name}")))
        .collect()
}

/// Rule names at the start of a line: `build:`, not `.PHONY:`, `X := 1` or `%.o:`.
fn make_targets(text: &str) -> Vec<String> {
    let mut targets: Vec<String> = Vec::new();
    for line in text.lines() {
        let Some((head, rest)) = line.split_once(':') else {
            continue;
        };
        if rest.starts_with('=') || head.contains('=') || head.starts_with(['\t', ' ', '.']) {
            continue;
        }
        for target in head.split_whitespace() {
            if target
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_/".contains(c))
                && !targets.iter().any(|known| known == target)
            {
                targets.push(target.to_string());
            }
        }
    }
    targets
}

impl HubView {
    /// Follows the active session's project; reads the disk only while the
    /// Overview shows the scripts.
    pub(super) fn refresh_scripts(&mut self, cx: &mut Context<Self>) {
        let workspace = self
            .active_chat
            .as_ref()
            .map(|chat| chat.read(cx).workspace().to_path_buf());
        let visible = self.docks.is_visible(PanelKind::Overview);
        let next = workspace.map(|path| {
            let scripts = if visible { detect(&path) } else { Vec::new() };
            (path, scripts)
        });
        if self.scripts != next {
            self.scripts = next;
            cx.notify();
        }
    }

    /// Cached scripts of the active session's project.
    pub(super) fn active_scripts(&self, cx: &Context<Self>) -> &[Script] {
        let workspace = self
            .active_chat
            .as_ref()
            .map(|chat| chat.read(cx).workspace().to_path_buf());
        match &self.scripts {
            Some((path, scripts)) if Some(path) == workspace.as_ref() => scripts,
            _ => &[],
        }
    }

    /// A new terminal tab in the project, with the command typed and run.
    pub(super) fn run_script(
        &mut self,
        command: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(chat) = &self.active_chat else {
            return;
        };
        let workspace = chat.read(cx).workspace().to_path_buf();
        self.terminal_open = true;
        self.add_terminal(&workspace, window, cx);
        if let Some(terminal) = self
            .terminals
            .get(&workspace)
            .and_then(TerminalTabs::active)
        {
            terminal.read(cx).run(command);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_scripts_use_the_project_manager() {
        let scripts = package_scripts(r#"{"scripts":{"dev":"vite","test":"vitest"}}"#, "pnpm");
        assert_eq!(
            scripts,
            [
                script("dev", "pnpm run dev"),
                script("test", "pnpm run test")
            ]
        );
        assert!(package_scripts("{ broken", "npm").is_empty());
        assert!(
            package_scripts(
                r#"{"scripts":{"x; rm -rf ~":"a","a&b":"b","$(id)":"c"}}"#,
                "npm"
            )
            .is_empty()
        );
        assert!(package_scripts(r#"{"name":"x"}"#, "npm").is_empty());
    }

    #[test]
    fn own_actions_come_first_and_bad_entries_are_skipped() {
        let actions = custom(
            r#"[{"name":"Deploy","command":"./deploy.sh"},
                {"name":"","command":"x"},
                {"name":"No command"},
                {"name":" Seed DB ","command":" psql -f seed.sql "}]"#,
        );
        assert_eq!(
            actions,
            [
                script("Deploy", "./deploy.sh"),
                script("Seed DB", "psql -f seed.sql")
            ]
        );
        assert!(custom("not json").is_empty());
    }

    #[test]
    fn make_targets_skip_specials_and_variables() {
        let makefile = "CC := gcc\nX = 1\nall: build\n\nbuild test: deps\n\tcargo build\n.PHONY: clean\nclean:\n%.o: %.c\nbuild:\nY ?= a:b\n";
        assert_eq!(make_targets(makefile), ["all", "build", "test", "clean"]);
    }

    #[test]
    fn detects_package_scripts_and_make_targets() {
        let root = std::env::temp_dir().join(format!("pi-gpui-scripts-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("package.json"), r#"{"scripts":{"dev":"vite"}}"#).unwrap();
        fs::write(root.join("bun.lock"), "").unwrap();
        fs::write(root.join("Makefile"), "lint:\n").unwrap();
        let commands: Vec<String> = detect(&root).into_iter().map(|s| s.command).collect();
        // Cargo tasks, with your own actions first.
        fs::write(root.join("Cargo.toml"), "[package]\nname = \"x\"\n").unwrap();
        fs::create_dir_all(root.join(".pi-gpui")).unwrap();
        fs::write(
            root.join(".pi-gpui/actions.json"),
            r#"[{"name":"Deploy","command":"./deploy.sh"}]"#,
        )
        .unwrap();
        let with_cargo: Vec<String> = detect(&root).into_iter().map(|s| s.command).collect();
        fs::remove_dir_all(&root).ok();
        assert_eq!(commands, ["bun run dev", "make lint"]);
        assert_eq!(
            with_cargo,
            [
                "./deploy.sh",
                "bun run dev",
                "cargo run",
                "cargo test",
                "make lint"
            ]
        );
    }
}
