/**
 * gitDropDecision 的可证伪断言（2026-12-10，Gemini 复审核查项「跨库误拖 / 方向」）。
 *
 * 跑法：node --experimental-strip-types desktop/src/components/gitDropDecision.check.ts
 *
 * ⚠️ 核心判据两条：
 *   1. **跨仓库必须拒**（两个同源仓库有相同 SHA，不拦就会在自己库里合并）；
 *   2. **方向不能反**：A 拖到 B ⇒ source=A、target=B（落到谁身上谁接收）。
 */
import { decideDrop, type DropBranch } from './gitDropDecision.ts';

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

const REPO_A = 'D:\\work\\a';
const REPO_B = 'D:\\work\\b';
const SHA_MAIN = 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa1';
const SHA_FEAT = 'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb2';
const SHA_FEAT2 = 'ccccccccccccccccccccccccccccccccccccccc3';

const branchesA: DropBranch[] = [
  { name: 'main', head: SHA_MAIN, remote: false },
  { name: 'feature', head: SHA_FEAT, remote: false },
  { name: 'origin/main', head: SHA_MAIN, remote: true },
];
// B 是同源克隆：SHA 完全相同
const branchesB: DropBranch[] = [...branchesA];

const branchesOf = (repo: string) => (repo === REPO_A ? branchesA : repo === REPO_B ? branchesB : []);

console.log('场景1：同库合并方向');
{
  const d = decideDrop({
    dragKind: 'merge',
    fromRepo: REPO_A,
    fromSha: SHA_FEAT,
    targetRepo: REPO_A,
    targetSha: SHA_MAIN,
    branchesOf,
    commitsOf: () => [{ sha: SHA_MAIN }, { sha: SHA_FEAT }, { sha: SHA_FEAT2 }],
  });
  check('产出 merge', d.kind === 'merge', JSON.stringify(d));
  if (d.kind === 'merge') {
    check('source 是被拖的分支（feature）', d.source === 'feature', d.source);
    check('target 是落点分支（main）', d.target === 'main', d.target);
    check('反向不会串（source≠target）', d.source !== d.target);
    check('repo 用被拖的那个库', d.repo === REPO_A, d.repo);
  }
}

console.log('场景2：跨仓库必须拒（同 SHA 的两个库）');
{
  const d = decideDrop({
    dragKind: 'merge',
    fromRepo: REPO_A,
    fromSha: SHA_FEAT,
    targetRepo: REPO_B,
    targetSha: SHA_MAIN,
    branchesOf,
    commitsOf: () => [{ sha: SHA_MAIN }, { sha: SHA_FEAT }, { sha: SHA_FEAT2 }],
  });
  check('拒掉跨库合并', d.kind === 'reject', JSON.stringify(d));
  if (d.kind === 'reject') {
    check('理由说明不能跨仓库', d.reason.includes('跨仓库'), d.reason);
  }
  // 反判据：不拦的话这里会变成 kind==='merge' 且 repo 仍是 A —— 在 A 库里合了 B 的落点
}

console.log('场景3：落点不是分支末端但在提交里 → 走「新建分支再合并」');
{
  const d = decideDrop({
    dragKind: 'merge',
    fromRepo: REPO_A,
    fromSha: SHA_FEAT,
    targetRepo: REPO_A,
    targetSha: SHA_FEAT2, // 不是任何本地分支末端，但是本仓库的提交
    branchesOf,
    commitsOf: () => [{ sha: SHA_MAIN }, { sha: SHA_FEAT }, { sha: SHA_FEAT2 }],
  });
  // ⚠️ 2026-12-10 定案 #4750：落到历史中间节点不再是拒绝，而是新建分支再合并
  check('产出 merge-into-commit', d.kind === 'merge-into-commit', JSON.stringify(d));
}

console.log('场景4：拖出去的节点不是分支末端 → 用完整 SHA 当 source');
{
  const d = decideDrop({
    dragKind: 'merge',
    fromRepo: REPO_A,
    fromSha: SHA_FEAT2,
    targetRepo: REPO_A,
    targetSha: SHA_MAIN,
    branchesOf,
    commitsOf: () => [{ sha: SHA_MAIN }, { sha: SHA_FEAT }, { sha: SHA_FEAT2 }],
  });
  check('仍是 merge', d.kind === 'merge', JSON.stringify(d));
  if (d.kind === 'merge') {
    check('source 用完整 SHA', d.source === SHA_FEAT2, d.source);
    check('target 仍是分支名', d.target === 'main', d.target);
  }
}

console.log('场景5：建分支不受落点影响');
{
  const d = decideDrop({
    dragKind: 'branch',
    fromRepo: REPO_A,
    fromSha: SHA_MAIN,
    // 哪怕松手压到 B 的块上
    targetRepo: REPO_B,
    targetSha: SHA_FEAT,
    branchesOf,
    commitsOf: () => [{ sha: SHA_MAIN }, { sha: SHA_FEAT }, { sha: SHA_FEAT2 }],
  });
  check('建分支落在被拖的库', d.kind === 'branch' && d.repo === REPO_A, JSON.stringify(d));
}

console.log('场景6：没落在节点上');
{
  const d = decideDrop({
    dragKind: 'merge',
    fromRepo: REPO_A,
    fromSha: SHA_FEAT,
    targetRepo: null,
    targetSha: null,
    branchesOf,
    commitsOf: () => [{ sha: SHA_MAIN }, { sha: SHA_FEAT }, { sha: SHA_FEAT2 }],
  });
  check('拒掉空落点', d.kind === 'reject', JSON.stringify(d));
}

console.log('场景7：落到历史中间节点 → 新建分支再合并（#4750）');
{
  const MID = 'ddddddddddddddddddddddddddddddddddddddd4'; // 不是任何分支末端，但在提交列表里
  const d = decideDrop({
    dragKind: 'merge',
    fromRepo: REPO_A,
    fromSha: SHA_FEAT,
    targetRepo: REPO_A,
    targetSha: MID,
    branchesOf,
    commitsOf: () => [{ sha: SHA_MAIN }, { sha: SHA_FEAT }, { sha: MID }],
  });
  check('产出 merge-into-commit', d.kind === 'merge-into-commit', JSON.stringify(d));
  if (d.kind === 'merge-into-commit') {
    check('目标是那个历史提交', d.targetSha === MID, d.targetSha);
    check('带短 SHA 给 UI 显示', d.targetShort === MID.slice(0, 7), d.targetShort);
    check('源仍是被拖的分支', d.source === 'feature', d.source);
  }
}

console.log('场景8：落点不在提交列表里 → 拒');
{
  const d = decideDrop({
    dragKind: 'merge',
    fromRepo: REPO_A,
    fromSha: SHA_FEAT,
    targetRepo: REPO_A,
    targetSha: 'eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee9',
    branchesOf,
    commitsOf: () => [{ sha: SHA_MAIN }, { sha: SHA_FEAT }],
  });
  check('拒掉不存在的落点', d.kind === 'reject', JSON.stringify(d));
}

{
  const decision = decideDrop({
    dragKind: 'merge', fromRepo: REPO_A, fromSha: SHA_FEAT,
    targetRepo: REPO_A, targetSha: SHA_MAIN,
    branchesOf: () => [...branchesA, { name: 'experiment', head: SHA_MAIN, remote: false }],
    commitsOf: () => [{ sha: SHA_MAIN }, { sha: SHA_FEAT }],
  });
  check('同点两条本地分支要求选择，不默选 main',
    decision.kind === 'choose-target' && decision.targets.join(',') === 'main,experiment');
}

console.log(`\n${passed} passed / ${failed} failed`);
if (failed > 0) throw new Error(`${failed} 条断言失败`);
