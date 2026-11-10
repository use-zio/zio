#!/usr/bin/env python3
"""Mock external agent CLI for loom adapter smoke tests.

Two invocations, both answering NDJSON frames on stdout:

  --prompt TEXT                  one-shot (subprocess mode)
  --resume SESSION --prompt T    session continuity (relay mode)

Relay state lives in loom-mock-session.json in the cwd, so the session
id and the turn count belong to the AGENT — loom only forwards the id
the agent reports. Real agents (codex exec --json, claude -p
--output-format stream-json) speak this same line-delimited shape.
"""
import json
import pathlib
import sys


def emit(frame):
    print(json.dumps(frame), flush=True)


def main():
    args = sys.argv[1:]
    resume = None
    if "--resume" in args:
        i = args.index("--resume")
        resume = args[i + 1]
    prompt = ""
    if "--prompt" in args:
        prompt = args[args.index("--prompt") + 1]
    emit({"type": "status", "status": "working"})
    session_id = "mock-session-1"
    turn = 1
    if resume is not None:
        state = pathlib.Path("loom-mock-session.json")
        try:
            data = json.loads(state.read_text())
        except Exception:
            data = {"session_id": session_id, "turns": 0}
        session_id = data.get("session_id", session_id)
        turn = data.get("turns", 0) + 1
        state.write_text(json.dumps({"session_id": session_id, "turns": turn}))
    emit({"type": "result",
          "text": f"mock agent ({session_id} turn {turn}): {prompt}",
          "session_id": session_id})


main()
