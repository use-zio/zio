# Zio 分层工程入口（M0 定稿）
#
# 统一门禁入口：
#   just verify <profile>   check | ci | ci-heavy | wasm | release | selfhost
#     check      日常开发默认门禁：fmt-check + lint + 快速单测（目标 < 2 min）
#     ci         全量回归（CI rust 侧）：合同 + LSP + MCP + contribs
#     ci-heavy   CI 重型回归：合同 + LSP + MCP + contribs（前置 fast-gate 已拦截
#                 fmt/version/lint/build/unit）
#     wasm       WASM 引擎构建 + 版本身份 + npm 合同
#     release    发布前：ci + wasm + release CLI 构建 + 一致性断言
#     selfhost   三阶段自举固定点（独立档位，release 档，>1h）
#
# 薄别名（与上表等价，仅省一次参数）：
#   just check           = just verify check
#   just test            = just verify ci
#   just test-self-host  = just verify selfhost
#   just release-check   = just verify release
#
# 每个档位经 tools/verify.mjs 运行并产出单份整合报告；单门 recipe 可独立调用。
# CI（.github/workflows/ci.yml）的每个 job 调用 `just verify <profile>`。

set positional-arguments

# rustup 工具（cargo、wasm-bindgen 等）统一可见，避免非登录 shell PATH 缺失
export PATH := env_var("HOME") + "/.cargo/bin:" + env_var("PATH")

default: check

# ── 基础工具 ─────────────────────────────────────────────────────────

# 格式化（写回）
fmt:
    cargo fmt --all

# 格式化检查（只读）
fmt-check:
    cargo fmt --all -- --check

# 版本同步门：Cargo workspace、内部依赖、npm 两包、Python crate
version-check:
    bash tools/bump-version.sh --check

# Clippy lint：允许列表与 CI 完全一致（单一来源就是本文件）
# result_large_err：S1/S2 合入后 EvalError 体积变大触发（211 处，集中在
# contribs/native）；Box 化/收缩 EvalError 是 M1 error 表达层工作，届时摘除本条。
lint:
    cargo clippy --locked --workspace --all-targets -- -D warnings \
        -A clippy::result_large_err \
        -A clippy::arc_with_non_send_sync \
        -A clippy::too_many_arguments \
        -A clippy::needless_return \
        -A clippy::needless_for_each \
        -A clippy::needless_borrow \
        -A clippy::single_match \
        -A clippy::collapsible_if \
        -A clippy::collapsible_else_if \
        -A clippy::collapsible_match \
        -A clippy::type_complexity \
        -A clippy::useless_conversion \
        -A clippy::useless_format \
        -A clippy::len_zero \
        -A clippy::manual_clamp \
        -A clippy::suspicious_map \
        -A clippy::wrong_self_convention \
        -A clippy::new_without_default \
        -A clippy::question_mark \
        -A clippy::unnecessary_to_owned \
        -A clippy::iter_cloned_collect \
        -A clippy::cmp_owned \
        -A clippy::unnecessary_cast \
        -A clippy::explicit_auto_deref \
        -A clippy::module_inception \
        -A clippy::vec_init_then_push \
        -A clippy::redundant_locals \
        -A clippy::redundant_closure \
        -A clippy::redundant_closure_for_method_calls \
        -A clippy::single_char_pattern \
        -A clippy::single_char_add_str \
        -A clippy::while_let_on_iterator \
        -A clippy::err_expect \
        -A clippy::map_unwrap_or \
        -A clippy::single_match_else

# 全目标构建（contracts/LSP/CLI 的产物基础）
build:
    # zio-wasi is a wasm32-wasip1-only binary: it imports the
    # wasi_snapshot_preview1 functions directly, so a host link cannot
    # resolve them. It is built for the wasm target by the WASI payload
    # path (`zio build --target wasm-wasi`), not here.
    cargo build --locked --workspace --all-targets --exclude zio-wasi

# ── 测试档位 ─────────────────────────────────────────────────────────

# 核心单测：workspace 全部 --lib 目标（合同测试走 ci 档）
test-unit:
    env RUST_MIN_STACK=134217728 cargo test --locked --workspace --all-features --lib

# 启用仓库内置 Git Hooks（pre-commit 秒级格式检查 + pre-push 快速门禁）
setup-hooks:
    git config core.hooksPath .githooks
    chmod +x .githooks/pre-commit .githooks/pre-push

# 统一门禁入口：check | ci | ci-heavy | wasm | release | selfhost（透传 --fail-fast / --no-fail-fast）
verify profile *args:
    node tools/verify.mjs --profile "{{profile}}" {{args}}

# 日常开发默认门禁：fmt + lint + 快速单测
check: (verify "check")

# 定向合同：just test-contract effect_contract（其余参数透传 cargo test --）
test-contract *args:
    env RUST_MIN_STACK=134217728 cargo test --locked --workspace --all-features -- "$@"

# 定向 Org 源块契约：docs/book 与 apps/site/content 的 ZIO_TEST 稳定合同
# （参数透传 cargo test --，如 just test-org-syntax org_corpus）
test-org-syntax *args:
    env RUST_MIN_STACK=134217728 cargo test --locked -p zio-lang --test org_syntax_contract -- "$@"

# 全量回归：合同 + LSP + MCP + contribs（剥离 WASM 与自举）
test: (verify "ci")

# 三阶段自举固定点验证（独立档位：release 构建 + --ignored 自举合同）
test-self-host: (verify "selfhost")

# 自举固定点原始命令（verify.mjs 的 selfhost 档调用；也可独立使用）
test-self-host-raw:
    env RUST_MIN_STACK=134217728 cargo test --locked --release -p zio-core --test self_hosting -- --ignored

# 发布一致性断言：版本同步点 + WASM 引擎身份 + release CLI 在位
release-consistency:
    bash tools/bump-version.sh --check
    node --input-type=module -e "import assert from 'node:assert/strict'; import { readFileSync } from 'node:fs'; import { getBuildInfo } from './apps/site/src/lib/build-info.mjs'; import { initSync, build_info } from './apps/site/public/wasm/zio.js'; initSync({ module: readFileSync('apps/site/public/wasm/zio.wasm') }); assert.equal(JSON.parse(build_info()).version, getBuildInfo(process.cwd()).version, 'shipped wasm engine version must match the workspace version'); console.log('release consistency ok');"
    test -x target/release/zio

# ── contribs 独立门禁（M0 起与默认快速门禁解耦） ────────────────────

# contribs/tensor：纯 Python CPU 合同
test-tensor:
    python3 -m unittest discover -s contribs/tensor/tests

# contribs 合同入口
test-contribs: test-tensor

# ── 专项构建 ─────────────────────────────────────────────────────────

# 重建浏览器 WASM 产物（页面加载的引擎；编译产物，不入库）
build-wasm:
    ./apps/site/scripts/build-wasm.sh

# WASM 门禁：构建引擎 + 版本身份断言 + 浏览器合同 + npm 合同
test-wasm:
    ./apps/site/scripts/build-wasm.sh
    node --input-type=module -e "import assert from 'node:assert/strict'; import { readFileSync } from 'node:fs'; import { getBuildInfo } from './apps/site/src/lib/build-info.mjs'; import { initSync, build_info } from './apps/site/public/wasm/zio.js'; initSync({ module: readFileSync('apps/site/public/wasm/zio.wasm') }); assert.equal(JSON.parse(build_info()).version, getBuildInfo(process.cwd()).version); console.log('engine build-info identity ok');"
    env RUST_MIN_STACK=134217728 cargo test --locked -p zio-lang --test bundle_contract browser_bundle_runs_through_the_wasm_engine
    node --test contribs/node/zio/build-info.test.mjs

# LSP 门禁：用 zio 自身构建 toolchain/lsp/zio/main.zio + 协议探针
test-lsp:
    tools/build.sh lsp -o target/lsp-selftest/bin/zio-lsp
    python3 tools/lsp_probe.py target/lsp-selftest/bin/zio-lsp

# MCP 门禁：构建 zio-mcp + 完整 stdio 合同探针
test-mcp:
    tools/build.sh mcp -o target/mcp-selftest/bin/zio-mcp
    ZIO_MCP_BIN=target/mcp-selftest/bin/zio-mcp node tools/mcp_live_test.mjs

# Release CLI 构建
build-cli:
    tools/build.sh core --profile release

# ── 基准 ─────────────────────────────────────────────────────────────

# 跨语言控制组基准（先验证结果再计时）；SCALE<1 缩小负载供合同用途
bench SCALE="1":
    env ZIO_BENCH_SCALE="{{SCALE}}" ./tools/bench.sh --output benchmarks/bench.jsonl

# ── 报告与发布 ───────────────────────────────────────────────────────

# 发布前门禁：ci + wasm + release CLI + 一致性断言（见 tools/verify.mjs）
release-check: (verify "release")

# 重新生成生成性状态清单（提交前跑；CI 用 --check 校验）
status:
    bash tools/project-status.sh > docs/plan/status.md

status-check:
    bash tools/project-status.sh --check

# 清理整合报告与过期日志（不动构建缓存）
clean-temp:
    rm -rf target/reports
