/**
 * dotWakeTargets 纯逻辑断言（2026-12-17 uc0.1.3 审查 M1/L1）。
 *
 * 跑法：node --experimental-strip-types desktop/src/api/dotWakeTargets.check.ts
 *
 * 反判据（这些断言能区分正反）：
 *   - 若 validateDotWakeTargets 把全空占位行当错 ⇒ 第 1 组红；
 *   - 若半残行（只填 id 或只填邮箱）没报错 ⇒ 第 2 组红；
 *   - 若重复 id 校验不做 trim+小写归一 ⇒ 第 3 组红；
 *   - 若 compatDotWakeTo 在清空目标后回退旧 to（M1 原 bug）⇒ 第 4 组红；
 *   - 若 cleanDotWakeTargets 把半残行写给后端 ⇒ 第 5 组红。
 */

import {
  validateDotWakeTargets,
  cleanDotWakeTargets,
  compatDotWakeTo,
  normalizeDotWakeRead,
} from './dotWakeTargets.ts';

let passed = 0;
let failed = 0;
function check(name: string, cond: boolean, detail: unknown = '') {
  if (cond) {
    passed += 1;
    console.log(`  ok   ${name}`);
  } else {
    failed += 1;
    console.log(`  FAIL ${name}${detail === '' ? '' : ` —— ${String(detail)}`}`);
  }
}

// 1) 全空占位行可忽略
{
  const e = validateDotWakeTargets([{ id: '', to: '', subjectPrefix: '' }]);
  check('全空占位行不报错', Object.keys(e).length === 0, e);
  const e2 = validateDotWakeTargets([]);
  check('空列表不报错', Object.keys(e2).length === 0, e2);
}
// 2) 只填一半的行必须报错
{
  const e = validateDotWakeTargets([{ id: 'gemini', to: '' }]);
  check('只填 id 缺邮箱 → 报错', e[0] === '缺少收件邮箱', e);
  const e2 = validateDotWakeTargets([{ id: '', to: 'x@example.test' }]);
  check('只填邮箱缺 id → 报错', e2[0] === '缺少成员 ID', e2);
  const e3 = validateDotWakeTargets([{ id: 'gemini', to: 'g@example.test' }]);
  check('完整目标不报错', Object.keys(e3).length === 0, e3);
}
// 3) 重复 id（归一化：trim + 小写）报在重复行
{
  const e = validateDotWakeTargets([
    { id: 'Dot', to: 'a@example.test' },
    { id: 'gemini', to: 'b@example.test' },
    { id: ' dot ', to: 'c@example.test' },
  ]);
  check('归一化后同 id 在重复行报错', e[2] === '与第 1 行的成员 ID 重复', e);
  check('第一次出现的行不报错', e[0] === undefined && e[1] === undefined, e);
  // 全空占位行不参与“第几行”的计数参考：报错文案按原数组行号
  const e2 = validateDotWakeTargets([
    { id: '', to: '' },
    { id: 'gemini', to: 'b@example.test' },
    { id: 'GEMINI', to: 'c@example.test' },
  ]);
  check('占位行不影响重复行指向（按原行号）', e2[2] === '与第 2 行的成员 ID 重复', e2);
}
// 4) M1：compat 旧顶层 to 只在有目标时取；清空目标为空串（绝不回退旧 to）
{
  const cleanedEmpty = cleanDotWakeTargets([
    { id: '   ', to: '' }, // 半残/空行
  ]);
  check('全空/半残目标清洗后为空', cleanedEmpty.length === 0, cleanedEmpty);
  check('M1：删光目标后 compatTo 必须为空串', compatDotWakeTo(cleanedEmpty) === '', compatDotWakeTo(cleanedEmpty));
  const cleaned = cleanDotWakeTargets([
    { id: 'Gemini', to: 'g@example.test' },
    { id: 'DOT', to: 'dot@example.test' },
  ]);
  check('compatTo 优先 dot 的邮箱', compatDotWakeTo(cleaned) === 'dot@example.test', cleaned);
  const cleanedNoDot = cleanDotWakeTargets([{ id: 'gemini', to: 'g@example.test' }]);
  check('无 dot 时 compatTo 取第一个目标邮箱', compatDotWakeTo(cleanedNoDot) === 'g@example.test');
}
// 5) 清洗规则：归一化 + 去半残 + 重复留第一个 + 可选项保留
{
  const cleaned = cleanDotWakeTargets([
    { id: ' Gemini ', to: ' g@example.test ', subjectPrefix: ' [G] ', from: ' f@example.test ' },
    { id: 'gemini', to: 'dup@example.test' }, // 重复 id → 丢
    { id: 'onlyid', to: '' }, // 半残 → 丢
    { id: '', to: 'onlyto@example.test' }, // 半残 → 丢
    { id: '', to: '' }, // 占位 → 丢
    { id: 'dot', to: 'dot@example.test' },
  ]);
  check('清洗后剩两条完整目标', cleaned.length === 2, cleaned);
  check('id 归一化 trim+小写', cleaned[0].id === 'gemini' && cleaned[1].id === 'dot', cleaned);
  check('to 去空白', cleaned[0].to === 'g@example.test', cleaned[0]);
  check('subjectPrefix/from 保留并 trim', cleaned[0].subjectPrefix === '[G]' && cleaned[0].from === 'f@example.test', cleaned[0]);
  check('重复 id 留第一个', cleaned[0].to === 'g@example.test', cleaned[0]);
  const noOpt = cleanDotWakeTargets([{ id: 'dot', to: 'd@example.test', subjectPrefix: '   ' }]);
  check('空白 subjectPrefix 不写入', noOpt[0].subjectPrefix === undefined && !('subjectPrefix' in noOpt[0]), noOpt[0]);
}

// 6) M1 读取侧：targets=[] 时旧顶层 to 不得把已删目标复活成 dot；旧配置（无 targets 字段）仍迁移
{
  // 新配置：targets 字段存在且 []，to 残留旧地址 → 界面不应出现任何目标
  const r1 = normalizeDotWakeRead({ enabled: true, to: 'legacy-dot@example.test', targets: [] });
  check('M1读取：targets=[] 不复活 dot', r1.targets.length === 0, r1.targets);
  check('M1读取：targets=[] 时 to 显示为空串', r1.to === '', r1.to);
  // 真正旧配置：没有 targets 字段，to 非空 → 迁移成 dot
  const r2 = normalizeDotWakeRead({ enabled: true, to: 'legacy-dot@example.test' });
  check('旧配置（无 targets 字段）迁移成 dot', r2.targets.length === 1 && r2.targets[0].id === 'dot' && r2.targets[0].to === 'legacy-dot@example.test', r2.targets);
  // 新配置带目标 → 用 targets，to 兼容镜像保留
  const r3 = normalizeDotWakeRead({ enabled: true, to: 'x@example.test', targets: [{ id: 'gemini', to: 'g@example.test' }] });
  check('新配置有目标 → 以 targets 为准', r3.targets.length === 1 && r3.targets[0].id === 'gemini', r3.targets);
  // oauth 凭据读取：oauth 优先于顶层
  const r4 = normalizeDotWakeRead({ oauth: { clientId: 'a', clientSecret: 'b', refreshToken: 'c' }, clientId: 'old' });
  check('oauth 字段优先于顶层 flat 字段', r4.clientId === 'a' && r4.clientSecret === 'b' && r4.refreshToken === 'c', r4);
}

console.log(`\n${passed} passed / ${failed} failed`);
if (failed > 0) throw new Error(`${failed} 条断言失败`);
