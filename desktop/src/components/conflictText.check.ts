/**
 * conflictText 的可证伪断言（2026-12-10，Gemini 复审第一项）。
 *
 * 跑法：node --experimental-strip-types desktop/src/components/conflictText.check.ts
 *
 * ⚠️ 核心判据只有一条：**未冲突行必须原样保留**。
 *    旧实现只把冲突块拼起来交回去（整份覆盖），文件头、中间无关代码全丢 ——
 *    下面场景 1/2 就是专门抓那个 bug 的，实现退回去必红。
 */
import { applyConflictChoices, splitConflictText, unchosenHunks } from './conflictText.ts';

let failed = 0;
let passed = 0;
function check(name: string, cond: boolean, detail = ''): void {
  if (cond) {
    passed += 1;
    console.log(`  ok   ${name}`);
  } else {
    failed += 1;
    console.log(`  FAIL ${name}${detail ? ` —— ${detail}` : ''}`);
  }
}
const eq = (name: string, got: string, want: string) =>
  check(name, got === want, `got=${JSON.stringify(got)} want=${JSON.stringify(want)}`);

// ── 场景 1：单冲突块，未冲突行必须保留 ─────────────────────────────────────
console.log('场景1：未冲突行保留（旧 bug 的反判据）');
{
  const src = 'head line\na\n<<<<<<< HEAD\nours\n=======\ntheirs\n>>>>>>> feat\nb\ntail\n';
  const { segments, hunkCount } = splitConflictText(src);
  check('认出 1 段冲突', hunkCount === 1, String(hunkCount));
  eq('选 A 保留前后行', applyConflictChoices(segments, { 0: 'ours' }), 'head line\na\nours\nb\ntail\n');
  eq('选 B 保留前后行', applyConflictChoices(segments, { 0: 'theirs' }), 'head line\na\ntheirs\nb\ntail\n');
  // 不选任何东西时按 A（ours）还原 —— 拼回去必须和「把所有标记段换成 ours」一致
  const restored = applyConflictChoices(segments, {});
  check('不选时按 A 输出（不会丢普通行）', restored.startsWith('head line\na\nours\n') && restored.endsWith('b\ntail\n'), JSON.stringify(restored));
  check('旧实现会丢的标记：输出里不该有冲突标记', !restored.includes('<<<<<<<') && !restored.includes('>>>>>>>'), JSON.stringify(restored));
}

// ── 场景 2：多冲突块 + 中间普通行 ─────────────────────────────────────────
console.log('场景2：多冲突块');
{
  const src =
    'x\n<<<<<<< HEAD\n1a\n=======\n1b\n>>>>>>> f\nmid line\n<<<<<<< HEAD\n2a\n=======\n2b\n>>>>>>> f\ny\n';
  const { segments, hunkCount } = splitConflictText(src);
  check('认出 2 段冲突', hunkCount === 2, String(hunkCount));
  eq(
    '第 1 段选 A、第 2 段选 B',
    applyConflictChoices(segments, { 0: 'ours', 1: 'theirs' }),
    'x\n1a\nmid line\n2b\ny\n',
  );
  eq(
    '第 1 段选 B、第 2 段选 A',
    applyConflictChoices(segments, { 0: 'theirs', 1: 'ours' }),
    'x\n1b\nmid line\n2a\ny\n',
  );
}

// ── 场景 3：diff3 风格（多一段 ||||||| base）──────────────────────────────
console.log('场景3：diff3 风格（base 段要丢掉）');
{
  const src = 'a\n<<<<<<< HEAD\nours\n||||||| base\nbase line\n=======\ntheirs\n>>>>>>> feat\nb\n';
  const { segments } = splitConflictText(src);
  eq('选 A 不带 base', applyConflictChoices(segments, { 0: 'ours' }), 'a\nours\nb\n');
  eq('选 B 不带 base', applyConflictChoices(segments, { 0: 'theirs' }), 'a\ntheirs\nb\n');
  const h = segments.find((s) => s.kind === 'hunk');
  check('base 段没混进 ours', !!h && h.kind === 'hunk' && !h.ours.includes('base line'), JSON.stringify(h));
}

// ── 场景 4：CRLF 文件不能被改写成 LF ──────────────────────────────────────
console.log('场景4：CRLF 行尾');
{
  const src = 'a\r\n<<<<<<< HEAD\r\nours\r\n=======\r\ntheirs\r\n>>>>>>> feat\r\nb\r\n';
  const { segments } = splitConflictText(src);
  const out = applyConflictChoices(segments, { 0: 'ours' });
  eq('CRLF 原样', out, 'a\r\nours\r\nb\r\n');
  check('没有孤立 LF', !out.replace(/\r\n/g, '').includes('\n'), JSON.stringify(out));
}

// ── 场景 5：冲突块在文件末尾且原文末尾无换行 ──────────────────────────────
console.log('场景5：末尾无换行不多空行');
{
  const src = 'a\n<<<<<<< HEAD\nours\n=======\ntheirs\n>>>>>>> feat';
  const { segments } = splitConflictText(src);
  eq('选 A 不加尾换行', applyConflictChoices(segments, { 0: 'ours' }), 'a\nours');
  eq('选 B 不加尾换行', applyConflictChoices(segments, { 0: 'theirs' }), 'a\ntheirs');
}

// ── 场景 6：自己改（manual）───────────────────────────────────────────────
console.log('场景6：自己改');
{
  const src = 'a\n<<<<<<< HEAD\nours\n=======\ntheirs\n>>>>>>> feat\nb\n';
  const { segments } = splitConflictText(src);
  eq('手写多行', applyConflictChoices(segments, { 0: 'manual' }, { 0: 'mix1\nmix2' }), 'a\nmix1\nmix2\nb\n');
  eq('手写自带尾换行不产生空行', applyConflictChoices(segments, { 0: 'manual' }, { 0: 'mix\n' }), 'a\nmix\nb\n');
  eq('手写清空这一段', applyConflictChoices(segments, { 0: 'manual' }, { 0: '' }), 'a\nb\n');
}

// ── 场景 7：一方删掉整段（空 ours）────────────────────────────────────────
console.log('场景7：空段');
{
  const src = 'a\n<<<<<<< HEAD\n=======\ntheirs\n>>>>>>> feat\nb\n';
  const { segments } = splitConflictText(src);
  eq('选空的 A', applyConflictChoices(segments, { 0: 'ours' }), 'a\nb\n');
  eq('选 B', applyConflictChoices(segments, { 0: 'theirs' }), 'a\ntheirs\nb\n');
}

// ── 场景 8：没有冲突的文件原样返回 ────────────────────────────────────────
console.log('场景8：无冲突');
{
  const src = 'just\nplain\ntext\n';
  const { segments, hunkCount } = splitConflictText(src);
  check('0 段冲突', hunkCount === 0);
  eq('原样返回', applyConflictChoices(segments, {}), src);
}

// ── 场景 9：未选项要报出来（UI 用它禁用按钮）─────────────────────────────
console.log('场景9：未选项');
{
  const src = 'x\n<<<<<<< HEAD\n1a\n=======\n1b\n>>>>>>> f\n<<<<<<< HEAD\n2a\n=======\n2b\n>>>>>>> f\n';
  const { segments } = splitConflictText(src);
  check('两段都没选', JSON.stringify(unchosenHunks(segments, {})) === '[0,1]');
  check('选了第一段', JSON.stringify(unchosenHunks(segments, { 0: 'ours' })) === '[1]');
  check('都选了', JSON.stringify(unchosenHunks(segments, { 0: 'ours', 1: 'theirs' })) === '[]');
}

console.log(`\n${passed} passed / ${failed} failed`);
if (failed > 0) throw new Error(`${failed} 条断言失败`);
