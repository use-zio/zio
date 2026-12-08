// org-render 站点合同探针：ZIO_TEST/RESULTS 新约定与 `:eval no`/`never`/`never-export` 头部参数
// 都不得泄漏进页面正文，也不得产生第二个可交互块。见 docs/site 评估记录。
import assert from 'node:assert/strict';
import { test } from 'node:test';
import { renderOrg } from './org-render.mjs';

const SRC = '#+TITLE: t\n\n#+BEGIN_SRC zio\n(println 36)\n#+END_SRC\n';

test('#+ZIO_TEST 不泄漏进正文，也不进 meta', () => {
  const r = renderOrg('#+ZIO_TEST: stdout\n' + SRC, { filePath: 'docs/x.org' });
  assert.ok(!r.html.includes('ZIO_TEST'));
  assert.ok(!('ZIO_TEST' in r.meta));
});

test('#+RESULTS: 的 fixed-width/example/text 结果可见且不可交互', () => {
  const r = renderOrg(
    SRC +
      '\n#+RESULTS:\n: 36\n\n' +
      SRC.replace('(println 36)', '(+ 1 2)') +
      '\n#+RESULTS:\n#+BEGIN_EXAMPLE\n3\n#+END_EXAMPLE\n\n' +
      SRC.replace('(println 36)', '(list 1)') +
      '\n#+RESULTS:\n#+BEGIN_SRC text\n(1)\n#+END_SRC\n',
    { filePath: 'docs/x.org' },
  );
  assert.ok(r.html.includes('<pre class="fixed-width">36</pre>'));
  assert.ok(r.html.includes('<div class="example">'));
  assert.ok(r.html.includes('data-language="text"'));
  const zio = r.html.match(/data-zio-block/g) ?? [];
  assert.equal(zio.length, 3, '只有三个源码块可交互，RESULTS 不附着 data-zio-block');
  assert.ok(!/#\+RESULTS/.test(r.html));
});

test('ZIO_TEST/RESULTS 前后源码块 HTML 与原页面逐字节相同', () => {
  const plain = renderOrg(SRC, { filePath: 'docs/x.org' }).html;
  const annotated = renderOrg(
    '#+ZIO_TEST: stdout\n' + SRC + '\n#+RESULTS:\n: 36\n',
    { filePath: 'docs/x.org' },
  ).html;
  assert.ok(annotated.includes(plain.replace('</pre>', '</pre>')));
  assert.equal(annotated.match(/<pre class="src-block"[\s\S]*?<\/pre>/)?.[0], plain.match(/<pre class="src-block"[\s\S]*?<\/pre>/)?.[0]);
});

test(':eval no / :eval never / :eval never-export 标记 data-zio-no-exec，其余头部参数不泄漏', () => {
  for (const args of [':eval no', ':eval never', ':eval never-export']) {
    const r = renderOrg(`#+BEGIN_SRC zio ${args}\n(println 1)\n#+END_SRC\n`, { filePath: 'docs/x.org' });
    assert.ok(r.html.includes('data-zio-no-exec'), args);
    assert.ok(!r.html.includes(':eval'), args);
  }
  const keep = renderOrg('#+BEGIN_SRC zio :results output :session s1\n(println 1)\n#+END_SRC\n', { filePath: 'docs/x.org' });
  assert.ok(!keep.html.includes('data-zio-no-exec'));
  assert.ok(keep.html.includes('data-zio-block'));
  assert.ok(!keep.html.includes(':session'));
});

test('data-zio-no-exec 只在 pre 上，不重复到内层 code', () => {
  const r = renderOrg('#+BEGIN_SRC zio :eval no\n(println 1)\n#+END_SRC\n', { filePath: 'docs/x.org' });
  assert.equal((r.html.match(/data-zio-no-exec/g) ?? []).length, 1);
  assert.match(r.html, /<pre[^>]*data-zio-no-exec[^>]*><code(?![^>]*data-zio-no-exec)/);
});
