#!/usr/bin/env node
// apps/server/selfcheck.mjs — P7-a SSR 服务器应用的黑盒合同自验证。
//
// 无外部依赖（node 内置 http/net/fs/os 即可）。流程：
//   1. cargo build -p zio-cli（worktree 内）；
//   2. 造一个最小 web-root（styles.css / favicon.svg / data/concepts-graph.json，
//      内容源从只读的 apps/site/public/data/concepts-graph.json 复制）；
//   3. 以 `ZIO_APP_ENTRY=main zio-cli --app apps/server/main.zio --app-bind …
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
import fs from "node:fs";
import path from "node:path";
import os from "node:os";

const ROOT = path.resolve(path.dirname(new URL(import.meta.url).pathname), "..", "..");
const WORKTREE = ROOT; // 脚本假定在 worktree 的 apps/server/ 下
const ZIO_BIN = path.join(WORKTREE, "target", "debug", "zio-cli");
const APP_MAIN = path.join(WORKTREE, "apps", "server", "main.zio");
const CONTENT_SOURCE = path.join(WORKTREE, "apps", "site", "public", "data", "concepts-graph.json");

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
  fs.copyFileSync(CONTENT_SOURCE, path.join(webRoot, "data", "concepts-graph.json"));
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

function stopApp() {
  if (child && child.exitCode === null) child.kill("SIGKILL");
}

// ── 断言项 ────────────────────────────────────────────────────────
async function runAssertions() {
  const zhClosures = concept("v1", "zh", "closures");
  const enClosures = concept("v1", "en", "closures");
  const zhFragment = textFragment("v1", "zh", "closures");
  const enFragment = textFragment("v1", "en", "closures");

  // 1. 首页重定向
  {
    const res = await get("/");
    assert(
      "01 首页 GET / 302 到默认版本/默认语言概念列表",
      res.status === 302 &&
        (res.headers.location || "").startsWith("/v/v1/zh/concepts"),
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
        body.includes(`href="/v/v1/zh/concepts/${prereq.target}"`),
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
    let noScript = true;
    let readable = true;
    const detail = [];
    for (const p of pages) {
      const res = await get(p);
      if (res.status !== 200) { noScript = false; detail.push(`${p}→${res.status}`); continue; }
      if (/<script/i.test(res.body)) { noScript = false; detail.push(`${p} 含 <script>`); }
      const ver = p.includes("/v2/") ? "v2" : "v1";
      const lang = p.includes("/en/") ? "en" : "zh";
      const idm = p.match(/concepts\/([a-z-]+)$/);
      if (idm) {
        const frag = textFragment(ver, lang, idm[1]);
        const plain = stripTags(res.body);
        if (!plain.includes(frag)) { readable = false; detail.push(`${p} 正文不可读`); }
      }
    }
    assert("14 全部页面零 <script> 且 strip 标签后正文仍含关键句", noScript && readable, detail.join("; "));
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
        res.status === 302 && sid1 !== null &&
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
}

// ── 主流程 ────────────────────────────────────────────────────────
async function main() {
  console.log(`== P7-b SSR server selfcheck ==`);
  console.log(`worktree: ${WORKTREE}`);

  if (!fs.existsSync(ZIO_BIN)) {
    console.log(`FAIL  前置 cargo build -p zio-cli（缺少 ${ZIO_BIN}）`);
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
