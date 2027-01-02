import assert from 'node:assert/strict';
import test from 'node:test';
import { renderMemoryMarkdown } from './memoryMarkdownRender.ts';

test('native memory reader renders headings, tables, lists and code', () => {
  const html = renderMemoryMarkdown('# Title\n\n| A | B |\n|---|---|\n| one | two |\n\n- item\n\n```js\nconst a = 1;\n```');
  for (const token of ['<h1>Title</h1>', '<table>', '<td>two</td>', '<li>item</li>', '<pre><code']) assert.ok(html.includes(token), token);
});
test('untrusted memory cannot inject active HTML, link or remote image', () => {
  const html = renderMemoryMarkdown('<script>alert(1)</script>\n\n[click](https://example.test/a) ![image](https://example.test/b)\n\n[bad](javascript:alert%281%29)\n\n<img src=x onerror=alert(1)>');
  assert.match(html, /&lt;script&gt;/);
  assert.doesNotMatch(html, /<script|<img|<a\b|<[^>]+\s(?:href|src)=/);
  assert.match(html, /\[图片：image\]/);
});
