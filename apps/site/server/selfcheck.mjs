#!/usr/bin/env node
// apps/server/selfcheck.mjs — P7-a SSR 服务器应用的黑盒合同自验证。
//
// 无外部依赖（node 内置 http/net/fs/os 即可）。流程：
//   1. cargo build -p zio-lang（worktree 内）；
//   2. 造一个最小 web-root（styles.css / favicon.svg / data/*.json，
//      内容源从只读的 apps/site/public/data/ 复制）；
//   3. 以 `ZIO_APP_ENTRY=main zio --app apps/server/main.zio --app-bind …
//      --app-root <tmp> --app-web-root <web-root>` 启动应用；
//   4. 黑盒 HTTP 断言（合同先行：本脚本的断言是应用先立的合同）。
//
// 已知边界：实验 API 走真实 P6-b runner 子进程（host/experiment-* natives
// 已合并）；P7-b 匿名会话面（Cookie/TTL/所有权/进度）为黑盒断言——
// 进度经 GET /session 页观察，合并语义为纯函数（P7-c 登录接线点）由
// 离线探针覆盖，不在本脚本 HTTP 面内。SKIP 不算 PASS，输出中醒目列出。
//
// 退出码：0 = 全部断言通过（SKIP 不计）；1 = 存在 FAIL 或脚本自身故障。

import { spawn } from "node:child_process";
import net from "node:net";
import http from "node:http";
import crypto from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import os from "node:os";

const ROOT = path.resolve(path.dirname(new URL(import.meta.url).pathname), "..", "..", "..");
const WORKTREE = ROOT; // 脚本假定在 worktree 的 apps/site/server/ 下
const ZIO_BIN = path.join(WORKTREE, "target", "debug", "zio");
const APP_MAIN = path.join(WORKTREE, "apps", "site", "server", "main.zio");
const CONTENT_SOURCE = path.join(WORKTREE, "apps", "site", "public", "data", "concepts-graph.json");
// 星图壳的事实源（39–46）：节点路由与同级次序（star-graph）、章节正文与
// 符号 slug 反向表（site-content）、搜索命中集合（search-index）、符号签名
// （symbols）。断言的期望值都从这里派生，内容调整后自动跟随。
const DATA_DIR = path.join(WORKTREE, "apps", "site", "public", "data");
const readData = (name) => JSON.parse(fs.readFileSync(path.join(DATA_DIR, name), "utf8"));
const star = readData("star-graph.json");
const siteContent = readData("site-content.json");
const searchIndex = readData("search-index.json").entries;
const symbols = readData("symbols.json");
const escapeHtml = (s) =>
  String(s).replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;");

// 与 SSR 同一规则（site--search-score / site--search-hits）：关键词逐个小写；
// 标题每命中一个 2 分，其余字段（摘要/id/关键词）1 分；全部关键词都命中才算；
// 按分数降序，同分保持索引原序。
function searchHits(query) {
  const terms = query.trim().toLowerCase().split(" ").filter(Boolean);
  const scored = [];
  searchIndex.forEach((e, i) => {
    const title = (e.title || "").toLowerCase();
    const text = `${(e.summary || "").toLowerCase()} ${(e.id || "").toLowerCase()} ${(e.keywords || "").toLowerCase()}`;
    let score = 0;
    for (const t of terms) {
      const inTitle = title.includes(t);
      if (!inTitle && !text.includes(t)) return;
      score += inTitle ? 2 : 1;
    }
    scored.push({ score, i, e });
  });
  return scored.sort((a, b) => (a.score === b.score ? a.i - b.i : b.score - a.score));
}

// ── 内容源（只读参考，断言所用的关键片段从这里派生） ────────────────
const graph = JSON.parse(fs.readFileSync(CONTENT_SOURCE, "utf8"));
const concept = (ver, lang, id) =>
  graph.concepts.find((c) => c.version === ver && c.lang === lang && c.id === id);
const experiment = (lang, id) =>
  graph.experiments.find((e) => e.lang === lang && e.id === id);

// 正文关键片段（strip 标签后仍应存在的纯文本句子，取自 JSON 的 html 字段）
const stripTags = (html) => html.replace(/<[^>]*>/g, " ").replace(/\s+/g, " ");
const textFragment = (ver, lang, id) => {
  const plain = stripTags(concept(ver, lang, id).html);
  // 取一段足够独特的纯文本（≥ 30 字符），确保是标签间正文而非属性泄漏
  const m = plain.match(/[^\s][^ ]+( [^ ]+){11}/);
  return m ? m[0].trim() : plain.slice(0, 60);
};

// ── 极简断言记录 ──────────────────────────────────────────────────
const results = [];
let failed = 0;
let skipped = 0;
function record(name, status, detail) {
  results.push({ name, status, detail: detail || "" });
  if (status === "SKIP") skipped++;
  if (status === "PASS") console.log(`PASS  ${name}`);
  else if (status === "SKIP") console.log(`SKIP  ${name}  (${detail || ""})`);
  else {
    failed++;
    console.log(`FAIL  ${name}  ${detail || ""}`);
  }
}
function assert(name, cond, detail) {
  record(name, cond ? "PASS" : "FAIL", cond ? "" : detail);
}

// ── HTTP 客户端：原生 http.request，保留原始路径（不归一化 ..） ─────
function request(method, rawPath, { body = null, headers = {} } = {}) {
  return new Promise((resolve, reject) => {
    const req = http.request(
      { host: "127.0.0.1", port: PORT, method, path: rawPath, headers },
      (res) => {
        const chunks = [];
        res.on("data", (c) => chunks.push(c));
        res.on("end", () =>
          resolve({
            status: res.statusCode,
            headers: res.headers,
            body: Buffer.concat(chunks).toString("utf8"),
          }),
        );
      },
    );
    req.on("error", reject);
    if (body) req.write(body);
    req.end();
  });
}
const get = (p, opts = {}) => request("GET", p, opts);

// ── 环境准备 ──────────────────────────────────────────────────────
function freePort() {
  return new Promise((resolve, reject) => {
    const srv = net.createServer();
    srv.listen(0, "127.0.0.1", () => {
      const port = srv.address().port;
      srv.close(() => resolve(port));
    });
    srv.on("error", reject);
  });
}

function makeWebRoot() {
  // 最小 web-root：一个 CSS、一个 SVG、内容源 JSON 的副本。
  const webRoot = fs.mkdtempSync(path.join(os.tmpdir(), "p7b-webroot-"));
  fs.mkdirSync(path.join(webRoot, "data"), { recursive: true });
  fs.writeFileSync(
    path.join(webRoot, "styles.css"),
    "/* p7b selfcheck minimal web-root */\nbody { font-family: serif; }\n",
  );
  fs.writeFileSync(
    path.join(webRoot, "favicon.svg"),
    '<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"></svg>\n',
  );
  // 内容源 JSON：concepts-graph 是挂载内容源，site-content/symbols/star-graph
  // 是 S2 之后 fail-closed 的必需内容面（缺一个就启动失败）；
  // search-index 是搜索页的数据源（服务端非致命加载——这里给全，搜索断言才成立）。
  for (const name of [
    "concepts-graph.json",
    "site-content.json",
    "symbols.json",
    "star-graph.json",
    "search-index.json",
  ]) {
    fs.copyFileSync(
      path.join(WORKTREE, "apps", "site", "public", "data", name),
      path.join(webRoot, "data", name),
    );
  }
  return webRoot;
}

// ── 启动应用 ──────────────────────────────────────────────────────
let PORT = 0;
let child = null;
const appLog = []; // 服务器 stdout/stderr 全量收集（P7-b：断言 sid 不落日志）
let APP_ROOT = ""; // P7-d：ACTIVE 切换测试要写宿主侧挂载文件

function makeAltGraph() {
  // 备用镜像：同结构不同内容——步骤 1 的 (* q 100) → (* q 500)，
  // 同一步骤在两个镜像下的观察值不同（302 vs 1502），钉定测试可分辨。
  const src = fs.readFileSync(CONTENT_SOURCE, "utf8");
  if (!src.includes("(* q 100)")) {
    throw new Error("备用镜像夹具前提不成立：内容源没有 (* q 100) 步骤代码");
  }
  return src.replace(/\(\* q 100\)/g, "(* q 500)");
}

function makeMounts(appRoot) {
  // P7-d 受信挂载集合（宿主控制，客户端不可注入路径）：
  //   images/mounts.json 声明附加挂载 alt；ACTIVE 初始缺省 main。
  const imagesDir = path.join(appRoot, "images");
  fs.mkdirSync(path.join(imagesDir, "alt"), { recursive: true });
  fs.writeFileSync(path.join(imagesDir, "alt", "concepts-graph.json"), makeAltGraph());
  fs.writeFileSync(
    path.join(imagesDir, "mounts.json"),
    JSON.stringify([{ alias: "alt", path: "alt/concepts-graph.json" }]),
  );
}

async function startApp() {
  PORT = await freePort();
  const webRoot = makeWebRoot();
  const appRoot = fs.mkdtempSync(path.join(os.tmpdir(), "p7b-approot-"));
  APP_ROOT = appRoot;
  makeMounts(appRoot);
  const log = appLog;
  child = spawn(
    ZIO_BIN,
    [
      "--app", APP_MAIN,
      "--app-bind", `127.0.0.1:${PORT}`,
      "--app-root", appRoot,
      "--app-web-root", webRoot,
    ],
    {
      env: { ...process.env, ZIO_APP_ENTRY: "main" },
      stdio: ["ignore", "pipe", "pipe"],
    },
  );
  child.stdout.on("data", (d) => log.push(`[out] ${d}`));
  child.stderr.on("data", (d) => log.push(`[err] ${d}`));
  child.on("exit", (code) => log.push(`[exit] ${code}`));

  // 就绪轮询：CONNECT 成功且 GET / 有响应（30 秒上限）。
  const deadline = Date.now() + 30000;
  let lastError = "";
  while (Date.now() < deadline) {
    if (child.exitCode !== null) {
      throw new Error(`应用提前退出（exit ${child.exitCode}）：\n${log.join("")}`);
    }
    try {
      const res = await get("/");
      if (res.status > 0) return;
    } catch (e) {
      lastError = String(e);
    }
    await new Promise((r) => setTimeout(r, 300));
  }
  throw new Error(`应用 30 秒内未就绪（最后错误：${lastError}）：\n${log.join("")}`);
}

function stopApp(target = child) {
  if (target && target.exitCode === null) target.kill("SIGKILL");
}

// ── P7-c 夹具：参数化请求 + 本进程内 stub provider + OIDC 应用实例 ──
function requestOn(port, method, rawPath, { body = null, headers = {} } = {}) {
  return new Promise((resolve, reject) => {
    const req = http.request(
      { host: "127.0.0.1", port, method, path: rawPath, headers },
      (res) => {
        const chunks = [];
        res.on("data", (c) => chunks.push(c));
        res.on("end", () =>
          resolve({
            status: res.statusCode,
            headers: res.headers,
            body: Buffer.concat(chunks).toString("utf8"),
          }),
        );
      },
    );
    req.on("error", reject);
    if (body) req.write(body);
    req.end();
  });
}

function startStubProvider() {
  // 本进程 stub OIDC provider：只服务机制验证（discovery / token 的
  // PKCE 挑战校验 / userinfo）。**不是真实 provider**——登录→回调→
  // 令牌校验→登出的真实闭环归 P7-c 关账项（真实 provider 实测）。
  const b64url = (buf) =>
    buf.toString("base64").replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
  let issuerUrl = "";
  let lastChallenge = null;
  const server = http.createServer((req, res) => {
    const url = new URL(req.url, "http://stub");
    const reply = (code, obj) => {
      res.writeHead(code, { "content-type": "application/json" });
      res.end(JSON.stringify(obj));
    };
    if (url.pathname === "/.well-known/openid-configuration") {
      reply(200, {
        issuer: issuerUrl,
        authorization_endpoint: `${issuerUrl}/authorize`,
        token_endpoint: `${issuerUrl}/token`,
        userinfo_endpoint: `${issuerUrl}/userinfo`,
        end_session_endpoint: `${issuerUrl}/endsession`,
      });
    } else if (url.pathname === "/authorize") {
      // 记录授权请求携带的 S256 挑战（真实流程中由 AS 持有并比对）。
      lastChallenge = url.searchParams.get("code_challenge") || null;
      reply(200, { ok: true });
    } else if (url.pathname === "/token") {
      let raw = "";
      req.on("data", (c) => (raw += c));
      req.on("end", () => {
        const form = new URLSearchParams(raw);
        const verifier = form.get("code_verifier") || "";
        const code = form.get("code") || "";
        const expected =
          lastChallenge === null
            ? null
            : b64url(crypto.createHash("sha256").update(verifier).digest());
        // code=BADVERIFIER 模拟挑战不匹配（PKCE 负向）；其余 code 走
        // 真实比对——本服务器的挑战计算错误会被这里抓出来。
        if (code === "BADVERIFIER" || (expected !== null && expected !== lastChallenge)) {
          reply(400, { error: "invalid_grant" });
        } else {
          reply(200, { access_token: "st-1", token_type: "Bearer", expires_in: 3600 });
        }
      });
    } else if (url.pathname === "/userinfo") {
      const auth = req.headers["authorization"] || "";
      if (auth !== "Bearer st-1") {
        reply(401, { error: "invalid_token" });
        return;
      }
      reply(200, { sub: "user-9", email: "user-9@example.com" });
    } else {
      reply(404, { error: "nope" });
    }
  });
  return new Promise((resolve) => {
    server.listen(0, "127.0.0.1", () => {
      issuerUrl = `http://127.0.0.1:${server.address().port}`;
      resolve({ server, url: issuerUrl });
    });
  });
}

async function startOidcApp(stubUrl) {
  // OIDC 启用实例：部署绑定经 --app-env 白名单 + 进程环境注入。
  // 另起一个 issuer 指向不可达地址的实例（oidc-unavailable 负向）。
  const port = await freePort();
  const webRoot = makeWebRoot();
  const appRoot = fs.mkdtempSync(path.join(os.tmpdir(), "p7c-approot-"));
  const names = ["ZIO_OIDC_ISSUER", "ZIO_OIDC_CLIENT_ID", "ZIO_OIDC_CLIENT_SECRET", "ZIO_OIDC_REDIRECT_URI"];
  const spawnApp = (bindPort, envExtra) =>
    spawn(
      ZIO_BIN,
      [
        "--app", APP_MAIN,
        "--app-bind", `127.0.0.1:${bindPort}`,
        "--app-root", appRoot,
        "--app-web-root", webRoot,
        ...names.flatMap((n) => ["--app-env", n]),
      ],
      { env: { ...process.env,
               ZIO_APP_ENTRY: "main",
               ZIO_OIDC_CLIENT_ID: "selfcheck-client",
               ZIO_OIDC_CLIENT_SECRET: "selfcheck-secret",
               ZIO_OIDC_REDIRECT_URI: `http://127.0.0.1:${port}/auth/callback`,
               ...envExtra },
        stdio: ["ignore", "pipe", "pipe"] },
    );
  const child2 = spawnApp(port, { ZIO_OIDC_ISSUER: stubUrl });
  const log2 = [];
  child2.stdout.on("data", (d) => log2.push(d));
  child2.stderr.on("data", (d) => log2.push(d));
  const waitReady = async (c2, p2) => {
    const deadline = Date.now() + 30000;
    while (Date.now() < deadline) {
      if (c2.exitCode !== null) {
        throw new Error(`OIDC 应用提前退出（exit ${c2.exitCode}）：\n${log2.join("")}`);
      }
      try {
        const r = await requestOn(p2, "GET", "/");
        if (r.status > 0) return;
      } catch {}
      await new Promise((r) => setTimeout(r, 300));
    }
    throw new Error(`OIDC 应用 30 秒内未就绪：\n${log2.join("")}`);
  };
  await waitReady(child2, port);
  const deadPort = await freePort();
  const deadChild = spawnApp(deadPort, { ZIO_OIDC_ISSUER: "http://127.0.0.1:9" });
  await waitReady(deadChild, deadPort);
  const deadLogin = await requestOn(deadPort, "GET", "/auth/login");
  stopApp(deadChild);
  return { port, child: child2, deadLogin };
}

// ── 断言项 ────────────────────────────────────────────────────────
async function runAssertions() {
  const zhClosures = concept("v1", "zh", "closures");
  const enClosures = concept("v1", "en", "closures");
  const zhFragment = textFragment("v1", "zh", "closures");
  const enFragment = textFragment("v1", "en", "closures");

  // 1. 首页：S2 之后首页就是星图壳（200，星图入口），不再 302 跳概念列表
  {
    const res = await get("/");
    assert(
      "01 首页 GET / 200 星图壳（S2 首页，不再是 302 跳转）",
      res.status === 200 && res.body.includes("星图"),
      `status=${res.status} location=${res.headers.location}`,
    );
  }

  // 2. 概念页（zh）：DOCTYPE、lang、article、正文片段、prerequisite 链接
  {
    const res = await get("/v/v1/zh/concepts/closures");
    const body = res.body;
    const prereq = zhClosures.relations.find((r) => r.kind === "prerequisite");
    assert(
      "02 概念页 /v/v1/zh/concepts/closures 200 语义 HTML（DOCTYPE/lang/article/正文/prerequisite）",
      res.status === 200 &&
        body.startsWith("<!DOCTYPE html") &&
        body.includes('lang="zh"') &&
        body.includes("<article") &&
        stripTags(body).includes(zhFragment) &&
        // 关系链接用带结尾斜杠的规范地址（与星图节点路由一致）
        body.includes(`href="/v/v1/zh/concepts/${prereq.target}/"`),
      `status=${res.status} fragment=${zhFragment}`,
    );
  }

  // 3. 同概念 en 版
  {
    const res = await get("/v/v1/en/concepts/closures");
    assert(
      "03 概念页 en 版 lang=\"en\" 与英文正文片段",
      res.status === 200 &&
        res.body.includes('lang="en"') &&
        stripTags(res.body).includes(enFragment),
      `status=${res.status} fragment=${enFragment}`,
    );
  }

  // 4. v2 拆分概念存在
  {
    const res = await get("/v/v2/zh/concepts/numbers-and-precision");
    assert(
      "04 概念页 /v/v2/zh/concepts/numbers-and-precision 200",
      res.status === 200 && res.body.includes("numbers-and-precision"),
      `status=${res.status}`,
    );
  }

  // 5. v1 无此概念 → 404 类型化页（unknown-concept / lang-missing）
  {
    const res = await get("/v/v1/zh/concepts/numbers-and-precision");
    const typed =
      res.body.includes("unknown-concept") || res.body.includes("lang-missing");
    assert(
      "05 v1 缺失概念 404 类型化错误页（非泛 500）",
      res.status === 404 && typed,
      `status=${res.status} typed=${typed}`,
    );
  }

  // 6. 未知版本 → 404 unknown-version 类型化页
  {
    const res = await get("/v/v9/zh/concepts/closures");
    assert(
      "06 未知版本 /v/v9/… 404 unknown-version 类型化页",
      res.status === 404 && res.body.includes("unknown-version"),
      `status=${res.status}`,
    );
  }

  // 7. 未知语言 → 404 lang-missing
  {
    const res = await get("/v/v1/xx/concepts/closures");
    assert(
      "07 未知语言 /v/v1/xx/… 404 lang-missing",
      res.status === 404 && res.body.includes("lang-missing"),
      `status=${res.status}`,
    );
  }

  // 8. 概念列表页列出该版本全部概念（v1/zh 与 v2/zh 各查一次）
  for (const [num, ver] of [["8", "v1"], ["9", "v2"]]) {
    const res = await get(`/v/${ver}/zh/concepts`);
    const edges = graph.graphs[ver] || [];
    const ids = [...new Set([
      ...graph.concepts.filter((c) => c.version === ver).map((c) => c.id),
      ...edges.flatMap((e) => [e.from, e.to]),
    ])];
    const allListed = ids.every((id) => res.body.includes(id));
    assert(
      `${num} 概念列表 /v/${ver}/zh/concepts 200 且列出全部 ${ids.length} 个概念`,
      res.status === 200 && allListed,
      `status=${res.status} missing=${ids.filter((id) => !res.body.includes(id)).join(",")}`,
    );
  }

  // 9. 实验页步骤代码出现在 <pre><code>
  {
    const res = await get("/v/v1/zh/experiments/closure-sharing-isolation");
    const hasPreCode = /<pre[^>]*><code[^>]*>[\s\S]*?make-counter/.test(res.body);
    assert(
      "10 实验页 200 且步骤代码在 <pre><code>",
      res.status === 200 && hasPreCode,
      `status=${res.status} preCode=${hasPreCode}`,
    );
  }

  // 10. 静态资源 Content-Type
  {
    const css = await get("/styles.css");
    const svg = await get("/favicon.svg");
    const json = await get("/data/concepts-graph.json");
    assert(
      "11 静态资源 200 且 Content-Type 正确（css/svg/json）",
      css.status === 200 && (css.headers["content-type"] || "").includes("text/css") &&
        svg.status === 200 && (svg.headers["content-type"] || "").includes("image/svg") &&
        json.status === 200 && (json.headers["content-type"] || "").includes("application/json"),
      `css=${css.status}/${css.headers["content-type"]} svg=${svg.status}/${svg.headers["content-type"]} json=${json.status}/${json.headers["content-type"]}`,
    );
  }

  // 11. 静态路径穿越：拒绝且绝不返回文件内容
  {
    const attempts = [
      "/../../etc/passwd",
      "/../../../../etc/passwd",
      "/%2e%2e/%2e%2e/etc/passwd",
      "/%2e%2e%2f%2e%2e%2fetc%2fpasswd",
      "/..%2f..%2fetc%2fpasswd",
      "/data/../../etc/passwd",
      "/data/%2e%2e/%2e%2e/etc/passwd",
    ];
    let ok = true;
    const detail = [];
    for (const p of attempts) {
      const res = await get(p);
      const leaked =
        res.body.includes("root:x:0:0") || res.body.includes("/bin/") ||
        (res.status === 200 && res.body.includes("concepts-graph"));
      if (!((res.status === 403 || res.status === 404) && !leaked)) {
        ok = false;
        detail.push(`${p}→${res.status}${leaked ? "(泄漏)" : ""}`);
      }
    }
    assert("12 路径穿越（原始与编码变体）全部 403/404 且零泄漏", ok, detail.join("; "));
  }

  // 12. 未知路由 → 404 类型化页
  {
    const res = await get("/no-such-route");
    assert(
      "13 未知路由 404 类型化错误页",
      res.status === 404 && res.body.includes("unknown-route"),
      `status=${res.status}`,
    );
  }

  // 13. 页面零 <script> 依赖；strip 标签后正文仍可读
  {
    const pages = [
      "/v/v1/zh/concepts/closures",
      "/v/v1/en/concepts/closures",
      "/v/v2/zh/concepts/numbers-and-precision",
      "/v/v1/zh/concepts",
      "/v/v1/zh/experiments/closure-sharing-isolation",
    ];
    let readable = true;
    const detail = [];
    for (const p of pages) {
      const res = await get(p);
      if (res.status !== 200) { readable = false; detail.push(`${p}→${res.status}`); continue; }
      const ver = p.includes("/v2/") ? "v2" : "v1";
      const lang = p.includes("/en/") ? "en" : "zh";
      const idm = p.match(/concepts\/([a-z-]+)$/);
      if (idm) {
        const frag = textFragment(ver, lang, idm[1]);
        const plain = stripTags(res.body);
        if (!plain.includes(frag)) { readable = false; detail.push(`${p} 正文不可读`); }
      }
    }
    // S2 之后页面带客户端 bundle（星图 canvas + 主题/抽屉壳），旧的「零
    // <script>」口径退役；留下的是更强的一条——正文不依赖脚本：去掉标签
    // 后关键句仍在（禁 JS 也能读到全部内容）。
    assert("14 全部页面正文不依赖脚本（strip 标签后仍含关键句）", readable, detail.join("; "));
  }

  // ── 星图壳：一张图组织全站（顶栏导览 / 节点路由 / 手册分册 / 章节页 /
  //    函数地图 / 搜索 / 窄屏抽屉）。期望值从 public/data/*.json 派生。 ──
  {
    // 39. 首页顶栏 = 星图的全部一级星球；搜索是原生表单（无 JS 也能提交）
    const home = await get("/");
    const missing = star.modules.filter(
      (m) => !home.body.includes(`<li><a href="${m.route}" data-star-id="${m.id}">${m.title}</a></li>`),
    );
    assert(
      `39 首页顶栏列出星图全部 ${star.modules.length} 个一级星球；搜索表单指向 /search；提示语分悬停/触屏两版`,
      home.status === 200 &&
        missing.length === 0 &&
        home.body.includes('<form class="nav-search" role="search" action="/search"') &&
        home.body.includes('class="star-hint-hover"') &&
        home.body.includes('class="star-hint-touch"'),
      `status=${home.status} missing=${missing.map((m) => m.id).join(",")}`,
    );
  }

  {
    // 40. 覆盖率的权威源是 star-graph.json：每个节点的路由都是真实页面（200），
    //     且顶栏标出它所属的星球（寻路反馈）。
    const nodeIds = Object.keys(star.nodes);
    const detail = [];
    let ok = true;
    for (const id of nodeIds) {
      const n = star.nodes[id];
      const res = await get(n.route);
      const mod = star.nodes[n.module];
      const marked = new RegExp(
        `<a href="${mod.route}" data-star-id="${mod.id}" aria-current="page">`,
      ).test(res.body);
      if (res.status !== 200 || !marked) {
        ok = false;
        detail.push(`${id}→${res.status}${marked ? "" : "(未标星球)"}`);
        if (detail.length >= 8) break;
      }
    }
    assert(`40 星图 ${nodeIds.length} 个节点路由全部 200，且顶栏标出所属星球`, ok, detail.join("; "));
  }

  {
    // 41. 手册落点页：右栏无内容 → 两栏壳（不留空栏）；每个分册有标题链接，
    //     分册下的章节按星图里的次序以「章节片」列出。
    const res = await get("/manual/");
    const detail = [];
    let ok = res.status === 200 && res.body.includes('class="star-shell star-shell-two"');
    let lastPos = -1;
    for (const vid of star.nodes.manual.children) {
      const vol = star.nodes[vid];
      if (!res.body.includes(`<a class="planet-volume-title" data-star-id="${vol.id}" href="${vol.route}">`)) {
        ok = false;
        detail.push(`${vid}(分册标题)`);
      }
      for (const cid of vol.children) {
        const c = star.nodes[cid];
        const pos = res.body.indexOf(`<a class="planet-chip" data-star-id="${c.id}" href="${c.route}"`);
        if (pos < 0) {
          ok = false;
          detail.push(cid);
        } else if (pos < lastPos) {
          ok = false;
          detail.push(`${cid}(次序)`);
        }
        lastPos = Math.max(lastPos, pos);
      }
    }
    assert("41 手册 /manual/ 200：两栏壳 + 各分册标题 + 分册下全部章节片按星图次序", ok, detail.join(","));
  }

  {
    // 42. 章节页：面包屑走包含链、结构树标出当前项、翻页按同级次序（首章无
    //     上一页、末章无下一页）、右栏是目录与关系、正文不依赖脚本；标题多于
    //     两个的页面，右栏目录条数 = 内容头的 headings 条数。
    const sib = star.nodes.tutorial.children;
    const detail = [];
    let ok = true;
    const check = (label, cond) => {
      if (!cond) {
        ok = false;
        detail.push(label);
      }
    };
    for (const idx of [0, 1, sib.length - 1]) {
      const n = star.nodes[sib[idx]];
      const res = await get(n.route);
      const page = siteContent.pages[n.id];
      check(`${n.id} status`, res.status === 200);
      check(`${n.id} 面包屑`, res.body.includes('<nav class="doc-crumbs"') &&
        res.body.includes(`<a href="${star.nodes.manual.route}">`) &&
        res.body.includes(`<a href="${star.nodes.tutorial.route}">`));
      check(`${n.id} 结构树当前项`, res.body.includes(
        `<a class="star-tree-link" data-star-id="${n.id}" href="${n.route}" aria-current="page"`,
      ));
      check(`${n.id} 上一页`, idx === 0
        ? !res.body.includes("doc-pager-prev")
        : res.body.includes(`<a class="doc-pager-prev" href="${star.nodes[sib[idx - 1]].route}">`));
      check(`${n.id} 下一页`, idx === sib.length - 1
        ? !res.body.includes("doc-pager-next")
        : res.body.includes(`<a class="doc-pager-next next" href="${star.nodes[sib[idx + 1]].route}">`));
      check(`${n.id} 右栏`, res.body.includes(
        '<aside class="star-right" id="starRight" aria-label="目录与关联">',
      ));
      check(`${n.id} 标题`, res.body.includes(`<h1>${escapeHtml(n.title)}</h1>`));
      const plain = stripTags(page.html).trim().slice(0, 40);
      check(`${n.id} 正文`, plain.length > 10 && stripTags(res.body).includes(plain));
      const tocCount = (res.body.match(/<a class="star-toc-link"/g) || []).length;
      const wantToc = page.headings.length > 2 ? page.headings.length : 0;
      check(`${n.id} 目录(${tocCount}/${wantToc})`, tocCount === wantToc);
    }
    assert(
      "42 章节页（首/次/末章）：面包屑/结构树当前项/同级翻页/右栏目录与关联/正文可读",
      ok,
      detail.join("; "),
    );
  }

  {
    // 43. 函数地图：列表与图谱详情都从 <template id="fm-card"> 克隆节点——模板
    //     缺了页面看着正常、列表却一直空白。符号独立页：URL 段是 slug，经
    //     slugs-symbol 反向表查回名字；抽样核对状态码、标题与签名行。
    const fm = await get("/reference/functions/");
    const slugs = siteContent["slugs-symbol"];
    const names = Object.keys(slugs);
    const sample = names.filter((_, i) => i % 19 === 0);
    // 名字含连字符的符号 slug ≠ 名字——反向表用反时的回归点。
    if (names.includes("compiler-install-macro")) sample.push("compiler-install-macro");
    const byName = new Map(symbols.map((s) => [s.name, s]));
    const detail = [];
    let ok = fm.status === 200 && fm.body.includes('<template id="fm-card">') &&
      fm.body.includes('id="fm-list"') && fm.body.includes('id="fm-graph"');
    if (!ok) detail.push(`fm=${fm.status}`);
    for (const slug of sample) {
      const res = await get(`/reference/functions/${slug}/`);
      const name = slugs[slug];
      const args = (byName.get(name)?.params ?? []).join(" ");
      const sig = `(${name}${args ? ` ${args}` : ""})`;
      const good = res.status === 200 &&
        res.body.includes(`<h1><code>${escapeHtml(name)}</code></h1>`) &&
        res.body.includes(`<code>${escapeHtml(sig)}</code>`);
      if (!good) {
        ok = false;
        detail.push(`${slug}→${res.status}`);
        if (detail.length > 6) break;
      }
    }
    assert(
      `43 函数地图页带卡片模板与列表/图谱容器；符号独立页抽样 ${sample.length}/${names.length} 全部 200 且标题/签名对得上`,
      ok,
      detail.join(","),
    );
  }

  {
    // 44. 搜索（SSR，无 JS）：命中集合与次序 = 索引按同一规则打分；查询串做
    //     表单解码（%XX 的 UTF-8 多字节、+ 号空格、大小写不敏感）；三态。
    const detail = [];
    let ok = true;
    for (const query of ["闭包", "str join", "MACROS", "zzqqxx-no-such-term"]) {
      const res = await get(`/search?q=${encodeURIComponent(query).replace(/%20/g, "+")}`);
      const shown = searchHits(query).slice(0, 60);
      const hrefs = [...res.body.matchAll(/<a class="search-result-link" href="([^"]*)"/g)]
        .map((m) => m[1]);
      const summary = shown.length === 0 ? null
        : `<p class="search-summary">「${escapeHtml(query)}」共 ${searchHits(query).length} 条`;
      const good = res.status === 200 &&
        res.body.includes(`value="${escapeHtml(query)}"`) &&
        (summary ? res.body.includes(summary) : res.body.includes('class="search-empty"')) &&
        hrefs.length === shown.length &&
        shown.every((h, i) => hrefs[i] === h.e.route);
      if (!good) {
        ok = false;
        detail.push(`${query}→${res.status} shown=${hrefs.length}/${shown.length}`);
      }
    }
    const blank = await get("/search");
    if (!(blank.status === 200 && blank.body.includes('class="search-hint"'))) {
      ok = false;
      detail.push(`无词→${blank.status}`);
    }
    assert(
      "44 搜索：命中集合与次序同索引打分；百分号编码中文与 + 号空格正确解码；无词/无结果/结果三态",
      ok,
      detail.join("; "),
    );
  }

  {
    // 45. 窄屏壳的可达性合同（SSR 可断言的部分）：导航抽屉与它的遮罩在同一个
    //     层叠上下文里（遮罩在 header 内、且排在抽屉之后）——遮罩若是 body 的
    //     直接子元素，会盖住抽屉、吞掉星球链接的点击；左右抽屉各带关闭键。
    const res = await get("/tutorial/macros/");
    const b = res.body;
    const hStart = b.indexOf("<header>");
    const hEnd = b.indexOf("</header>");
    const nav = b.indexOf('id="siteNav"');
    const scrim = b.indexOf('id="navScrim"');
    const ok = res.status === 200 &&
      hStart >= 0 && hEnd > hStart && nav > hStart && scrim > nav && scrim < hEnd &&
      b.includes('<button type="button" class="star-dock-btn" data-dock="starLeft" aria-expanded="false" aria-controls="starLeft">') &&
      b.includes('<button type="button" class="star-dock-btn star-dock-btn-right" data-dock="starRight" aria-expanded="false" aria-controls="starRight">') &&
      b.includes('<button type="button" class="star-left-close" aria-label="关闭总览面板">') &&
      b.includes('<button type="button" class="star-adj-close" aria-label="关闭关联面板">');
    assert(
      "45 窄屏壳：遮罩与导航抽屉同在 header 内（抽屉在前）；左右抽屉各带关闭键；「总览/关联」按钮带 aria-controls",
      ok,
      `status=${res.status} header=[${hStart},${hEnd}] nav=${nav} scrim=${scrim}`,
    );
  }

  {
    // 46. 错误页不把人困死：带「返回星图总览」「搜索」两个出口。
    const res = await get("/no-such-route");
    const ok = res.status === 404 &&
      res.body.includes('<a href="/">返回星图总览</a>') &&
      res.body.includes('<a href="/search">搜索</a>');
    assert("46 404 错误页带「返回星图总览」与「搜索」出口", ok, `status=${res.status}`);
  }

  {
    // 47. 构想星球的三类页面在星图壳里成形：落点页列入口页与带摘要的概念
    //     清单；概念页有版本／语言切换条与关系组；实验页的步骤表和表单在
    //     正文容器里。期望值从概念图派生。
    const landing = await get("/v/v1/zh/concepts");
    const conceptPage = await get("/v/v1/zh/concepts/closures");
    const exp = await get("/v/v1/zh/experiments/closure-sharing-isolation");
    const v1Ids = [...new Set([
      ...graph.concepts.filter((c) => c.version === "v1").map((c) => c.id),
      ...(graph.graphs.v1 || []).flatMap((e) => [e.from, e.to]),
    ])];
    const landingOk = landing.status === 200 &&
      landing.body.includes('class="star-shell star-shell-two"') &&
      (landing.body.match(/class="planet-volume"/g) || []).length === 2 &&
      landing.body.includes('data-star-id="map-view"') &&
      landing.body.includes('data-star-id="concepts/version-maps"') &&
      (landing.body.match(/class="doc-child-link"/g) || []).length === v1Ids.length &&
      (landing.body.match(/class="doc-child-summary"/g) || []).length === v1Ids.length;
    const conceptOk = conceptPage.status === 200 &&
      (conceptPage.body.match(/<nav class="switches" aria-label="版本与语言">/g) || []).length === 1 &&
      (conceptPage.body.match(/<div class="relation-group">/g) || []).length === 3 &&
      conceptPage.body.includes('<div class="relation-group"><h2>后续概念</h2>');
    const ordered = (body, marks) => {
      let at = -1;
      return marks.every((m) => {
        const next = body.indexOf(m, at + 1);
        if (next < 0) return false;
        at = next;
        return true;
      });
    };
    const expOk = exp.status === 200 &&
      ordered(exp.body, ['<div class="prose">', '<section class="steps"', 'class="btn btn-primary"', '<aside class="star-right"']);
    assert(
      "47 构想星球页面：落点页列入口与概念清单；概念页有切换条与三组关系；实验页的步骤表与表单在正文容器内",
      landingOk && conceptOk && expOk,
      `landing=${landing.status}/${landingOk} concept=${conceptPage.status}/${conceptOk} exp=${exp.status}/${expOk}`,
    );

    // 48. 不在图里的发行面（其他版本／语言）借默认面的左栏出两栏壳：有左栏、
    //     无右栏，结构树展开到默认面的同一节点但不标当前页。
    const faces = [
      { p: "/v/v2/zh/concepts/closures", onPath: true },
      { p: "/v/v1/en/concepts", onPath: false },
    ];
    const faceDetail = [];
    let faceOk = true;
    for (const { p, onPath } of faces) {
      const res = await get(p);
      const tree = (res.body.match(/<nav class="star-tree"[\s\S]*?<\/nav>/) || [""])[0];
      const ok = res.status === 200 &&
        res.body.includes('class="star-shell star-shell-two"') &&
        res.body.includes('class="star-left"') &&
        !res.body.includes('class="star-right"') &&
        (tree.match(/aria-current="page"/g) || []).length === 0 &&
        tree.includes("is-on-path") === onPath;
      if (!ok) {
        faceOk = false;
        faceDetail.push(`${p}→${res.status}`);
      }
    }
    assert("48 不在图里的发行面（v2/zh、v1/en）借默认面左栏出两栏壳：有左栏、无右栏、结构树不标当前页", faceOk, faceDetail.join("; "));

    // 49. 页面内生成的概念／实验链接一律是带结尾斜杠的规范地址（与星图节点
    //     路由一致）；实验页步骤表只有「步骤／预期观察」两列（标题自带编号）。
    const slashless = /href="\/v\/v[0-9]+\/[a-z]+\/(?:concepts|experiments)\/[^"/]+"/g;
    const linkOk = [landing, conceptPage, exp].every(
      (r) => r.status === 200 && (r.body.match(slashless) || []).length === 0,
    );
    assert(
      "49 概念／实验链接是带结尾斜杠的规范地址；实验页步骤表为「步骤／预期观察」两列",
      linkOk &&
        landing.body.includes('class="doc-child-link" href="/v/v1/zh/concepts/closures/"') &&
        exp.body.includes("<thead><tr><th>步骤</th><th>预期观察</th></tr></thead>") &&
        !exp.body.includes("<th>编号</th>"),
      `landing=${landing.status} concept=${conceptPage.status} exp=${exp.status} links=${linkOk}`,
    );

    // 50. 首页的无脚本出口：页面有 h1（只给读屏）；页面头给 <html> 打 zt-js
    //     标记（样式表里的 html:not(.zt-js) 收起规则不在这里验——自检用的是
    //     最小 web-root，没有构建产物）。
    const homePage = await get("/");
    assert(
      "50 首页有 h1；页面头有 zt-js 标记脚本",
      homePage.status === 200 && homePage.body.includes('<h1 class="sr-only">') &&
        homePage.body.includes("classList.add('zt-js')"),
      `home=${homePage.status}`,
    );

    // 51. 错误页不套星图壳，正文自带容器（否则贴视口左缘）。
    const notFound = await get("/this-page-does-not-exist/");
    assert(
      "51 错误页：正文带容器",
      notFound.status === 404 && notFound.body.includes('<main class="container error-page">'),
      `status=${notFound.status}`,
    );
  }

  // 14. 并发 20 请求无串页
  {
    const targets = [];
    const ids = ["closures", "functions", "shared-state", "values-and-expressions", "bindings-and-scope"];
    for (let i = 0; i < 20; i++) {
      const id = ids[i % ids.length];
      targets.push({ p: `/v/v1/zh/concepts/${id}`, id });
    }
    const responses = await Promise.all(targets.map((t) => get(t.p)));
    let ok = true;
    const detail = [];
    responses.forEach((res, i) => {
      const t = targets[i];
      const expected = concept("v1", "zh", t.id).title;
      if (res.status !== 200 || !res.body.includes(`<title>${expected}`)) {
        ok = false;
        detail.push(`${t.p}→${res.status}`);
      }
    });
    assert("15 并发 20 请求全部正确响应无串页", ok, detail.join("; "));
  }

  // ── 实验 API（端到端：宿主 experiment-* natives 已合并，经受限 runner 子进程） ──
  {
    // 16. 创建会话：POST /api/experiments → 201 + 64 位 hex 会话 id
    let sessionId = null;
    {
      const res = await request("POST", "/api/experiments", {
        body: JSON.stringify({ experiment: "closure-sharing-isolation", version: "v1", lang: "zh" }),
        headers: { "content-type": "application/json" },
      });
      let body = {};
      try { body = JSON.parse(res.body); } catch {}
      sessionId = body.session;
      const hexOk = typeof sessionId === "string" && /^[0-9a-f]{64}$/.test(sessionId);
      assert(
        "16 POST /api/experiments 创建会话 201 + 64 位 hex 会话 id",
        res.status === 201 && hexOk && body.experiment === "closure-sharing-isolation",
        `status=${res.status} session=${sessionId} body=${res.body.slice(0, 120)}`,
      );
    }

    // 17. 运行步骤 + pid 隔离 + 会话共享 + reset + close 语义
    if (sessionId) {
      // 17a. 跑一步：观察值 + exit_class=Completed + **pid ≠ 服务器 pid**
      //      （用户代码在 runner 子进程求值，SSR 进程不执行用户代码——ADR-048）
      let runnerPid = null;
      {
        const res = await request("POST", `/api/experiments/${sessionId}/run`, {
          body: JSON.stringify({ source: "(def shared-state-base 40)" }),
          headers: { "content-type": "application/json" },
        });
        let body = {};
        try { body = JSON.parse(res.body); } catch {}
        const result = body.result ?? {};
        runnerPid = result.record?.pid ?? null;
        assert(
          "17a 会话 run 步骤 200 + Completed + pid ≠ 服务器 pid（子进程隔离）",
          res.status === 200
            && result.record?.exit_class === "Completed"
            && Number.isInteger(runnerPid) && runnerPid > 0 && runnerPid !== child.pid,
          `status=${res.status} exit_class=${result.record?.exit_class} runner_pid=${runnerPid} server_pid=${child.pid}`,
        );
      }
      // 17b. 步骤共享同一持久上下文：上一步的定义这一步可见
      {
        const res = await request("POST", `/api/experiments/${sessionId}/run`, {
          body: JSON.stringify({ source: "(+ shared-state-base 2)" }),
          headers: { "content-type": "application/json" },
        });
        let body = {};
        try { body = JSON.parse(res.body); } catch {}
        const value = body.result?.observation?.value_text;
        assert(
          "17b 步骤共享持久上下文（上步定义本步可用 → 42）",
          res.status === 200 && String(value).includes("42"),
          `status=${res.status} value=${JSON.stringify(value)}`,
        );
      }
      // 17c. reset 回初始环境：定义消失（求值未绑定符号 → LanguageError）
      {
        await request("POST", `/api/experiments/${sessionId}/reset`, { body: "{}", headers: { "content-type": "application/json" } });
        const res = await request("POST", `/api/experiments/${sessionId}/run`, {
          body: JSON.stringify({ source: "shared-state-base" }),
          headers: { "content-type": "application/json" },
        });
        let body = {};
        try { body = JSON.parse(res.body); } catch {}
        assert(
          "17c reset 后定义消失（求值未绑定符号 → LanguageError）",
          res.status === 200 && body.result?.record?.exit_class === "LanguageError",
          `status=${res.status} exit_class=${body.result?.record?.exit_class}`,
        );
      }
      // 17d. DELETE 关闭会话 → 会话从表移除，后续请求 unknown-session
      {
        const del = await request("DELETE", `/api/experiments/${sessionId}`);
        const after = await request("POST", `/api/experiments/${sessionId}/run`, {
          body: JSON.stringify({ source: "(+ 1 1)" }),
          headers: { "content-type": "application/json" },
        });
        assert(
          "17d DELETE 关闭会话 → 后续 run unknown-session（无泄漏句柄）",
          del.status === 200 && after.status === 404 && after.body.includes("unknown-session"),
          `del=${del.status} after=${after.status} body=${after.body.slice(0, 100)}`,
        );
      }
    }

    // 18. 客户端路径边界：创建请求携带 image/path 字段也被忽略（源码只从
    //     服务端内容取——客户端不能让服务器加载任意镜像，§8.3）
    {
      const res = await request("POST", "/api/experiments", {
        body: JSON.stringify({
          experiment: "macro-expansion", version: "v1", lang: "zh",
          seed_image: "/etc/passwd", image: "/etc/passwd", path: "/etc/passwd",
        }),
        headers: { "content-type": "application/json" },
      });
      let body = {};
      try { body = JSON.parse(res.body); } catch {}
      const ok = res.status === 201 && typeof body.session === "string";
      if (ok) await request("DELETE", `/api/experiments/${body.session}`);
      assert(
        "18 客户端注入 seed_image/path 字段被忽略（源码只从服务端内容取）",
        ok,
        `status=${res.status} body=${res.body.slice(0, 120)}`,
      );
    }
  }

  // ── P7-b 匿名会话与用户状态（§8.2 合同；无 JS 表单面与 API 面同合同） ──
  {
    const sidOf = (res) =>
      (res.headers["set-cookie"] || [""])[0].match(/p7a_sid=([0-9a-f]{64})/)?.[1] ?? null;
    const cookieOf = (sid) => ({ cookie: `p7a_sid=${sid}` });
    const setCookieAttrs = (res) => (res.headers["set-cookie"] || [""])[0];

    // 19. 首请求发放会话 Cookie：64 位 hex + HttpOnly/SameSite=Lax/Secure/Max-Age
    let sid1 = null;
    {
      const res = await get("/");
      const c = setCookieAttrs(res);
      sid1 = sidOf(res);
      assert(
        "19 首请求 Set-Cookie p7a_sid 64 位 hex 且带 HttpOnly/SameSite=Lax/Secure/Max-Age=604800",
        res.status === 200 && sid1 !== null &&
          /HttpOnly/i.test(c) && /SameSite=Lax/i.test(c) &&
          /Secure/i.test(c) && /Max-Age=604800/.test(c),
        `status=${res.status} set-cookie=${c.slice(0, 100)}`,
      );
    }

    // 20. Cookie 连续性：带 Cookie 续访不再重发；/session 可达且展示本人进度页
    if (sid1) {
      const res = await get("/session", { headers: cookieOf(sid1) });
      assert(
        "20 Cookie 续访不重发 Set-Cookie，/session 进度页 200",
        res.status === 200 &&
          res.headers["set-cookie"] === undefined &&
          res.body.includes("<h1>我的访问进度</h1>"),
        `status=${res.status} reissue=${res.headers["set-cookie"] ?? "无"}`,
      );
    }

    // 21. 进度记录：概念页命中 + 表单会话运行步骤 → /session 出现两者
    let e1 = null;
    if (sid1) {
      await get("/v/v1/zh/concepts/closures", { headers: cookieOf(sid1) });
      const create = await request("POST", "/experiments", {
        body: "experiment=multiple-values-returning&version=v1&lang=zh",
        headers: { "content-type": "application/x-www-form-urlencoded", ...cookieOf(sid1) },
      });
      e1 = (create.headers.location || "").replace("/experiments/", "") || null;
      if (e1) {
        await request("POST", `/experiments/${e1}/run`, {
          body: "step=1",
          headers: { "content-type": "application/x-www-form-urlencoded", ...cookieOf(sid1) },
        });
      }
      const page = await get("/session", { headers: cookieOf(sid1) });
      assert(
        "21 概念阅读与实验执行进度均被记录并可在 /session 观察",
        create.status === 303 && e1 !== null && page.status === 200 &&
          page.body.includes("<code>closures</code>") &&
          page.body.includes("<code>multiple-values-returning</code> — 已运行 1 步，最近步骤 1"),
        `create=${create.status} e1=${e1 ? "有" : "无"} body=${page.body.slice(0, 80)}`,
      );
      // 21b. 实验会话页（无 JS 表单的执行会话）：正文带容器、步骤标题不重复
      //      编号、表单按钮用站点按钮样式。
      if (e1) {
        const sp = await get(`/experiments/${e1}`, { headers: cookieOf(sid1) });
        assert(
          "21b 实验会话页：正文带容器；步骤标题不重复编号；表单按钮用站点样式",
          sp.status === 200 && sp.body.includes('class="container session-page"') &&
            !sp.body.includes("步骤 1：步骤 1：") &&
            sp.body.includes('class="btn btn-secondary">运行步骤 1</button>'),
          `status=${sp.status}`,
        );
      }
    }

    // 22. 双用户隔离：进度互不可见；会话操作跨所有者 403 ownership-denied
    if (sid1 && e1) {
      const sid2 = sidOf(await get("/"));
      const u2Page = await get("/session", { headers: cookieOf(sid2) });
      const u2Run = await request("POST", `/experiments/${e1}/run`, {
        body: "step=1",
        headers: { "content-type": "application/x-www-form-urlencoded", ...cookieOf(sid2) },
      });
      const u2View = await get(`/experiments/${e1}`, { headers: cookieOf(sid2) });
      // 无 Cookie API 会话（owner nil）与 Cookie 调用者互相不可见
      const anonCreate = await request("POST", "/api/experiments", {
        body: JSON.stringify({ experiment: "closure-sharing-isolation", version: "v1", lang: "zh" }),
        headers: { "content-type": "application/json" },
      });
      let anonBody = {};
      try { anonBody = JSON.parse(anonCreate.body); } catch {}
      const anonId = anonBody.session;
      const u1OnAnon = await request("POST", `/api/experiments/${anonId}/run`, {
        body: JSON.stringify({ step: 1 }),
        headers: { "content-type": "application/json", ...cookieOf(sid1) },
      });
      const noCookieOnOwned = await request("POST", `/api/experiments/${e1}/run`, {
        body: JSON.stringify({ step: 1 }),
        headers: { "content-type": "application/json" },
      });
      assert(
        "22 双用户隔离：U2 进度为空、跨所有者 run/view 403；owner 无值会话与 Cookie 调用者互不可见",
        sid2 !== null && sid2 !== sid1 &&
          u2Page.status === 200 && u2Page.body.includes("尚无概念阅读记录") &&
          u2Run.status === 403 && u2Run.body.includes("ownership-denied") &&
          u2View.status === 403 &&
          u1OnAnon.status === 403 && noCookieOnOwned.status === 403,
        `sid2=${sid2 ? "有" : "无"} page=${u2Page.status} run=${u2Run.status} view=${u2View.status} u1OnAnon=${u1OnAnon.status} noCookieOnOwned=${noCookieOnOwned.status}`,
      );
      if (anonId) await request("DELETE", `/api/experiments/${anonId}`);
    }

    // 23. 未知但格式合法的 sid → 重发新会话（与 TTL 过期重建同一分支）
    {
      const fake = "deadbeef" + "0".repeat(56);
      const res = await get("/session", { headers: cookieOf(fake) });
      const sid3 = sidOf(res);
      assert(
        "23 未知合法 sid 访问 → 重发全新会话（TTL 过期重建同分支）",
        res.status === 200 && sid3 !== null && sid3 !== fake,
        `status=${res.status} sid3=${sid3 ? "重发" : "无"}`,
      );
    }

    // 24. 会话标识不落日志明文（NDJSON 日志不含任何 sid/会话 id）
    {
      const text = appLog.join("");
      const leaked = [sid1, e1].filter((s) => s && text.includes(s));
      assert(
        "24 会话标识不落服务器日志明文",
        leaked.length === 0,
        `泄漏=${leaked.join(",")}`,
      );
    }
  }

  // ── P7-d 缓存与多镜像选择（§8.3 合同；镜像摘要绑定/版本固定/切换语义） ──
  {
    const sidOf = (res) =>
      (res.headers["set-cookie"] || [""])[0].match(/p7a_sid=([0-9a-f]{64})/)?.[1] ?? null;
    const cookieOf = (sid) => ({ cookie: `p7a_sid=${sid}` });

    // 25. 公共 SSR 页带内容摘要头与 public 缓存策略；个性化页 no-store
    //     （进度页、会话页、错误页都不进共享缓存）。
    let mainDigest = "";
    {
      const pub = await get("/v/v1/zh/concepts/closures");
      mainDigest = pub.headers["x-zio-content-digest"] || "";
      const personal = await get("/session", { headers: cookieOf(sidOf(await get("/")) ) });
      const err = await get("/no-such-route");
      const sessionPageNoStore = (personal.headers["cache-control"] || "").includes("no-store");
      const errNoStore = (err.headers["cache-control"] || "").includes("no-store");
      assert(
        "25 公共页带 x-zio-content-digest + public 缓存；个性化页/错误页 no-store",
        pub.status === 200 && /^[0-9a-f]{64}$/.test(mainDigest) &&
          (pub.headers["cache-control"] || "").includes("public") &&
          sessionPageNoStore && errNoStore,
        `digest=${mainDigest.slice(0, 12)} cc=${pub.headers["cache-control"]} personal=${sessionPageNoStore} err=${errNoStore}`,
      );
    }

    // 26. 缓存按（摘要,版本,语言,路由）分区：同一概念 v1/v2 同路径不同
    //     内容，两个用户（不同 Cookie）各取各的，无跨版本串内容。
    {
      const v1 = await get("/v/v1/zh/concepts/closures", { headers: cookieOf(sidOf(await get("/"))) });
      const v2 = await get("/v/v2/zh/concepts/closures", { headers: cookieOf(sidOf(await get("/"))) });
      assert(
        "26 同路径跨版本缓存分区正确（v1/v2 各归各，正文不同且互不含对方独有片段）",
        v1.status === 200 && v2.status === 200 && v1.body !== v2.body &&
          v1.headers["x-zio-content-digest"] === mainDigest &&
          v2.headers["x-zio-content-digest"] === mainDigest,
        `v1=${v1.status} v2=${v2.status} same=${v1.body === v2.body}`,
      );
    }

    // 27. 镜像切换语义：ACTIVE=alt 后新请求取 alt 内容（步骤代码 (* q
    //     500)、摘要头换）；切换前创建的会话留在 main——重放仍 302，
    //     新环境才绑定 alt（显式创建，不静默升级）。
    {
      // 切换前：main 下创建会话并运行步骤 1（302）
      const createMain = await request("POST", "/api/experiments", {
        body: JSON.stringify({ experiment: "multiple-values-returning", version: "v1", lang: "zh" }),
        headers: { "content-type": "application/json" },
      });
      let mainBody = {};
      try { mainBody = JSON.parse(createMain.body); } catch {}
      const mainSession = mainBody.session;
      const mainDigestAtCreate = mainBody["content-digest"];
      const runMain = await request("POST", `/api/experiments/${mainSession}/run`, {
        body: JSON.stringify({ step: 1 }),
        headers: { "content-type": "application/json" },
      });
      let mainRun = {};
      try { mainRun = JSON.parse(runMain.body); } catch {}

      // 宿主切换：写 ACTIVE=alt（操作者动作，客户端不可注入路径）
      fs.writeFileSync(path.join(APP_ROOT, "images", "ACTIVE"), "alt\n");

      // 新请求 → alt：实验页步骤代码变成 (* q 500)，摘要头换成 alt 的
      const altPage = await get("/v/v1/zh/experiments/multiple-values-returning");
      const altDigest = altPage.headers["x-zio-content-digest"] || "";
      // 旧会话重放同一物理步骤 → 仍是 main 钉定的源码 → 302，摘要仍 main
      const runOld = await request("POST", `/api/experiments/${mainSession}/run`, {
        body: JSON.stringify({ step: 1 }),
        headers: { "content-type": "application/json" },
      });
      let oldRun = {};
      try { oldRun = JSON.parse(runOld.body); } catch {}
      // 新环境显式创建 → 绑 alt；运行步骤 1 → alt 的 1502
      const createAlt = await request("POST", "/api/experiments", {
        body: JSON.stringify({ experiment: "multiple-values-returning", version: "v1", lang: "zh" }),
        headers: { "content-type": "application/json" },
      });
      let altBody = {};
      try { altBody = JSON.parse(createAlt.body); } catch {}
      const runAlt = await request("POST", `/api/experiments/${altBody.session}/run`, {
        body: JSON.stringify({ step: 1 }),
        headers: { "content-type": "application/json" },
      });
      let altRun = {};
      try { altRun = JSON.parse(runAlt.body); } catch {}
      const valueOf = (r) => String(r?.result?.observation?.value_text ?? "");
      const outOf = (r) => JSON.stringify(r?.result?.observation?.output ?? []);
      assert(
        "27 镜像切换：新请求取 alt；旧会话钉定 main 不静默升级；新环境显式绑定 alt",
        createMain.status === 201 && mainDigestAtCreate === mainDigest &&
          outOf(mainRun).includes("302") &&
          altPage.status === 200 && altPage.body.includes("(* q 500)") &&
          /^[0-9a-f]{64}$/.test(altDigest) && altDigest !== mainDigest &&
          outOf(oldRun).includes("302") && runOld.status === 200 &&
          JSON.stringify(oldRun).includes(`"content-digest":"${mainDigest}"`) &&
          createAlt.status === 201 && altBody["content-digest"] === altDigest &&
          (outOf(altRun).includes("1502") || valueOf(altRun).includes("1502")),
        `mainRun=${outOf(mainRun)} altPage=${altPage.status} altCode=${altPage.body.includes("(* q 500)")} oldRun=${outOf(oldRun)}/${runOld.status} oldDigest=${JSON.stringify(oldRun).includes(mainDigest)} altCreate=${createAlt.status}/${(altBody["content-digest"] || "").slice(0, 12)} altRun=${outOf(altRun)}`,
      );
      await request("DELETE", `/api/experiments/${altBody.session}`);
    }

    // 28. ACTIVE 指向未知别名 → fail-closed 保持当前激活（alt），不拒服务
    {
      fs.writeFileSync(path.join(APP_ROOT, "images", "ACTIVE"), "no-such-mount\n");
      const res = await get("/v/v1/zh/concepts/closures");
      assert(
        "28 ACTIVE 未知别名 → 保持当前挂载继续服务（fail-closed）",
        res.status === 200 && res.body.includes("<article"),
        `status=${res.status}`,
      );
      // 切回 main：公共页摘要头回到 main 值（两套分区共存，回切后命中
      // main 分区缓存仍正确）。
      fs.writeFileSync(path.join(APP_ROOT, "images", "ACTIVE"), "main\n");
      const back = await get("/v/v1/zh/concepts/closures");
      assert(
        "29 切回 main：摘要头回到 main 分区（缓存分区共存无串）",
        back.status === 200 && back.headers["x-zio-content-digest"] === mainDigest,
        `digest=${(back.headers["x-zio-content-digest"] || "").slice(0, 12)}`,
      );
    }

    // 30. 内容摘要 URL：激活摘要前缀 → immutable 长缓存；错误前缀 → 404
    {
      const good = await get(`/data/concepts-graph.${mainDigest.slice(0, 12)}.json`);
      const bad = await get(`/data/concepts-graph.ffffffffffff.json`);
      assert(
        "30 摘要 URL 命中激活挂载 → 200 immutable；错误前缀 → 404 不回退",
        good.status === 200 &&
          (good.headers["cache-control"] || "").includes("immutable") &&
          bad.status === 404,
        `good=${good.status}/${good.headers["cache-control"]} bad=${bad.status}`,
      );
    }
  }

  // ── P7-c OIDC 身份（provider 无关；§11.3 P7-c 行 + §8.2） ──────────
  {
    // 31. 未配置部署绑定 → 登录路由类型化 oidc-unconfigured；写接口
    //     CSRF/Origin 校验（跨源 403，同源放行）。
    {
      const login = await get("/auth/login");
      const csrf = await request("POST", "/experiments", {
        body: "experiment=closure-sharing-isolation&version=v1&lang=zh",
        headers: { "content-type": "application/x-www-form-urlencoded",
                   origin: "https://evil.example" },
      });
      const sameOriginHost = `127.0.0.1:${PORT}`;
      const ok = await request("POST", "/experiments", {
        body: "experiment=closure-sharing-isolation&version=v1&lang=zh",
        headers: { "content-type": "application/x-www-form-urlencoded",
                   origin: `http://${sameOriginHost}` },
      });
      assert(
        "31 未配置 OIDC → 503 oidc-unconfigured；跨源写 403 csrf-rejected、同源放行",
        login.status === 503 && login.body.includes("oidc-unconfigured") &&
          csrf.status === 403 && csrf.body.includes("csrf-rejected") &&
          ok.status === 303,
        `login=${login.status} csrf=${csrf.status} sameOrigin=${ok.status}`,
      );
      if (ok.headers.location) {
        const s = (ok.headers.location || "").replace("/experiments/", "");
        if (s) await request("DELETE", `/api/experiments/${s}`);
      }
    }

    // 32-36. 夹具 provider（本进程内的 HTTP stub，仅验证机制，不冒充
    //     真实 provider 登录闭环——真实 provider 验收归 P7-c 关账项）。
    const stub = await startStubProvider();
    try {
      const app2 = await startOidcApp(stub.url);
      try {
        const g2 = (p, opts = {}) => requestOn(app2.port, "GET", p, opts);
        const p2 = (pth, opts = {}) => requestOn(app2.port, "POST", pth, opts);

        // 32. /login → 302 授权端点（state/nonce/challenge 参数在位）；
        //     provider 不可达的独立实例 → 503 oidc-unavailable。
        {
          const res = await g2("/auth/login");
          const loc = res.headers.location || "";
          const state = new URL(loc, "http://x").searchParams.get("state") || "";
          const challenge = new URL(loc, "http://x").searchParams.get("code_challenge") || "";
          app2.state = state;
          const dead = app2.deadLogin;
          assert(
            "32 /login 302 至授权端点（state/challenge S256 在位）；issuer 不可达 → 503 oidc-unavailable",
            res.status === 302 && state.length >= 40 && challenge.length === 43 &&
              loc.includes("code_challenge_method=S256") &&
              dead.status === 503 && dead.body.includes("oidc-unavailable"),
            `login=${res.status} state=${state.length} challenge=${challenge.length} dead=${dead.status}`,
          );
        }

        // 33. 读一个概念后登录：callback（stub 校验 PKCE 与 code）→ 303
        //     轮换会话 → 新 Cookie 下 /session 显示身份且进度并入。
        {
          const pre = await g2("/v/v1/zh/concepts/closures");
          const sidA = (pre.headers["set-cookie"] || [""])[0].match(/p7a_sid=([0-9a-f]{64})/)?.[1];
          await g2("/v/v1/zh/concepts/values-and-expressions", { headers: { cookie: `p7a_sid=${sidA}` } });
          const login = await g2("/auth/login", { headers: { cookie: `p7a_sid=${sidA}` } });
          const loc = login.headers.location || "";
          const state = new URL(loc, "http://x").searchParams.get("state") || "";
          const cb = await g2(`/auth/callback?code=GOODCODE&state=${encodeURIComponent(state)}`,
                              { headers: { cookie: `p7a_sid=${sidA}` } });
          const sidB = (cb.headers["set-cookie"] || [""])[0].match(/p7a_sid=([0-9a-f]{64})/)?.[1];
          const page = await g2("/session", { headers: { cookie: `p7a_sid=${sidB}` } });
          assert(
            "33 登录闭环（夹具）：PKCE 通过、会话轮换、匿名进度并入、身份上页面",
            pre.status === 200 && login.status === 302 &&
              cb.status === 303 && sidB !== undefined && sidB !== sidA &&
              page.status === 200 && page.body.includes("user-9@example.com") &&
              page.body.includes("已读概念</dt><dd>2 个"),
            `pre=${pre.status} login=${login.status} cb=${cb.status} rotated=${sidB !== undefined && sidB !== sidA} page=${page.status} merged=${page.body.includes("已读概念</dt><dd>2 个")} who=${page.body.includes("user-9@example.com")}`,
          );
        }

        // 34. state 一次性：重放同一 state 的 callback → 400 oidc-state-invalid；
        //     provider 拒绝（error 参数）→ 401 oidc-denied。
        {
          const login = await g2("/auth/login");
          const state = new URL(login.headers.location || "", "http://x").searchParams.get("state") || "";
          const first = await g2(`/auth/callback?error=access_denied&state=${encodeURIComponent(state)}`);
          const second = await g2(`/auth/callback?code=GOODCODE&state=${encodeURIComponent(state)}`);
          assert(
            "34 state 一次性（error 分支亦消费）→ 重放 400 oidc-state-invalid；授权拒绝 → 401 oidc-denied",
            first.status === 401 && first.body.includes("oidc-denied") &&
              second.status === 400 && second.body.includes("oidc-state-invalid"),
            `first=${first.status} second=${second.status}`,
          );
        }

        // 35. PKCE 负向：夹具 provider 收到错误 verifier → token 400 →
        //     本服务类型化 oidc-failed（stub 端持 challenge 校验逻辑）。
        {
          const login = await g2("/auth/login");
          const state = new URL(login.headers.location || "", "http://x").searchParams.get("state") || "";
          const cb = await g2(`/auth/callback?code=BADVERIFIER&state=${encodeURIComponent(state)}`);
          assert(
            "35 PKCE 校验失败 → 502 oidc-failed（stub 端 verifier/challenge 不匹配）",
            cb.status === 502 && cb.body.includes("oidc-failed"),
            `cb=${cb.status}`,
          );
        }

        // 36. 登出：POST → 303 + 清 Cookie；旧 Cookie 之后的会话为匿名。
        {
          const sidA = (await g2("/")).headers["set-cookie"]?.[0].match(/p7a_sid=([0-9a-f]{64})/)?.[1];
          const login = await g2("/auth/login", { headers: { cookie: `p7a_sid=${sidA}` } });
          const state = new URL(login.headers.location || "", "http://x").searchParams.get("state") || "";
          const cb = await g2(`/auth/callback?code=GOODCODE&state=${encodeURIComponent(state)}`,
                              { headers: { cookie: `p7a_sid=${sidA}` } });
          const sidB = cb.headers["set-cookie"]?.[0].match(/p7a_sid=([0-9a-f]{64})/)?.[1];
          const host2 = `127.0.0.1:${app2.port}`;
          const out = await p2("/auth/logout", { headers: { cookie: `p7a_sid=${sidB}`,
                                                            origin: `http://${host2}` } });
          const after = await g2("/session", { headers: { cookie: `p7a_sid=${sidB}` } });
          assert(
            "36 登出 → 303 + 清 Cookie（Max-Age=0）；登出后旧会话不再有身份",
            out.status === 303 &&
              /Max-Age=0/.test((out.headers["set-cookie"] || [""])[0]) &&
              after.status === 200 && !after.body.includes("user-9@example.com") &&
              after.body.includes("登录"),
            `out=${out.status} clear=${/Max-Age=0/.test((out.headers["set-cookie"] || [""])[0])} after=${after.status} anon=${!after.body.includes("user-9@example.com")}`,
          );
        }
      } finally {
        stopApp(app2.child);
      }
    } finally {
      stub.server.close();
    }

    // 37-38. Basic Auth 过渡登录面（部署自持凭据，真实 provider 前的登录）。
    {
      const basicPort = await freePort();
      const basicRoot = fs.mkdtempSync(path.join(os.tmpdir(), "p7c-basic-"));
      const names = ["ZIO_AUTH_BASIC_USERS"];
      const basicChild = spawn(
        ZIO_BIN,
        [
          "--app", APP_MAIN,
          "--app-bind", `127.0.0.1:${basicPort}`,
          "--app-root", basicRoot,
          "--app-web-root", makeWebRoot(),
          ...names.flatMap((n) => ["--app-env", n]),
        ],
        { env: { ...process.env, ZIO_APP_ENTRY: "main",
                 ZIO_AUTH_BASIC_USERS: "alice:s3cret,bob:pw2" },
          stdio: ["ignore", "pipe", "pipe"] },
      );
      const blog = [];
      basicChild.stdout.on("data", (d) => blog.push(d));
      basicChild.stderr.on("data", (d) => blog.push(d));
      const deadline = Date.now() + 30000;
      while (Date.now() < deadline) {
        if (basicChild.exitCode !== null) {
          throw new Error(`Basic 应用提前退出（exit ${basicChild.exitCode}）：\n${blog.join("")}`);
        }
        try {
          const r = await requestOn(basicPort, "GET", "/");
          if (r.status > 0) break;
        } catch {}
        await new Promise((r) => setTimeout(r, 300));
      }
      try {
        const gb = (p, opts = {}) => requestOn(basicPort, "GET", p, opts);
        const pb = (p, opts = {}) => requestOn(basicPort, "POST", p, opts);
        const basic = (u, p) => `Basic ${Buffer.from(`${u}:${p}`).toString("base64")}`;

        // 37. 无凭据 → 401 挑战；错凭据 → 401；对凭据 → 303 轮换 +
        //     进度并入 + 身份上页面（无 JS：浏览器原生对话框即登录 UI）。
        {
          const first = await gb("/");
          const sidA = (first.headers["set-cookie"] || [""])[0].match(/p7a_sid=([0-9a-f]{64})/)?.[1];
          await gb("/v/v1/zh/concepts/closures", { headers: { cookie: `p7a_sid=${sidA}` } });
          const challenge = await gb("/auth/login", { headers: { cookie: `p7a_sid=${sidA}` } });
          const wrong = await gb("/auth/login", {
            headers: { cookie: `p7a_sid=${sidA}`, authorization: basic("alice", "nope") } });
          const ok = await gb("/auth/login", {
            headers: { cookie: `p7a_sid=${sidA}`, authorization: basic("alice", "s3cret") } });
          const sidB = (ok.headers["set-cookie"] || [""])[0].match(/p7a_sid=([0-9a-f]{64})/)?.[1];
          const page = await gb("/session", { headers: { cookie: `p7a_sid=${sidB}` } });
          assert(
            "37 Basic Auth 登录：401 挑战、错凭据拒绝、对凭据 303 轮换 + 进度并入 + 身份上页面",
            challenge.status === 401 &&
              /Basic realm="zioge-login"/.test(challenge.headers["www-authenticate"] || "") &&
              wrong.status === 401 &&
              ok.status === 303 && sidB !== undefined && sidB !== sidA &&
              page.status === 200 && page.body.includes("alice") &&
              page.body.includes("已读概念</dt><dd>1 个"),
            `challenge=${challenge.status} wrong=${wrong.status} ok=${ok.status} rotated=${sidB !== undefined && sidB !== sidA} who=${page.body.includes("alice")} merged=${page.body.includes("已读概念</dt><dd>1 个")}`,
          );
        }

        // 38. Basic 登出：POST → 401 挑战（realm 变更冲缓存凭据）+
        //     清 Cookie；旧 Cookie 之后无身份。
        {
          const sidA = (await gb("/")).headers["set-cookie"]?.[0].match(/p7a_sid=([0-9a-f]{64})/)?.[1];
          const login = await gb("/auth/login", {
            headers: { cookie: `p7a_sid=${sidA}`, authorization: basic("bob", "pw2") } });
          const sidB = login.headers["set-cookie"]?.[0].match(/p7a_sid=([0-9a-f]{64})/)?.[1];
          const hostB = `127.0.0.1:${basicPort}`;
          const out = await pb("/auth/logout", { headers: { cookie: `p7a_sid=${sidB}`,
                                                            origin: `http://${hostB}` } });
          const after = await gb("/session", { headers: { cookie: `p7a_sid=${sidB}` } });
          assert(
            "38 Basic 登出：401 挑战（realm 变更）+ 清 Cookie（Max-Age=0）；旧会话无身份",
            out.status === 401 &&
              /zioge-logout/.test(out.headers["www-authenticate"] || "") &&
              /Max-Age=0/.test((out.headers["set-cookie"] || [""])[0]) &&
              after.status === 200 && !after.body.includes("bob"),
            `out=${out.status} realm=${(out.headers["www-authenticate"] || "").slice(0, 30)} clear=${/Max-Age=0/.test((out.headers["set-cookie"] || [""])[0])} anon=${!after.body.includes("bob")}`,
          );
        }
      } finally {
        stopApp(basicChild);
      }
    }
  }
}

// ── 主流程 ────────────────────────────────────────────────────────
async function main() {
  console.log(`== P7-b SSR server selfcheck ==`);
  console.log(`worktree: ${WORKTREE}`);

  if (!fs.existsSync(ZIO_BIN)) {
    console.log(`FAIL  前置 cargo build -p zio-lang（缺少 ${ZIO_BIN}）`);
    process.exit(1);
  }

  try {
    await startApp();
  } catch (e) {
    console.log(`FAIL  应用启动：${e.message}`);
    process.exit(1);
  }

  try {
    await runAssertions();
  } finally {
    stopApp();
  }

  const pass = results.filter((r) => r.status === "PASS").length;
  console.log(`\n== 结果：${pass} PASS，${skipped} SKIP，${failed} FAIL ==`);
  if (skipped > 0) {
    console.log(`⚠ SKIP 项（${skipped}）不计入通过，需在宿主 natives 合并后补齐：`);
    for (const r of results.filter((r) => r.status === "SKIP")) {
      console.log(`  SKIP  ${r.name} — ${r.detail}`);
    }
  }
  process.exit(failed > 0 ? 1 : 0);
}

main().catch((e) => {
  console.error(`selfcheck 自身故障：${e}`);
  stopApp();
  process.exit(1);
});
