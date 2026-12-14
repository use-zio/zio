// 积木工坊（/blocks/）—— Scratch 风格的低代码块编辑器。
//
// 结构分两层，纯函数与 UI 严格分开，方便对「块树 → zio 文本」做单测式自检：
//   1) 纯模型层（无 DOM 依赖，可在 node/bun 里直接 import）：
//      · 块模型 BlockNode / SlotValue / OpDef（op 目录 OP_DEFS）
//      · generateProgram(roots)：块树 → zio 源码（未完成块以 ;; ⚠ 注释占位）
//      · astToBlocks(ast)：引擎 parse 出的 AST JSON → 块树（code→blocks 回填）
//   2) UI 层（mountBlocks）：palette / workspace / code+output 三栏，
//      pointer 拖拽 + 命中检测、撤销快照栈、localStorage 持久化、
//      通过 zio-session.run() 共享会话执行。
//
// 引擎语义备忘（Lisp-2，ADR-044）：函数作为值传入时要用 #'name
// （(map #'inc xs)）；「函数引用」块专门生成 #' 前缀。

/* ═══════════════════════ 1. 块模型 ═══════════════════════ */

export type LitType = 'number' | 'string' | 'bool';

export interface LitValue {
  type: LitType;
  /** number/bool: 原样文本；string: 未转义的原始内容（生成时统一转义）。 */
  text: string;
}

export type SlotValue =
  | { tag: 'empty' }
  | { tag: 'block'; node: BlockNode }
  | { tag: 'lit'; lit: LitValue }
  | { tag: 'raw'; text: string }
  | { tag: 'body'; nodes: BlockNode[]; collapsed?: boolean }
  | { tag: 'multi'; items: SlotValue[] };

export interface BlockNode {
  id: string;
  op: string;
  slots: SlotValue[];
}

export type SlotKind = 'expr' | 'bool' | 'fn' | 'text' | 'enum' | 'body' | 'multi';

export interface SlotSpec {
  name: string;
  kind: SlotKind;
  choices?: string[]; // enum
  /** 空槽不阻断生成（生成时省略，或文本槽允许空串）。 */
  optional?: boolean;
  /** 文本槽保留首尾空格（字符串字面量内容，如分隔符 " "）。 */
  keepSpace?: boolean;
  ph?: string; // 输入占位
  /** multi 最少项数。 */
  min?: number;
}

export type CatKey = 'def' | 'ctrl' | 'list' | 'map' | 'math' | 'bool' | 'io' | 'data';

export interface OpDef {
  op: string;
  label: string;
  cat: CatKey;
  /** stmt = 顶层/body；expr = 表达式，可嵌槽；leaf = 字面量类。 */
  kind: 'stmt' | 'expr' | 'leaf';
  slots: SlotSpec[];
  gen: (parts: GenPart[], depth: number) => string;
}

export type GenPart = { k: 'text'; text: string } | { k: 'lines'; lines: string[] };
// lines 语义：body 槽 = 每个子块的完整文本（可能含换行，续行已带绝对缩进）；
// multi 槽 = 每个项的单行文本。

const EMPTY: SlotValue = { tag: 'empty' };

let idSeq = 0;
export function newId(): string {
  idSeq += 1;
  return `b${Date.now().toString(36)}${idSeq.toString(36)}`;
}

/** 深拷贝块树并刷新所有 id（示例载入/旧值回顶时防 id 撞车）。 */
export function freshIds(node: BlockNode): BlockNode {
  const walkNode = (n: BlockNode): BlockNode => ({
    id: newId(),
    op: n.op,
    slots: n.slots.map(walkSlot),
  });
  const walkSlot = (v: SlotValue): SlotValue => {
    if (v.tag === 'block') return { tag: 'block', node: walkNode(v.node) };
    if (v.tag === 'body') return { tag: 'body', nodes: v.nodes.map(walkNode), collapsed: v.collapsed };
    if (v.tag === 'multi') return { tag: 'multi', items: v.items.map(walkSlot) };
    return v;
  };
  return walkNode(node);
}

const isBlockNode = (x: unknown): x is BlockNode =>
  typeof x === 'object' && x !== null && 'op' in (x as Record<string, unknown>) && 'slots' in (x as Record<string, unknown>);
const blk = (node: BlockNode): SlotValue => ({ tag: 'block', node });
const litOf = (type: LitType, text: string): SlotValue => ({ tag: 'lit', lit: { type, text } });

/** 便捷构造：b('defun', 'square', 'x', [bodyNode]) —— 字符串 → 文本槽 raw；BlockNode/blk() → 块槽；数组 → body 槽；
 * multi 槽吸收其余全部参数（b('+', a, b, c) → 三个项）。 */
function b(op: string, ...slotArgs: unknown[]): BlockNode {
  const def = OP_DEFS[op];
  const slots: SlotValue[] = [];
  let ai = 0;
  def?.slots.forEach((spec) => {
    if (spec.kind === 'multi') {
      const rest = slotArgs.slice(ai);
      ai = slotArgs.length;
      slots.push({ tag: 'multi', items: rest.filter(isBlockNode).map(blk) });
      return;
    }
    const arg = slotArgs[ai];
    ai += 1;
    if (arg === undefined || arg === null) {
      slots.push({ ...EMPTY });
      return;
    }
    if (spec.kind === 'body') {
      const arr = Array.isArray(arg) ? arg : [arg];
      slots.push({ tag: 'body', nodes: arr.map((x) => (isBlockNode(x) ? x : b('raw', String(x)))) });
      return;
    }
    if (isBlockNode(arg)) {
      slots.push(blk(arg));
      return;
    }
    slots.push({ tag: 'raw', text: String(arg) });
  });
  return { id: newId(), op, slots };
}

/** body 槽嵌入：单块单行 → 内联空格前缀；否则换行 + 缩进（depth+1）。
 * 子块文本的续行已按其自身深度带绝对缩进，此处不再重复加缩进。 */
function embed(texts: string[], depth: number): string {
  if (texts.length === 0) return '';
  if (texts.length === 1 && !texts[0].includes('\n')) return ` ${texts[0]}`;
  const pad = '  '.repeat(depth + 1);
  let out = '';
  for (const t of texts) {
    const ls = t.split('\n');
    out += `\n${pad}${ls[0]}`;
    for (let i = 1; i < ls.length; i += 1) out += `\n${ls[i]}`;
  }
  return out;
}

/** 前缀 + 项列表（空列表不带尾空格）。 */
function joined(prefix: string, lines: string[]): string {
  return lines.length === 0 ? prefix : `${prefix} ${lines.join(' ')}`;
}

export function escapeZioString(s: string): string {
  return s.replace(/\\/g, '\\\\').replace(/"/g, '\\"').replace(/\n/g, '\\n').replace(/\t/g, '\\t');
}

/* ═══════════════════════ 2. op 目录 ═══════════════════════ */

export const OP_DEFS: Record<string, OpDef> = {
  /* ── 字面量与引用 ── */
  num: {
    op: 'num', label: '数字', cat: 'data', kind: 'leaf',
    slots: [{ name: '值', kind: 'text', ph: '42' }],
    gen: (p) => (p[0] as GenPart & { text: string }).text,
  },
  strlit: {
    op: 'strlit', label: '字符串', cat: 'data', kind: 'leaf',
    slots: [{ name: '内容', kind: 'text', ph: '文本', optional: true, keepSpace: true }],
    gen: (p) => `"${escapeZioString((p[0] as GenPart & { text: string }).text)}"`,
  },
  bool: {
    op: 'bool', label: '真伪', cat: 'data', kind: 'leaf',
    slots: [{ name: '值', kind: 'enum', choices: ['true', 'false'] }],
    gen: (p) => (p[0] as GenPart & { text: string }).text,
  },
  kw: {
    op: 'kw', label: '关键字 :k', cat: 'data', kind: 'leaf',
    slots: [{ name: '名', kind: 'text', ph: 'k' }],
    gen: (p) => `:${(p[0] as GenPart & { text: string }).text}`,
  },
  nilv: { op: 'nilv', label: 'nil', cat: 'data', kind: 'leaf', slots: [], gen: () => 'nil' },
  name: {
    op: 'name', label: '名字引用', cat: 'data', kind: 'leaf',
    slots: [{ name: '名字', kind: 'text', ph: '变量名' }],
    gen: (p) => (p[0] as GenPart & { text: string }).text,
  },
  fnref: {
    op: 'fnref', label: "函数引用 #'", cat: 'data', kind: 'leaf',
    slots: [{ name: "函数 #'", kind: 'text', ph: '函数名' }],
    gen: (p) => `#'${(p[0] as GenPart & { text: string }).text}`,
  },
  call: {
    op: 'call', label: '调用函数', cat: 'def', kind: 'expr',
    slots: [
      { name: '函数名', kind: 'text', ph: '函数名' },
      { name: '参数', kind: 'multi', min: 0 },
    ],
    gen: (p) => {
      const args = (p[1] as GenPart & { lines: string[] }).lines;
      return joined(`(${(p[0] as GenPart & { text: string }).text}`, args) + ')';
    },
  },
  raw: {
    op: 'raw', label: '原样代码', cat: 'data', kind: 'stmt',
    slots: [{ name: '代码', kind: 'text', ph: '任意 zio 代码（原样生成）' }],
    gen: (p) => (p[0] as GenPart & { text: string }).text,
  },

  /* ── 定义 ── */
  defun: {
    op: 'defun', label: '定义函数 defun', cat: 'def', kind: 'stmt',
    slots: [
      { name: '名', kind: 'text', ph: 'square' },
      { name: '参数', kind: 'text', ph: 'x y', optional: true },
      { name: '体', kind: 'body' },
    ],
    gen: (p, d) => `(defun ${(p[0] as GenPart & { text: string }).text} (${(p[1] as GenPart & { text: string }).text})${embed((p[2] as GenPart & { lines: string[] }).lines, d)})`,
  },
  def: {
    op: 'def', label: '定义变量 def', cat: 'def', kind: 'stmt',
    slots: [
      { name: '名', kind: 'text', ph: 'x' },
      { name: '值', kind: 'expr' },
    ],
    gen: (p) => `(def ${(p[0] as GenPart & { text: string }).text} ${(p[1] as GenPart & { text: string }).text})`,
  },
  let: {
    op: 'let', label: '局部绑定 let', cat: 'def', kind: 'expr',
    slots: [
      { name: '绑定', kind: 'text', ph: '(a 1) (b 2)', optional: true },
      { name: '体', kind: 'body' },
    ],
    gen: (p, d) => `(let (${(p[0] as GenPart & { text: string }).text})${embed((p[1] as GenPart & { lines: string[] }).lines, d)})`,
  },
  'set!': {
    op: 'set!', label: '修改变量 set!', cat: 'def', kind: 'stmt',
    slots: [
      { name: '名', kind: 'text', ph: 'x' },
      { name: '新值', kind: 'expr' },
    ],
    gen: (p) => `(set! ${(p[0] as GenPart & { text: string }).text} ${(p[1] as GenPart & { text: string }).text})`,
  },

  /* ── 控制 ── */
  if: {
    op: 'if', label: '条件 if', cat: 'ctrl', kind: 'expr',
    slots: [
      { name: '条件', kind: 'bool' },
      { name: '则', kind: 'expr' },
      { name: '否则', kind: 'expr', optional: true },
    ],
    gen: (p) => {
      const c = (p[0] as GenPart & { text: string }).text;
      const t = (p[1] as GenPart & { text: string }).text;
      const e = (p[2] as GenPart & { text: string } | null);
      return e && e.text !== '' ? `(if ${c} ${t} ${e.text})` : `(if ${c} ${t})`;
    },
  },
  when: {
    op: 'when', label: '当…执行 when', cat: 'ctrl', kind: 'expr',
    slots: [
      { name: '条件', kind: 'bool' },
      { name: '体', kind: 'body' },
    ],
    gen: (p, d) => `(when ${(p[0] as GenPart & { text: string }).text}${embed((p[1] as GenPart & { lines: string[] }).lines, d)})`,
  },
  cond: {
    op: 'cond', label: '多路分支 cond', cat: 'ctrl', kind: 'expr',
    slots: [{ name: '子句', kind: 'body' }],
    gen: (p, d) => `(cond${embed((p[0] as GenPart & { lines: string[] }).lines, d)})`,
  },
  clause: {
    op: 'clause', label: '分支子句 (test 结果)', cat: 'ctrl', kind: 'expr',
    slots: [
      { name: '条件', kind: 'bool' },
      { name: '结果', kind: 'body' },
    ],
    gen: (p, d) => `(${(p[0] as GenPart & { text: string }).text}${embed((p[1] as GenPart & { lines: string[] }).lines, d)})`,
  },
  dotimes: {
    op: 'dotimes', label: '计数循环 dotimes', cat: 'ctrl', kind: 'stmt',
    slots: [
      { name: '循环名', kind: 'text', ph: 'i' },
      { name: '次数', kind: 'expr' },
      { name: '体', kind: 'body' },
    ],
    gen: (p, d) => `(dotimes [${(p[0] as GenPart & { text: string }).text} ${(p[1] as GenPart & { text: string }).text}]${embed((p[2] as GenPart & { lines: string[] }).lines, d)})`,
  },
  loop: {
    op: 'loop', label: '循环 loop', cat: 'ctrl', kind: 'expr',
    slots: [
      { name: '绑定', kind: 'text', ph: '(d 2)', optional: true },
      { name: '体', kind: 'body' },
    ],
    gen: (p, d) => `(loop (${(p[0] as GenPart & { text: string }).text})${embed((p[1] as GenPart & { lines: string[] }).lines, d)})`,
  },
  recur: {
    op: 'recur', label: '再循环 recur', cat: 'ctrl', kind: 'expr',
    slots: [{ name: '新参', kind: 'multi', min: 0 }],
    gen: (p) => `${joined('(recur', (p[0] as GenPart & { lines: string[] }).lines)})`,
  },

  /* ── 列表 ── */
  list: {
    op: 'list', label: '列表 list', cat: 'list', kind: 'expr',
    slots: [{ name: '元素', kind: 'multi', min: 0 }],
    gen: (p) => `${joined('(list', (p[0] as GenPart & { lines: string[] }).lines)})`,
  },
  vec: {
    op: 'vec', label: '向量 [..]', cat: 'list', kind: 'expr',
    slots: [{ name: '元素', kind: 'multi', min: 0 }],
    gen: (p) => `[${(p[0] as GenPart & { lines: string[] }).lines.join(' ')}]`,
  },
  cons: {
    op: 'cons', label: '前插 cons', cat: 'list', kind: 'expr',
    slots: [{ name: '元素', kind: 'expr' }, { name: '列表', kind: 'expr' }],
    gen: (p) => `(cons ${(p[0] as GenPart & { text: string }).text} ${(p[1] as GenPart & { text: string }).text})`,
  },
  map: {
    op: 'map', label: '逐项映射 map', cat: 'list', kind: 'expr',
    slots: [{ name: '函数', kind: 'fn' }, { name: '列表', kind: 'multi', min: 1 }],
    gen: (p) => `(map ${(p[0] as GenPart & { text: string }).text} ${(p[1] as GenPart & { lines: string[] }).lines.join(' ')})`,
  },
  filter: {
    op: 'filter', label: '过滤 filter', cat: 'list', kind: 'expr',
    slots: [{ name: '谓词', kind: 'fn' }, { name: '列表', kind: 'expr' }],
    gen: (p) => `(filter ${(p[0] as GenPart & { text: string }).text} ${(p[1] as GenPart & { text: string }).text})`,
  },
  reduce: {
    op: 'reduce', label: '折叠 reduce', cat: 'list', kind: 'expr',
    slots: [{ name: '函数', kind: 'fn' }, { name: '初值', kind: 'expr' }, { name: '列表', kind: 'expr' }],
    gen: (p) => `(reduce ${(p[0] as GenPart & { text: string }).text} ${(p[1] as GenPart & { text: string }).text} ${(p[2] as GenPart & { text: string }).text})`,
  },
  count: {
    op: 'count', label: '数量 count', cat: 'list', kind: 'expr',
    slots: [{ name: '集合', kind: 'expr' }],
    gen: (p) => `(count ${(p[0] as GenPart & { text: string }).text})`,
  },
  nth: {
    op: 'nth', label: '取第 n 项 nth', cat: 'list', kind: 'expr',
    slots: [{ name: '集合', kind: 'expr' }, { name: '序号', kind: 'expr' }],
    gen: (p) => `(nth ${(p[0] as GenPart & { text: string }).text} ${(p[1] as GenPart & { text: string }).text})`,
  },
  first: {
    op: 'first', label: '首项 first', cat: 'list', kind: 'expr',
    slots: [{ name: '集合', kind: 'expr' }],
    gen: (p) => `(first ${(p[0] as GenPart & { text: string }).text})`,
  },
  last: {
    op: 'last', label: '末项 last', cat: 'list', kind: 'expr',
    slots: [{ name: '集合', kind: 'expr' }],
    gen: (p) => `(last ${(p[0] as GenPart & { text: string }).text})`,
  },
  concat: {
    op: 'concat', label: '拼接 concat', cat: 'list', kind: 'expr',
    slots: [{ name: '集合', kind: 'multi', min: 1 }],
    gen: (p) => `(concat ${(p[0] as GenPart & { lines: string[] }).lines.join(' ')})`,
  },
  into: {
    op: 'into', label: '追加并入 into', cat: 'list', kind: 'expr',
    slots: [{ name: '目标', kind: 'expr' }, { name: '来源', kind: 'expr' }],
    gen: (p) => `(into ${(p[0] as GenPart & { text: string }).text} ${(p[1] as GenPart & { text: string }).text})`,
  },
  sort: {
    op: 'sort', label: '排序 sort', cat: 'list', kind: 'expr',
    slots: [{ name: '集合', kind: 'expr' }],
    gen: (p) => `(sort ${(p[0] as GenPart & { text: string }).text})`,
  },
  range: {
    op: 'range', label: '数列 range', cat: 'list', kind: 'expr',
    slots: [{ name: '起/终', kind: 'expr' }, { name: '终', kind: 'expr', optional: true }],
    gen: (p) => {
      const a = (p[0] as GenPart & { text: string }).text;
      const e = (p[1] as GenPart & { text: string } | null);
      return e && e.text !== '' ? `(range ${a} ${e.text})` : `(range ${a})`;
    },
  },
  slice: {
    op: 'slice', label: '切片 slice', cat: 'list', kind: 'expr',
    slots: [{ name: '集合', kind: 'expr' }, { name: '起', kind: 'expr' }, { name: '止', kind: 'expr' }],
    gen: (p) => `(slice ${(p[0] as GenPart & { text: string }).text} ${(p[1] as GenPart & { text: string }).text} ${(p[2] as GenPart & { text: string }).text})`,
  },
  unique: {
    op: 'unique', label: '去重 unique', cat: 'list', kind: 'expr',
    slots: [{ name: '集合', kind: 'expr' }],
    gen: (p) => `(unique ${(p[0] as GenPart & { text: string }).text})`,
  },
  reverse: {
    op: 'reverse', label: '反转 reverse', cat: 'list', kind: 'expr',
    slots: [{ name: '集合', kind: 'expr' }],
    gen: (p) => `(reverse ${(p[0] as GenPart & { text: string }).text})`,
  },

  /* ── 映射 ── */
  'hash-map': {
    op: 'hash-map', label: '哈希表 {..}', cat: 'map', kind: 'expr',
    slots: [{ name: '键值', kind: 'multi', min: 0 }],
    gen: (p) => `{${(p[0] as GenPart & { lines: string[] }).lines.join(' ')}}`,
  },
  put: {
    op: 'put', label: '存入键值 put', cat: 'map', kind: 'expr',
    slots: [{ name: '表', kind: 'expr' }, { name: '键', kind: 'expr' }, { name: '值', kind: 'expr' }],
    gen: (p) => `(put ${(p[0] as GenPart & { text: string }).text} ${(p[1] as GenPart & { text: string }).text} ${(p[2] as GenPart & { text: string }).text})`,
  },
  get: {
    op: 'get', label: '取值 get', cat: 'map', kind: 'expr',
    slots: [{ name: '集合', kind: 'expr' }, { name: '键', kind: 'expr' }, { name: '缺省', kind: 'expr', optional: true }],
    gen: (p) => {
      const c = (p[0] as GenPart & { text: string }).text;
      const k = (p[1] as GenPart & { text: string }).text;
      const d = (p[2] as GenPart & { text: string } | null);
      return d && d.text !== '' ? `(get ${c} ${k} ${d.text})` : `(get ${c} ${k})`;
    },
  },
  keys: {
    op: 'keys', label: '键列表 keys', cat: 'map', kind: 'expr',
    slots: [{ name: '表', kind: 'expr' }],
    gen: (p) => `(keys ${(p[0] as GenPart & { text: string }).text})`,
  },
  vals: {
    op: 'vals', label: '值列表 vals', cat: 'map', kind: 'expr',
    slots: [{ name: '表', kind: 'expr' }],
    gen: (p) => `(vals ${(p[0] as GenPart & { text: string }).text})`,
  },

  /* ── 数学 ── */
  '+': { op: '+', label: '加 +', cat: 'math', kind: 'expr', slots: [{ name: '数', kind: 'multi', min: 2 }], gen: (p) => `(+ ${(p[0] as GenPart & { lines: string[] }).lines.join(' ')})` },
  '-': { op: '-', label: '减 -', cat: 'math', kind: 'expr', slots: [{ name: '数', kind: 'multi', min: 2 }], gen: (p) => `(- ${(p[0] as GenPart & { lines: string[] }).lines.join(' ')})` },
  '*': { op: '*', label: '乘 *', cat: 'math', kind: 'expr', slots: [{ name: '数', kind: 'multi', min: 2 }], gen: (p) => `(* ${(p[0] as GenPart & { lines: string[] }).lines.join(' ')})` },
  '/': { op: '/', label: '除 /', cat: 'math', kind: 'expr', slots: [{ name: '数', kind: 'multi', min: 2 }], gen: (p) => `(/ ${(p[0] as GenPart & { lines: string[] }).lines.join(' ')})` },
  mod: { op: 'mod', label: '取余 mod', cat: 'math', kind: 'expr', slots: [{ name: '被除数', kind: 'expr' }, { name: '除数', kind: 'expr' }], gen: (p) => `(mod ${(p[0] as GenPart & { text: string }).text} ${(p[1] as GenPart & { text: string }).text})` },
  min: { op: 'min', label: '最小 min', cat: 'math', kind: 'expr', slots: [{ name: 'a', kind: 'expr' }, { name: 'b', kind: 'expr' }], gen: (p) => `(min ${(p[0] as GenPart & { text: string }).text} ${(p[1] as GenPart & { text: string }).text})` },
  max: { op: 'max', label: '最大 max', cat: 'math', kind: 'expr', slots: [{ name: 'a', kind: 'expr' }, { name: 'b', kind: 'expr' }], gen: (p) => `(max ${(p[0] as GenPart & { text: string }).text} ${(p[1] as GenPart & { text: string }).text})` },
  abs: { op: 'abs', label: '绝对值 abs', cat: 'math', kind: 'expr', slots: [{ name: '数', kind: 'expr' }], gen: (p) => `(abs ${(p[0] as GenPart & { text: string }).text})` },
  inc: { op: 'inc', label: '加一 inc', cat: 'math', kind: 'expr', slots: [{ name: '数', kind: 'expr' }], gen: (p) => `(inc ${(p[0] as GenPart & { text: string }).text})` },
  dec: { op: 'dec', label: '减一 dec', cat: 'math', kind: 'expr', slots: [{ name: '数', kind: 'expr' }], gen: (p) => `(dec ${(p[0] as GenPart & { text: string }).text})` },

  /* ── 比较 ── */
  '=': { op: '=', label: '等于 =', cat: 'math', kind: 'expr', slots: [{ name: 'a', kind: 'expr' }, { name: 'b', kind: 'expr' }], gen: (p) => `(= ${(p[0] as GenPart & { text: string }).text} ${(p[1] as GenPart & { text: string }).text})` },
  'not=': { op: 'not=', label: '不等于 not=', cat: 'math', kind: 'expr', slots: [{ name: 'a', kind: 'expr' }, { name: 'b', kind: 'expr' }], gen: (p) => `(not= ${(p[0] as GenPart & { text: string }).text} ${(p[1] as GenPart & { text: string }).text})` },
  '<': { op: '<', label: '小于 <', cat: 'math', kind: 'expr', slots: [{ name: 'a', kind: 'expr' }, { name: 'b', kind: 'expr' }], gen: (p) => `(< ${(p[0] as GenPart & { text: string }).text} ${(p[1] as GenPart & { text: string }).text})` },
  '>': { op: '>', label: '大于 >', cat: 'math', kind: 'expr', slots: [{ name: 'a', kind: 'expr' }, { name: 'b', kind: 'expr' }], gen: (p) => `(> ${(p[0] as GenPart & { text: string }).text} ${(p[1] as GenPart & { text: string }).text})` },
  '<=': { op: '<=', label: '小于等于 <=', cat: 'math', kind: 'expr', slots: [{ name: 'a', kind: 'expr' }, { name: 'b', kind: 'expr' }], gen: (p) => `(<= ${(p[0] as GenPart & { text: string }).text} ${(p[1] as GenPart & { text: string }).text})` },
  '>=': { op: '>=', label: '大于等于 >=', cat: 'math', kind: 'expr', slots: [{ name: 'a', kind: 'expr' }, { name: 'b', kind: 'expr' }], gen: (p) => `(>= ${(p[0] as GenPart & { text: string }).text} ${(p[1] as GenPart & { text: string }).text})` },

  /* ── 逻辑 ── */
  and: { op: 'and', label: '且 and', cat: 'bool', kind: 'expr', slots: [{ name: '条件', kind: 'multi', min: 1 }], gen: (p) => `(and ${(p[0] as GenPart & { lines: string[] }).lines.join(' ')})` },
  or: { op: 'or', label: '或 or', cat: 'bool', kind: 'expr', slots: [{ name: '条件', kind: 'multi', min: 1 }], gen: (p) => `(or ${(p[0] as GenPart & { lines: string[] }).lines.join(' ')})` },
  not: { op: 'not', label: '非 not', cat: 'bool', kind: 'expr', slots: [{ name: '条件', kind: 'expr' }], gen: (p) => `(not ${(p[0] as GenPart & { text: string }).text})` },

  /* ── 字符串与输出 ── */
  str: {
    op: 'str', label: '转字符串 str', cat: 'io', kind: 'expr',
    slots: [{ name: '内容', kind: 'multi', min: 0 }],
    gen: (p) => `${joined('(str', (p[0] as GenPart & { lines: string[] }).lines)})`,
  },
  'str-join': {
    op: 'str-join', label: '连接字符串 str-join', cat: 'io', kind: 'expr',
    slots: [{ name: '分隔符', kind: 'expr' }, { name: '各段', kind: 'multi', min: 1 }],
    gen: (p) => `(str-join ${(p[0] as GenPart & { text: string }).text} ${(p[1] as GenPart & { lines: string[] }).lines.join(' ')})`,
  },
  'str-split': {
    op: 'str-split', label: '分割字符串 str-split', cat: 'io', kind: 'expr',
    slots: [{ name: '分隔符', kind: 'expr' }, { name: '字符串', kind: 'expr' }],
    gen: (p) => `(str-split ${(p[0] as GenPart & { text: string }).text} ${(p[1] as GenPart & { text: string }).text})`,
  },
  subs: {
    op: 'subs', label: '取子串 subs', cat: 'io', kind: 'expr',
    slots: [{ name: '字符串', kind: 'expr' }, { name: '起', kind: 'expr' }, { name: '止', kind: 'expr' }],
    gen: (p) => `(subs ${(p[0] as GenPart & { text: string }).text} ${(p[1] as GenPart & { text: string }).text} ${(p[2] as GenPart & { text: string }).text})`,
  },
  'str-upper': { op: 'str-upper', label: '转大写 str-upper', cat: 'io', kind: 'expr', slots: [{ name: '字符串', kind: 'expr' }], gen: (p) => `(str-upper ${(p[0] as GenPart & { text: string }).text})` },
  'str-lower': { op: 'str-lower', label: '转小写 str-lower', cat: 'io', kind: 'expr', slots: [{ name: '字符串', kind: 'expr' }], gen: (p) => `(str-lower ${(p[0] as GenPart & { text: string }).text})` },
  'str-reverse': { op: 'str-reverse', label: '反转字符串 str-reverse', cat: 'io', kind: 'expr', slots: [{ name: '字符串', kind: 'expr' }], gen: (p) => `(str-reverse ${(p[0] as GenPart & { text: string }).text})` },
  'str-contains?': { op: 'str-contains?', label: '包含子串 str-contains?', cat: 'io', kind: 'expr', slots: [{ name: '长串', kind: 'expr' }, { name: '子串', kind: 'expr' }], gen: (p) => `(str-contains? ${(p[0] as GenPart & { text: string }).text} ${(p[1] as GenPart & { text: string }).text})` },
  println: {
    op: 'println', label: '打印换行 println', cat: 'io', kind: 'stmt',
    slots: [{ name: '内容', kind: 'multi', min: 0 }],
    gen: (p) => `${joined('(println', (p[0] as GenPart & { lines: string[] }).lines)})`,
  },
  print: {
    op: 'print', label: '打印 print', cat: 'io', kind: 'stmt',
    slots: [{ name: '内容', kind: 'multi', min: 0 }],
    gen: (p) => `${joined('(print', (p[0] as GenPart & { lines: string[] }).lines)})`,
  },
};

export const CATEGORY_DEFS: { key: CatKey; label: string }[] = [
  { key: 'def', label: '定义' },
  { key: 'ctrl', label: '控制' },
  { key: 'list', label: '列表' },
  { key: 'map', label: '映射' },
  { key: 'math', label: '数学与比较' },
  { key: 'bool', label: '逻辑' },
  { key: 'io', label: '字符串与输出' },
];

export const LITERAL_OPS = ['num', 'strlit', 'bool', 'kw', 'nilv', 'name', 'fnref', 'call', 'raw'];

/* ═══════════════════════ 3. 生成器（纯函数） ═══════════════════════ */

export interface GenResult {
  text: string;
  complete: boolean;
}

export function genBlock(node: BlockNode, depth = 0): GenResult {
  const def = OP_DEFS[node.op];
  if (!def) return { text: '', complete: false };
  const parts: (GenPart | null)[] = [];
  let complete = true;
  for (let i = 0; i < def.slots.length; i += 1) {
    const spec = def.slots[i];
    const part = genSlot(node.slots[i], spec, depth);
    if (part === null && !spec.optional) complete = false;
    parts.push(part);
  }
  if (!complete) return { text: '', complete: false };
  try {
    return { text: def.gen(parts as GenPart[], depth), complete: true };
  } catch {
    return { text: '', complete: false };
  }
}

function genSlot(v: SlotValue | undefined, spec: SlotSpec, depth: number): GenPart | null {
  const val = v ?? EMPTY;
  switch (val.tag) {
    case 'empty':
      return spec.optional ? { k: 'text', text: '' } : null;
    case 'block': {
      const r = genBlock(val.node, depth);
      return r.complete ? { k: 'text', text: r.text } : null;
    }
    case 'lit':
      return { k: 'text', text: genLit(val.lit) };
    case 'raw': {
      const text = spec.keepSpace ? val.text : val.text.trim();
      if (text === '' && !spec.optional) return null;
      return { k: 'text', text };
    }
    case 'body': {
      const lines: string[] = [];
      for (const child of val.nodes) {
        const r = genBlock(child, depth + 1);
        if (!r.complete) return null;
        lines.push(r.text); // 完整子块文本（续行已带绝对缩进），由 embed() 排版
      }
      return { k: 'lines', lines };
    }
    case 'multi': {
      const lines: string[] = [];
      for (const item of val.items) {
        const part = genSlot(item, { name: '', kind: 'expr' }, depth);
        if (part === null) return null;
        lines.push((part as GenPart & { text: string }).text);
      }
      if (val.items.length < (spec.min ?? 0)) return null;
      return { k: 'lines', lines };
    }
  }
}

function genLit(litv: LitValue): string {
  if (litv.type === 'string') return `"${escapeZioString(litv.text)}"`;
  return litv.text.trim();
}

/** 顶层块树 → 完整程序文本。未完成的顶层 form 以 ;; ⚠ 注释占位，不破坏其余行。 */
export function generateProgram(roots: BlockNode[]): string {
  const lines: string[] = [];
  for (const root of roots) {
    const r = genBlock(root, 0);
    if (!r.complete) {
      lines.push(`;; ⚠ 未完成: ${OP_DEFS[root.op]?.label ?? root.op}`);
    } else {
      lines.push(...r.text.split('\n'));
    }
  }
  return lines.join('\n');
}

/** 单个块是否完整（UI 警示用）。 */
export function isBlockComplete(node: BlockNode): boolean {
  return genBlock(node, 0).complete;
}

/* ═══════════════════════ 4. code→blocks 回填（纯函数） ═══════════════════════ */

// 引擎 session.parse 返回的 AST JSON 节点：
// { kind: {$keyword: 'list'|'vector'|'map'|'symbol'|'string'|'integer'|'float'|'keyword'|'boolean'|'nil'},
//   value: string|null, children: Node[] }
export interface AstNode {
  kind: { $keyword: string };
  value: string | null;
  children?: AstNode[];
}

const kindOf = (n: AstNode) => n.kind?.$keyword ?? '';
const childrenOf = (n: AstNode): AstNode[] => (Array.isArray(n.children) ? n.children : []);

/** 把 AST 节点还原为 zio 文本（用于 raw 兜底块与文本槽）。 */
export function astToText(n: AstNode): string {
  switch (kindOf(n)) {
    case 'list': return `(${childrenOf(n).map(astToText).join(' ')})`;
    case 'vector': return `[${childrenOf(n).map(astToText).join(' ')}]`;
    case 'map': return `{${childrenOf(n).map(astToText).join(' ')}}`;
    case 'string': return `"${escapeZioString(n.value ?? '')}"`;
    case 'keyword': return `:${n.value ?? ''}`;
    case 'nil': return 'nil';
    default: return n.value ?? '';
  }
}

/** 顶层 AST forms → 块树。 */
export function astToBlocks(ast: AstNode[]): BlockNode[] {
  return ast.map(nodeFromAst);
}

/** 任意 AST 节点 → BlockNode（永不失败：未知 form → call 块，真正怪异的节点 → raw 块）。 */
export function nodeFromAst(n: AstNode): BlockNode {
  const k = kindOf(n);
  switch (k) {
    case 'symbol':
      return b('name', n.value ?? '');
    case 'integer':
    case 'float':
      return b('num', n.value ?? '');
    case 'string':
      return b('strlit', n.value ?? '');
    case 'boolean':
      return b('bool', n.value === 'false' ? 'false' : 'true');
    case 'keyword':
      return b('kw', n.value ?? '');
    case 'nil':
      return b('nilv');
    case 'vector': {
      const node = b('vec');
      node.slots[0] = { tag: 'multi', items: childrenOf(n).map((c) => blk(nodeFromAst(c))) };
      return node;
    }
    case 'list': {
      const kids = childrenOf(n);
      const head = kids[0];
      const headName = head && kindOf(head) === 'symbol' ? head.value ?? '' : '';
      // #'name 糖在 AST 里是 (function name)
      if (headName === 'function' && kids.length === 2 && kindOf(kids[1]) === 'symbol') {
        return b('fnref', kids[1].value ?? '');
      }
      const def = OP_DEFS[headName];
      if (!def) {
        // 未知头部（用户函数调用、未收录原生/宏）→ call 块：文本可无损往返
        const node = b('call', headName);
        node.slots[1] = { tag: 'multi', items: kids.slice(1).map((c) => blk(nodeFromAst(c))) };
        return node;
      }
      const node = b(headName);
      return fillFromAst(def, kids.slice(1), node) ? node : b('raw', astToText(n));
    }
    default:
      return b('raw', astToText(n));
  }
}

/** 按槽位定义顺序消费 AST 子节点；返回 false 表示形状不匹配（调用方降级 raw）。
 * defun/let/loop/dotimes/cond 的参数形状特殊（参数表/绑定节、子句列表），走专属填充。 */
function fillFromAst(def: OpDef, args: AstNode[], node: BlockNode): boolean {
  switch (def.op) {
    case 'defun': return fillDefun(args, node);
    case 'let':
    case 'loop': return fillBindBody(args, node);
    case 'dotimes': return fillDotimes(args, node);
    case 'cond': return fillCond(args, node);
  }
  let ai = 0;
  const next = () => (ai < args.length ? args[ai++] : null);
  for (let si = 0; si < def.slots.length; si += 1) {
    const spec = def.slots[si];
    switch (spec.kind) {
      case 'text': {
        const a = next();
        node.slots[si] = { tag: 'raw', text: a ? rawTextFor(a) : '' };
        break;
      }
      case 'enum': {
        const a = next();
        node.slots[si] = { tag: 'raw', text: a ? astToText(a) : (spec.choices?.[0] ?? 'true') };
        break;
      }
      case 'expr':
      case 'bool':
      case 'fn': {
        const a = next();
        if (!a) {
          node.slots[si] = { ...EMPTY };
        } else if (spec.kind === 'fn' && kindOf(a) === 'symbol') {
          // fn 槽里的裸 symbol 一律包成函数引用块（Lisp-2：值位置需要 #'）
          node.slots[si] = blk(b('fnref', a.value ?? ''));
        } else {
          node.slots[si] = blk(nodeFromAst(a));
        }
        break;
      }
      case 'body': {
        const rest = args.slice(ai);
        ai = args.length;
        node.slots[si] = { tag: 'body', nodes: rest.map(nodeFromAst) };
        break;
      }
      case 'multi': {
        const rest = args.slice(ai);
        ai = args.length;
        node.slots[si] = { tag: 'multi', items: rest.map((c) => blk(nodeFromAst(c))) };
        break;
      }
    }
  }
  if (ai < args.length) return false; // 有剩余参数没槽可放 → 降级 raw
  return arityOk(def.op, args);
}

/** 专属填充：(defun name (params) body...)。 */
function fillDefun(args: AstNode[], node: BlockNode): boolean {
  const name = args[0];
  const params = args[1];
  if (!name || kindOf(name) !== 'symbol' || !params) return false;
  const shape = kindOf(params);
  if (shape !== 'list' && shape !== 'vector') return false;
  node.slots[0] = { tag: 'raw', text: name.value ?? '' };
  node.slots[1] = { tag: 'raw', text: childrenOf(params).map(astToText).join(' ') };
  node.slots[2] = { tag: 'body', nodes: args.slice(2).map(nodeFromAst) };
  return true;
}

/** 专属填充：(let|loop (bindings) body...)。 */
function fillBindBody(args: AstNode[], node: BlockNode): boolean {
  const bind = args[0];
  if (!bind) return false;
  const shape = kindOf(bind);
  if (shape !== 'list' && shape !== 'vector') return false;
  node.slots[0] = { tag: 'raw', text: childrenOf(bind).map(astToText).join(' ') };
  node.slots[1] = { tag: 'body', nodes: args.slice(1).map(nodeFromAst) };
  return true;
}

/** 专属填充：(dotimes [i n] body...)。 */
function fillDotimes(args: AstNode[], node: BlockNode): boolean {
  const bind = args[0];
  if (!bind || kindOf(bind) !== 'vector' || childrenOf(bind).length !== 2) return false;
  const kids = childrenOf(bind);
  if (kindOf(kids[0]) !== 'symbol') return false;
  node.slots[0] = { tag: 'raw', text: kids[0].value ?? '' };
  node.slots[1] = blk(nodeFromAst(kids[1]));
  node.slots[2] = { tag: 'body', nodes: args.slice(1).map(nodeFromAst) };
  return true;
}

/** 专属填充：(cond clause...)，子句为 list → clause 块，怪异子句降级 raw 块。 */
function fillCond(args: AstNode[], node: BlockNode): boolean {
  const clauses = args.map((a) => {
    if (kindOf(a) !== 'list') return nodeFromAst(a);
    const kids = childrenOf(a);
    if (kids.length < 2) return b('raw', astToText(a));
    const cl = b('clause');
    cl.slots[0] = blk(nodeFromAst(kids[0]));
    cl.slots[1] = { tag: 'body', nodes: kids.slice(1).map(nodeFromAst) };
    return cl;
  });
  node.slots[0] = { tag: 'body', nodes: clauses };
  return true;
}

/** 通用填充后的元数校验（失败 → 调用方降级 raw）。 */
function arityOk(op: string, args: AstNode[]): boolean {
  switch (op) {
    case 'get':
      return args.length >= 2 && args.length <= 3;
    case 'range':
      return args.length >= 1 && args.length <= 2;
    case 'sort':
      return args.length === 1; // (sort cmp coll) 暂不支持 → 降级 raw
    case 'if':
      return args.length >= 2 && args.length <= 3;
    default:
      return true;
  }
}

function rawTextFor(a: AstNode): string {
  // 文本槽（名字/参数/绑定）存「未转义原文」：string 节点取解码后的 value
  if (kindOf(a) === 'string') return a.value ?? '';
  return astToText(a);
}

/* ═══════════════════════ 5. 持久化（纯序列化） ═══════════════════════ */

export const STORAGE_KEY = 'zio-blocks-v1';

export interface StoredState {
  v: 1;
  roots: BlockNode[];
  manualCode?: string;
}

export function serializeState(roots: BlockNode[], manualCode?: string): string {
  const state: StoredState = { v: 1, roots, ...(manualCode !== undefined ? { manualCode } : {}) };
  return JSON.stringify(state);
}

export function deserializeState(text: string): StoredState | null {
  try {
    const data = JSON.parse(text) as unknown;
    if (typeof data !== 'object' || data === null) return null;
    const state = data as StoredState;
    if (state.v !== 1 || !Array.isArray(state.roots)) return null;
    const validSlot = (v: unknown): boolean => {
      if (typeof v !== 'object' || v === null) return false;
      const tag = (v as { tag?: unknown }).tag;
      return tag === 'empty' || tag === 'block' || tag === 'lit' || tag === 'raw' || tag === 'body' || tag === 'multi';
    };
    const walkNode = (n: unknown): boolean => {
      if (typeof n !== 'object' || n === null) return false;
      const node = n as { op?: unknown; slots?: unknown };
      if (typeof node.op !== 'string' || !Array.isArray(node.slots)) return false;
      return node.slots.every((v) => {
        if (!validSlot(v)) return false;
        const sv = v as SlotValue;
        if (sv.tag === 'block') return walkNode(sv.node);
        if (sv.tag === 'body') return sv.nodes.every(walkNode);
        if (sv.tag === 'multi') return sv.items.every((it) => validSlot(it) && (it.tag !== 'block' || walkNode((it as SlotValue).node)));
        return true;
      });
    };
    if (!state.roots.every(walkNode)) return null;
    return state;
  } catch {
    return null;
  }
}

/* ═══════════════════════ 6. 路径工具（拖拽/删除的核心） ═══════════════════════ */

// 路径记号："r0"、"r0.s1"、"r0.s1.b0"、"r0.s0.m2"
// r = 顶层行；s = slots 下标；b = body.nodes 下标；m = multi.items 下标。

function parsePath(path: string): string[] {
  return path.split('.').filter(Boolean);
}

/** a 是否位于 b 的子树内（b 是 a 的前缀）。 */
function pathIsWithin(a: string, b: string): boolean {
  if (!a || !b) return false;
  return a === b || a.startsWith(`${b}.`);
}

/** 路径 → 块节点（路径必须落在块上）。 */
function nodeAtPath(rs: BlockNode[], tokens: string[]): BlockNode | null {
  let cur: BlockNode | null = null;
  let slotVal: SlotValue | null = null;
  for (let t = 0; t < tokens.length; t += 1) {
    const tok = tokens[t];
    const idx = Number(tok.slice(1));
    if (tok[0] === 'r') {
      cur = rs[idx] ?? null;
      slotVal = null;
      if (t === tokens.length - 1) return cur;
      if (!cur) return null;
      continue;
    }
    if (tok[0] === 's') {
      if (!cur) return null;
      slotVal = cur.slots[idx] ?? null;
      if (t === tokens.length - 1) return slotVal && slotVal.tag === 'block' ? slotVal.node : null;
      if (!slotVal) return null;
      if (slotVal.tag === 'block') cur = slotVal.node;
      else cur = null; // body/multi 由后续 b/m 段消费（slotVal 保留）
      continue;
    }
    if (tok[0] === 'b') {
      if (!slotVal || slotVal.tag !== 'body') return null;
      const child = slotVal.nodes[idx] ?? null;
      if (t === tokens.length - 1) return child;
      if (!child) return null;
      cur = child;
      slotVal = null;
      continue;
    }
    if (tok[0] === 'm') {
      if (!slotVal || slotVal.tag !== 'multi') return null;
      const item = slotVal.items[idx] ?? null;
      if (t === tokens.length - 1) return item && item.tag === 'block' ? item.node : null;
      if (!item || item.tag !== 'block') return null;
      cur = item.node;
      slotVal = null;
      continue;
    }
    return null;
  }
  return cur;
}

/** 槽路径（末段是 s）→ 槽的当前值。 */
function slotValueAt(rs: BlockNode[], tokens: string[]): SlotValue | null {
  if (tokens.length < 2 || tokens[tokens.length - 1][0] !== 's') return null;
  const parent = nodeAtPath(rs, tokens.slice(0, -1));
  if (!parent) return null;
  return parent.slots[Number(tokens[tokens.length - 1].slice(1))] ?? null;
}

/** 从树中摘除路径指向的块（槽置空 / body、multi、顶层 splice 掉），返回被摘的值。 */
function detachAt(rs: BlockNode[], tokens: string[]): SlotValue | null {
  if (tokens.length === 0) return null;
  const last = tokens[tokens.length - 1];
  const parentTokens = tokens.slice(0, -1);
  const idx = Number(last.slice(1));
  if (last[0] === 'r') {
    if (idx >= rs.length) return null;
    const [node] = rs.splice(idx, 1);
    return { tag: 'block', node };
  }
  if (last[0] === 's') {
    const parent = nodeAtPath(rs, parentTokens);
    if (!parent) return null;
    const v = parent.slots[idx];
    if (!v) return null;
    parent.slots[idx] = { ...EMPTY };
    return v;
  }
  if (last[0] === 'b') {
    // b 段的父容器通过「父路径的槽值」定位：parentTokens 最后一段是 s 指向 body 槽
    const bodyVal = slotValueAt(rs, parentTokens);
    if (bodyVal && bodyVal.tag === 'body') {
      const [child] = bodyVal.nodes.splice(idx, 1);
      return child ? { tag: 'block', node: child } : null;
    }
    return null;
  }
  if (last[0] === 'm') {
    const multiVal = slotValueAt(rs, parentTokens);
    if (!multiVal || multiVal.tag !== 'multi') return null;
    const [item] = multiVal.items.splice(idx, 1);
    return item ?? null;
  }
  return null;
}

/** SlotValue → 等价可拖拽 BlockNode（被替换的旧值移回顶层，不丢内容）。 */
function slotValueToBlock(v: SlotValue): BlockNode | null {
  if (v.tag === 'block') return v.node;
  if (v.tag === 'lit') {
    if (v.lit.type === 'number') return b('num', v.lit.text);
    if (v.lit.type === 'bool') return b('bool', v.lit.text);
    return b('strlit', v.lit.text);
  }
  if (v.tag === 'raw') {
    const text = v.text.trim();
    if (text === 'true' || text === 'false') return b('bool', text);
    if (/^-?\d+(\.\d+)?$/.test(text)) return b('num', text);
    return b('name', text);
  }
  return null;
}

/** 供单测/自检使用的路径与树操作内部函数（不在 UI 中使用以外的入口）。 */
export const __internals = { parsePath, pathIsWithin, nodeAtPath, slotValueAt, detachAt };

/* ═══════════════════════ 7. 示例 ═══════════════════════ */

export interface ExampleDef {
  key: string;
  label: string;
  build: () => BlockNode[];
}

export const EXAMPLES: ExampleDef[] = [
  {
    key: 'greet',
    label: '问候与列表',
    build: () => [
      b('defun', 'greet', 'name', [
        b('str-join', b('strlit', ' '), b('strlit', '你好,'), b('name', 'name')),
      ]),
      b('def', 'friends', b('list', b('strlit', 'zio'), b('strlit', 'lisp'))),
      b('println', b('call', 'greet', b('strlit', '世界'))),
      b('println', b('map', b('fnref', 'greet'), b('name', 'friends'))),
      b('println', b('filter', b('fnref', 'even?'), b('range', b('num', '10')))),
    ],
  },
  {
    key: 'primes',
    label: '素数筛 loop/dotimes',
    build: () => {
      const primeDefun = b('defun', 'prime?', 'n', [
        b('loop', 'd 2', [
          b('cond', [
            b('clause', b('>', b('*', b('name', 'd'), b('name', 'd')), b('name', 'n')), [b('bool', 'true')]),
            b('clause', b('=', b('mod', b('name', 'n'), b('name', 'd')), b('num', '0')), [b('bool', 'false')]),
            b('clause', b('bool', 'true'), [b('recur', b('+', b('name', 'd'), b('num', '1')))]),
          ]),
        ]),
      ]);
      const whenBlock = b('when',
        b('and', b('>', b('name', 'i'), b('num', '1')), b('call', 'prime?', b('name', 'i'))),
        [b('println', b('name', 'i'), b('strlit', '是素数'))],
      );
      return [primeDefun, b('dotimes', 'i', b('num', '20'), [whenBlock])];
    },
  },
  {
    key: 'fib',
    label: '递归 fib',
    build: () => [
      b('defun', 'fib', 'n', [
        b('if',
          b('<', b('name', 'n'), b('num', '2')),
          b('name', 'n'),
          b('+',
            b('call', 'fib', b('-', b('name', 'n'), b('num', '1'))),
            b('call', 'fib', b('-', b('name', 'n'), b('num', '2'))),
          ),
        ),
      ]),
      b('println', b('map', b('fnref', 'fib'), b('range', b('num', '10')))),
    ],
  },
];

/* ═══════════════════════ 8. UI ═══════════════════════ */

interface DropTarget {
  mode: 'delete' | 'slot' | 'body' | 'multi' | 'row';
  /** slot/body/multi 的目标路径（row 模式无）。 */
  path?: string;
  /** body/multi/row 的插入下标。 */
  index?: number;
}

interface InserterCap {
  insert: (v: SlotValue) => boolean;
  /** 同容器内移动时用于下标修正。 */
  container: string;
  index: number;
  existing?: SlotValue | null;
}

interface DragState {
  source: 'palette' | 'move';
  op?: string;
  path?: string;
  ghost: HTMLElement;
  offsetX: number;
  offsetY: number;
  startX: number;
  startY: number;
  x: number;
  y: number;
  moved: boolean;
  raf: number;
}

const UNDO_LIMIT = 80;

export function mountBlocks(host: HTMLElement): void {
  const $ = <T extends HTMLElement>(sel: string): T => {
    const el = host.querySelector<T>(sel);
    if (!el) throw new Error(`blocks: missing ${sel}`);
    return el;
  };

  const paletteEl = $<HTMLElement>('.blk-palette');
  const litRow = $<HTMLElement>('.blk-lit-row');
  const paletteGroups = $<HTMLElement>('.blk-palette-groups');
  const rowsEl = $<HTMLElement>('.blk-rows');
  const workspaceEl = $<HTMLElement>('.blk-workspace');
  const codeHost = $<HTMLElement>('.blk-code-host');
  const codeHintBar = $<HTMLElement>('.blk-code-hint');
  const codeHintText = $<HTMLElement>('.blk-code-hint-text');
  const backfillBtn = $<HTMLButtonElement>('.blk-backfill');
  const revertBtn = $<HTMLButtonElement>('.blk-revert');
  const outEl = $<HTMLElement>('.blk-out');
  const runBtn = $<HTMLButtonElement>('.blk-run');
  const badgeEl = $<HTMLElement>('.blk-badge');
  const outClearBtn = $<HTMLButtonElement>('.blk-out-clear');
  const copyBtn = $<HTMLButtonElement>('.blk-copy');
  const openBtn = $<HTMLAnchorElement>('.blk-open');
  const undoBtn = $<HTMLButtonElement>('.blk-undo');
  const clearBtn = $<HTMLButtonElement>('.blk-clear');
  const examplesEl = $<HTMLElement>('.blk-examples');
  const countEl = $<HTMLElement>('.blk-count');

  let roots: BlockNode[] = [];
  let manualCode: string | undefined;
  let undoStack: string[] = [];
  let redoStack: string[] = [];
  let selectedRow: string | null = null;
  let saveTimer = 0;
  let syncGuard = false;
  let editor: { getValue(): string; setValue(v: string): void; view: { dom: HTMLElement } } | null = null;
  let sessionRun: ((src: string, timeout?: number) => Promise<{ ok: boolean; value?: string; error?: string; output: string; truncated?: boolean; reset: boolean }>) | null = null;
  let symbolNames: string[] = [];
  let parseFn: ((source: string, name: string) => string) | null = null;
  let parsePromise: Promise<void> | null = null;
  let drag: DragState | null = null;

  const base = document.querySelector('meta[name="zt-base"]')?.getAttribute('content')?.replace(/\/$/, '') ?? '';

  // 可折叠面板（details>summary）：summary 内的按钮/链接不应触发行折叠。
  for (const summary of host.querySelectorAll<HTMLSummaryElement>('.blk-panel > summary')) {
    summary.addEventListener('click', (ev) => {
      if ((ev.target as HTMLElement).closest('button, a, input, select')) ev.preventDefault();
    });
  }

  /* ── 持久化 / 撤销 ── */

  function scheduleSave() {
    window.clearTimeout(saveTimer);
    saveTimer = window.setTimeout(() => {
      try {
        localStorage.setItem(STORAGE_KEY, serializeState(roots, manualCode));
      } catch { /* 隐私模式等：忽略 */ }
    }, 250);
  }

  function pushUndo() {
    undoStack.push(serializeState(roots));
    if (undoStack.length > UNDO_LIMIT) undoStack.shift();
    redoStack = [];
    undoBtn.disabled = false;
  }

  function restore(text: string) {
    const state = deserializeState(text);
    if (!state) return;
    roots = state.roots;
    rerender();
    changed();
  }

  function undo() {
    const prev = undoStack.pop();
    if (!prev) return;
    redoStack.push(serializeState(roots));
    manualCode = undefined;
    restore(prev);
  }

  function redo() {
    const next = redoStack.pop();
    if (!next) return;
    undoStack.push(serializeState(roots));
    manualCode = undefined;
    restore(next);
  }

  /** 结构变化后：代码面板重生成 + 存盘。手动代码让位于积木（工作区是真源）。 */
  function changed() {
    manualCode = undefined;
    syncCode();
    scheduleSave();
  }

  /* ── 代码面板 ── */

  function syncCode() {
    if (!editor) return;
    syncGuard = true;
    editor.setValue(manualCode !== undefined ? manualCode : generateProgram(roots));
    syncGuard = false;
    updateHint();
  }

  function updateHint() {
    const manual = manualCode !== undefined;
    codeHintBar.hidden = !manual;
    if (manual) codeHintText.textContent = '代码已手动修改——积木与代码不一致；可回填为积木或还原生成代码。';
  }

  async function ensureEditor() {
    if (editor) return;
    const { createZioEditor } = await import('./zio-editor');
    editor = createZioEditor(codeHost, {
      value: generateProgram(roots),
      lineWrapping: true,
      minRows: 6,
      maxRows: 18,
      ariaLabel: '生成的 Zio 代码（可编辑；修改后可回填积木）',
      placeholder: '拖入积木后自动生成代码',
    });
    editor.view.dom.addEventListener('input', () => {
      if (syncGuard || !editor) return;
      manualCode = editor.getValue();
      updateHint();
      scheduleSave();
    });
  }

  async function ensureSession() {
    if (sessionRun) return;
    const session = await import('./zio-session');
    sessionRun = session.run;
    session.onSessionStatus((status) => {
      badgeEl.dataset.status = status;
      badgeEl.textContent = status === 'loading' ? '引擎加载中…' : status === 'running' ? '运行中…' : '共享会话空闲';
      runBtn.disabled = status !== 'idle';
    });
  }

  async function ensureParse() {
    if (parseFn || parsePromise) return parsePromise ?? undefined;
    parsePromise = (async () => {
      const { loadEngine } = await import('../lib/engine');
      const engine = await loadEngine();
      parseFn = (source: string, name: string) => engine.parse(source, name);
    })();
    return parsePromise;
  }

  /** 代码面板当前文本 → 块树。返回错误消息或 null。 */
  async function backfill(): Promise<string | null> {
    if (!editor) return '编辑器尚未就绪。';
    const source = editor.getValue();
    if (!source.trim()) return '代码为空。';
    try {
      await ensureParse();
      if (!parseFn) return '解析器尚未就绪。';
      let astJson: string;
      try {
        astJson = parseFn(source, 'blocks');
      } catch (err) {
        return `解析失败：${envelopeMessage(String(err))}`;
      }
      const ast = JSON.parse(astJson) as AstNode[];
      if (!Array.isArray(ast)) return '解析结果异常。';
      pushUndo();
      roots = astToBlocks(ast).map(freshIds);
      manualCode = undefined;
      rerender();
      changed();
      return null;
    } catch (err) {
      return `回填失败：${err instanceof Error ? err.message : String(err)}`;
    }
  }

  function envelopeMessage(text: string): string {
    const t = text.startsWith('Error: ') ? text.slice(7) : text;
    try {
      const env = JSON.parse(t) as { kind?: string; message?: string };
      if (env?.kind === 'zio-error' && typeof env.message === 'string') return env.message;
    } catch { /* 保留原文 */ }
    return t;
  }

  /* ── 运行 ── */

  async function doRun() {
    if (!editor) return;
    // 窄屏输出面板可能被折叠：运行时展开，保证结果可见
    const outPanel = outEl.closest('details');
    if (outPanel) (outPanel as HTMLDetailsElement).open = true;
    await ensureSession();
    if (!sessionRun) return;
    const source = editor.getValue().trim();
    outEl.textContent = '';
    outEl.removeAttribute('data-error');
    if (!source) {
      renderOut(['（工作区为空——先拖几块积木）'], false);
      return;
    }
    const result = await sessionRun(source, 10_000);
    const lines: string[] = [];
    if (result.output) lines.push(...result.output.replace(/\n$/, '').split('\n'));
    if (result.truncated) lines.push('[输出已截断]');
    if (result.ok) {
      if (result.value && result.value !== 'nil') lines.push(`=> ${result.value}`);
      else if (lines.length === 0) lines.push('=> nil');
      renderOut(lines, false);
    } else {
      lines.push(`Error: ${result.error ?? '未知错误'}`);
      renderOut(lines, true);
    }
  }

  function renderOut(lines: string[], isError: boolean) {
    outEl.textContent = '';
    for (const line of lines) {
      const div = document.createElement('div');
      div.textContent = line; // 不可信内容一律 textContent
      outEl.appendChild(div);
    }
    if (isError) outEl.dataset.error = '1';
  }

  /* ── 名字提示（datalist） ── */

  async function loadSymbolNames() {
    try {
      const res = await fetch(`${base}/data/symbols.json`);
      if (!res.ok) return;
      const data = (await res.json()) as { name?: string }[];
      if (Array.isArray(data)) symbolNames = data.map((s) => s.name ?? '').filter(Boolean);
    } catch { /* 提示词拉取失败可容忍 */ }
  }

  function definedNames(): string[] {
    const names: string[] = [];
    const walk = (n: BlockNode) => {
      if (n.op === 'defun' || n.op === 'def' || n.op === 'call' || n.op === 'name' || n.op === 'fnref') {
        const v = n.slots[0];
        if (v && v.tag === 'raw' && v.text.trim()) names.push(v.text.trim());
      }
      for (const v of n.slots) {
        if (v.tag === 'block') walk(v.node);
        else if (v.tag === 'body') v.nodes.forEach(walk);
        else if (v.tag === 'multi') v.items.forEach((it) => { if (it.tag === 'block') walk(it.node); });
      }
    };
    roots.forEach(walk);
    return [...new Set([...names, ...symbolNames])];
  }

  function makeDatalist(): HTMLDataListElement {
    const dl = document.createElement('datalist');
    dl.id = `blk-names-${newId()}`;
    for (const n of definedNames().slice(0, 400)) {
      const opt = document.createElement('option');
      opt.value = n;
      dl.appendChild(opt);
    }
    return dl;
  }

  /* ── 渲染 ── */

  function rerender() {
    const scrollTop = rowsEl.scrollTop;
    rowsEl.textContent = '';
    roots.forEach((root, i) => {
      rowsEl.appendChild(renderRow(root, i));
    });
    if (roots.length === 0) {
      const empty = document.createElement('div');
      empty.className = 'blk-empty';
      empty.textContent = '从左侧积木箱拖入或点击积木开始拼程序；右上示例可一键载入完整程序。';
      rowsEl.appendChild(empty);
    }
    rowsEl.scrollTop = scrollTop;
    countEl.textContent = `${roots.length} 块顶层 · ${countBlocks()} 块总计`;
    undoBtn.disabled = undoStack.length === 0;
  }

  function countBlocks(): number {
    let count = 0;
    const walkNode = (n: BlockNode) => {
      count += 1;
      for (const v of n.slots) {
        if (v.tag === 'block') walkNode(v.node);
        else if (v.tag === 'body') v.nodes.forEach(walkNode);
        else if (v.tag === 'multi') v.items.forEach((it) => { if (it.tag === 'block') walkNode(it.node); });
      }
    };
    roots.forEach(walkNode);
    return count;
  }

  function renderRow(root: BlockNode, index: number): HTMLElement {
    const row = document.createElement('div');
    row.className = 'blk-row';
    row.dataset.rowPath = `r${index}`;
    if (selectedRow === `r${index}`) row.dataset.selected = '1';
    row.appendChild(renderBlock(root, `r${index}`));
    return row;
  }

  function renderBlock(node: BlockNode, path: string): HTMLElement {
    const def = OP_DEFS[node.op] ?? { label: node.op, cat: 'data' as CatKey, slots: [] as SlotSpec[] };
    const el = document.createElement('div');
    el.className = `blk blk-c-${def.cat}`;
    el.dataset.blockPath = path;
    if (!isBlockComplete(node)) el.dataset.incomplete = '1';

    const head = document.createElement('div');
    head.className = 'blk-head';
    const grip = document.createElement('span');
    grip.className = 'blk-grip';
    grip.textContent = '⋮⋮';
    grip.setAttribute('aria-hidden', 'true');
    grip.dataset.grip = path;
    grip.title = '拖拽移动此积木';
    const label = document.createElement('span');
    label.className = 'blk-label';
    label.textContent = def.label;
    const del = document.createElement('button');
    del.type = 'button';
    del.className = 'blk-del';
    del.textContent = '×';
    del.title = '删除此积木';
    del.setAttribute('aria-label', `删除积木：${def.label}`);
    del.addEventListener('click', (ev) => {
      ev.stopPropagation();
      pushUndo();
      detachAt(roots, parsePath(path));
      selectedRow = null;
      rerender();
      changed();
    });
    head.append(grip, label, del);
    head.addEventListener('click', () => selectRow(path));
    el.appendChild(head);

    const slotsEl = document.createElement('div');
    slotsEl.className = 'blk-slots';
    def.slots.forEach((spec, si) => {
      // 兼容：槽位值与规格不符时（回填历史/旧数据）就地矫正
      if (node.slots[si] === undefined) node.slots[si] = { ...EMPTY };
      if (spec.kind === 'body' && node.slots[si].tag !== 'body') {
        const v = node.slots[si];
        node.slots[si] = { tag: 'body', nodes: v.tag === 'block' ? [v.node] : [] };
      }
      if (spec.kind === 'multi' && node.slots[si].tag !== 'multi') {
        const v = node.slots[si];
        node.slots[si] = { tag: 'multi', items: v.tag === 'block' ? [v] : v.tag === 'empty' ? [] : [v] };
      }

      const wrap = document.createElement('span');
      wrap.className = 'blk-slot-wrap';
      const name = document.createElement('span');
      name.className = 'blk-slotname';
      name.textContent = spec.name;
      wrap.appendChild(name);
      const slotPath = `${path}.s${si}`;
      if (spec.kind === 'body') {
        wrap.appendChild(renderBodySlot(node.slots[si] as Extract<SlotValue, { tag: 'body' }>, spec, slotPath));
      } else if (spec.kind === 'multi') {
        wrap.appendChild(renderMultiSlot(node.slots[si] as Extract<SlotValue, { tag: 'multi' }>, spec, slotPath));
      } else {
        const set = (nv: SlotValue) => {
          node.slots[si] = nv;
          changed();
        };
        wrap.appendChild(renderValueSlot(node.slots[si], spec, slotPath, set));
      }
      slotsEl.appendChild(wrap);
    });
    el.appendChild(slotsEl);
    return el;
  }

  function selectRow(path: string) {
    selectedRow = selectedRow === path ? null : path;
    rowsEl.querySelectorAll('[data-selected]').forEach((el) => { (el as HTMLElement).removeAttribute('data-selected'); });
    if (selectedRow) {
      const row = rowsEl.querySelector(`[data-row-path="${CSS.escape(selectedRow)}"]`);
      if (row) row.setAttribute('data-selected', '1');
    }
  }

  /** expr/bool/fn/text/enum 槽。 */
  function renderValueSlot(v: SlotValue, spec: SlotSpec, path: string, set: (nv: SlotValue) => void): HTMLElement {
    const slot = document.createElement('span');
    slot.className = `slot slot-${spec.kind}`;
    slot.dataset.slotPath = path;
    slot.dataset.slotKind = spec.kind;

    if (v.tag === 'block') {
      slot.appendChild(renderBlock(v.node, path));
      return slot;
    }
    if (v.tag === 'lit') {
      slot.appendChild(renderLitChip(v.lit, set));
      return slot;
    }
    if (v.tag === 'raw') {
      slot.appendChild(renderTextInput(v.text, set, spec.kind === 'enum', spec.choices, spec.ph));
      return slot;
    }
    if (spec.kind === 'enum') {
      slot.appendChild(renderTextInput('', set, true, spec.choices, spec.ph));
      return slot;
    }
    // 空槽：「?」占位 + 点击快速输入
    slot.classList.add('slot-empty');
    const ph = document.createElement('button');
    ph.type = 'button';
    ph.className = 'slot-ph';
    ph.textContent = '?';
    ph.title = '空槽：点击快速输入，或拖入积木';
    ph.setAttribute('aria-label', `空槽 ${spec.name}：点击输入，或把积木拖到这里`);
    ph.addEventListener('click', () => openQuickInput(slot, spec, set));
    slot.appendChild(ph);
    return slot;
  }

  function renderLitChip(litv: LitValue, set: (nv: SlotValue) => void): HTMLElement {
    const chip = document.createElement('span');
    chip.className = `slot-lit slot-lit-${litv.type}`;
    const input = document.createElement('input');
    input.type = 'text';
    input.value = litv.text;
    input.inputMode = litv.type === 'number' ? 'decimal' : 'text';
    input.setAttribute('aria-label', `字面量（${litv.type === 'number' ? '数字' : litv.type === 'bool' ? '真伪' : '字符串'}）`);
    input.addEventListener('input', () => {
      set({ tag: 'lit', lit: { type: litv.type, text: input.value } });
    });
    chip.appendChild(input);
    return chip;
  }

  function renderTextInput(text: string, set: (nv: SlotValue) => void, isEnum: boolean, choices: string[] | undefined, ph?: string): HTMLElement {
    const chip = document.createElement('span');
    chip.className = 'slot-raw';
    if (isEnum && choices) {
      const select = document.createElement('select');
      select.setAttribute('aria-label', '枚举槽');
      for (const c of choices) {
        const opt = document.createElement('option');
        opt.value = c;
        opt.textContent = c;
        if (c === text) opt.selected = true;
        select.appendChild(opt);
      }
      select.addEventListener('change', () => set({ tag: 'raw', text: select.value }));
      chip.appendChild(select);
      return chip;
    }
    const input = document.createElement('input');
    input.type = 'text';
    input.value = text;
    if (ph) input.placeholder = ph;
    input.setAttribute('aria-label', '文本槽');
    const dl = makeDatalist();
    input.setAttribute('list', dl.id);
    chip.appendChild(input);
    chip.appendChild(dl);
    input.addEventListener('input', () => set({ tag: 'raw', text: input.value }));
    return chip;
  }

  function openQuickInput(slotEl: HTMLElement, spec: SlotSpec, set: (nv: SlotValue) => void) {
    slotEl.textContent = '';
    slotEl.classList.remove('slot-empty');
    const input = document.createElement('input');
    input.type = 'text';
    input.className = 'slot-quick';
    input.placeholder = spec.kind === 'text' ? (spec.ph ?? '输入文本，回车确认') : '数字/true/false/文本，回车确认';
    input.setAttribute('aria-label', `快速输入 ${spec.name}`);
    slotEl.appendChild(input);
    input.focus();
    const commit = () => {
      const rawValue = input.value.trim();
      if (rawValue !== '') {
        pushUndo();
        set(spec.kind === 'text' ? { tag: 'raw', text: rawValue } : quickValue(rawValue));
        rerender();
      } else {
        rerender();
      }
    };
    input.addEventListener('keydown', (ev) => {
      if (ev.key === 'Enter') {
        ev.preventDefault();
        commit();
      } else if (ev.key === 'Escape') {
        ev.preventDefault();
        rerender();
      }
      ev.stopPropagation();
    });
    input.addEventListener('blur', () => {
      if (slotEl.querySelector('.slot-quick')) rerender();
    });
  }

  function quickValue(raw: string): SlotValue {
    if (/^-?\d+(\.\d+)?$/.test(raw)) return { tag: 'lit', lit: { type: 'number', text: raw } };
    if (raw === 'true' || raw === 'false') return { tag: 'lit', lit: { type: 'bool', text: raw } };
    return { tag: 'lit', lit: { type: 'string', text: raw } };
  }

  function renderBodySlot(bodyVal: Extract<SlotValue, { tag: 'body' }>, spec: SlotSpec, path: string): HTMLElement {
    const container = document.createElement('div');
    container.className = 'blk-body';
    container.dataset.bodyPath = path;

    const bar = document.createElement('div');
    bar.className = 'blk-body-bar';
    const toggle = document.createElement('button');
    toggle.type = 'button';
    toggle.className = 'blk-body-toggle';
    toggle.textContent = bodyVal.collapsed ? '▸' : '▾';
    toggle.setAttribute('aria-label', bodyVal.collapsed ? '展开语句区' : '折叠语句区');
    toggle.setAttribute('aria-expanded', String(!bodyVal.collapsed));
    toggle.addEventListener('click', () => {
      pushUndo();
      bodyVal.collapsed = !bodyVal.collapsed;
      rerender();
      scheduleSave();
    });
    const blabel = document.createElement('span');
    blabel.className = 'blk-body-label';
    blabel.textContent = `${spec.name} · ${bodyVal.nodes.length}`;
    bar.append(toggle, blabel);
    container.appendChild(bar);

    if (!bodyVal.collapsed) {
      const zone = document.createElement('div');
      zone.className = 'blk-body-zone';
      bodyVal.nodes.forEach((child, bi) => {
        const item = document.createElement('div');
        item.className = 'blk-body-item';
        item.dataset.bodyIndex = String(bi);
        item.appendChild(renderBlock(child, `${path}.b${bi}`));
        zone.appendChild(item);
      });
      if (bodyVal.nodes.length === 0) {
        const emptyBody = document.createElement('div');
        emptyBody.className = 'blk-body-empty';
        emptyBody.textContent = '拖入语句块（体为空则整体未完成）';
        zone.appendChild(emptyBody);
      }
      container.appendChild(zone);
    }
    return container;
  }

  function renderMultiSlot(multi: Extract<SlotValue, { tag: 'multi' }>, spec: SlotSpec, path: string): HTMLElement {
    const container = document.createElement('span');
    container.className = 'slot-multi';
    container.dataset.multiPath = path;
    multi.items.forEach((item, mi) => {
      const itemEl = document.createElement('span');
      itemEl.className = 'slot-multi-item';
      itemEl.dataset.slotPath = `${path}.m${mi}`;
      itemEl.dataset.slotKind = 'expr';
      itemEl.dataset.multiItem = '1';
      itemEl.dataset.multiParent = path;
      itemEl.dataset.multiIndex = String(mi);
      const set = (nv: SlotValue) => {
        multi.items[mi] = nv;
        changed();
      };
      itemEl.appendChild(renderValueSlot(item, { name: '', kind: 'expr' }, `${path}.m${mi}`, set));
      // multi 项的值槽自身也要带 multi 标记：否则拖到项内空槽/文本区时
      // resolveDrop 会把它当成普通 expr 槽（nodeAtPath 无法解析 m 段）而丢失吸附。
      const innerSlot = itemEl.querySelector<HTMLElement>(':scope > .slot');
      if (innerSlot) {
        innerSlot.dataset.multiItem = '1';
        innerSlot.dataset.multiParent = path;
        innerSlot.dataset.multiIndex = String(mi);
      }
      const rm = document.createElement('button');
      rm.type = 'button';
      rm.className = 'slot-multi-rm';
      rm.textContent = '×';
      rm.title = '移除此项';
      rm.setAttribute('aria-label', `移除第 ${mi + 1} 项`);
      rm.addEventListener('click', (ev) => {
        ev.stopPropagation();
        pushUndo();
        multi.items.splice(mi, 1);
        rerender();
        changed();
      });
      itemEl.appendChild(rm);
      container.appendChild(itemEl);
    });
    const add = document.createElement('button');
    add.type = 'button';
    add.className = 'slot-multi-add';
    add.textContent = '+';
    add.title = '追加一个空项';
    add.setAttribute('aria-label', `追加空项到 ${spec.name}`);
    add.addEventListener('click', (ev) => {
      ev.stopPropagation();
      pushUndo();
      multi.items.push({ ...EMPTY });
      rerender();
      changed();
    });
    container.appendChild(add);
    return container;
  }

  /* ── palette ── */

  function buildPalette() {
    for (const op of LITERAL_OPS) {
      const def = OP_DEFS[op];
      if (def) litRow.appendChild(makeChip(def));
    }
    for (const cat of CATEGORY_DEFS) {
      const details = document.createElement('details');
      details.className = 'blk-cat';
      details.open = cat.key === 'def' || cat.key === 'ctrl';
      const summary = document.createElement('summary');
      summary.textContent = cat.label;
      const chips = document.createElement('div');
      chips.className = 'blk-chips';
      for (const def of Object.values(OP_DEFS)) {
        if (def.cat === cat.key) chips.appendChild(makeChip(def));
      }
      details.append(summary, chips);
      paletteGroups.appendChild(details);
    }
  }

  function makeChip(def: OpDef): HTMLElement {
    const chip = document.createElement('button');
    chip.type = 'button';
    chip.className = `blk-chip blk-c-${def.cat}`;
    chip.dataset.op = def.op;
    chip.textContent = def.label;
    chip.title = `${def.label}：点击添加到工作区，或拖入积木槽`;
    chip.setAttribute('aria-label', `添加积木：${def.label}`);
    chip.addEventListener('pointerdown', (ev) => {
      chip.dataset.pointerDownAt = String(Date.now());
      startDrag(ev, { source: 'palette', op: def.op, anchorEl: chip });
    });
    // 键盘激活（Enter/Space）：detail === 0，指针路径已由 pointerup 处理；
    // 拖拽结束后浏览器合成的 click（detail 可能为 0）用 pointerDownAt 时间戳挡掉。
    chip.addEventListener('click', (ev) => {
      if (ev.detail !== 0) return;
      const downAt = Number(chip.dataset.pointerDownAt ?? 0);
      if (Date.now() - downAt < 800) return;
      appendFromPalette(def.op);
    });
    return chip;
  }

  function createFromOp(op: string): BlockNode {
    const def = OP_DEFS[op];
    const slots: SlotValue[] = def.slots.map((spec) => {
      if (spec.kind === 'body') return { tag: 'body', nodes: [] };
      if (spec.kind === 'multi') return { tag: 'multi', items: spec.min && spec.min > 0 ? Array.from({ length: spec.min }, () => ({ ...EMPTY })) : [] };
      if (spec.kind === 'enum') return { tag: 'raw', text: spec.choices?.[0] ?? 'true' };
      return { ...EMPTY };
    });
    return { id: newId(), op, slots };
  }

  /** palette 点击：插入到选中行之后（「光标处」），否则追加到末尾。 */
  function appendFromPalette(op: string) {
    pushUndo();
    const node = createFromOp(op);
    let index = roots.length;
    if (selectedRow) {
      const m = /^r(\d+)$/.exec(selectedRow);
      if (m) index = Math.min(Number(m[1]) + 1, roots.length);
    }
    roots.splice(index, 0, node);
    selectedRow = null;
    rerender();
    changed();
  }

  /* ── 拖拽（pointer events + 命中检测） ── */

  // DEBUG-PROBE (temporary): record pointer event stream for drag debugging.
  (window as unknown as { __blkEvents: string[] }).__blkEvents = [];
  const probe = (e: Event) => {
    const arr = (window as unknown as { __blkEvents: string[] }).__blkEvents;
    if (arr.length < 400) arr.push(`${e.type}@${Math.round((e as PointerEvent).clientX)},${Math.round((e as PointerEvent).clientY)}`);
  };
  for (const t of ['pointerdown', 'pointermove', 'pointerup', 'pointercancel', 'mousemove', 'mouseup', 'mousedown', 'dragstart', 'click'] as const) {
    window.addEventListener(t, probe, true);
  }

  // 拖拽落点验证说明：浏览器自动化（IAB cua.drag）只派发 move 事件（无
  // press/release），pointer 拖拽无法端到端自动化；落点/摘除逻辑由纯函数
  // __internals 单测覆盖（见 blocks-gen-test），交互路径为标准 pointer 序列。

  function startDrag(ev: PointerEvent, opts: { source: 'palette' | 'move'; op?: string; path?: string; anchorEl: HTMLElement }) {
    if (drag) return;
    if (ev.pointerType === 'mouse' && ev.button !== 0) return;
    const target = ev.target as HTMLElement;
    if (target.closest('input, select, textarea, button:not(.blk-chip):not([data-grip])')) {
      if (opts.source === 'palette') return;
      if (!target.closest('[data-grip]')) return;
    }
    ev.preventDefault();

    const rect = opts.anchorEl.getBoundingClientRect();
    const g = document.createElement('div');
    g.className = 'blk-ghost';
    if (opts.source === 'palette') {
      const chip = document.createElement('span');
      chip.className = `blk-chip blk-c-${OP_DEFS[opts.op!]?.cat ?? 'data'}`;
      chip.textContent = OP_DEFS[opts.op!]?.label ?? opts.op!;
      g.appendChild(chip);
    } else {
      g.appendChild(opts.anchorEl.cloneNode(true) as HTMLElement);
    }
    document.body.appendChild(g);

    drag = {
      source: opts.source,
      op: opts.op,
      path: opts.path,
      ghost: g,
      offsetX: ev.clientX - rect.left,
      offsetY: ev.clientY - rect.top,
      startX: ev.clientX,
      startY: ev.clientY,
      x: ev.clientX,
      y: ev.clientY,
      moved: false,
      raf: 0,
    };
    positionGhost();
    document.body.classList.add('blk-dragging');
    window.addEventListener('pointermove', onDragMove);
    window.addEventListener('pointerup', onDragEnd, { once: true });
    window.addEventListener('pointercancel', onDragCancel, { once: true });
  }

  function positionGhost() {
    if (!drag) return;
    drag.ghost.style.transform = `translate(${drag.x - drag.offsetX}px, ${drag.y - drag.offsetY}px)`;
  }

  function onDragMove(ev: PointerEvent) {
    if (!drag) return;
    drag.x = ev.clientX;
    drag.y = ev.clientY;
    if (!drag.moved && Math.hypot(drag.x - drag.startX, drag.y - drag.startY) > 5) drag.moved = true;
    positionGhost();
    if (drag.raf) return;
    drag.raf = requestAnimationFrame(() => {
      if (!drag) return;
      drag.raf = 0;
      highlightPending(resolveDrop(drag.x, drag.y));
    });
  }

  /** 命中检测：palette=删除；槽=替换；multi 项=按下标插入；body/行=按中点插入。 */
  function resolveDrop(x: number, y: number): DropTarget | null {
    const el = document.elementFromPoint(x, y);
    if (!el) return null;
    if (el.closest('.blk-palette')) return { mode: 'delete' };
    const slotEl = el.closest<HTMLElement>('[data-slot-path]');
    if (slotEl) {
      if (slotEl.dataset.multiItem === '1') {
        return { mode: 'multi', path: slotEl.dataset.multiParent, index: Number(slotEl.dataset.multiIndex) };
      }
      return { mode: 'slot', path: slotEl.dataset.slotPath };
    }
    const multiEl = el.closest<HTMLElement>('[data-multi-path]');
    if (multiEl) return { mode: 'multi', path: multiEl.dataset.multiPath, index: undefined };
    const bodyEl = el.closest<HTMLElement>('[data-body-path]');
    if (bodyEl) {
      const zone = bodyEl.querySelector('.blk-body-zone') ?? bodyEl;
      const index = insertionIndexIn(Array.from(zone.querySelectorAll(':scope > .blk-body-item')), y, (item) => item.getBoundingClientRect());
      return { mode: 'body', path: bodyEl.dataset.bodyPath, index };
    }
    if (el.closest('[data-row-path]') || el.closest('.blk-workspace')) {
      const index = insertionIndexIn(Array.from(rowsEl.querySelectorAll(':scope > .blk-row')), y, (row) => row.getBoundingClientRect());
      return { mode: 'row', index };
    }
    return null;
  }

  /** 按指针 y 与子元素中点求插入下标（上半 → 之前，下半 → 之后）。 */
  function insertionIndexIn(children: Element[], y: number, rectOf: (el: Element) => DOMRect): number {
    for (let i = 0; i < children.length; i += 1) {
      const r = rectOf(children[i]);
      if (y < r.top + r.height / 2) return i;
    }
    return children.length;
  }

  function highlightPending(target: DropTarget | null) {
    document.querySelectorAll('.drop-ok, .drop-del').forEach((el) => {
      el.classList.remove('drop-ok', 'drop-del');
      (el as HTMLElement).removeAttribute('data-drop-index');
    });
    if (!target) return;
    if (target.mode === 'delete') {
      paletteEl.classList.add('drop-del');
      return;
    }
    let el: Element | null = null;
    if (target.mode === 'slot' && target.path) el = document.querySelector(`[data-slot-path="${CSS.escape(target.path)}"]`);
    else if (target.mode === 'body' && target.path) el = document.querySelector(`[data-body-path="${CSS.escape(target.path)}"]`);
    else if (target.mode === 'multi' && target.path) el = document.querySelector(`[data-multi-path="${CSS.escape(target.path)}"]`);
    else if (target.mode === 'row') el = rowsEl;
    if (el) {
      el.classList.add('drop-ok');
      el.setAttribute('data-drop-index', String(target.index ?? -1));
    }
  }

  function onDragEnd(ev: PointerEvent) {
    const state = drag;
    cleanupDrag();
    if (!state) return;
    if (!state.moved) {
      // palette 轻点 = 添加到工作区；工作区轻点 = 忽略（块选择由 head click 处理）
      if (state.source === 'palette') appendFromPalette(state.op!);
      return;
    }
    // 用最后一次 pointermove 的位置解析落点：某些合成输入（自动化/触控）
    // 的 pointerup 坐标不可靠，而 move 序列的终点即用户意图位置。
    executeDrop(state, resolveDrop(state.x, state.y));
    void ev;
  }

  function onDragCancel() {
    cleanupDrag();
  }

  function cleanupDrag() {
    if (!drag) return;
    if (drag.raf) cancelAnimationFrame(drag.raf);
    drag.ghost.remove();
    drag = null;
    document.body.classList.remove('blk-dragging');
    window.removeEventListener('pointermove', onDragMove);
    highlightPending(null);
  }

  /** 在摘除源块之前捕获目标位置的插入器（对象引用不受后续 splice 影响）。 */
  function captureInserter(target: DropTarget): InserterCap | null {
    if (target.mode === 'slot' && target.path) {
      const tokens = parsePath(target.path);
      const parent = nodeAtPath(roots, tokens.slice(0, -1));
      if (!parent) return null;
      const idx = Number(tokens[tokens.length - 1].slice(1));
      if (idx >= parent.slots.length) return null;
      return {
        insert: (v) => {
          parent.slots[idx] = v;
          return true;
        },
        container: tokens.slice(0, -1).join('.') || 'roots',
        index: idx,
        existing: parent.slots[idx],
      };
    }
    if (target.mode === 'body' && target.path) {
      const bodyVal = slotValueAt(roots, parsePath(target.path));
      if (!bodyVal || bodyVal.tag !== 'body') return null;
      const idx = target.index ?? bodyVal.nodes.length;
      return {
        insert: (v) => {
          if (v.tag !== 'block') return false;
          bodyVal.nodes.splice(Math.min(idx, bodyVal.nodes.length), 0, v.node);
          bodyVal.collapsed = false;
          return true;
        },
        container: target.path,
        index: idx,
      };
    }
    if (target.mode === 'multi' && target.path) {
      const multiVal = slotValueAt(roots, parsePath(target.path));
      if (!multiVal || multiVal.tag !== 'multi') return null;
      const idx = Math.min(target.index ?? multiVal.items.length, multiVal.items.length);
      return {
        insert: (v) => {
          multiVal.items.splice(idx, 0, v);
          return true;
        },
        container: target.path,
        index: idx,
      };
    }
    if (target.mode === 'row') {
      const idx = target.index ?? roots.length;
      return {
        insert: (v) => {
          if (v.tag !== 'block') return false;
          roots.splice(Math.min(idx, roots.length), 0, v.node);
          return true;
        },
        container: 'roots',
        index: idx,
      };
    }
    return null;
  }

  function executeDrop(state: DragState, target: DropTarget | null) {
    if (!target || target.mode === 'delete') {
      if (target && target.mode === 'delete' && state.source === 'move' && state.path) {
        pushUndo();
        detachAt(roots, parsePath(state.path));
        selectedRow = null;
        rerender();
        changed();
        return;
      }
      if (state.source === 'palette') appendFromPalette(state.op!); // 无命中/拖回箱外的轻点
      return;
    }
    const cap = captureInserter(target);
    if (!cap) {
      if (state.source === 'palette') appendFromPalette(state.op!);
      return;
    }
    let value: SlotValue;
    if (state.source === 'palette') {
      value = { tag: 'block', node: createFromOp(state.op!) };
      pushUndo();
    } else {
      if (!state.path) return;
      if (target.path && pathIsWithin(target.path, state.path)) return; // 不能拖进自己的子树
      pushUndo();
      const removed = detachAt(roots, parsePath(state.path));
      if (!removed || removed.tag !== 'block') {
        rerender();
        changed();
        return;
      }
      value = removed;
      // 同容器内向下移动：摘除后目标下标左移一位
      const srcTokens = parsePath(state.path);
      const srcParent = srcTokens.length === 1 ? 'roots' : srcTokens.slice(0, -1).join('.');
      const srcIndex = Number(srcTokens[srcTokens.length - 1].slice(1));
      if (srcParent === cap.container && srcIndex < cap.index) cap.index -= 1;
    }
    // 被替换的旧块移回顶层，不丢内容
    if (target.mode === 'slot' && cap.existing && cap.existing.tag === 'block') {
      roots.push(cap.existing.node);
    }
    if (!cap.insert(value) && state.source === 'move' && value.tag === 'block') {
      roots.push(value.node); // 插入失败兜底：放回顶层
    }
    selectedRow = null;
    rerender();
    changed();
  }

  /* ── 工作区拖拽绑定（事件委托到 grip） ── */

  rowsEl.addEventListener('pointerdown', (ev) => {
    const grip = (ev.target as HTMLElement).closest<HTMLElement>('[data-grip]');
    if (!grip) return;
    const blockEl = grip.closest<HTMLElement>('.blk');
    if (!blockEl) return;
    startDrag(ev, { source: 'move', path: blockEl.dataset.blockPath!, anchorEl: blockEl });
    ev.stopPropagation();
  });

  /* ── 键盘：撤销 / 重做（输入框与 CodeMirror 除外） ── */

  document.addEventListener('keydown', (ev) => {
    const mod = ev.metaKey || ev.ctrlKey;
    if (!mod) return;
    const t = ev.target as HTMLElement | null;
    if (t && t.closest('input, textarea, select, .cm-editor')) return;
    if (ev.key.toLowerCase() === 'z' && !ev.shiftKey) {
      ev.preventDefault();
      undo();
    } else if ((ev.key.toLowerCase() === 'z' && ev.shiftKey) || ev.key.toLowerCase() === 'y') {
      ev.preventDefault();
      redo();
    }
  });

  /* ── 顶层控件 ── */

  runBtn.addEventListener('click', () => { void doRun(); });
  outClearBtn.addEventListener('click', () => {
    outEl.textContent = '';
    outEl.removeAttribute('data-error');
  });
  copyBtn.addEventListener('click', async () => {
    if (!editor) return;
    const text = editor.getValue();
    try {
      await navigator.clipboard.writeText(text);
      copyBtn.textContent = '已复制';
    } catch {
      copyBtn.textContent = '复制失败';
    }
    window.setTimeout(() => { copyBtn.textContent = '复制'; }, 1200);
  });
  openBtn.addEventListener('click', (ev) => {
    ev.preventDefault();
    if (!editor) return;
    const href = `${base}/playground/?code=${encodeURIComponent(editor.getValue())}`;
    window.open(href, '_blank', 'noopener');
  });
  backfillBtn.addEventListener('click', () => {
    void backfill().then((err) => {
      codeHintBar.hidden = false;
      codeHintText.textContent = err ?? '已回填为积木。';
      if (!err) window.setTimeout(updateHint, 1800);
    });
  });
  revertBtn.addEventListener('click', () => {
    manualCode = undefined;
    syncCode();
    scheduleSave();
  });
  undoBtn.addEventListener('click', () => undo());
  clearBtn.addEventListener('click', () => {
    pushUndo();
    roots = [];
    selectedRow = null;
    rerender();
    changed();
  });

  for (const ex of EXAMPLES) {
    const btn = document.createElement('button');
    btn.type = 'button';
    btn.className = 'blk-example-btn';
    btn.textContent = ex.label;
    btn.title = `载入示例：${ex.label}`;
    btn.addEventListener('click', () => {
      pushUndo();
      roots = ex.build().map(freshIds);
      selectedRow = null;
      manualCode = undefined;
      rerender();
      changed();
    });
    examplesEl.appendChild(btn);
  }

  /* ── 启动 ── */

  buildPalette();
  try {
    const saved = localStorage.getItem(STORAGE_KEY);
    if (saved) {
      const state = deserializeState(saved);
      if (state) {
        roots = state.roots;
        manualCode = state.manualCode;
      }
    }
  } catch { /* 忽略 */ }
  rerender();
  void ensureEditor().then(() => syncCode());
  void ensureSession();
  void loadSymbolNames();
}

// 页面自动装配：/blocks/ 的 <div id="blocks-app"> 出现即挂载。
if (typeof document !== 'undefined') {
  const boot = () => {
    const host = document.getElementById('blocks-app');
    if (host) mountBlocks(host);
  };
  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', boot, { once: true });
  } else {
    boot();
  }
}
