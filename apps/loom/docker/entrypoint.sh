#!/bin/sh
# loom container entrypoint: write the provider config from env (the
# API key value never lands in a file — provider.json only names the
# env var), start the bundled mock upstream when pointed at the default
# URL, then exec the launcher into `serve` on 0.0.0.0:7512.
#
# Env (all optional):
#   LOOM_LLM_BASEURL  OpenAI-compatible endpoint; default is the mock
#   LOOM_LLM_MODEL    model name; default mock-1
#   LOOM_LLM_API_KEY  the provider key (real mode: set this in the
#                     platform panel; mock mode gets a placeholder,
#                     because loom's honest-secret rule requires the
#                     named env to carry a value even when the mock
#                     checks no auth)
#   LOOM_LLM_API_KEY_NAME  grant a different env name instead
set -eu
BASEURL="${LOOM_LLM_BASEURL:-http://127.0.0.1:8099/v1}"
MODEL="${LOOM_LLM_MODEL:-mock-1}"
KEYENV="${LOOM_LLM_API_KEY_NAME:-LOOM_LLM_API_KEY}"
ROOT="${LOOM_ROOT:-/data}"
mkdir -p "$ROOT"
printf '{"baseURL": "%s", "model": "%s", "apiKeyEnv": "%s"}\n' \
  "$BASEURL" "$MODEL" "$KEYENV" > "$ROOT/provider.json"
if [ "$BASEURL" = "http://127.0.0.1:8099/v1" ]; then
  export LOOM_LLM_API_KEY="${LOOM_LLM_API_KEY:-mock-no-key-needed}"
  python3 /opt/zio/apps/loom/tools/mock-upstream.py 8099 &
fi
exec /opt/zio/apps/loom/loom serve \
  --provider-config "$ROOT/provider.json" --bind 0.0.0.0:7512
