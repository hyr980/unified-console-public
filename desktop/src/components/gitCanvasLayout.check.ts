/**
 * gitCanvasLayout.uncommittedNodePosition 的可证伪断言（2026-12-10，R2 复审第 1 项）。
 *
 * 跑法：node --experimental-strip-types desktop/src/components/gitCanvasLayout.check.ts
 *
 * ⚠️ 核心判据：**空仓（刚 init 还没首提）有未跟踪文件时也要画得出未提交节点**。
 *    旧实现在 commits.length===0 时直接 return null —— 新建仓库里用户看不到「有东西可提交」。
 */
import { CANVAS_PAD_X, CANVAS_PAD_Y, REPO_GAP, COL_START_X, LANE_START_Y, commitEdgePath, commitHitLimits, commitHitRadius, layoutCanvas, layoutRepoBlock, uncommittedNodePosition } from './gitCanvasLayout.ts';
import { buildBranchModel } from './gitBranchModel.ts';
import { commitCaptions } from './gitCanvasLayout.ts';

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

{
  const commits = ['a', 'b', 'c'].map(sha => ({
    sha, short: sha, subject: '调整花园灯光和材质', author: '测试', authorEmail: '', date: '', parents: [],
  }));
  const pos = new Map([['a', { x: 44, y: 0 }], ['b', { x: 22, y: 0 }], ['c', { x: 0, y: 64 }]]);
  const labels = commitCaptions(commits, pos, 0.95, 'a', null, null, true);
  check('当前摘要给右侧工作区留位', labels.get('a')?.end === true);
  check('相邻节点不叠字，其他轨道保留摘要', !labels.has('b') && labels.has('c'));
  const hover = commitCaptions(commits, pos, 1.2, 'a', 'a', 'b', false);
  check('悬停优先，放大显示作者', !hover.has('a') && hover.get('b')?.meta === '测试');
  const adjacent = commitCaptions(commits, pos, 1, 'a', null, null, true, new Map([['c', 64]]));
  check('上一行摘要避开下方分支标签', (adjacent.get('a')?.offset ?? 0) <= -84);
}

const SHA_A = 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa1';
const SHA_B = 'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb2';

console.log('场景1：空仓有未提交改动');
{
  const p = uncommittedNodePosition({
    dirty: true,
    branch: 'main',
    commits: [],
    branches: [{ name: 'main', head: '', remote: false }],
    pos: new Map(),
    spacing: 88,
  });
  check('空仓也要给位置（不能 null）', p !== null, JSON.stringify(p));
  check('落在第一列第一行', p?.x === COL_START_X && p?.y === LANE_START_Y, JSON.stringify(p));
}

console.log('场景2：工作区干净');
{
  const p = uncommittedNodePosition({
    dirty: false,
    branch: 'main',
    commits: [{ sha: SHA_A }],
    branches: [{ name: 'main', head: SHA_A, remote: false }],
    pos: new Map([[SHA_A, { lane: 0, col: 0, x: COL_START_X, y: LANE_START_Y }]]),
    spacing: 88,
  });
  check('干净就不画', p === null, JSON.stringify(p));
}

console.log('场景3：当前分支末端右边一列（按实际列距）');
{
  const p = uncommittedNodePosition({
    dirty: true,
    branch: 'main',
    commits: [{ sha: SHA_A }, { sha: SHA_B }],
    branches: [{ name: 'main', head: SHA_B, remote: false }],
    pos: new Map([
      [SHA_A, { lane: 0, col: 0, x: COL_START_X, y: LANE_START_Y }],
      [SHA_B, { lane: 0, col: 1, x: COL_START_X + 22, y: LANE_START_Y }],
    ]),
    spacing: 22, // 拥挤缩档后的列距
  });
  check('跟在末端右边一列', p?.x === COL_START_X + 2 * 22, JSON.stringify(p));
  check('同一行', p?.y === LANE_START_Y, JSON.stringify(p));
  // 反判据：硬用默认列距（88）时这里会是 COL_START_X+176
  check('没有硬用默认列距', p?.x !== COL_START_X + 2 * 88);
}

console.log('场景4：认不出当前分支 → 最右那笔右边');
{
  const p = uncommittedNodePosition({
    dirty: true,
    branch: 'HEAD', // detached
    commits: [{ sha: SHA_A }, { sha: SHA_B }],
    branches: [{ name: 'main', head: SHA_A, remote: false }],
    pos: new Map([
      [SHA_A, { lane: 0, col: 0, x: COL_START_X, y: LANE_START_Y }],
      [SHA_B, { lane: 2, col: 3, x: COL_START_X + 3 * 44, y: LANE_START_Y + 2 * 64 }],
    ]),
    spacing: 44,
  });
  check('跟最右提交同行右边一列', p?.x === COL_START_X + 4 * 44 && p?.y === LANE_START_Y + 2 * 64, JSON.stringify(p));
}

console.log('场景5：有提交但一个都定位不到（不进死路）');
{
  const p = uncommittedNodePosition({
    dirty: true,
    branch: 'main',
    commits: [{ sha: SHA_A }],
    branches: [{ name: 'main', head: SHA_A, remote: false }],
    pos: new Map(), // 空
    spacing: 88,
  });
  check('退回第一列第一行而不是 null', p?.x === COL_START_X && p?.y === LANE_START_Y, JSON.stringify(p));
}

console.log('场景6：没有分支主人的提交不能丢（第二父链 / 远端独有）');
{
  const A1 = 'a1aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa';
  const A2 = 'a2aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa';
  const R1 = 'r1rrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrr';
  const block = layoutRepoBlock({
    path: 'D:\\work\\r',
    name: 'r',
    branch: 'main',
    commits: [
      { sha: A1, short: A1.slice(0, 7), parents: [], author: 'a', authorEmail: 'a@x', date: '2026-01-01T00:00:00Z', subject: 'a1' },
      { sha: A2, short: A2.slice(0, 7), parents: [A1], author: 'a', authorEmail: 'a@x', date: '2026-01-02T00:00:00Z', subject: 'a2' },
      // 只在远端分支上的提交：不在任何本地分支的第一父链上
      { sha: R1, short: R1.slice(0, 7), parents: [A1], author: 'b', authorEmail: 'b@x', date: '2026-01-03T00:00:00Z', subject: 'r1' },
    ],
    branches: [
      { ref: 'refs/heads/main', name: 'main', head: A2, remote: false },
      { ref: 'refs/remotes/origin/feat', name: 'origin/feat', head: R1, remote: true },
    ],
    dirty: false,
    dirtyCount: 0,
    hasRemoteRefs: true,
    index: 0,
    previousRight: 0,
  });
  check('远端独有提交要有坐标（不能被吞）', block.pos.has(R1), JSON.stringify([...block.pos.keys()]));
  check('记进 orphanShas', block.orphanShas.includes(R1), JSON.stringify(block.orphanShas));
  const p = block.pos.get(R1)!;
  check('放在分支行下面一行', p.lane === 1, JSON.stringify(p));
  // 块高要装得下这条兜底行
  check('块高装得下兜底行', block.height > p.y, `height=${block.height} y=${p.y}`);
}

// ── 场景7：中间点合入 → 从目标哈希向右开新延续（定案 #4653 / #4743）────────
console.log('场景7：中间点延续');
{
  const mk = (sha: string, parents: string[], date: string) => ({
    sha,
    short: sha.slice(0, 7),
    parents,
    author: 'a',
    authorEmail: 'a@x',
    date,
    subject: sha,
  });
  const commits = [
    mk('a1bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb', [], '2026-01-01T00:00:00Z'),
    mk('a2bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb', ['a1bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb'], '2026-01-02T00:00:00Z'),
    mk('a3bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb', ['a2bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb'], '2026-01-03T00:00:00Z'),
    mk('c1bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb', ['a2bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb'], '2026-01-04T00:00:00Z'),
    mk('c2bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb', ['c1bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb'], '2026-01-05T00:00:00Z'),
    // 合进 main 的**中间节点 a2**（第一父 a2，第二父 c2）
    mk('mmbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb', ['a2bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb', 'c2bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb'], '2026-01-06T00:00:00Z'),
  ];
  const branches = [
    { ref: 'refs/heads/main', name: 'main', head: 'a3bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb', remote: false },
    { ref: 'refs/heads/C', name: 'C', head: 'c2bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb', remote: false },
  ];
  const block = layoutRepoBlock({
    path: 'D:\\work\\mid',
    name: 'mid',
    branch: 'main',
    commits,
    branches,
    dirty: false,
    dirtyCount: 0,
    hasRemoteRefs: true,
    index: 0,
    previousRight: 0,
  });

  const a2 = block.pos.get('a2bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb')!;
  const mm = block.pos.get('mmbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb');
  check('合并提交有坐标（不被吞）', !!mm, JSON.stringify([...block.pos.keys()]));
  check('它属于「新延续」而不是孤儿兜底', block.continuationShas.includes('mmbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb'), JSON.stringify(block.continuationShas));
  check('不在 orphanShas 里', !block.orphanShas.includes('mmbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb'));
  check('从目标哈希向右（x 更大）', (mm?.x ?? 0) > a2.x, `${mm?.x} vs ${a2.x}`);
  check('另起一行（不压原分支的行）', (mm?.y ?? 0) !== a2.y, `${mm?.y} vs ${a2.y}`);
  // 原目标分支不被改写：a1/a2/a3 都还在原来那条链上（同 y）
  const a1 = block.pos.get('a1bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb')!;
  const a3 = block.pos.get('a3bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb')!;
  check('原分支 a1/a2/a3 同一行（不改原分支）', a1.y === a2.y && a3.y === a2.y, `${a1.y}/${a2.y}/${a3.y}`);
  check('原分支 X 递增', a1.x < a2.x && a2.x < a3.x, `${a1.x}/${a2.x}/${a3.x}`);

  // 不画闭环：合进中间点 ≠ 合进末端
  const model = buildBranchModel(commits, branches);
  const C = model.branches.find((b) => b.name === 'C')!;
  check('C 认得出合进了 main', C.mergedIntoBranch === 'main', String(C.mergedIntoBranch));
  check('合进中间点不画闭环', C.closed === false, String(C.closed));
}

// ── 场景8：空分支上的未提交节点不能落在父行（#4749）──────────────────────
console.log('场景8：空分支未提交节点不重叠');
{
  const mk = (sha: string, parents: string[], date: string) => ({
    sha,
    short: sha.slice(0, 7),
    parents,
    author: 'a',
    authorEmail: 'a@x',
    date,
    subject: sha,
  });
  const A1 = 'a1cccccccccccccccccccccccccccccccccccccc';
  const A2 = 'a2cccccccccccccccccccccccccccccccccccccc';
  const A3 = 'a3cccccccccccccccccccccccccccccccccccccc';
  const commits = [
    mk(A1, [], '2026-01-01T00:00:00Z'),
    mk(A2, [A1], '2026-01-02T00:00:00Z'),
    mk(A3, [A2], '2026-01-03T00:00:00Z'),
  ];
  // feat 是空分支：head 指着 a2（父节点），自己有未提交文件
  const block = layoutRepoBlock({
    path: 'D:\\work\\empty',
    name: 'empty',
    branch: 'feat',
    commits,
    branches: [
      { ref: 'refs/heads/main', name: 'main', head: A3, remote: false },
      { ref: 'refs/heads/feat', name: 'feat', head: A2, remote: false },
    ],
    dirty: true,
    dirtyCount: 2,
    hasRemoteRefs: false,
    index: 0,
    previousRight: 0,
  });
  const p = uncommittedNodePosition({
    dirty: block.dirty,
    branch: block.branch,
    commits: block.commits,
    branches: block.branches,
    pos: block.pos,
    spacing: block.spacing,
    currentLaneY: block.branchLaneY['feat'],
  });
  const a2 = block.pos.get(A2)!;
  const a3 = block.pos.get(A3)!;
  check('空分支有自己的一行', block.branchLaneY['feat'] !== undefined, JSON.stringify(block.branchLaneY));
  check('未提交节点不在父节点那一行', (p?.y ?? -1) !== a2.y, `${p?.y} vs ${a2.y}`);
  check('未提交节点落在自己那一行', p?.y === block.branchLaneY['feat'], `${p?.y} vs ${block.branchLaneY['feat']}`);
  // 反判据：落在父行时它正好压住 a3（a2 右边一列）
  check('不压在 a3 上', !(p?.x === a3.x && p?.y === a3.y), `${p?.x},${p?.y} vs ${a3.x},${a3.y}`);
}

check('same-row commits get a straight edge',
  commitEdgePath({ x: 10, y: 5 }, { x: 90, y: 5 }) === 'M 10 5 L 90 5');
check('lane change keeps a long straight segment and bends near the child',
  commitEdgePath({ x: 10, y: 5 }, { x: 90, y: 35 }) === 'M 10 5 H 48 C 69 5, 69 35, 90 35');
check('reverse merge bends without overshooting the child',
  commitEdgePath({ x: 30, y: 40 }, { x: 10, y: 5 }) === 'M 30 40 H 30 C 20 40, 20 5, 10 5');

{
  const limits = commitHitLimits(new Map([['a', { x: 0, y: 0 }], ['b', { x: 14, y: 0 }]]), [{ x: 14, y: 12 }]);
  check('dense commits cannot overlap the next hit area', commitHitRadius(limits.get('a')!, 0.35) < 7);
  check('nearby pending node also caps the hit radius', commitHitRadius(limits.get('b')!, 0.35) < 6);
  check('sparse commit targets stay usable when zoomed out', commitHitRadius(Infinity, 0.5) * 0.5 === 11);
}

{
  const repo = (name: string) => ({
    path: name, name, branch: 'main', commits: [], branches: [], dirty: false, dirtyCount: 0, hasRemoteRefs: false,
  });
  const origin = (layout: ReturnType<typeof layoutCanvas>, name: string) => layout.blocks.find((b) => b.path === name)!;
  const initial = layoutCanvas([repo('A'), repo('B')]);
  const previous = new Map(initial.blocks.map((b) => [b.path, { x: b.x, y: b.y }]));
  const changedOrder = layoutCanvas([repo('B'), repo('A')], previous);
  check('repositories share a left edge and stack below the previous block',
    initial.blocks.every((b) => b.x === CANVAS_PAD_X) && origin(initial, 'A').y === CANVAS_PAD_Y &&
    origin(initial, 'B').y === origin(initial, 'A').y + origin(initial, 'A').height + REPO_GAP);
  check('repository discovery order does not reverse existing blocks',
    changedOrder.blocks.map((b) => b.path).join(',') === 'A,B');
  const removed = layoutCanvas([repo('B')], previous);
  check('removing a repository closes the gap', origin(removed, 'B').y === CANVAS_PAD_Y);
  const added = layoutCanvas([repo('C'), repo('B'), repo('A')], previous);
  check('new repositories append below existing blocks',
    added.blocks.map((b) => b.path).join(',') === 'A,B,C' &&
    origin(added, 'C').y === origin(added, 'B').y + origin(added, 'B').height + REPO_GAP);
  check('canvas bounds enclose the last repository', added.height >= origin(added, 'C').y + origin(added, 'C').height);
}

console.log(`\n${passed} passed / ${failed} failed`);
if (failed > 0) throw new Error(`${failed} 条断言失败`);
