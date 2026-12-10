/**
 * gitBranchModel 的可证伪断言（2026-12-10）。
 *
 * 跑法：node --experimental-strip-types desktop/src/components/gitBranchModel.check.ts
 *
 * ⚠️ 纪律：每条断言先确认「改坏实现会红」，不能只验通过。
 */
import { buildBranchModel, isTrunkName, type ModelBranch, type ModelCommit } from './gitBranchModel.ts';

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

const br = (name: string, head: string): ModelBranch => ({ name, head, remote: false });
const c = (sha: string, ...parents: string[]): ModelCommit => ({ sha, parents });

// ── 场景 1：A 拉出 B，B 拉出 C，C 合进 A 末端（定案 3.9 的例子）──────────────
console.log('场景1：C 合进 A 末端 → C 闭环、mergedInto 指向合并提交');
{
  const commits = [
    c('a1'),
    c('a2', 'a1'),
    c('a3', 'a2'),
    c('b1', 'a2'),
    c('b2', 'b1'),
    c('c1', 'b2'),
    c('c2', 'c1'),
    c('m', 'a3', 'c2'), // 合进 A 末端
  ];
  const m = buildBranchModel(commits, [br('main', 'm'), br('B', 'b2'), br('C', 'c2')]);
  const A = m.branches.find((b) => b.name === 'main')!;
  const B = m.branches.find((b) => b.name === 'B')!;
  const C = m.branches.find((b) => b.name === 'C')!;

  check('main 的 own 是 a1,a2,a3,m', A.ownShas.join(',') === 'a1,a2,a3,m', A.ownShas.join(','));
  check('main 不记 mergedInto', A.mergedInto === null, String(A.mergedInto));
  check('B 的 own 是 b1,b2（a2 归 main）', B.ownShas.join(',') === 'b1,b2', B.ownShas.join(','));
  check('B 的 forkFrom = a2、forkBranch = main', B.forkFrom === 'a2' && B.forkBranch === 'main', `${B.forkFrom}/${B.forkBranch}`);
  check('C 的 own 是 c1,c2（b1,b2 归 B）', C.ownShas.join(',') === 'c1,c2', C.ownShas.join(','));
  check('C 的 forkFrom = b2、forkBranch = B', C.forkFrom === 'b2' && C.forkBranch === 'B', `${C.forkFrom}/${C.forkBranch}`);
  check('C 的 mergedInto = m、合进 main', C.mergedInto === 'm' && C.mergedIntoBranch === 'main', `${C.mergedInto}/${C.mergedIntoBranch}`);
  check('C closed = true（m 正是 main 的 head）', C.closed === true);
  check('B closed = false（没合）', B.closed === false);
  check('B 不被判成 incomplete（历史完整）', B.incomplete === false);
  check('没有截断', m.truncated === false);
  // 反例：若实现把 B 也判成 mergedInto，closed 就会错
  check('B 的 mergedInto 必须是 null', B.mergedInto === null, String(B.mergedInto));
}

// ── 场景 2：合进中间节点（定案 3.8：不画闭环）──────────────────────────────
console.log('场景2：合进 A 的中间节点 → 不闭环');
{
  const commits = [
    c('a1'),
    c('a2', 'a1'),
    c('a3', 'a2'),
    c('a4', 'a3'),
    c('b1', 'a2'),
    c('m', 'a3', 'b1'), // 合进 a3，但 main 的 head 是 a4
  ];
  const m = buildBranchModel(commits, [br('main', 'a4'), br('B', 'b1')]);
  const B = m.branches.find((b) => b.name === 'B')!;
  check('B mergedInto = m', B.mergedInto === 'm', String(B.mergedInto));
  check('B closed = false（目标末端是 a4 不是 m）', B.closed === false);
  check('B 不 incomplete', B.incomplete === false);
}

// ── 场景 3：历史被截断（dot #1288：标未判定，不能当未合并）──────────────────
console.log('场景3：历史截断 → incomplete');
{
  const commits = [
    c('a2', 'a1'), // a1 不在集合里 = 被截断
    c('a3', 'a2'),
    c('b1', 'a2'),
  ];
  const m = buildBranchModel(commits, [br('main', 'a3'), br('B', 'b1')]);
  const B = m.branches.find((b) => b.name === 'B')!;
  check('truncated = true', m.truncated === true);
  check('B 找不到合并提交时标 incomplete', B.incomplete === true);
  check('B 的 closed 是 false 但 incomplete 是 true（界面据此标未判定）', B.closed === false && B.incomplete === true);
}

// ── 场景 4：分支 head 不在提交集里（分支比 limit 还新）──────────────────────
console.log('场景4：head 缺失 → incomplete');
{
  const commits = [c('a1'), c('a2', 'a1')];
  const m = buildBranchModel(commits, [br('main', 'a2'), br('B', 'zzz')]);
  const B = m.branches.find((b) => b.name === 'B')!;
  check('head 不在集合里标 incomplete', B.incomplete === true);
  check('ownShas 为空', B.ownShas.length === 0);
}

// ── 场景 5：空分支（刚拉出来还没提交）──────────────────────────────────────
console.log('场景5：空分支');
{
  const commits = [c('a1'), c('a2', 'a1')];
  const m = buildBranchModel(commits, [br('main', 'a2'), br('B', 'a2')]);
  const B = m.branches.find((b) => b.name === 'B')!;
  check('空分支 ownShas 为空', B.ownShas.length === 0, B.ownShas.join(','));
  check('空分支 forkFrom = a2（指向拉出来的那笔）', B.forkFrom === 'a2', String(B.forkFrom));
  check('空分支 forkBranch = main', B.forkBranch === 'main', String(B.forkBranch));
  check('空分支不 closed 不 incomplete', B.closed === false && B.incomplete === false);
}

// ── 场景 6：远端分支不建实体（本轮只画本地）────────────────────────────────
console.log('场景6：远端分支跳过');
{
  const commits = [c('a1'), c('a2', 'a1')];
  const m = buildBranchModel(commits, [br('main', 'a2'), { name: 'main', head: 'a2', remote: true }]);
  check('实体只有本地分支', m.branches.length === 1, String(m.branches.length));
}

// ── 场景 7：独立历史（无 fork 点）──────────────────────────────────────────
console.log('场景7：独立历史');
{
  const commits = [c('a1'), c('x1'), c('x2', 'x1')];
  const m = buildBranchModel(commits, [br('main', 'a1'), br('X', 'x2')]);
  const X = m.branches.find((b) => b.name === 'X')!;
  check('独立历史 forkFrom = null', X.forkFrom === null, String(X.forkFrom));
  check('独立历史 own = x1,x2', X.ownShas.join(',') === 'x1,x2', X.ownShas.join(','));
}

// ── 场景 8：同分时主干优先（保证渲染稳定）──────────────────────────────────
console.log('场景8：共享提交同分时归主干');
{
  // 两条分支 head 指向同一条链的不同位置，共享段对两者步数不同
  const commits = [c('a1'), c('a2', 'a1'), c('a3', 'a2')];
  const m = buildBranchModel(commits, [br('main', 'a3'), br('B', 'a2')]);
  const B = m.branches.find((b) => b.name === 'B')!;
  check('B 的 own 为空（a1,a2 都离 main.head 更近或同分归 main）', B.ownShas.length === 0, B.ownShas.join(','));
  check('B forkFrom = a2', B.forkFrom === 'a2', String(B.forkFrom));
}

// ── 场景 9：isTrunkName ────────────────────────────────────────────────────
console.log('场景9：主干名判定');
check('main 是主干', isTrunkName('main'));
check('master 是主干', isTrunkName('Master'));
check('feat/x 不是主干', !isTrunkName('feat/x'));

// ── 场景 10：合并后又提交，闭环不能被撤销（R3 复审第 3 项）─────────────────
console.log('场景10：目标继续前进后仍算已合入');
{
  // main: a1 → 合并 mm(a1,b1) → a2（head=a2）
  // feature: b1（第二父 === b1）
  const cm = [
    { sha: 'a1', short: 'a1', parents: [] as string[], author: '', authorEmail: '', date: '2026-01-01T00:00:00Z', subject: '' },
    { sha: 'b1', short: 'b1', parents: ['a1'] as string[], author: '', authorEmail: '', date: '2026-01-02T00:00:00Z', subject: '' },
    { sha: 'mm', short: 'mm', parents: ['a1', 'b1'] as string[], author: '', authorEmail: '', date: '2026-01-03T00:00:00Z', subject: '' },
    { sha: 'a2', short: 'a2', parents: ['mm'] as string[], author: '', authorEmail: '', date: '2026-01-04T00:00:00Z', subject: '' },
  ];
  const br = [
    { ref: 'refs/heads/main', name: 'main', head: 'a2', remote: false },
    { ref: 'refs/heads/feature', name: 'feature', head: 'b1', remote: false },
  ];
  const m = buildBranchModel(cm, br);
  const f = m.branches.find((b) => b.name === 'feature')!;
  check('feature 认得出合并提交', f.mergedInto === 'mm', String(f.mergedInto));
  check('目标分支是 main', f.mergedIntoBranch === 'main', String(f.mergedIntoBranch));
  check('目标又提交了也仍算已闭环', f.closed === true, String(f.closed));
  check('主干不会被算成合并未判定', m.branches.find((b) => b.name === 'main')!.incomplete === false);
}

console.log(`\n${passed} passed / ${failed} failed`);
// ⚠️ 用 throw 而不是 process.exit(1)：项目没装 @types/node，tsc 会报「找不到 process」。
//    node 跑到未捕获异常同样以退出码 1 结束，CI 判红效果一样。
if (failed > 0) throw new Error(`${failed} 条断言失败`);
