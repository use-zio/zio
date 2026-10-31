#!/usr/bin/env bash
# smoke-trace — end-to-end offline smoke for the teaching-trace path.
#
# The launcher grants LOOM_TEACH_MODULES=agent (the opt-in), serve runs
# the real agent loop against the mock provider, and the panel's two
# endpoints must answer: POST /api/run drives agent-run (the loop's
# calls land in the teaching ring) and GET /api/trace returns those
# calls with names, line numbers and capped arguments. CORS is checked
# because the landing page is the trace's second consumer.
#
# What this proves: launcher grant → teaching port → ring → trace API.
# What it does NOT prove: the browser panel — open the console and look.
set -eu

ROOT="$(cd "$(dirname "$0")/../../.." && pwd)"
LOOM_DIR="$ROOT/apps/loom"
WORK="$ROOT/target/loom-smoke-trace"
rm -rf "$WORK"
mkdir -p "$WORK/root"
UP_PORT=18201
SERVE_PORT=18513
UP_PID=""
SERVE_PID=""
cleanup() {
  [ -n "$UP_PID" ] && kill "$UP_PID" 2>/dev/null || true
  [ -n "$SERVE_PID" ] && kill "$SERVE_PID" 2>/dev/null || true
  rm -rf "$WORK"
}
trap cleanup EXIT

python3 "$LOOM_DIR/tools/mock-upstream.py" "$UP_PORT" & UP_PID=$!

cat > "$WORK/provider.json" <<EOF
{"baseURL": "http://127.0.0.1:$UP_PORT", "model": "loom-mock", "apiKeyEnv": "LOOM_LLM_API_KEY"}
EOF
export LOOM_LLM_API_KEY=mock-key
export LOOM_ROOT="$WORK/root"
# The opt-in under test: the launcher must turn this env name into a
# grant, and the teaching port must watch the agent loop's calls.
export LOOM_TEACH_MODULES=agent

"$LOOM_DIR/loom" serve --provider-config "$WORK/provider.json" \
  --bind "127.0.0.1:$SERVE_PORT" > "$WORK/serve.log" 2>&1 & SERVE_PID=$!

ok=""
for _ in $(seq 1 50); do
  if curl -s "http://127.0.0.1:$SERVE_PORT/api/health" 2>/dev/null | grep -q '"ok"'; then
    ok=1; break
  fi
  sleep 0.2
done
if [ -z "$ok" ]; then
  echo "FAIL: serve did not come up; log:" >&2
  cat "$WORK/serve.log" >&2
  exit 1
fi

HEALTH=$(curl -s "http://127.0.0.1:$SERVE_PORT/api/health")
echo "health: $HEALTH"
echo "$HEALTH" | grep -q '"teach":true' \
  || { echo "FAIL: health should report the teaching port armed"; exit 1; }

RUN=$(curl -s -X POST "http://127.0.0.1:$SERVE_PORT/api/run" \
  -H 'content-type: application/json' -d '{"message":"print the sum 1..10"}')
echo "run: $RUN"
echo "$RUN" | grep -q '"status"' || { echo "FAIL: run returned no status"; exit 1; }

TRACE=$(curl -s "http://127.0.0.1:$SERVE_PORT/api/trace")
echo "$TRACE" | head -c 400; echo
echo "$TRACE" | grep -q '"events":\[' || { echo "FAIL: trace returned no events"; exit 1; }
# The watch boundary is the CALLER module (agent.zio): the loop's own
# decisions are visible with their arguments; the entry call — whose
# call site is oneshot.zio — is outside the boundary by design.
echo "$TRACE" | grep -q '"name":"complete"' \
  || { echo "FAIL: the ask-the-model call is not in the trace"; exit 1; }
echo "$TRACE" | grep -q '"name":"execute"' \
  || { echo "FAIL: the candidate-execution call is not in the trace"; exit 1; }
echo "$TRACE" | grep -q '"name":"revise"' \
  || { echo "FAIL: the revise call is not in the trace"; exit 1; }
echo "$TRACE" | grep -q '"args":\[' || { echo "FAIL: calls carry no argument renderings"; exit 1; }
echo "$TRACE" | grep -q 'libs/loom/agent.zio' \
  || { echo "FAIL: events should name the agent module they came from"; exit 1; }
# The redaction boundary: nothing from session.zio (where the API key
# travels) may appear in the ring, even though the loop called into it.
if echo "$TRACE" | grep -q 'session\.zio'; then
  echo "FAIL: the teaching port leaked a module outside the allowlist"; exit 1
fi

# The source route: the panel fetches the file a trace event names.
MODULE=$(echo "$TRACE" | python3 -c '
import json,sys
events = json.load(sys.stdin)["events"]
print(next(e["module"] for e in events if e["kind"] == "call"))')
SRC=$(curl -s "http://127.0.0.1:$SERVE_PORT/api/source?path=$(python3 -c "import urllib.parse,sys; print(urllib.parse.quote(sys.argv[1], safe=''))" "$MODULE")")
echo "$SRC" | grep -q 'agent-run' \
  || { echo "FAIL: /api/source did not return the traced module's source"; exit 1; }
SRC_REFUSED=$(curl -s -o /dev/null -w '%{http_code}' "http://127.0.0.1:$SERVE_PORT/api/source?path=/etc/passwd")
if [ "$SRC_REFUSED" = "200" ]; then
  echo "FAIL: /api/source served a file outside the app tree"; exit 1
fi

# Cursor: everything already seen, so an explicit cursor returns nothing
# new, and the count must match the run's event count.
CURSOR=$(echo "$TRACE" | python3 -c 'import json,sys; print(json.load(sys.stdin)["cursor"])')
AFTER=$(curl -s "http://127.0.0.1:$SERVE_PORT/api/trace?after=$CURSOR")
if echo "$AFTER" | grep -q '"events":\[\]'; then :; else
  echo "FAIL: explicit cursor must return no new events: $AFTER"; exit 1
fi

CORS=$(curl -s -D - -o /dev/null "http://127.0.0.1:$SERVE_PORT/api/trace" | grep -i "access-control-allow-origin" || true)
echo "$CORS" | grep -q "groiz.lszio.space" \
  || { echo "FAIL: /api/trace must allow the landing-page origin"; exit 1; }

# The landing page may also trigger ONE BOUNDED RUN (metered, clamped
# server-side); chat stays same-origin. Preflight answers the narrow
# grant (POST + content-type), not a reflection of the request.
RUN_CORS=$(curl -s -D - -o /dev/null -X POST "http://127.0.0.1:$SERVE_PORT/api/run" \
  -H 'content-type: application/json' -d '{"message":"print the sum 1..10"}' \
  | grep -i "access-control-allow-origin" || true)
echo "$RUN_CORS" | grep -q "groiz.lszio.space" \
  || { echo "FAIL: /api/run must allow the landing-page origin"; exit 1; }
PREFLIGHT=$(curl -s -D - -o /dev/null -X OPTIONS "http://127.0.0.1:$SERVE_PORT/api/run" \
  -H 'Origin: https://groiz.lszio.space' \
  -H 'Access-Control-Request-Method: POST' \
  -H 'Access-Control-Request-Headers: content-type')
echo "$PREFLIGHT" | grep -qi "^HTTP/.* 204" \
  || { echo "FAIL: /api/run preflight must answer 204: $PREFLIGHT"; exit 1; }
echo "$PREFLIGHT" | grep -qi "access-control-allow-methods: *POST" \
  || { echo "FAIL: preflight must grant POST"; exit 1; }
echo "$PREFLIGHT" | grep -qi "access-control-allow-headers: *content-type" \
  || { echo "FAIL: preflight must grant content-type"; exit 1; }

NO_CORS=$(curl -s -D - -o /dev/null -X POST "http://127.0.0.1:$SERVE_PORT/api/chat" \
  -H 'content-type: application/json' -d '{"message":"plain hello"}' | grep -ci "access-control-allow-origin" || true)
if [ "$NO_CORS" != "0" ]; then
  echo "FAIL: open-ended chat must stay same-origin (no CORS)"; exit 1
fi

echo "PASS: trace smoke (teaching port + run + cursor + CORS, offline)"
