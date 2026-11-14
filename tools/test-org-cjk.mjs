// CJK-adjacency test for the org conversion + rendering pipeline.
//
// The known uniorg pitfall: inline markup (=..=, ~..~, *..*, /..=) whose
// markers sit next to CJK ideographs or full-width punctuation does not
// parse (uniorg's emphasisRegexpComponents pre/post sets do not contain
// those characters) and the raw markers leak into the rendered HTML.
//
// The fix under test, end to end:
//   1. md2org's serializer inserts U+200B zero-width spaces wherever a
//      markup marker would otherwise border a non-border character (CJK,
//      full-width punctuation, stray markup chars). uniorg-parse explicitly
//      supports this — its default components include \u200b precisely so
//      ZWSP can act as a markup border.
//   2. org-render.mjs renders the marked-up org; markers are consumed into
//      real tags, so the output HTML must not contain literal `=`, `~` or
//      `**` adjacent to CJK outside <pre>/<code>.
//
// The fixture is serialized by the real converter (md2org exports its
// serializer), then rendered by the real pipeline.
//
// Run from anywhere:  bun tools/test-org-cjk.mjs

import { renderOrg } from '../apps/site/src/lib/org-render.mjs';
import { parseMd, serializeBlocks } from '../apps/site/scripts/md2org.mjs';

let failures = 0;
function check(name, fn) {
  try {
    fn();
    console.log(`PASS ${name}`);
  } catch (error) {
    failures++;
    console.error(`FAIL ${name}: ${error.message}`);
  }
}
function assert(condition, message) {
  if (!condition) throw new Error(message);
}

// Characters whose presence next to an inline marker breaks uniorg parsing.
const CJK_BOUND = '[\\u2e80-\\u9fff\\uf900-\\ufaff\\ufe30-\\ufe4f\\uff00-\\uffef]';
const ZWSP = '\u200b';

// Markdown fixture that deliberately puts every marker type against CJK and
// full-width punctuation with NO intervening whitespace, plus spans adjacent
// to spans and spans inside spans — the positions the ZWSP pass must cover.
const FIXTURE_MD = [
  '中文**加粗**紧邻`求值`内容`字面`，全角（*括号*）与（`括号代码`）混排，',
  '嵌套 **加粗含`代码`继续**，行尾斜体*斜体*。',
  '',
  '## 标题含`代码`与**粗体**邻接',
  '',
  '- 列表项：中文*加粗*紧邻与`代码`中文',
  '- 相邻 span：**粗**`码`后',
  '',
  '| 表格 | 邻接 |',
  '| --- | --- |',
  '| 中文`代码`紧邻 | （*加粗*） |',
  '',
  '> 引用块里：中文*加粗*邻接与`码`中文。',
  '',
].join('\n');

// Convert the fixture md → org exactly like the corpus migration does.
const tree = parseMd(FIXTURE_MD);
const ctx = { srcOld: '/tmp/cjk-test/fixture.md', srcNewDir: '/tmp/cjk-test', indent: '', seenH1: true };
const org = ['#+TITLE: CJK 边界测试', '#+DESCRIPTION: 内联标记紧邻中文。', '#+ORDER: 0', '', ...serializeBlocks(tree.children, ctx)].join('\n');

check('converter inserts ZWSP at CJK marker boundaries', () => {
  assert(org.includes(ZWSP), 'converted org contains no zero-width space at all');
  assert(org.includes(`中文${ZWSP}*加粗*${ZWSP}紧邻`), `intraword bold: ${JSON.stringify(org.match(/中文.{0,3}加粗.{0,3}紧邻/)?.[0])}`);
  assert(org.includes('`求值`'.replace(/`/g, '=')), 'code serialized with = delimiters');
  assert(org.includes(`紧邻${ZWSP}=求值=${ZWSP}内容`), `code CJK borders: ${JSON.stringify(org.match(/紧邻.{0,3}求值.{0,3}内容/)?.[0])}`);
  assert(org.includes(`（${ZWSP}/括号/${ZWSP}）`), `full-width parens around italic: ${JSON.stringify(org.match(/（.{0,3}括号.{0,3}）/)?.[0])}`);
  assert(org.includes(`（${ZWSP}=括号代码=${ZWSP}）`), `full-width parens around code: ${JSON.stringify(org.match(/（.{0,5}括号代码.{0,3}）/)?.[0])}`);
  assert(org.includes(`*粗*${ZWSP}=码=${ZWSP}后`), `adjacent spans: ${JSON.stringify(org.match(/粗.{0,3}码.{0,3}后/)?.[0])}`);
});

check('span content edges carry no ZWSP (border rule would break)', () => {
  // A ZWSP as first/last char of a span's content makes uniorg reject the
  // span (content must start/end with a non-border char). Heading prefixes
  // are stripped first so heading asterisks are not mistaken for bold.
  const lines = org.split('\n').map((l) => l.replace(/^\*+ /, ''));
  const spans = lines.flatMap((l) => [...l.matchAll(/=([^=\n]*)=/g), ...l.matchAll(/\*([^*\n]+)\*/g)]);
  assert(spans.length >= 8, `fixture produced too few spans to test: ${spans.length}`);
  for (const m of spans) {
    assert(!m[1].startsWith(ZWSP) && !m[1].endsWith(ZWSP), `ZWSP at span content edge: ${JSON.stringify(m[0])}`);
  }
});

const filePath = '/tmp/cjk-test/fixture.org';
const { html } = renderOrg(org, { filePath });

function outsidePre(html) {
  return html.replace(/<(pre|code)[\s\S]*?<\/\1>/g, '');
}

check('rendered HTML: markup parses into real tags', () => {
  assert(outsidePre(html).includes('<strong>加粗</strong>'), `strong: ${outsidePre(html).match(/<strong>[^<]*<\/strong>/)?.[0] ?? 'missing'}`);
  assert(outsidePre(html).includes('<em>括号</em>'), 'em inside full-width parens parses');
  assert(/<code class="inline-(?:code|verbatim)">求值<\/code>/.test(html), 'CJK code content parses, content has no ZWSP');
  assert(/<code class="inline-(?:code|verbatim)">码<\/code>/.test(html), 'code adjacent to bold parses');
});

check('rendered HTML: no literal markers adjacent to CJK outside pre/code', () => {
  const text = outsidePre(html);
  const leaks = [];
  if (text.includes('**')) leaks.push('**');
  if (text.includes('[[') || text.includes(']]')) leaks.push('[[');
  if (text.includes('#+')) leaks.push('#+');
  if (text.includes('|---')) leaks.push('|---');
  const markerRe = new RegExp(`(${CJK_BOUND})\\s*[=~*/]|[=~*/]\\s*(${CJK_BOUND})`, 'g');
  let m;
  while ((m = markerRe.exec(text)) !== null) leaks.push(JSON.stringify(text.slice(Math.max(0, m.index - 10), m.index + 10)));
  assert(leaks.length === 0, `leaks: ${leaks.slice(0, 6).join(' | ')}`);
});

check('negative control: ZWSP stripped → markers leak (detector is real)', () => {
  const broken = org.replace(new RegExp(ZWSP, 'g'), '');
  const { html: brokenHtml } = renderOrg(broken, { filePath: '/tmp/cjk-test/fixture-broken.org' });
  const text = outsidePre(brokenHtml);
  const markerRe = new RegExp(`(${CJK_BOUND})\\s*[=~*/]|[=~*/]\\s*(${CJK_BOUND})`, 'g');
  const leaks = [...text.matchAll(markerRe)];
  assert(leaks.length > 0, 'stripping ZWSP should reproduce the original leak, but none detected');
  console.log(`  (negative control found ${leaks.length} leak position(s), e.g. ${JSON.stringify(text.slice(Math.max(0, leaks[0].index - 10), leaks[0].index + 10))})`);
});

console.log(failures ? '\nRESULT: FAILED' : '\nRESULT: all CJK boundary tests passed');
process.exit(failures ? 1 : 0);
