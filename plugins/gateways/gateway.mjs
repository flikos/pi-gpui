// Pi GPUI gateways: chat with pi from Telegram, Discord and Slack.
//
// Each conversation is a real pi session (it shows in the sidebar
// and can be continued in the app). Only users listed in "Who may talk to
// pi" are answered; anyone else gets their ID back so you can add them.
// When pi asks permission, the question goes to the chat: reply yes or no.
// No dependencies: Node 22+ has fetch and WebSocket built in.
import readline from "node:readline";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { dirname, join } from "node:path";

// ---- Plugin protocol ------------------------------------------------------
const send = (message) => process.stdout.write(JSON.stringify(message) + "\n");
const notify = (method, params = {}) => send({ method, params });
let nextId = 1;
const pending = new Map();
const request = (method, params = {}) =>
  new Promise((resolve, reject) => {
    const id = nextId++;
    pending.set(id, { resolve, reject });
    send({ id, method, params });
  });
const log = (message) => notify("log", { message: `gateways: ${message}` });

let settings = {};
let stateFile;
let state = { sessions: {} }; // "telegram:<chat>" -> session file
const connectors = new Map(); // platform -> { key, stop }
const conversations = new Map(); // "platform:chat" -> Conversation
const bySession = new Map(); // open session id -> Conversation

readline.createInterface({ input: process.stdin }).on("line", (line) => {
  let message;
  try {
    message = JSON.parse(line);
  } catch {
    return;
  }
  if (message.id !== undefined && pending.has(message.id)) {
    const { resolve, reject } = pending.get(message.id);
    pending.delete(message.id);
    if (message.error) reject(new Error(message.error.message));
    else resolve(message.result ?? {});
    return;
  }
  const params = message.params ?? {};
  switch (message.method) {
    case "initialize":
      stateFile = statePath();
      try {
        state = JSON.parse(readFileSync(stateFile, "utf8"));
      } catch {}
      applySettings(params.settings ?? {});
      break;
    case "settings.changed":
      applySettings(params.settings ?? {});
      break;
    case "session.events":
      bySession.get(params.session)?.onEvents(params.events ?? []);
      break;
    case "session.closed":
      bySession.delete(params.session);
      break;
  }
});
process.stdin.on("end", () => process.exit(0));

// Next to settings.json, not inside the app bundle: an update replaces the
// bundle, and the map of chats to sessions has to outlive it.
function statePath() {
  const home = homedir();
  const config = process.env.XDG_CONFIG_HOME || join(home, ".config");
  const data = process.platform === "darwin"
    ? join(home, "Library", "Application Support", "pi-gpui")
    : join(config, "pi-gpui");
  return join(data, "gateways.json");
}

const saveState = () => {
  try {
    mkdirSync(dirname(stateFile), { recursive: true });
    writeFileSync(stateFile, JSON.stringify(state, null, 2));
  } catch {}
};

// ---- Settings and connectors ----------------------------------------------
export function allowedSet(text) {
  return new Set(
    String(text ?? "")
      .split(/[\s,]+/)
      .map((entry) => entry.trim().toLowerCase())
      .filter(Boolean),
  );
}

function isAllowed(platform, user) {
  const allowed = allowedSet(settings.allowed_users);
  return allowed.has(`${platform}:${user}`.toLowerCase());
}

function applySettings(next) {
  settings = next;
  const wanted = {
    telegram: settings.telegram_token ? [startTelegram, settings.telegram_token] : null,
    discord: settings.discord_token ? [startDiscord, settings.discord_token] : null,
    slack: settings.slack_app_token && settings.slack_bot_token ? [startSlack, `${settings.slack_app_token}|${settings.slack_bot_token}`] : null,
  };
  for (const [platform, spec] of Object.entries(wanted)) {
    const running = connectors.get(platform);
    if (running && running.key === spec?.[1]) continue;
    running?.stop();
    connectors.delete(platform);
    notify("status.clear", { id: platform });
    if (!spec) continue;
    const [start, key] = spec;
    const stop = start(key);
    connectors.set(platform, { key, stop });
  }
}

const label = { telegram: "Telegram", discord: "Discord", slack: "Slack" };
const status = (platform, text, tone, busy = false) =>
  notify("status.set", { id: platform, text: `${label[platform]} ${text}`, tone, busy });

// ---- Conversations: one Crust session per chat ------------------------
class Conversation {
  constructor(platform, chat, reply, title) {
    this.platform = platform;
    this.chat = chat;
    this.reply = reply; // (text) => Promise
    this.title = title;
    this.session = null;
    this.lastText = "";
    this.question = null;
    this.queue = Promise.resolve();
  }

  async ensureSession() {
    if (this.session) return this.session;
    const key = `${this.platform}:${this.chat}`;
    const workspace = settings.workspace?.trim() || (await chatsWorkspace());
    const file = state.sessions[key];
    let summary;
    try {
      summary = await request("sessions.open", file ? { workspace, file } : { workspace });
    } catch {
      summary = await request("sessions.open", { workspace });
    }
    this.session = summary.id;
    bySession.set(summary.id, this);
    await request("sessions.subscribe", { session: summary.id });
    if (!file) {
      await request("sessions.rename", { session: summary.id, name: this.title }).catch(() => {});
    }
    if (summary.file) {
      state.sessions[key] = summary.file;
      saveState();
    }
    return this.session;
  }

  handle(text) {
    this.queue = this.queue.then(() => this.handleNow(text)).catch((error) => {
      log(error.message);
      this.reply(`Something went wrong: ${error.message}`).catch(() => {});
    });
  }

  async handleNow(text) {
    // A pending permission question takes the answer first.
    if (this.question) {
      const answer = text.trim().toLowerCase();
      const yes = /^(y|yes|ok|allow|sure|go)\b/.test(answer);
      const no = /^(n|no|deny|stop|cancel)\b/.test(answer);
      if (yes || no) {
        const question = this.question;
        this.question = null;
        await request("sessions.answer", { session: this.session, question, confirmed: yes });
        return;
      }
    }
    const session = await this.ensureSession();
    const summary = await request("sessions.get", { session });
    await request("sessions.prompt", { session, message: text, ...(summary.running ? { mode: "followUp" } : {}) });
  }

  onEvents(events) {
    for (const event of events) {
      if (event.type === "message_end" && event.message?.role === "assistant") {
        const text = (event.message.content ?? []).filter((part) => part.type === "text").map((part) => part.text).join("\n").trim();
        if (text) this.lastText = text;
      } else if (event.type === "agent_settled") {
        const text = this.lastText;
        this.lastText = "";
        if (text) this.reply(text).catch((error) => log(error.message));
      } else if (event.type === "extension_ui_request" && event.method === "confirm") {
        this.question = event.id;
        this.reply(`pi asks: ${event.title}\n${event.message ?? ""}\n\nReply yes or no.`).catch(() => {});
      } else if (event.type === "process_exited") {
        bySession.delete(this.session);
        this.session = null;
      }
    }
  }
}

async function chatsWorkspace() {
  const listing = await request("sessions.list", { limit: 1 });
  const projects = listing.projects ?? [];
  const chats = projects.find((project) => project.name === "Chats") ?? projects[0];
  if (!chats) throw new Error("Add a project in Pi GPUI first, or set one for gateway chats in Settings.");
  return chats.path;
}

const warned = new Map();
function receive(platform, { chat, user, name, text, reply }) {
  if (!text?.trim()) return;
  if (!isAllowed(platform, user)) {
    const key = `${platform}:${user}`;
    if (Date.now() - (warned.get(key) ?? 0) > 3_600_000) {
      warned.set(key, Date.now());
      reply(`This pi is private. Your ID is ${platform}:${user}. Ask its owner to add it in Pi GPUI, Settings, Gateways.`).catch(() => {});
      notify("notify", { message: `${name} (${platform}:${user}) messaged your ${label[platform]} bot. Add that ID under Gateways to let them in.`, tone: "info" });
    }
    return;
  }
  const key = `${platform}:${chat}`;
  let conversation = conversations.get(key);
  if (!conversation) {
    conversation = new Conversation(platform, chat, reply, `${label[platform]} · ${name}`);
    conversations.set(key, conversation);
  }
  conversation.reply = reply;
  conversation.handle(text);
}

/** Splits long answers to fit a platform's message limit, at line breaks when possible. */
export function chunks(text, size) {
  const parts = [];
  let rest = text;
  while (rest.length > size) {
    let cut = rest.lastIndexOf("\n", size);
    if (cut < size / 2) cut = size;
    parts.push(rest.slice(0, cut));
    rest = rest.slice(cut).replace(/^\n/, "");
  }
  if (rest) parts.push(rest);
  return parts;
}

// ---- Telegram: Bot API long polling ----------------------------------------
function startTelegram(token) {
  const api = (method, body) =>
    fetch(`https://api.telegram.org/bot${token}/${method}`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify(body ?? {}),
      signal: controller.signal,
    }).then((response) => response.json());
  const controller = new AbortController();
  (async () => {
    status("telegram", "connecting", "info", true);
    let offset = 0;
    try {
      const me = await api("getMe");
      if (!me.ok) throw new Error(me.description ?? "bad token");
      status("telegram", `@${me.result.username}`, "success");
    } catch (error) {
      if (!controller.signal.aborted) status("telegram", `error: ${error.message}`, "error");
      return;
    }
    while (!controller.signal.aborted) {
      try {
        const updates = await api("getUpdates", { offset, timeout: 30, allowed_updates: ["message"] });
        for (const update of updates.result ?? []) {
          offset = update.update_id + 1;
          const message = update.message;
          if (!message?.text || message.from?.is_bot) continue;
          const chat = message.chat.id;
          receive("telegram", {
            chat,
            user: message.from.id,
            name: message.from.username ? `@${message.from.username}` : message.from.first_name ?? "Telegram",
            text: message.text,
            reply: async (text) => {
              for (const part of chunks(text, 4000)) await api("sendMessage", { chat_id: chat, text: part });
            },
          });
          api("sendChatAction", { chat_id: chat, action: "typing" }).catch(() => {});
        }
      } catch (error) {
        if (controller.signal.aborted) return;
        status("telegram", "reconnecting", "warning", true);
        await new Promise((resolve) => setTimeout(resolve, 5000));
      }
    }
  })();
  return () => controller.abort();
}

// ---- Discord: gateway WebSocket, replies over REST --------------------------
function startDiscord(token) {
  let socket;
  let heartbeat;
  let sequence = null;
  let self = null;
  let stopped = false;
  const rest = (path, body) =>
    fetch(`https://discord.com/api/v10${path}`, {
      method: "POST",
      headers: { authorization: `Bot ${token}`, "content-type": "application/json" },
      body: JSON.stringify(body),
    });
  const connect = () => {
    status("discord", "connecting", "info", true);
    socket = new WebSocket("wss://gateway.discord.gg/?v=10&encoding=json");
    socket.onmessage = (event) => {
      const payload = JSON.parse(event.data);
      if (payload.s !== null && payload.s !== undefined) sequence = payload.s;
      if (payload.op === 10) {
        clearInterval(heartbeat);
        heartbeat = setInterval(() => socket.send(JSON.stringify({ op: 1, d: sequence })), payload.d.heartbeat_interval);
        // Guild messages, direct messages and message content.
        const intents = (1 << 9) | (1 << 12) | (1 << 15);
        socket.send(JSON.stringify({ op: 2, d: { token, intents, properties: { os: process.platform, browser: "pi-gpui", device: "pi-gpui" } } }));
      } else if (payload.op === 0 && payload.t === "READY") {
        self = payload.d.user;
        status("discord", self.username, "success");
      } else if (payload.op === 0 && payload.t === "MESSAGE_CREATE") {
        const message = payload.d;
        if (message.author?.bot || !self) return;
        const direct = !message.guild_id;
        const mentioned = (message.mentions ?? []).some((user) => user.id === self.id);
        if (!direct && !mentioned) return;
        const text = message.content.replace(new RegExp(`<@!?${self.id}>`, "g"), "").trim();
        receive("discord", {
          chat: message.channel_id,
          user: message.author.id,
          name: message.author.global_name ?? message.author.username,
          text,
          reply: async (answer) => {
            for (const part of chunks(answer, 1900)) await rest(`/channels/${message.channel_id}/messages`, { content: part });
          },
        });
        rest(`/channels/${message.channel_id}/typing`, {}).catch(() => {});
      } else if (payload.op === 9) {
        status("discord", "error: invalid session or token", "error");
        stopped = true;
        socket.close();
      }
    };
    socket.onclose = () => {
      clearInterval(heartbeat);
      if (stopped) return;
      status("discord", "reconnecting", "warning", true);
      setTimeout(connect, 5000);
    };
    socket.onerror = () => {};
  };
  connect();
  return () => {
    stopped = true;
    clearInterval(heartbeat);
    socket?.close();
  };
}

// ---- Slack: Socket Mode -----------------------------------------------------
function startSlack(key) {
  const [appToken, botToken] = key.split("|");
  let socket;
  let stopped = false;
  let botUser = null;
  const slack = (method, body, tokenOverride) =>
    fetch(`https://slack.com/api/${method}`, {
      method: "POST",
      headers: { authorization: `Bearer ${tokenOverride ?? botToken}`, "content-type": "application/json; charset=utf-8" },
      body: JSON.stringify(body ?? {}),
    }).then((response) => response.json());
  const connect = async () => {
    status("slack", "connecting", "info", true);
    try {
      const auth = await slack("auth.test");
      if (!auth.ok) throw new Error(auth.error);
      botUser = auth.user_id;
      const opened = await slack("apps.connections.open", {}, appToken);
      if (!opened.ok) throw new Error(opened.error);
      socket = new WebSocket(opened.url);
    } catch (error) {
      status("slack", `error: ${error.message}`, "error");
      if (!stopped) setTimeout(connect, 30000);
      return;
    }
    socket.onmessage = (event) => {
      const envelope = JSON.parse(event.data);
      if (envelope.type === "hello") status("slack", "connected", "success");
      if (envelope.envelope_id) socket.send(JSON.stringify({ envelope_id: envelope.envelope_id }));
      if (envelope.type === "disconnect") socket.close();
      const message = envelope.payload?.event;
      if (envelope.type !== "events_api" || !message || message.bot_id || message.subtype) return;
      const direct = message.channel_type === "im";
      if (!(direct && message.type === "message") && message.type !== "app_mention") return;
      const thread = direct ? undefined : message.thread_ts ?? message.ts;
      receive("slack", {
        chat: thread ? `${message.channel}:${thread}` : message.channel,
        user: message.user,
        name: message.user,
        text: String(message.text ?? "").replace(new RegExp(`<@${botUser}>`, "g"), "").trim(),
        reply: async (answer) => {
          for (const part of chunks(answer, 3500)) await slack("chat.postMessage", { channel: message.channel, text: part, thread_ts: thread });
        },
      });
    };
    socket.onclose = () => {
      if (stopped) return;
      status("slack", "reconnecting", "warning", true);
      setTimeout(connect, 3000);
    };
    socket.onerror = () => {};
  };
  connect();
  return () => {
    stopped = true;
    socket?.close();
  };
}
