/**
 * `mergeOutcomeText` 的可证伪断言（#4767③）。
 *
 * 跑法：node --experimental-strip-types desktop/src/components/mergeOutcome.check.ts
 *
 * 反判据：如果实现把「已经包含」和「新建了分支」说成同一句，
 * 用户会以为多出一条分支（或者以为合过了其实没合）—— 下面几条会红。
 */

import { mergeOutcomeText } from './mergeOutcome.ts';

let failed = 0;
let passed = 0;
function check(name: string, cond: boolean, detail?: unknown) {
  if (!cond) {
    failed += 1;
    console.error(`✗ ${name}`, detail ?? '');
  } else {
    passed += 1;
    console.log(`✓ ${name}`);
  }
}

// 1) 已经包含：必须明确说「没建分支、没产生提交」
const already = mergeOutcomeText({ alreadyMerged: true, mode: 'noop' }, 'C', 'a1b2c3d');
check('已包含要说清不做事', already.includes('不需要再合并') && already.includes('没建分支'), already);
check('已包含不许提「已新建分支」', !already.includes('已新建分支'), already);

// 2) mode=noop 等价于 alreadyMerged（同一个目标标签下应当一字不差）
check(
  'mode=noop 同样按已包含说',
  mergeOutcomeText({ mode: 'noop' }, 'C', 'a1b2c3d') === already,
);

// 3) 目标是分支末端 → 说合进哪条分支，且不提临时分支
const toBranch = mergeOutcomeText({ mode: 'branch', targetBranch: 'D' }, 'C', 'd1');
check('分支末端说合并进分支', toBranch.includes('合并进分支 D'), toBranch);
check('分支末端不许提新建分支', !toBranch.includes('新建'), toBranch);

// 4) 历史中间点 → 说新建的分支名 + 原分支没动
const toPoint = mergeOutcomeText({ newBranch: 'uc-merge/C-into-a1b2c3d' }, 'C', 'a1b2c3d');
check('中间点要说新建的分支名', toPoint.includes('uc-merge/C-into-a1b2c3d'), toPoint);
check('中间点要说原分支没动', toPoint.includes('原分支没动'), toPoint);

// 5) 兜底：啥都没有就只说合进来了，不编分支名
const bare = mergeOutcomeText(undefined, 'C', 'main');
check('没有结果就只说合进来', bare === '已把 C 合进来', bare);
check('兜底不许编 uc- 分支', !bare.includes('uc-'), bare);

// 6) 目标标签是用户给的原样（哈希/分支名都可能），不擅自加前缀
const raw = mergeOutcomeText({ mode: 'branch', targetBranch: 'feature/x' }, 'fix', 'abc1234');
check('分支名原样保留', raw.includes('feature/x'), raw);

console.log(`\n${passed} passed / ${failed} failed`);
if (failed > 0) {
  // 用 throw 而不是 process.exit：这个文件也在 tsc 的 include 里，不该依赖 node 类型
  throw new Error(`${failed} 条断言失败`);
}
