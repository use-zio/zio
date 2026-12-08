// Zio 性能基准数据（单一数据源，由 build-site-graph.mjs 打包并由 apps/server/site.zio 渲染于 /benchmarks/）。
// 所有数字均为 2026-12-04 在本机以 Release profile 实测并校验计算结果正确性后采信；
// 严格遵守 docs/plan/benchmarks.md「冷热不混、结果先验、缺工具显式跳过」合同。

export const benchmarksData = {
  meta: {
    date: '2026-12-04',
    revision: 'fcde92e',
    profile: 'cargo build --release / cargo bench (release)',
    cpu: 'AMD Ryzen 9 6900HX (16 threads, x86_64)',
    os: 'Linux x86_64 · 30 GiB RAM',
    toolchains: [
      { name: 'Zio', version: 'v0.7.5 (fcde92e · zio-vm-perform)' },
      { name: 'Rust', version: 'rustc 1.100.0 (-O)' },
      { name: 'Node / V8', version: 'v26.13.1' },
      { name: 'Python / CPython', version: '3.14.10' },
      { name: 'SBCL', version: '未安装（skipped）' },
    ],
    commands: [
      'bash tools/bench.sh --output /tmp/zio-bench.jsonl',
      'RUST_MIN_STACK=134217728 cargo bench -p zio-core --bench zio_bench -- --warm-up-time 1 --measurement-time 2 --sample-size 40',
      'RUST_MIN_STACK=134217728 cargo bench -p zio-core --bench capture_bench -- --warm-up-time 1 --measurement-time 2 --sample-size 40',
    ],
  },

  // 顶部核心执行性能速览（4 张卡片）
  kpis: [
    {
      label: '热 VM 10k 循环求和',
      value: '11.21 ms',
      detail: 'vm_execute_precompiled · 比 Stage-0 AST (22.93 ms) 快 2.05×',
      tone: 'cyan',
    },
    {
      label: 'CLI 冷启动空载',
      value: '128.0 ms',
      detail: '(+ 1 2) 5 次中位数，含标准库与自举前端装载',
      tone: 'amber',
    },
    {
      label: '10M 累加进程内执行',
      value: '4.62 s',
      detail: 'Zio VM vs CPython 0.84 s / Node V8 40.9 ms / Rust 3.4 ms',
      tone: 'amber',
    },
    {
      label: 'call-cc 捕获（深度 100）',
      value: '160.4 µs',
      detail: '相对无捕获基线 (88.3 µs) 增量 +72.1 µs，线性随深度增长',
      tone: 'green',
    },
  ],

  // 1. 跨语言冷启动空载对照（(+ 1 2)，5 次独立进程中位数）
  coldStart: {
    workload: '(+ 1 2) 输出 3 · 5 次独立冷进程中位数',
    rows: [
      { lang: 'Rust (-O)', medianMs: 0.90, samples: '0.63 / 0.66 / 0.90 / 1.01 / 1.04 ms', note: '原生可执行文件' },
      { lang: 'Python 3.14', medianMs: 11.12, samples: '11.04 / 11.07 / 11.12 / 11.68 / 11.90 ms', note: 'CPython 解释器启动' },
      { lang: 'Node v26', medianMs: 32.26, samples: '29.85 / 30.20 / 32.26 / 34.19 / 35.66 ms', note: 'V8 隔离区初始化' },
      { lang: 'Zio CLI (Release)', medianMs: 127.99, samples: '126.34 / 126.74 / 127.99 / 129.53 / 135.50 ms', note: '含内置标准库与自举前端装载（尚未做镜像预热）', highlight: true },
    ],
  },

  // 2. 跨语言冷进程执行对照（tools/bench.sh，每项独立进程、先验结果后计时）
  crossLang: {
    workloads: [
      {
        id: 'sum_10M',
        title: 'sum_10M（1000 万次循环累加）',
        expected: '49999995000000',
        summary: '检验纯标量算术热循环与循环变量更新成本（Zio 使用 tail loop/recur）。',
        rows: [
          { lang: 'Rust', engine: 'rustc -O', status: 'completed', externalMs: 6, selfMs: 3.38 },
          { lang: 'Node / V8', engine: 'node-v8', status: 'completed', externalMs: 77, selfMs: 40.93 },
          { lang: 'Python 3.14', engine: 'cpython3', status: 'completed', externalMs: 859, selfMs: 843.14 },
          { lang: 'Zio VM', engine: 'zio-vm-perform', status: 'completed', externalMs: 4774, selfMs: 4618, highlight: true },
          { lang: 'SBCL', engine: 'sbcl', status: 'skipped', externalMs: null, selfMs: null, note: '本机未安装' },
        ],
      },
      {
        id: 'fn_call_10M',
        title: 'fn_call_10M（1000 万次函数调用）',
        expected: '10000000',
        summary: '检验小函数 (a1 x) 重复调用的帧分配、参数传递与返回派发开销。',
        rows: [
          { lang: 'Rust', engine: 'rustc -O', status: 'completed', externalMs: 6, selfMs: 2.71 },
          { lang: 'Node / V8', engine: 'node-v8', status: 'completed', externalMs: 49, selfMs: 6.33 },
          { lang: 'Python 3.14', engine: 'cpython3', status: 'completed', externalMs: 973, selfMs: 958.36 },
          { lang: 'Zio VM', engine: 'zio-vm-perform', status: 'completed', externalMs: 6519, selfMs: 6371, highlight: true },
          { lang: 'SBCL', engine: 'sbcl', status: 'skipped', externalMs: null, selfMs: null, note: '本机未安装' },
        ],
      },
      {
        id: 'fib_30',
        title: 'fib_30（树状递归斐波那契）',
        expected: '832040',
        summary: '约 269 万次非尾递归调用，直接暴露调用栈帧与动态查找开销。',
        rows: [
          { lang: 'Rust', engine: 'rustc -O', status: 'completed', externalMs: 7, selfMs: 4.52 },
          { lang: 'Node / V8', engine: 'node-v8', status: 'completed', externalMs: 51, selfMs: 10.42 },
          { lang: 'Python 3.14', engine: 'cpython3', status: 'completed', externalMs: 107, selfMs: 93.26 },
          { lang: 'Zio VM', engine: 'zio-vm-perform', status: 'completed', externalMs: 1634, selfMs: 1483, highlight: true },
          { lang: 'SBCL', engine: 'sbcl', status: 'skipped', externalMs: null, selfMs: null, note: '本机未安装' },
        ],
      },
      {
        id: 'map_1000x1000',
        title: 'map_1000x1000（高阶函数与持久序列映射）',
        expected: '1998',
        summary: '对长度 1000 序列执行 1000 轮高阶 map；Zio 使用 Lisp-2 #\'dbl 与纯 Zio 持久序列实现。',
        rows: [
          { lang: 'Rust', engine: 'rustc -O', status: 'completed', externalMs: 3, selfMs: 0.26 },
          { lang: 'Python 3.14', engine: 'cpython3', status: 'completed', externalMs: 43, selfMs: 27.60 },
          { lang: 'Node / V8', engine: 'node-v8', status: 'completed', externalMs: 52, selfMs: 14.69 },
          { lang: 'Zio VM', engine: 'zio-vm-perform', status: 'completed', externalMs: 6553, selfMs: 6396, highlight: true },
          { lang: 'SBCL', engine: 'sbcl', status: 'skipped', externalMs: null, selfMs: null, note: '本机未安装' },
        ],
      },
    ],
    diagnosis: '当前 Zio 字节码 VM 尚处于 M0 正确性基线阶段：所有值采用装箱 Value 枚举（含 R-NUM-03 精确整数溢出校验）、字节码循环未做指令特化/拆箱/内联缓存，且 map 为纯 Zio 层递归而非原生快路径，因此目前较 CPython 慢 5–16×、较 V8 JIT 慢约两个数量级。下方热 VM 分项与优化路线清晰定位了每项瓶颈。',
  },

  // 3. 热 VM 与编译分项（Criterion Release · zio_bench，进程内不含启动）
  hotVm: {
    note: 'Criterion Release（40 samples, 1s warmup, 2s measure），严格区分预编译热 VM 执行、纯编译、源码全流程与 Stage-0 AST。',
    pipelines: [
      {
        unit: 'sum_loop_unit（10k loop/recur + println）',
        compile: '6.45 ms',
        compileInterval: '6.24 – 6.70 ms',
        hotVm: '11.21 ms',
        hotVmInterval: '10.94 – 11.52 ms',
        prodRun: '20.36 ms',
        prodRunInterval: '19.84 – 20.94 ms',
        stage0Ast: '22.93 ms',
        takeaway: '热 VM 执行比 Stage-0 AST 快 2.05×；预编译为 .zioc 可省去 6.45 ms 前端编译。',
      },
      {
        unit: 'recursion_unit（500 层非尾递归调用）',
        compile: '16.25 ms',
        compileInterval: '16.01 – 16.52 ms',
        hotVm: '1.10 ms',
        hotVmInterval: '1.03 – 1.21 ms',
        prodRun: '21.32 ms',
        prodRunInterval: '20.68 – 21.99 ms',
        stage0Ast: '—',
        takeaway: '热 VM 仅 1.10 ms（约 2.2 µs/层）；全流程耗时主要在自举编译前端（16.25 ms）。',
      },
      {
        unit: 'macro_unit（defmacro unless 展开求值）',
        compile: '9.39 ms',
        compileInterval: '9.05 – 9.77 ms',
        hotVm: '11.64 µs',
        hotVmInterval: '11.28 – 12.14 µs',
        prodRun: '9.61 ms',
        prodRunInterval: '9.41 – 9.82 ms',
        stage0Ast: '3.41 µs*',
        takeaway: '宏在编译期完成展开，热 VM 运行期仅 11.64 µs（*AST 项为单次已定义宏微测）。',
      },
    ],
    microAst: [
      { name: 'stage0_ast/fn_call', median: '2.46 µs', interval: '2.35 – 2.58 µs', what: 'Stage-0 AST 读入并调用二元函数 (+ a b)' },
      { name: 'stage0_ast/macro_expand', median: '3.41 µs', interval: '3.31 – 3.54 µs', what: 'Stage-0 AST 展开并求值 (unless false 42)' },
      { name: 'stage0_ast/gf_dispatch_circle', median: '3.42 µs', interval: '3.37 – 3.49 µs', what: 'ZOS 单参数泛型函数派发 (draw ci)' },
      { name: 'stage0_ast/gf_multi_dispatch', median: '4.72 µs', interval: '4.65 – 4.81 µs', what: 'ZOS 双参数多分派 (collide ci2 ti)' },
    ],
  },

  // 4. 续体捕获成本锚（Criterion Release · capture_bench）
  captureAnchors: {
    note: 'ADR-079 / ADR-088 基线锚：测量同栈深度下无捕获基线、宿主 pause 捕获与完整 call-cc 捕获的绝对耗时。',
    rows: [
      { depth: 1, baselineUs: 17.76, pauseUs: 22.88, callccUs: 26.57 },
      { depth: 10, baselineUs: 29.94, pauseUs: 30.96, callccUs: 54.02 },
      { depth: 100, baselineUs: 88.25, pauseUs: 102.11, callccUs: 160.38 },
      { depth: 1000, baselineUs: 771.11, pauseUs: 832.04, callccUs: 1407.80 },
    ],
  },

  // 5. 瓶颈归因与已定案优化路线（明确标明：设计目标，非已实测收益）
  perfRoadmap: [
    {
      stage: 'M1 · ADR-088',
      target: '代数效应四级零捕获 VM',
      bottleneck: '当前捕获随栈深 O(depth) 复制（depth=1000 约 +637 µs）且 DynFrame 退出存在克隆开销。',
      plan: '尾恢复走 Tier 0 直接复用帧零捕获，单次 (&once ...) 走 Tier 2 连续切片零拷贝移交，证据表 O(1) 查找。',
    },
    {
      stage: 'M1 · ADR-089',
      target: 'ZOS 快路径位图与槽偏移 PIC',
      bottleneck: '对象槽读写与泛型函数多分派缺乏单态内联缓存与偏移直读。',
      plan: '内置基础类锁定物理布局，未覆写自定义元协议时由快路径位图直走偏移直读与 u32 Layer ID O(1) 缓存。',
    },
    {
      stage: 'M1–M2 · ADR-092',
      target: '多核 Share-Nothing 吞吐扩展',
      bottleneck: '当前单线程同步执行，阻塞 IO 或重算任务无法利用多核。',
      plan: 'L0 Fiber Reduction 软抢占 + Reactor 消除 IO 阻塞，L1 多 VM 线程池与未启动 TaskSpec 窃取线性扩展多核吞吐。',
    },
    {
      stage: 'M3–M4 · ADR-093 / ZIR',
      target: '数值拆箱、去虚化与原生代码生成',
      bottleneck: '当前标量循环与函数调用（sum_10M 4.62 s）受限于装箱 Value、通用指令派发与无 JIT/AOT。',
      plan: '结合 ADR-093 渐进类型声明做 Fixnum 拆箱（严格保持 R-NUM-03 溢出类型化错误等价）、消费 ADR-089 完整失效合同的单态去虚化与 ZIR / 原生后端。',
    },
  ],
};
