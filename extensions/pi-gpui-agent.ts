/**
 * Pi GPUI agent plugin.
 *
 * Loaded into every pi the app starts (`--extension`). Everything here reads
 * Pi GPUI's settings.json on each use, so a change made in the app, by
 * hand or by the agent itself takes effect at once, no restart:
 *
 * - "pi_experience": "classic" | "everyday" | "agentic"
 *     classic   pi exactly as it ships, nothing added
 *     everyday  + plan mode (/plan) that ends in a plan card (propose_plan),
 *               a goal (/goal) and a pinned task list (todo_write)
 *     agentic   + subagents (the pi_gpui_subagent tool: its runs are drawn as
 *               live cards; the name differs from pi-subagents' "subagent" so
 *               both extensions can load in one pi)
 * - "autopilot": true   agentic with a goal set keeps going, up to
 *     MAX_AUTOPILOT_TURNS extra turns, until it calls goal_done
 * - "permission_mode": "full" | "auto" | "edits" | "ask" | "plan"
 *     full   pi's default, every tool runs
 *     auto   read-only tools run; a model ("auto_model", default: the
 *            session's) decides whether each other call is safe or asks you
 *     edits  file reads and edits run; shell commands ask first
 *     ask    anything beyond reading asks first
 *     plan   read only: edits are blocked, shell is limited to read commands
 *
 * The app shows the goal and task list through `setStatus` keys it reads.
 */
import { spawn } from "node:child_process";
import { existsSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const SETTINGS = process.env.PI_GPUI_SETTINGS;
const TODOS_KEY = "pi-gpui:todos";
const GOAL_KEY = "pi-gpui:goal";
const READ_ONLY_TOOLS = new Set(["read", "grep", "find", "ls", "todo_write", "goal_done", "propose_plan"]);
const EDIT_TOOLS = new Set(["write", "edit"]);
const MAX_SUBAGENTS = 4;
/**
 * Our own tool name: pi refuses to start when two extensions register one name,
 * and the popular pi-subagents extension already owns "subagent". The app draws
 * live cards from this tool's `details`, so it keeps a name of its own.
 */
const SUBAGENT_TOOL = "pi_gpui_subagent";
// shortcut: a fixed cap stops a model that never calls goal_done; make it a setting if people ask.
const MAX_AUTOPILOT_TURNS = 6;

type Experience = "classic" | "everyday" | "agentic";
type PermissionMode = "full" | "auto" | "edits" | "ask" | "plan";
type Todo = { content: string; status: "pending" | "in_progress" | "completed" };
/** One subagent run, as the app draws it (`details.subagents` of the subagent tool). */
type Run = {
	name: string;
	brief: string;
	status: "running" | "done" | "failed";
	startedAt: number;
	endedAt?: number;
	tokens: number;
	lastTool: string;
	sessionFile?: string;
};

/** JSON with comments and trailing commas, as the app writes it. */
export function parseJsonc(text: string): any {
	text = text.replace(/^﻿/, ""); // Windows editors add a byte order mark
	let out = "";
	let inString = false;
	for (let i = 0; i < text.length; i++) {
		const c = text[i];
		if (inString) {
			out += c;
			if (c === "\\") out += text[++i] ?? "";
			else if (c === '"') inString = false;
		} else if (c === '"') {
			inString = true;
			out += c;
		} else if (c === "/" && text[i + 1] === "/") {
			while (i < text.length && text[i] !== "\n") i++;
			out += "\n";
		} else if (c === "/" && text[i + 1] === "*") {
			i = text.indexOf("*/", i + 2);
			if (i < 0) break;
			i++;
		} else out += c;
	}
	return JSON.parse(out.replace(/,(\s*[}\]])/g, "$1"));
}

function settings(): any {
	try {
		return SETTINGS ? parseJsonc(readFileSync(SETTINGS, "utf8")) : {};
	} catch {
		return {};
	}
}

/** Rewrites one top-level string value and keeps the rest of the file, comments included. */
export function withSetting(text: string, key: string, value: string): string {
	const pattern = new RegExp(`("${key}"\\s*:\\s*)"(?:[^"\\\\]|\\\\.)*"`);
	if (pattern.test(text)) return text.replace(pattern, `$1${JSON.stringify(value)}`);
	const open = text.indexOf("{");
	if (open < 0) return `{\n  ${JSON.stringify(key)}: ${JSON.stringify(value)}\n}\n`;
	return `${text.slice(0, open + 1)}\n  ${JSON.stringify(key)}: ${JSON.stringify(value)},${text.slice(open + 1)}`;
}

function setSetting(key: string, value: string) {
	if (!SETTINGS) return;
	const text = existsSync(SETTINGS) ? readFileSync(SETTINGS, "utf8") : "{}";
	writeFileSync(SETTINGS, withSetting(text, key, value));
}

function experience(): Experience {
	const value = chatModes().pi_experience ?? settings().pi_experience;
	return value === "everyday" || value === "agentic" ? value : "classic";
}

/**
 * This chat's agent modes, from the file the app rewrites whenever a chip
 * changes (so a switch reaches the running pi without a restart). The
 * environment holds what the chat started with; settings.json is the default
 * for new chats and the fallback when pi is started by hand.
 */
function chatModes(): any {
	const file = process.env.PI_GPUI_PERMISSION_FILE;
	try {
		if (file) {
			const text = readFileSync(file, "utf8").trim();
			if (text) return JSON.parse(text);
		}
	} catch {
		// Missing or unreadable: the environment and settings answer instead.
	}
	return {};
}

function permissionMode(): PermissionMode {
	const own = chatModes().permission_mode ?? process.env.PI_GPUI_PERMISSION ?? "";
	const value = own || settings().permission_mode;
	return ["auto", "edits", "ask", "plan"].includes(value) ? (value as PermissionMode) : "full";
}

/** Shell commands that only look: allowed in plan mode, and without asking in auto mode. */
export function isReadOnlyCommand(command: string): boolean {
	const text = command.trim();
	if (/[>|;&`$]|\b(rm|mv|cp|mkdir|touch|chmod|chown|sudo|kill|tee|dd)\b/.test(text.replace(/\|\s*(head|tail|wc|sort|grep|rg)\b/g, ""))) {
		return false;
	}
	return /^(cat|head|tail|less|grep|rg|find|fd|ls|dir|pwd|tree|wc|which|where|echo|type|stat|file|du|df|uname|whoami|date|git (status|log|diff|show|branch|remote|blame)|npm (ls|list|outdated|view)|cargo (tree|metadata)|node -v|python --version)\b/.test(
		text,
	);
}

function describeCall(name: string, input: any): string {
	if (name === "bash") return input?.command ?? "";
	if (input?.path) return input.path;
	return JSON.stringify(input ?? {}).slice(0, 400);
}

export default function (pi: any) {
	let todos: Todo[] = [];
	let goal = "";
	let goalFile: string | undefined;
	// What /plan goes back to when it is turned off again.
	let modeBeforePlan: PermissionMode = "full";

	const publishTodos = (ctx: any) => {
		if (ctx.hasUI) ctx.ui.setStatus(TODOS_KEY, todos.length ? JSON.stringify(todos) : "");
	};
	const publishGoal = (ctx: any) => {
		if (ctx.hasUI) ctx.ui.setStatus(GOAL_KEY, goal);
	};

	// ---- Session state: the task list and goal follow the session.
	pi.on("session_start", (_event: any, ctx: any) => {
		todos = [];
		for (const entry of ctx.sessionManager.getBranch?.() ?? []) {
			const content = entry?.message?.role === "assistant" ? entry.message.content : undefined;
			for (const part of Array.isArray(content) ? content : []) {
				if (part?.type === "toolCall" && part.name === "todo_write" && Array.isArray(part.arguments?.todos)) {
					todos = part.arguments.todos;
				}
			}
		}
		const file = ctx.sessionManager.getSessionFile?.();
		goalFile = file ? `${file}.goal` : undefined;
		try {
			goal = goalFile && existsSync(goalFile) ? readFileSync(goalFile, "utf8").trim() : "";
		} catch {
			goal = "";
		}
		publishTodos(ctx);
		publishGoal(ctx);
	});

	const setGoal = (text: string, ctx: any) => {
		goal = text.trim();
		try {
			if (goalFile) writeFileSync(goalFile, goal);
		} catch {}
		publishGoal(ctx);
	};

	// ---- What each experience adds to the prompt.
	pi.on("before_agent_start", (event: any) => {
		const mode = experience();
		const options = event.systemPromptOptions;
		if (!options) return;
		const rules: string[] = options.promptGuidelines ?? (options.promptGuidelines = []);
		if (permissionMode() === "plan") {
			rules.push(
				mode === "classic"
					? "Plan mode is on: you can read and search but not change files or run commands that change anything. Investigate, then reply with a short numbered plan and ask the user to switch plan mode off to carry it out."
					: "Plan mode is on: you can read and search but not change files or run commands that change anything. Investigate, then call propose_plan once with a short title and the full plan in markdown (numbered steps, the files to touch, how to check it works). The app shows it as a card with an Implement button, so end your turn right after it, without repeating the plan.",
			);
		}
		if (mode === "classic") return;
		if (goal) {
			options.sections = { ...(options.sections ?? {}), goal: `The user's standing goal for this session: ${goal}\nKeep working toward it. When it is fully met, say so and call goal_done.` };
		}
		if (SETTINGS) {
			rules.push(
				`You are running inside Pi GPUI, a desktop app for pi. Its settings file is ${SETTINGS} (JSON with comments). You may edit it to change the app for the user: "theme", "verbosity" (everything, balanced, essentials), "auto_model", and the defaults for new chats "pi_experience" (classic, everyday, agentic), "autopilot" (true or false) and "permission_mode" (full, auto, edits, ask, plan). Each open chat keeps its own experience, autopilot and permission mode, which the user changes with the composer chips. The app applies edits immediately.`,
			);
		}
	});

	// ---- Permissions, for every experience.
	pi.on("tool_call", async (event: any, ctx: any) => {
		const mode = permissionMode();
		const name: string = event.toolName ?? event.name ?? "";
		const input = event.input ?? {};
		if (mode === "full" || READ_ONLY_TOOLS.has(name)) return;
		const command = name === "bash" ? String(input.command ?? "") : "";
		const readOnly = name === "bash" && isReadOnlyCommand(command);
		if (mode === "plan") {
			if (readOnly) return;
			return { block: true, reason: "Plan mode is on, so nothing can change yet. Finish the plan and ask the user to turn plan mode off." };
		}
		if (readOnly) return;
		if (mode === "edits" && EDIT_TOOLS.has(name)) return;
		if (mode === "auto" && (await autoApproves(name, input, ctx))) return;
		if (!ctx.hasUI) return { block: true, reason: "This needs the user's permission and no one is here to give it." };
		const ok = await ctx.ui.confirm(`Allow ${name}?`, describeCall(name, input));
		if (!ok) return { block: true, reason: "The user declined this tool call." };
	});

	async function autoApproves(name: string, input: any, ctx: any): Promise<boolean> {
		try {
			const wanted = String(settings().auto_model ?? "");
			const [provider, ...rest] = wanted.split("/");
			const model = (wanted && ctx.modelRegistry.find(provider, rest.join("/"))) || ctx.model;
			if (!model) return false;
			const response = await ctx.modelRegistry.complete(
				model,
				{
					systemPrompt:
						"You review one tool call from a coding agent working in the user's project. Reply ALLOW if it is routine and safe to run without asking: it only affects files inside the project, is easy to undo, and sends nothing to outside services. Reply ASK if it deletes or overwrites data outside normal edits, touches system or global state, installs or publishes anything, pushes to git, spends money, or you are unsure. Reply with one word.",
					messages: [
						{
							role: "user",
							content: [{ type: "text", text: `Working directory: ${ctx.cwd ?? process.cwd()}\nTool: ${name}\nInput: ${JSON.stringify(input).slice(0, 4000)}` }],
							timestamp: Date.now(),
						},
					],
				},
				{ cacheRetention: "none", signal: ctx.signal },
			);
			const text = (response?.content ?? []).filter((part: any) => part.type === "text").map((part: any) => part.text).join("");
			return /^\s*ALLOW\b/i.test(text);
		} catch {
			return false;
		}
	}

	// ---- Plan mode and goal, from everyday up.
	const classicOnly = (what: string, ctx: any) => {
		if (experience() !== "classic") return false;
		if (ctx.hasUI) ctx.ui.notify(`${what} comes with Everyday and Agentic pi. Switch with the experience chip under the composer.`, "info");
		return true;
	};

	pi.registerCommand("plan", {
		description: "Toggle plan mode: read and plan, change nothing",
		handler: async (_args: string, ctx: any) => {
			if (classicOnly("Plan mode", ctx)) return;
			const on = permissionMode() !== "plan";
			if (on) modeBeforePlan = permissionMode();
			setSetting("permission_mode", on ? "plan" : modeBeforePlan);
			if (ctx.hasUI) ctx.ui.notify(on ? "Plan mode on. pi will read and plan, and change nothing." : "Plan mode off.", "info");
		},
	});

	pi.registerCommand("goal", {
		description: "Set a standing goal pi keeps working toward (/goal clear to remove it)",
		handler: async (args: string, ctx: any) => {
			const text = args.trim();
			if (text !== "clear" && classicOnly("/goal", ctx)) return;
			if (!text) {
				if (ctx.hasUI) ctx.ui.notify(goal ? `Goal: ${goal}` : "No goal set. Use /goal followed by what you want done.", "info");
				return;
			}
			setGoal(text === "clear" ? "" : text, ctx);
			if (ctx.hasUI) ctx.ui.notify(text === "clear" ? "Goal cleared." : `Goal set: ${goal}`, "info");
		},
	});

	pi.registerTool({
		name: "goal_done",
		label: "Goal done",
		description: "Mark the session's standing goal as met, once it truly is. Clears the goal.",
		parameters: { type: "object", properties: { summary: { type: "string", description: "One sentence on how the goal was met" } } },
		async execute(_id: string, params: any, _signal: any, _update: any, ctx: any) {
			if (!goal) return { content: [{ type: "text", text: "There is no goal set." }], details: {} };
			const was = goal;
			setGoal("", ctx);
			if (ctx.hasUI) ctx.ui.notify(`Goal met: ${was}`, "info");
			return { content: [{ type: "text", text: `Goal cleared. ${params?.summary ?? ""}` }], details: {} };
		},
	});

	// Like Claude Code's exit_plan_mode: the app draws the plan as a card to approve.
	pi.registerTool({
		name: "propose_plan",
		label: "Plan",
		description: "Show the user your finished plan as a card with Implement and Keep planning buttons. Call it once, when planning is done.",
		promptSnippet: "propose_plan: hand the user a finished plan to approve",
		parameters: {
			type: "object",
			required: ["plan"],
			properties: {
				title: { type: "string", description: "Short title, like 'Add dark mode'" },
				plan: { type: "string", description: "The full plan in markdown" },
			},
		},
		async execute(_id: string, params: any) {
			const plan = { title: String(params?.title ?? "").trim() || "Plan", markdown: String(params?.plan ?? "") };
			return {
				content: [{ type: "text", text: "The plan is shown to the user with Implement and Keep planning buttons. End your turn now." }],
				details: { plan },
			};
		},
	});

	// ---- Autopilot (agentic): keep going until the goal is met, a few turns at most.
	let autopilotTurns = 0;
	pi.on("input", () => {
		autopilotTurns = 0;
	});
	pi.on("agent_before_settle", (event: any) => {
		const autopilotOn = (chatModes().autopilot ?? settings().autopilot) === true;
		if (experience() !== "agentic" || !autopilotOn || !goal || permissionMode() === "plan") return;
		if (autopilotTurns >= MAX_AUTOPILOT_TURNS) return;
		autopilotTurns++;
		return {
			entries: [
				...(event.entries ?? []),
				{
					type: "custom_message",
					customType: "pi-gpui-autopilot",
					content: `Autopilot: the goal is not marked met yet: ${goal}\nKeep working toward it. When it is fully met, call goal_done. If you are blocked or need a decision from the user, say so in one line and stop.`,
					display: false,
				},
			],
			continue: true,
		};
	});

	pi.registerTool({
		name: "todo_write",
		label: "Tasks",
		description:
			"Replace the task list pinned under the chat, so the user can see what you are doing. Send the whole list each time: every item with its status. Keep exactly one item in_progress while working.",
		promptSnippet: "todo_write: keep a short task list pinned for the user",
		promptGuidelines: [
			"Use todo_write for any task with three or more steps: write the plan first, then update it as each step starts and finishes. Skip todo_write for quick one-step answers.",
		],
		parameters: {
			type: "object",
			required: ["todos"],
			properties: {
				todos: {
					type: "array",
					items: {
						type: "object",
						required: ["content", "status"],
						properties: {
							content: { type: "string", description: "Short imperative step, like 'Add the login form'" },
							status: { type: "string", enum: ["pending", "in_progress", "completed"] },
						},
					},
				},
			},
		},
		async execute(_id: string, params: any, _signal: any, _update: any, ctx: any) {
			todos = (params?.todos ?? []).map((todo: any) => ({ content: String(todo.content), status: todo.status }));
			publishTodos(ctx);
			const done = todos.filter((todo) => todo.status === "completed").length;
			return { content: [{ type: "text", text: `Task list updated: ${done} of ${todos.length} done.` }], details: { todos } };
		},
	});

	pi.registerTool({
		name: SUBAGENT_TOOL,
		label: "Subagents",
		description: `Hand independent tasks to subagents: separate pi processes with fresh context that work in the same folder and report back. Up to ${MAX_SUBAGENTS} run in parallel. Give each a complete, self-contained brief; they cannot see this conversation. The app shows each run as a live card.`,
		promptSnippet: `${SUBAGENT_TOOL}: delegate independent tasks to parallel pi workers`,
		promptGuidelines: [
			`Use ${SUBAGENT_TOOL} to research or build independent pieces in parallel, such as exploring several parts of a codebase at once. Do small or tightly connected work yourself. Never give two subagents overlapping files to edit.`,
		],
		parameters: {
			type: "object",
			required: ["tasks"],
			properties: {
				tasks: {
					type: "array",
					maxItems: MAX_SUBAGENTS,
					items: {
						type: "object",
						required: ["brief"],
						properties: {
							name: { type: "string", description: "Short label, like 'Scout auth code'" },
							brief: { type: "string", description: "Everything the subagent needs to do the task and what to report" },
							read_only: { type: "boolean", description: "Plan mode for this subagent: it can look but not change anything" },
						},
					},
				},
			},
		},
		async execute(_id: string, params: any, signal: AbortSignal | undefined, onUpdate: any, ctx: any) {
			const tasks = (params?.tasks ?? []).slice(0, MAX_SUBAGENTS);
			const runs: Run[] = tasks.map((task: any, index: number) => ({
				name: String(task.name ?? `Subagent ${index + 1}`),
				brief: String(task.brief ?? ""),
				status: "running",
				startedAt: Date.now(),
				tokens: 0,
				lastTool: "",
			}));
			// The app draws `subagents` as live cards and opens `sessionLinks`.
			const details = () => ({
				subagents: runs,
				piGpui: { sessionLinks: runs.filter((run) => run.sessionFile).map((run) => ({ file: run.sessionFile, label: run.name })) },
			});
			const text = () => runs.map((run) => `${run.name}: ${run.status === "running" ? "working" : run.status}`).join("\n");
			const update = () => onUpdate?.({ content: [{ type: "text", text: text() }], details: details() });
			update();
			const results = await Promise.all(
				tasks.map(async (task: any, index: number) => {
					const run = runs[index];
					const output = await runSubagent(run, Boolean(task.read_only), ctx, signal, update);
					run.status = output.ok ? "done" : "failed";
					run.endedAt = Date.now();
					update();
					return `## ${run.name}\n${output.text}`;
				}),
			);
			return { content: [{ type: "text", text: results.join("\n\n") }], details: details() };
		},
	});

	// Classic is pi as it ships: none of the everyday or agentic tools.
	const syncTools = () => {
		const mode = experience();
		const everyday = ["todo_write", "goal_done"];
		const agentic = [SUBAGENT_TOOL];
		const active = new Set<string>(pi.getActiveTools?.() ?? []);
		for (const name of [...everyday, ...agentic, "propose_plan"]) active.delete(name);
		if (mode !== "classic") for (const name of everyday) active.add(name);
		if (mode !== "classic" && permissionMode() === "plan") active.add("propose_plan");
		if (mode === "agentic") for (const name of agentic) active.add(name);
		pi.setActiveTools?.([...active]);
	};
	pi.on("session_start", syncTools);
	pi.on("before_agent_start", syncTools);
}

/** Runs one subagent as its own saved pi session next to this one, so the app can open it. */
function runSubagent(run: Run, readOnly: boolean, ctx: any, signal: AbortSignal | undefined, onProgress: () => void): Promise<{ ok: boolean; text: string }> {
	return new Promise((resolve) => {
		const script = process.argv[1];
		const sessionDir: string | undefined = ctx.sessionManager?.getSessionDir?.();
		const args = ["--mode", "json", "-p", "--name", `Subagent: ${run.name}`];
		if (sessionDir) args.push("--session-dir", sessionDir);
		else args.push("--no-session");
		if (ctx.model) args.push("--model", `${ctx.model.provider}/${ctx.model.id}`);
		if (readOnly) args.push("--tools", "read,grep,find,ls");
		args.push(`Task: ${run.brief}`);
		let sessionId = "";
		const findSession = () => {
			if (run.sessionFile || !sessionDir || !sessionId) return;
			try {
				const name = readdirSync(sessionDir).find((file) => file.endsWith(`_${sessionId}.jsonl`));
				if (name) run.sessionFile = join(sessionDir, name);
			} catch {}
		};
		const [command, argv] = script && existsSync(script) ? [process.execPath, [script, ...args]] : ["pi", args];
		let last = "";
		let buffer = "";
		let proc: ReturnType<typeof spawn>;
		try {
			proc = spawn(command, argv, { cwd: ctx.cwd ?? process.cwd(), shell: false, stdio: ["ignore", "pipe", "pipe"], windowsHide: true });
		} catch (error) {
			resolve({ ok: false, text: String(error) });
			return;
		}
		const abort = () => proc.kill();
		signal?.addEventListener("abort", abort, { once: true });
		proc.stdout?.on("data", (data) => {
			const lines = (buffer + data.toString()).split("\n");
			buffer = lines.pop() ?? "";
			for (const line of lines) {
				try {
					const event = JSON.parse(line);
					if (event.type === "session") sessionId = String(event.id ?? "");
					else if (event.type === "tool_execution_start") {
						run.lastTool = `${event.toolName ?? "tool"} ${describeCall(event.toolName ?? "", event.args)}`.slice(0, 160);
						findSession();
						onProgress();
					} else if (event.type === "message_end" && event.message?.role === "assistant") {
						const text = (event.message.content ?? []).filter((part: any) => part.type === "text").map((part: any) => part.text).join("\n");
						if (text) last = text;
						run.tokens += Number(event.message.usage?.totalTokens ?? 0);
						findSession();
						onProgress();
					}
				} catch {}
			}
		});
		proc.on("close", (code) => {
			findSession();
			signal?.removeEventListener("abort", abort);
			resolve({ ok: code === 0, text: last || (code === 0 ? "(no output)" : `Exited with code ${code}`) });
		});
		proc.on("error", (error) => resolve({ ok: false, text: String(error) }));
	});
}
