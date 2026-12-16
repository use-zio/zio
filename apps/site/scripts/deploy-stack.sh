#!/usr/bin/env bash
# 生产/开发栈重部署：按名称在所有 Dokploy 项目/环境中解析 compose，触发
# deploy（deployment.md「部署与域名绑定」的自动化入口；zio/zio-dev 两栈
# 同一 compose 文件、不同域名）。
#
#   STACK_NAME=zio STACK_BRANCH=main bash apps/site/scripts/deploy-stack.sh     # 钉分支+部署
#   STACK_NAME=zio-dev bash apps/site/scripts/deploy-stack.sh                   # 仅重部署（不改分支）
#
# 端点形状（2026-11-20 实测）：tRPC，头 x-api-key，GET 的 ?input= 与 POST 的
# body 都要包一层 {"json":...}——不包则 400 "expected object, received undefined"。
set -euo pipefail

api="${DOKPLOY_API_URL:?DOKPLOY_API_URL is required, e.g. https://dokploy.lszio.space}"
token="${DOKPLOY_API_TOKEN:?DOKPLOY_API_TOKEN is required}"
stack="${STACK_NAME:?STACK_NAME is required, e.g. zio}"
branch="${STACK_BRANCH:-}"
compose_file="${STACK_COMPOSE_FILE:-apps/site/docker-compose.dokploy.yml}"

post() { # post <procedure> <json-body>
  curl -sS --fail-with-body -X POST "$api/api/trpc/$1" \
    -H "x-api-key: $token" -H 'Content-Type: application/json' -d "{\"json\":$2}"
  printf '\n'
}

get() { # get <procedure> <json-input>
  curl -sS --fail-with-body "$api/api/trpc/$1?input=$(jq -rn --arg v "{\"json\":$2}" '$v|@uri')" \
    -H "x-api-key: $token"
  printf '\n'
}

jq_pick() { # jq_pick <json> <field>：跨层取第一个非空字段（Dokploy tRPC
  # 响应包 .result.data.json 一层或多层，形状不作硬假设）。
  printf '%s' "$1" | jq -r --arg f "$2" '[.. | objects | select(has($f) and .[$f] != null) | .[$f]][0] // ""'
}

# project.all → 跨项目/环境按名称找 compose（名称解析是 preview-stack.sh
# 实测出的唯一可靠方式：compose.one 只收 composeId）。
projects="$(get project.all '{}')"
compose_id="$(printf '%s' "$projects" | jq -r --arg stack "$stack" \
  '[.. | objects | select(.name? == $stack and .composeId? != null) | .composeId][0] // ""')"
if [ -z "$compose_id" ]; then
  printf 'compose named %s not found；原始响应：\n%s\n' "$stack" "$projects" >&2
  exit 1
fi
printf 'composeId=%s\n' "$compose_id"

one="$(get compose.one "{\"composeId\":\"$compose_id\"}")"
printf 'compose.one：\n%s\n' "$one"

if [ -n "$branch" ]; then
  github_id="$(jq_pick "$one" githubId)"
  owner="$(jq_pick "$one" owner)"
  repo="$(jq_pick "$one" repository)"
  if [ -z "$github_id" ] || [ -z "$owner" ] || [ -z "$repo" ]; then
    printf 'compose.one 缺 githubId/owner/repository，无法钉分支\n' >&2
    exit 1
  fi
  post compose.update "{\"composeId\":\"$compose_id\",\"sourceType\":\"github\",\"githubId\":$github_id,\"owner\":\"$owner\",\"repository\":\"$repo\",\"branch\":\"$branch\",\"composePath\":\"$compose_file\",\"autoDeploy\":true}"
  printf 'branch pinned to %s\n' "$branch"
fi

post compose.deploy "{\"composeId\":\"$compose_id\"}"
printf 'deploy triggered for %s\n' "$stack"
