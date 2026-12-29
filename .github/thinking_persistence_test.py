#!/usr/bin/env python3
"""Conversation-scoped thinking effort: resume must restore the thread's own
level instead of asking the user to set it again or falling back to whatever
global default another conversation changed.

Drives the built binary over --rpc with a local mock provider and an isolated
YAK_USER_PATH. Usage: python .github/thinking_persistence_test.py <yak>
"""

from __future__ import annotations

import json
import os
import subprocess
import sys
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path


class Handler(BaseHTTPRequestHandler):
    efforts: list[str | None] = []
    models: list[str] = []
    include_reasoning = False

    def log_message(self, *args):
        pass

    def do_POST(self):
        request = json.loads(self.rfile.read(int(self.headers.get("Content-Length", "0"))))
        self.efforts.append(request.get("reasoning_effort"))
        self.models.append(request["model"])
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        delta = {"content": "ok\n"}
        if self.include_reasoning:
            delta["reasoning_content"] = "mock reasoning"
        chunk = {
            "choices": [{"index": 0, "delta": delta, "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 5, "completion_tokens": 1},
        }
        self.wfile.write(b"data: " + json.dumps(chunk).encode() + b"\n\n")
        self.wfile.write(b"data: [DONE]\n\n")
        self.wfile.flush()


def run_rpc(binary: str, user: Path, work: Path, args: list[str], commands: list[dict]) -> list[dict]:
    env = dict(os.environ)
    env["YAK_USER_PATH"] = str(user)
    env["TERM"] = "xterm-256color"
    env["PATH"] = os.path.dirname(sys.executable) + os.pathsep + env.get("PATH", "")
    payload = "".join(json.dumps(cmd) + "\n" for cmd in commands)
    proc = subprocess.run(
        [binary, "--approval", "allow", "--rpc", *args],
        input=payload,
        text=True,
        capture_output=True,
        cwd=str(work),
        env=env,
        timeout=120,
    )
    if proc.returncode != 0:
        raise AssertionError((proc.returncode, proc.stderr[-1200:]))
    return [json.loads(line) for line in proc.stdout.splitlines() if line.startswith("{")]


def response_for(events: list[dict], command: str) -> dict:
    for event in events:
        if event.get("type") == "response" and event.get("command") == command:
            return event
    raise AssertionError((command, events))


def main() -> int:
    if len(sys.argv) != 2:
        print(__doc__, file=sys.stderr)
        return 2
    binary = str(Path(sys.argv[1]).resolve())
    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    try:
        with tempfile.TemporaryDirectory(prefix="yak-thinking-persist-") as tmp:
            root = Path(tmp)
            user, work = root / "user", root / "work"
            user.mkdir()
            work.mkdir()
            config = user / "config.json"
            config.write_text(
                json.dumps(
                    {
                        "providers": {
                            "mock": {
                                "kind": "openai-compat",
                                "api_key": "test",
                                "base_url": f"http://127.0.0.1:{server.server_port}/v1",
                                "models": ["m", "other"],
                            }
                        },
                        # global default deliberately differs from the thread level
                        "models": {
                            "default": "mock/m",
                            "thinking": "low",
                            "options": {
                                "mock/m": {"thinking_levels": '["low","high"]'},
                                "mock/other": {"thinking_levels": '["low","high"]'},
                            },
                        },
                    }
                ),
                encoding="utf-8",
            )

            # 1. Start a thread with an explicit high effort and persist a turn.
            events = run_rpc(
                binary, user, work, ["--thinking", "high"],
                [
                    {"id": "p1", "type": "prompt", "message": "remember high"},
                    {"id": "q1", "type": "quit"},
                ],
            )
            prompt = response_for(events, "prompt")
            assert prompt.get("success"), prompt
            # find the thread id from the transcript/result event
            thread = None
            for event in events:
                data = event.get("data") or {}
                if isinstance(data, dict) and data.get("thread"):
                    thread = data["thread"]
                if event.get("thread"):
                    thread = event["thread"]
            if not thread:
                # ask the store for the only thread
                threads = sorted((user / "threads").glob("*.jsonl"))
                assert len(threads) == 1, threads
                thread = threads[0].stem

            # 2. Resume without --thinking: the thread level must win over
            #    the global default (low).
            events = run_rpc(
                binary, user, work, ["--session", thread],
                [{"id": "s1", "type": "get_state"}, {"type": "quit"}],
            )
            resumed = response_for(events, "get_state")["data"]
            assert resumed.get("thinking") == "high", resumed

            # 3. An idle /thinking change recorded in the per-thread sidecar
            #    overrides the turn record on the next resume.
            prefs = user / "threads" / "thread-prefs.json"
            prefs.write_text(json.dumps({thread: {"thinking": "low"}}), encoding="utf-8")
            events = run_rpc(
                binary, user, work, ["--session", thread],
                [{"id": "s2", "type": "get_state"}, {"type": "quit"}],
            )
            assert response_for(events, "get_state")["data"].get("thinking") == "low"

            # 4. Explicit model default (empty sidecar value) overrides both
            #    the turn record and the global default.
            prefs.write_text(json.dumps({thread: {"thinking": ""}}), encoding="utf-8")
            events = run_rpc(
                binary, user, work, ["--session", thread],
                [{"id": "s3", "type": "get_state"}, {"type": "quit"}],
            )
            assert response_for(events, "get_state")["data"].get("thinking") is None

            # 5. A fresh conversation still uses the configured global default.
            events = run_rpc(
                binary, user, work, ["--no-session"],
                [{"id": "s4", "type": "get_state"}, {"type": "quit"}],
            )
            data = response_for(events, "get_state")["data"]
            assert data.get("thinking") == "low", data

            # 6. A model-bound sidecar follows its owning model across an
            #    idle switch, while the other model keeps its recorded effort.
            prefs.write_text(
                json.dumps({thread: {"thinking": "low", "model": "mock/other"}}),
                encoding="utf-8",
            )
            events = run_rpc(
                binary, user, work, ["--session", thread],
                [{"id": "s6a", "type": "get_state"}, {"type": "quit"}],
            )
            data = response_for(events, "get_state")["data"]
            assert (data.get("model"), data.get("thinking")) == ("mock/m", "high"), data
            events = run_rpc(
                binary, user, work, ["--session", thread, "-m", "mock/other"],
                [{"id": "s6b", "type": "get_state"}, {"type": "quit"}],
            )
            data = response_for(events, "get_state")["data"]
            assert (data.get("model"), data.get("thinking")) == ("mock/other", "low"), data
            events = run_rpc(
                binary, user, work, ["--session", thread, "-m", "mock/m"],
                [{"id": "s6c", "type": "get_state"}, {"type": "quit"}],
            )
            data = response_for(events, "get_state")["data"]
            assert (data.get("model"), data.get("thinking")) == ("mock/m", "high"), data

            # 7. RPC switch_session must not inherit a target thread's bound
            #    effort when the live model is different, even if the level is
            #    nominally supported by that model.
            prefs.write_text(
                json.dumps({thread: {"thinking": "high", "model": "mock/m"}}),
                encoding="utf-8",
            )
            events = run_rpc(
                binary, user, work, ["-m", "mock/other"],
                [
                    {"id": "s7a", "type": "get_state"},
                    {"id": "s7b", "type": "switch_session", "thread": thread},
                    {"id": "s7c", "type": "get_state"},
                    {"type": "quit"},
                ],
            )
            switched = next(
                (e for e in events if e.get("id") == "s7c"),
                None,
            )
            assert switched and switched.get("success"), switched
            data = switched["data"]
            assert (data.get("model"), data.get("thinking")) == ("mock/other", "low"), data

            # A fresh Flash configuration routes requests without a thinking setting.
            flash = "mock/deepseek-flash"
            routing_config = json.loads(config.read_text(encoding="utf-8"))
            routing_config["providers"]["mock"]["models"].append("deepseek-flash")
            routing_config["models"] = {
                "default": flash,
                "options": {flash: {
                    "thinking_levels": '["low","high"]',
                    "thinking_style": "deepseek",
                }},
            }
            config.write_text(json.dumps(routing_config), encoding="utf-8")
            cases = [
                ("Translate hello", [], "auto", "low"),
                ("Implement retry logic", [], "auto", "high"),
                ("Implement retry logic", ["--thinking", "low"], "low", "low"),
                ("Translate hello", ["--thinking", "default"], None, None),
            ]
            for message, flags, expected_state, expected_effort in cases:
                Handler.efforts.clear()
                events = run_rpc(binary, user, work, ["--no-session", *flags], [
                    {"id": "auto-state", "type": "get_state"},
                    {"id": "auto-prompt", "type": "prompt", "message": message},
                    {"type": "quit"},
                ])
                state = response_for(events, "get_state")["data"]
                assert (state.get("model"), state.get("thinking")) == (flash, expected_state), state
                assert response_for(events, "prompt").get("success"), events
                assert Handler.efforts == [expected_effort], (message, Handler.efforts)
            print("DeepSeek Flash default automatic routing passed")

            pro = "mock/deepseek-v4-pro"
            routing_config["providers"]["mock"]["models"].append("deepseek-v4-pro")
            routing_config["models"]["options"][pro] = {
                "thinking_levels": '["low","high","max"]',
                "thinking_style": "deepseek",
            }
            routing_config["agent"] = {"router": {"pool": [
                {"model": flash, "tier": "daily", "cost": 1},
                {"model": pro, "tier": "strong", "cost": 8},
            ]}}
            cases = [
                ("thinking", "Implement retries", [], None, "deepseek-flash", "high"),
                ("full", "Translate hello", [], None, "deepseek-flash", "low"),
                ("full", "Implement retries", [], None, "deepseek-v4-pro", "high"),
                ("model", "Implement retries", [], "low", "deepseek-v4-pro", "low"),
                ("model", "Implement retries", [], None, "deepseek-v4-pro", None),
                ("off", "Implement retries", [], None, "deepseek-flash", None),
                ("full", "Implement retries", ["--thinking", "low"], None, "deepseek-v4-pro", "low"),
                ("full", "Implement retries", ["-m", flash], None, "deepseek-flash", "high"),
            ]
            for scope, message, flags, configured, expected_model, expected_effort in cases:
                routing_config["agent"]["router"]["scope"] = scope
                if configured:
                    routing_config["models"]["thinking"] = configured
                else:
                    routing_config["models"].pop("thinking", None)
                config.write_text(json.dumps(routing_config), encoding="utf-8")
                Handler.efforts.clear()
                Handler.models.clear()
                events = run_rpc(binary, user, work, ["--no-session", *flags], [
                    {"id": "route", "type": "prompt", "message": message},
                    {"type": "quit"},
                ])
                assert response_for(events, "prompt").get("success"), events
                assert Handler.models == [expected_model], (scope, Handler.models)
                assert Handler.efforts == [expected_effort], (scope, Handler.efforts)

            # A routed task records Pro for usage while resume still starts
            # from the user's Flash selection.
            paths_before = set((user / "threads").glob("*.jsonl"))
            Handler.models.clear()
            events = run_rpc(binary, user, work, [], [
                {"id": "strong-turn", "type": "prompt", "message": "Implement retries"},
                {"type": "quit"},
            ])
            assert response_for(events, "prompt").get("success"), events
            assert Handler.models == ["deepseek-v4-pro"], Handler.models
            new_paths = set((user / "threads").glob("*.jsonl")) - paths_before
            assert len(new_paths) == 1, new_paths
            routed_thread = new_paths.pop()
            Handler.models.clear()
            events = run_rpc(binary, user, work, ["--session", routed_thread.stem], [
                {"id": "resumed-base", "type": "get_state"},
                {"id": "daily-turn", "type": "prompt", "message": "Translate hello"},
                {"type": "quit"},
            ])
            state = response_for(events, "get_state")["data"]
            assert state.get("model") == flash, state
            assert Handler.models == ["deepseek-flash"], Handler.models

            # A different provider needs opt-in. Once it creates provider
            # reasoning, the following task must stay with that provider.
            foreign = "other/remote-strong"
            routing_config["providers"]["other"] = {
                "kind": "openai-compat",
                "api_key": "test",
                "base_url": f"http://127.0.0.1:{server.server_port}/other",
                "models": ["remote-strong"],
            }
            routing_config["models"]["options"][foreign] = {
                "thinking_levels": '["low","high"]',
                "thinking_style": "deepseek",
            }
            router = routing_config["agent"]["router"]
            router["pool"] = [{"model": foreign, "tier": "strong"}]
            config.write_text(json.dumps(routing_config), encoding="utf-8")
            Handler.models.clear()
            events = run_rpc(binary, user, work, ["--no-session"], [
                {"id": "cross-disabled", "type": "prompt", "message": "Implement retries"},
                {"type": "quit"},
            ])
            assert response_for(events, "prompt").get("success"), events
            assert Handler.models == ["deepseek-flash"], Handler.models
            router["cross_provider"] = True
            config.write_text(json.dumps(routing_config), encoding="utf-8")
            Handler.models.clear()
            Handler.include_reasoning = True
            paths_before = set((user / "threads").glob("*.jsonl"))
            events = run_rpc(binary, user, work, [], [
                {"id": "cross-allowed", "type": "prompt", "message": "Implement retries"},
                {"type": "quit"},
            ])
            assert response_for(events, "prompt").get("success"), events
            assert Handler.models == ["remote-strong"], Handler.models
            new_paths = set((user / "threads").glob("*.jsonl")) - paths_before
            assert len(new_paths) == 1, new_paths
            Handler.models.clear()
            events = run_rpc(binary, user, work, ["--session", new_paths.pop().stem], [
                {"id": "cross-resume", "type": "prompt", "message": "Translate hello"},
                {"type": "quit"},
            ])
            assert response_for(events, "prompt").get("success"), events
            assert Handler.models == ["remote-strong"], Handler.models
            Handler.include_reasoning = False
            print("Router control scopes and manual overrides passed")
            print("conversation thinking persistence passed")
    finally:
        server.shutdown()
        server.server_close()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
