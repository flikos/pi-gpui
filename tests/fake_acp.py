#!/usr/bin/env python3
"""A scripted ACP agent on stdio, for the crate's tests.

Usage: python3 -u fake_acp.py --scenario <name> --log <path>

It speaks the ACP v1 JSON-RPC 2.0 framing: one JSON object per line on
stdin/stdout. Every inbound message is appended to `--log` as
``{"in": <message>}``, followed by a ``{"fake": "start", "pid": ...}`` line
written before the first read; tests use the log to check what the client
actually sent (answers exactly once, the loaded session id) and the pid to
check that no child is left behind.

The scenarios are deterministic: fixed ids, no network, no clock-dependent
content. Run `fake_acp.py --list` to print them.
"""

import argparse
import json
import os
import sys

PROTOCOL_VERSION = 1
SESSION_ID = "s1"
SESSION_TITLE = "Scripted session"
SESSION_UPDATED_AT = "2026-12-07T12:00:00Z"
PERMISSION_IDS = (100, 101)
PROVIDER_ERROR = (
    "Internal error: Failed to resolve provider and model: "
    "Configuration value not found: GOOSE_PROVIDER"
)

SCENARIOS = [
    "initialize",
    "initialize-error",
    "unknown-method",
    "malformed",
    "prompt",
    "permission",
    "permission-queued",
    "cancel-answer",
    "cancel-no-answer",
    "load",
    "load-error",
    "list",
    "rpc-error",
    "exit-mid-turn",
    "auth-open",
    "auth-prompt",
]


class Agent:
    def __init__(self, scenario, log_path):
        self.scenario = scenario
        self.log = open(log_path, "a", encoding="utf-8", buffering=1)
        self.session = SESSION_ID
        self.prompt_count = 0
        # Server request id -> permission state.
        self.permissions = {}
        # A prompt request the agent has not answered yet.
        self.pending_prompt = None

    def record(self, message):
        self.log.write(json.dumps({"in": message}, separators=(",", ":")) + "\n")
        self.log.flush()

    def send(self, message):
        sys.stdout.write(json.dumps(message, separators=(",", ":")) + "\n")
        sys.stdout.flush()

    def result(self, request_id, result):
        self.send({"jsonrpc": "2.0", "id": request_id, "result": result})

    def error(self, request_id, code, message, data=None):
        error = {"code": code, "message": message}
        if data is not None:
            error["data"] = data
        self.send({"jsonrpc": "2.0", "id": request_id, "error": error})

    def notify(self, method, params):
        self.send({"jsonrpc": "2.0", "method": method, "params": params})

    def update(self, update):
        self.notify(
            "session/update",
            {"sessionId": self.session, "update": update},
        )

    def chunk(self, text):
        self.update(
            {
                "sessionUpdate": "agent_message_chunk",
                "content": {"type": "text", "text": text},
            }
        )

    def thought(self, text):
        self.update(
            {
                "sessionUpdate": "agent_thought_chunk",
                "content": {"type": "text", "text": text},
            }
        )

    def tool_call(self, tool_id, title, status):
        self.update(
            {
                "sessionUpdate": "tool_call",
                "toolCallId": tool_id,
                "title": title,
                "kind": "execute",
                "rawInput": {"command": "echo hi"},
                "status": status,
            }
        )

    def tool_done(self, tool_id, ok, text):
        self.update(
            {
                "sessionUpdate": "tool_call_update",
                "toolCallId": tool_id,
                "status": "completed" if ok else "failed",
                "content": [{"type": "text", "text": text}],
            }
        )

    def initialize_result(self):
        result = {
            "protocolVersion": PROTOCOL_VERSION,
            "agentInfo": {"name": "fake-acp", "version": "0.1"},
            "agentCapabilities": {
                "loadSession": True,
                "promptCapabilities": {"image": True, "embeddedContext": True},
                "sessionCapabilities": {"list": {}, "delete": {}, "close": {}},
            },
        }
        if self.scenario in ("auth-open", "auth-prompt"):
            result["authMethods"] = [
                {
                    "id": "goose-provider",
                    "name": "Configure Provider",
                    "description": "Run `goose configure` to set up your AI provider",
                }
            ]
        return result

    def run(self):
        self.log.write(
            json.dumps(
                {
                    "fake": "start",
                    "pid": os.getpid(),
                    "scenario": self.scenario,
                },
                separators=(",", ":"),
            )
            + "\n"
        )
        self.log.flush()
        for line in sys.stdin:
            line = line.strip()
            if not line:
                continue
            try:
                message = json.loads(line)
            except json.JSONDecodeError:
                self.log.write(
                    json.dumps({"fake": "unparsed", "line": line}) + "\n"
                )
                self.log.flush()
                continue
            self.record(message)
            self.handle(message)

    def handle(self, message):
        method = message.get("method")
        if method is None:
            self.on_reply(message)
            return
        request_id = message.get("id")
        params = message.get("params") or {}
        if method == "initialize":
            if self.scenario == "initialize-error":
                self.error(request_id, -32000, "fake initialize failed")
                return
            if self.scenario == "unknown-method":
                # Before the answer, so the handshake cannot finish first and
                # leave the probe unread. The client must answer -32601.
                self.send(
                    {
                        "jsonrpc": "2.0",
                        "id": 900,
                        "method": "vendor/ping",
                        "params": {"probe": True},
                    }
                )
            elif self.scenario == "malformed":
                sys.stdout.write("this line is not JSON\n")
                sys.stdout.flush()
            self.result(request_id, self.initialize_result())
        elif method == "session/new":
            if self.scenario == "auth-open":
                self.error(request_id, -32603, PROVIDER_ERROR)
            else:
                self.result(
                    request_id,
                    {
                        # `list` opens a different session so the sidebar
                        # shows both the new chat and the listed row.
                        "sessionId": "new-0" if self.scenario == "list" else SESSION_ID,
                        "configOptions": [
                            {"id": "provider", "currentValue": "fake"},
                            {"id": "model", "currentValue": "scripted"},
                        ],
                    },
                )
        elif method == "session/load":
            self.on_load(request_id, params)
        elif method == "session/list":
            self.result(
                request_id,
                {
                    "sessions": [
                        {
                            "sessionId": SESSION_ID,
                            "cwd": os.getcwd(),
                            "title": SESSION_TITLE,
                            "updatedAt": SESSION_UPDATED_AT,
                            "_meta": {
                                "messageCount": 3,
                                "providerId": "fake",
                                "modelId": "scripted",
                            },
                        }
                    ]
                },
            )
        elif method == "session/prompt":
            self.on_prompt(request_id, params)
        elif method == "session/cancel":
            self.on_cancel()
        elif method == "session/close":
            pass
        elif request_id is not None:
            self.error(request_id, -32601, f"method not found: {method}")

    def on_load(self, request_id, params):
        # `list` also replays: one fixture serves the sidebar listing and the
        # row the app opens from it.
        if self.scenario not in ("load", "list"):
            self.error(request_id, -32602, "unknown session")
            return
        self.session = params.get("sessionId") or SESSION_ID
        self.update(
            {
                "sessionUpdate": "user_message_chunk",
                "content": {"type": "text", "text": "hello"},
            }
        )
        self.chunk("hi there")
        self.tool_call("t1", "read · notes.txt", "in_progress")
        self.tool_done("t1", True, "notes")
        self.result(
            request_id,
            {
                "configOptions": [
                    {"id": "provider", "currentValue": "fake"},
                    {"id": "model", "currentValue": "scripted"},
                ]
            },
        )

    def on_prompt(self, request_id, params):
        self.prompt_count += 1
        if self.scenario == "load" and params.get("sessionId") != SESSION_ID:
            self.error(
                request_id,
                -32602,
                f"expected session {SESSION_ID}, got {params.get('sessionId')}",
            )
            return
        self.pending_prompt = request_id
        scenario = self.scenario
        if scenario == "prompt":
            self.stream_full_turn(request_id)
        elif scenario == "permission":
            self.ask_permissions(request_id, PERMISSION_IDS[:1])
        elif scenario == "permission-queued":
            self.ask_permissions(request_id, PERMISSION_IDS)
        elif scenario == "cancel-answer":
            if self.prompt_count == 1:
                self.chunk("partial")
            else:
                self.chunk("after cancel")
                self.result(request_id, {"stopReason": "end_turn"})
                self.pending_prompt = None
        elif scenario == "cancel-no-answer":
            self.chunk("partial")
        elif scenario == "load":
            self.chunk("continued")
            self.result(request_id, {"stopReason": "end_turn"})
            self.pending_prompt = None
        elif scenario == "rpc-error":
            if self.prompt_count == 1:
                self.error(
                    request_id,
                    -32000,
                    "model exploded",
                    {"retryable": False},
                )
                self.pending_prompt = None
            else:
                self.chunk("recovered")
                self.result(request_id, {"stopReason": "end_turn"})
                self.pending_prompt = None
        elif scenario == "exit-mid-turn":
            self.chunk("dying")
            sys.stderr.write("fake agent fell over\n")
            sys.stderr.flush()
            os._exit(7)
        elif scenario == "auth-prompt":
            self.error(request_id, -32603, PROVIDER_ERROR)
            self.pending_prompt = None
        elif scenario in ("malformed",):
            self.chunk("still here")
            self.result(request_id, {"stopReason": "end_turn"})
            self.pending_prompt = None
        else:
            self.chunk("ok")
            self.result(request_id, {"stopReason": "end_turn"})
            self.pending_prompt = None

    def stream_full_turn(self, request_id):
        self.thought("thinking about it")
        self.chunk("Hel")
        self.chunk("lo")
        self.tool_call("t1", "shell · echo hi", "in_progress")
        self.update(
            {
                "sessionUpdate": "tool_call_update",
                "toolCallId": "t1",
                "status": "in_progress",
                "content": [{"type": "text", "text": "hi"}],
            }
        )
        self.tool_done("t1", True, "hi\n")
        self.chunk("done")
        self.result(request_id, {"stopReason": "end_turn"})
        self.pending_prompt = None

    def ask_permissions(self, request_id, ids):
        for offset, server_id in enumerate(ids):
            tool_id = f"t{offset + 1}"
            self.tool_call(tool_id, f"shell · echo {tool_id}", "in_progress")
            self.permissions[server_id] = {
                "prompt": request_id,
                "tool": tool_id,
                "answered": False,
                "cancelled": False,
            }
            self.send(
                {
                    "jsonrpc": "2.0",
                    "id": server_id,
                    "method": "session/request_permission",
                    "params": {
                        "sessionId": self.session,
                        "toolCall": {
                            "toolCallId": tool_id,
                            "title": f"shell · echo {tool_id}",
                            "kind": "execute",
                        },
                        "options": [
                            {
                                "optionId": "allow",
                                "name": "Allow once",
                                "kind": "allow_once",
                            },
                            {
                                "optionId": "reject",
                                "name": "Reject once",
                                "kind": "reject_once",
                            },
                        ],
                    },
                }
            )

    def on_reply(self, message):
        request_id = message.get("id")
        state = self.permissions.get(request_id)
        if state is None or state["answered"]:
            return
        state["answered"] = True
        outcome = (message.get("result") or {}).get("outcome") or {}
        selected = outcome.get("outcome") == "selected"
        option = outcome.get("optionId")
        state["cancelled"] = not selected
        allowed = selected and option == "allow"
        self.tool_done(
            state["tool"],
            allowed,
            "hi\n" if allowed else "rejected",
        )
        if all(entry["answered"] for entry in self.permissions.values()):
            if any(entry["cancelled"] for entry in self.permissions.values()):
                # A cancelled dialog is followed by the turn's own cancel.
                return
            self.chunk("after the tool")
            self.result(state["prompt"], {"stopReason": "end_turn"})
            self.pending_prompt = None

    def on_cancel(self):
        if self.pending_prompt is None:
            return
        if any(entry["cancelled"] for entry in self.permissions.values()):
            self.result(self.pending_prompt, {"stopReason": "cancelled"})
            self.pending_prompt = None
        elif self.scenario == "cancel-answer":
            self.result(self.pending_prompt, {"stopReason": "cancelled"})
            self.pending_prompt = None
        # cancel-no-answer deliberately stays silent: the client's fallback
        # has to settle the turn without an answer.


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--scenario", choices=SCENARIOS)
    parser.add_argument("--log", default=os.devnull)
    parser.add_argument("--list", action="store_true")
    args = parser.parse_args()
    if args.list:
        print("\n".join(SCENARIOS))
        return
    if not args.scenario:
        parser.error("--scenario is required")
    Agent(args.scenario, args.log).run()


if __name__ == "__main__":
    main()