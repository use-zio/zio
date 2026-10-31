#!/usr/bin/env bash
# smoke-ui — end-to-end offline smoke for the agent UI rendering path.
#
# Real entries, real HTTP, no simulation at the loom layer: the mock
# upstream plays the provider, `loom serve` runs under its launcher
# with loom's render_ui tool in the session, and /api/chat must return
# the hiccup block for a UI reply and nothing for a plain reply. What
# this proves: tool-spec → session → from-reply → response envelope.
# What it does NOT prove: the browser renderer (web/index.html) — open
# the console against a serve and look at it.
set -eu

ROOT="$(cd "$(dirname "$0")/../../.." && pwd)"
LOOM_DIR="$ROOT/apps/loom"
# The launcher grants the repo root as the app's read root, so the
# provider config and the data root must live under it — outside roots
# the host refuses the read, which is the launcher working, not a bug.
WORK="$ROOT/target/loom-smoke-ui"
rm -rf "$WORK"
mkdir -p "$WORK/root"
UP_PORT=18199
SERVE_PORT=18512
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
mkdir -p "$LOOM_ROOT"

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

UI_REPLY=$(curl -s -X POST "http://127.0.0.1:$SERVE_PORT/api/chat" \
  -H 'content-type: application/json' -d '{"message":"show me the ui-demo"}')
echo "ui-demo reply: $UI_REPLY"
echo "$UI_REPLY" | grep -q '"ui":\[' || { echo "FAIL: ui block missing from ui-demo reply"; exit 1; }
echo "$UI_REPLY" | grep -q 'loom-ui-panel' || { echo "FAIL: hiccup panel missing"; exit 1; }
echo "$UI_REPLY" | grep -q 'here is the live budget view' \
  || { echo "FAIL: reply text should come from the JSON text field"; exit 1; }

PLAIN_REPLY=$(curl -s -X POST "http://127.0.0.1:$SERVE_PORT/api/chat" \
  -H 'content-type: application/json' -d '{"message":"plain hello"}')
echo "plain reply: $PLAIN_REPLY"
if echo "$PLAIN_REPLY" | grep -q '"ui":\['; then
  echo "FAIL: plain reply must not carry a ui block"; exit 1
fi

echo "PASS: ui smoke (serve + render_ui extraction, offline)"
