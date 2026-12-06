// Tests for the agent extension the app loads into every pi:
//   node --test extensions/pi-gpui-agent.test.mjs
//
// The extension reads its modes on every call, so one temp settings file and
// one temp modes file are rewritten per test instead of reloading the module.

import { test } from "node:test";
import assert from "node:assert/strict";
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const directory = mkdtempSync(join(tmpdir(), "pi-gpui-agent-"));
const settingsFile = join(directory, "settings.json");
const modesFile = join(directory, "modes.json");
const sessionFile = join(directory, "session.jsonl");
const goalFile = `${sessionFile}.goal`;

process.env.PI_GPUI_SETTINGS = settingsFile;
process.env.PI_GPUI_PERMISSION_FILE = modesFile;

const { default: install, isReadOnlyCommand, parseJsonc, withSetting } = await import(
	"./pi-gpui-agent.ts"
);

test.after(() => rmSync(directory, { recursive: true, force: true }));

function settings(value) {
	writeFileSync(settingsFile, JSON.stringify(value));
}

function modes(value) {
	if (value == null) rmSync(modesFile, { force: true });
	else writeFileSync(modesFile, JSON.stringify(value));
}

function environment(value) {
	if (value == null) delete process.env.PI_GPUI_PERMISSION;
	else process.env.PI_GPUI_PERMISSION = value;
}

function load() {
	const handlers = new Map();
	const commands = new Map();
	const tools = new Map();
	const pi = {
		on(name, handler) {
			const list = handlers.get(name) ?? [];
			list.push(handler);
			handlers.set(name, list);
		},
		registerCommand(name, command) {
			commands.set(name, command);
		},
		registerTool(tool) {
			tools.set(tool.name, tool);
		},
		getActiveTools: () => [...tools.keys()],
		setActiveTools() {},
	};
	install(pi);
	return {
		handlers,
		commands,
		tools,
		async fire(name, event, ctx) {
			for (const handler of handlers.get(name) ?? []) {
				const result = await handler(event, ctx);
				if (result !== undefined) return result;
			}
			return undefined;
		},
	};
}

function context({ hasUI = true, confirm = true } = {}) {
	const statuses = [];
	const notices = [];
	const confirmations = [];
	const ctx = {
		hasUI,
		cwd: directory,
		sessionManager: { getSessionFile: () => sessionFile, getBranch: () => [] },
		modelRegistry: { find: () => undefined },
		signal: undefined,
		ui: {
			setStatus(key, value) {
				statuses.push([key, value]);
			},
			notify(text) {
				notices.push(text);
			},
			async confirm(title, body) {
				confirmations.push({ title, body });
				return confirm;
			},
		},
		statuses,
		notices,
		confirmations,
	};
	return ctx;
}

async function toolCall(extension, ctx, name, input) {
	return extension.fire("tool_call", { toolName: name, input }, ctx);
}

test("isReadOnlyCommand allows look-only commands", () => {
	for (const command of [
		"ls",
		"ls -la",
		"cat src/main.rs",
		"grep -rn todo src",
		"rg 'fn main'",
		"find . -name '*.rs'",
		"head -n 5 Cargo.toml",
		"pwd",
		"git status",
		"git log --oneline -5",
		"git diff",
		"git branch",
		"npm ls",
		"cargo metadata",
		"node -v",
		"python --version",
		"ls | head -n 3",
		"grep foo src | sort",
	]) {
		assert.equal(isReadOnlyCommand(command), true, command);
	}
});

test("isReadOnlyCommand rejects anything that can change state", () => {
	for (const command of [
		"rm -rf target",
		"mv a b",
		"cp a b",
		"mkdir out",
		"touch x",
		"chmod +x run.sh",
		"sudo ls",
		"echo hi > out.txt",
		"cat a | tee b",
		"ls && rm x",
		"ls; rm x",
		"echo $(whoami)",
		"echo `whoami`",
		"git commit -m x",
		"git push",
		"npm install",
		"cargo build",
		"ls | rm",
	]) {
		assert.equal(isReadOnlyCommand(command), false, command);
	}
});

test("chat modes file wins over environment and settings", async () => {
	settings({ permission_mode: "ask" });
	modes({ permission_mode: "plan" });
	environment("edits");
	const extension = load();
	const ctx = context();

	// Plan mode still lets read-only shell through.
	assert.equal(await toolCall(extension, ctx, "bash", { command: "ls" }), undefined);
	const blocked = await toolCall(extension, ctx, "bash", { command: "rm -rf x" });
	assert.equal(blocked.block, true);
	assert.match(blocked.reason, /Plan mode/);
	// Edits are blocked too, even though the file tools are not shell.
	assert.equal((await toolCall(extension, ctx, "write", { path: "x" })).block, true);
});

test("environment answers when the chat modes file is empty", async () => {
	settings({ permission_mode: "ask" });
	modes(null);
	environment("edits");
	const extension = load();
	const ctx = context({ confirm: false });

	// edits: file edits run, shell commands ask.
	assert.equal(await toolCall(extension, ctx, "write", { path: "x" }), undefined);
	const blocked = await toolCall(extension, ctx, "bash", { command: "rm -rf x" });
	assert.equal(blocked.block, true);
	assert.equal(ctx.confirmations.length, 1);
});

test("settings answer when there is no chat mode and no environment", async () => {
	settings({ permission_mode: "ask" });
	modes(null);
	environment(null);
	const extension = load();
	const ctx = context({ confirm: false });

	const blocked = await toolCall(extension, ctx, "write", { path: "x" });
	assert.equal(blocked.block, true);
	assert.equal(ctx.confirmations.length, 1);
});

test("full mode runs everything and auto asks when no model decides", async () => {
	settings({ permission_mode: "full" });
	modes(null);
	environment(null);
	let extension = load();
	let ctx = context({ confirm: false });
	assert.equal(await toolCall(extension, ctx, "bash", { command: "rm -rf x" }), undefined);
	assert.equal(ctx.confirmations.length, 0);

	settings({ permission_mode: "auto" });
	extension = load();
	ctx = context({ confirm: false });
	const blocked = await toolCall(extension, ctx, "write", { path: "x" });
	assert.equal(blocked.block, true);
	assert.equal(ctx.confirmations.length, 1);
});

test("plan mode toggles back to the mode it started from", async () => {
	settings({ pi_experience: "everyday", permission_mode: "ask" });
	modes(null);
	environment(null);
	const extension = load();
	const ctx = context();

	await extension.commands.get("plan").handler("", ctx);
	assert.equal(parseJsonc(readFileSync(settingsFile, "utf8")).permission_mode, "plan");
	assert.match(ctx.notices.at(-1), /Plan mode on/);

	await extension.commands.get("plan").handler("", ctx);
	assert.equal(parseJsonc(readFileSync(settingsFile, "utf8")).permission_mode, "ask");
	assert.match(ctx.notices.at(-1), /Plan mode off/);
});

test("classic pi refuses plan mode and the goal", async () => {
	settings({ pi_experience: "classic" });
	modes(null);
	environment(null);
	const extension = load();
	const ctx = context();

	await extension.commands.get("plan").handler("", ctx);
	assert.match(ctx.notices.at(-1), /comes with Everyday and Agentic/);
	assert.equal(parseJsonc(readFileSync(settingsFile, "utf8")).permission_mode, undefined);

	await extension.commands.get("goal").handler("Ship it", ctx);
	assert.match(ctx.notices.at(-1), /comes with Everyday and Agentic/);
	assert.equal(existsSync(goalFile), false);
});

test("the chat modes file can turn on everyday for a running chat", async () => {
	settings({ pi_experience: "classic" });
	modes({ pi_experience: "everyday" });
	environment(null);
	const extension = load();
	const ctx = context();
	await extension.fire("session_start", {}, ctx);
	await extension.commands.get("goal").handler("Ship it", ctx);
	assert.equal(readFileSync(goalFile, "utf8"), "Ship it");
	assert.deepEqual(ctx.statuses.at(-1), ["pi-gpui:goal", "Ship it"]);
});

test("goal is written, published, cleared by /goal clear and goal_done", async () => {
	settings({ pi_experience: "everyday" });
	modes(null);
	environment(null);
	rmSync(goalFile, { force: true });
	const extension = load();
	const ctx = context();
	await extension.fire("session_start", {}, ctx);

	await extension.commands.get("goal").handler("Ship the release", ctx);
	assert.equal(readFileSync(goalFile, "utf8"), "Ship the release");
	assert.deepEqual(ctx.statuses.at(-1), ["pi-gpui:goal", "Ship the release"]);

	const done = await extension.tools
		.get("goal_done")
		.execute("call-1", { summary: "Tagged and uploaded" }, undefined, undefined, ctx);
	assert.match(done.content[0].text, /Goal cleared/);
	assert.equal(readFileSync(goalFile, "utf8"), "");
	assert.deepEqual(ctx.statuses.at(-1), ["pi-gpui:goal", ""]);
	assert.match(ctx.notices.at(-1), /Goal met: Ship the release/);

	await extension.commands.get("goal").handler("Again", ctx);
	await extension.commands.get("goal").handler("clear", ctx);
	assert.equal(readFileSync(goalFile, "utf8"), "");
});

test("a goal from the session file comes back with the session", async () => {
	settings({ pi_experience: "everyday" });
	modes(null);
	environment(null);
	writeFileSync(goalFile, "Keep it");
	const extension = load();
	const ctx = context();
	await extension.fire("session_start", {}, ctx);
	assert.deepEqual(ctx.statuses.at(-1), ["pi-gpui:goal", "Keep it"]);
	await extension.commands.get("goal").handler("", ctx);
	assert.match(ctx.notices.at(-1), /Goal: Keep it/);
});

test("jsonc and withSetting keep the rest of the settings file", () => {
	const text = `{
  // the theme
  "theme": "dark",
  "permission_mode": "ask",
  "trailing": [1, 2,],
}`;
	const parsed = parseJsonc(text);
	assert.equal(parsed.theme, "dark");
	assert.deepEqual(parsed.trailing, [1, 2]);
	const rewritten = withSetting(text, "permission_mode", "plan");
	assert.match(rewritten, /"theme": "dark"/);
	assert.match(rewritten, /"permission_mode": "plan"/);
	assert.equal(parseJsonc(rewritten).permission_mode, "plan");
	// A missing key is added without dropping the comments.
	const added = parseJsonc(withSetting(text, "pi_experience", "agentic"));
	assert.equal(added.pi_experience, "agentic");
	assert.equal(added.theme, "dark");
});