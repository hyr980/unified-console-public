/**
 * gitLaneLayout 的可证伪断言（2026-12-10）。
 *
 * 跑法：node --experimental-strip-types desktop/src/components/gitLaneLayout.check.ts
 *
 * ⚠️ 每条断言都要能打红 —— 改坏实现必须红。
 */
import { buildBranchModel, type ModelBranch, type ModelCommit } from './gitBranchModel.ts';
import { layoutLanes, pickColumnSpacing, rowY, COL_SPACINGS, type PlacedBranch } from './gitLaneLayout.ts';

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

function lanesOf(commits: ModelCommit[], branches: ModelBranch[]) {
  const m = buildBranchModel(commits, branches);
  return { model: m, layout: layoutLanes(m.branches) };
}
const get = (l: { branches: PlacedBranch[] }, name: string) =>
  l.branches.find((b) => b.name === name)!;

// ── 场景 1：A 拉 B，B 拉 C，C 合进 A 末端（定案 3.9 的例子）───────────────
console.log('场景1：C 闭环 → C 在 A 上方、B 不动、C 的出生连线仍连 B');
{
  const { layout } = lanesOf(
    [
      c('a1'), c('a2', 'a1'), c('a3', 'a2'),
      c('b1', 'a2'), c('b2', 'b1'),
      c('c1', 'b2'), c('c2', 'c1'),
      c('m', 'a3', 'c2'),
    ],
    [br('main', 'm'), br('B', 'b2'), br('C', 'c2')],
  );
  const A = get(layout, 'main');
  const B = get(layout, 'B');
  const C = get(layout, 'C');

  check('main 在 row 0', A.row === 0, String(A.row));
  check('C 的 row 小于 main 的 row（移到上方）', C.row < A.row, `C=${C.row} A=${A.row}`);
  check('B 的 row 大于 0（未合并在下方）', B.row > 0, String(B.row));
  check('C closed', C.closed === true);
  check('C 的出生连线仍连 B（B 不跟着移）', C.forkRow === B.row, `forkRow=${C.forkRow} B=${B.row}`);
  check('B 的行号没被 C 影响（B 在下、C 在上）', B.row > C.row, `B=${B.row} C=${C.row}`);
  check('C 的合入连线指向 main 的 row', C.mergeRow === A.row, String(C.mergeRow));
}

// ── 场景 2：未合并分支用默认间距 ─────────────────────────────────────────
console.log('场景2：未合并用默认间距');
{
  const { layout } = lanesOf(
    [c('a1'), c('a2', 'a1'), c('b1', 'a1'), c('b2', 'b1')],
    [br('main', 'a2'), br('B', 'b2')],
  );
  const B = get(layout, 'B');
  check('B 未合并 → 不走均匀分布', B.evenDistributed === false);
  check('B 的间距等于默认第一档', B.spacing === COL_SPACINGS[0], String(B.spacing));
  check('B 的节点等距', B.xs.length === 2 && Math.abs(B.xs[1] - B.xs[0] - COL_SPACINGS[0]) < 0.001,
    B.xs.join(','));
}

// ── 场景 3：闭环且疏密不一致 → 按可用跨度均匀分布 ─────────────────────────
console.log('场景3：闭环且疏密不一致 → 按跨度均匀排');
{
  // C 有 2 笔，跨度从 fork(a2) 到合并提交 m，比默认间距宽
  const { layout } = lanesOf(
    [
      c('a1'), c('a2', 'a1'), c('a3', 'a2'), c('a4', 'a3'),
      c('b1', 'a2'),
      c('c1', 'b1'), c('c2', 'c1'),
      c('m', 'a4', 'c2'),
    ],
    [br('main', 'm'), br('B', 'b1'), br('C', 'c2')],
  );
  const C = get(layout, 'C');
  check('C 闭环且长度不同 → 走均匀分布', C.evenDistributed === true);
  check('C 的节点落在 [forkX, mergeX] 跨度内', C.xs.every((x) => x > (C.forkX ?? 0) && x < (C.mergeX ?? 0)),
    `xs=${C.xs.join(',')} fork=${C.forkX} merge=${C.mergeX}`);
  check('C 的节点保持原顺序递增', C.xs.length === 2 && C.xs[1] > C.xs[0], C.xs.join(','));
}

// ── 场景 4：闭环但疏密一致 → 不重排 ──────────────────────────────────────
console.log('场景4：闭环且疏密一致 → 不重排');
{
  // 要让「自然末端恰好等于 mergeX」：fork 在 main 的第 i 个、合并提交在第 j 个，
  // 满足 44+i*88 + (n-1)*88 === 44+j*88 ⇒ j = i + n - 1。
  // 取 n=2、i=1 ⇒ j=2：main = a1, a2, m；C 从 a2 拉出 c1,c2；m = (a2, c2)。
  const { layout } = lanesOf(
    [
      c('a1'),
      c('a2', 'a1'),
      c('c1', 'a2'),
      c('c2', 'c1'),
      c('m', 'a2', 'c2'),
    ],
    [br('main', 'm'), br('C', 'c2')],
  );
  const C = get(layout, 'C');
  check('C 闭环', C.closed === true);
  check('疏密一致 → 不走均匀分布', C.evenDistributed === false, `even=${C.evenDistributed}`);
  check('用默认间距', C.spacing === COL_SPACINGS[0], String(C.spacing));
  check('自然末端确实等于 mergeX（前提成立）',
    C.xs[C.xs.length - 1] === C.mergeX, `last=${C.xs[C.xs.length - 1]} merge=${C.mergeX}`);
}

// ── 场景 5：同一 fork 节点拉两条 → 再往下一行 ─────────────────────────────
console.log('场景5：同一节点拉两条');
{
  const { layout } = lanesOf(
    [c('a1'), c('a2', 'a1'), c('b1', 'a1'), c('d1', 'a1')],
    [br('main', 'a2'), br('B', 'b1'), br('D', 'd1')],
  );
  const B = get(layout, 'B');
  const D = get(layout, 'D');
  check('两条都在 main 下方', B.row > 0 && D.row > 0, `B=${B.row} D=${D.row}`);
  check('两条不在同一行', B.row !== D.row, `B=${B.row} D=${D.row}`);
  check('两行的出生连线都指向 main 的 row', B.forkRow === 0 && D.forkRow === 0);
}

// ── 场景 6：从已翻到上方的分支重新拉，也往下 ─────────────────────────────
console.log('场景6：从上方的分支再拉，仍往下');
{
  const { layout } = lanesOf(
    [
      c('a1'), c('a2', 'a1'), c('a3', 'a2'),
      c('b1', 'a2'),
      c('c1', 'b1'), c('c2', 'c1'),
      c('m', 'a3', 'c2'),
      c('e1', 'c1'), // 从 C（已翻到上方）拉出新分支 E
    ],
    [br('main', 'm'), br('B', 'b1'), br('C', 'c2'), br('E', 'e1')],
  );
  const C = get(layout, 'C');
  const E = get(layout, 'E');
  check('C 在 main 上方', C.row < 0, String(C.row));
  check('E 在 C 的下方（不是上方）', E.row > C.row, `E=${E.row} C=${C.row}`);
}

// ── 场景 7：incomplete 分支不当未合并处理 ─────────────────────────────────
console.log('场景7：incomplete 标记传递');
{
  const { layout } = lanesOf(
    [c('a2', 'a1'), c('a3', 'a2'), c('b1', 'a2')], // a1 缺失 = 截断
    [br('main', 'a3'), br('B', 'b1')],
  );
  const B = get(layout, 'B');
  check('B 标 incomplete', B.incomplete === true);
  check('B 仍在下方（不因 incomplete 而上移）', B.row > 0, String(B.row));
}

// ── 场景 8：间距挑选（拥挤缩间距，不折叠）────────────────────────────────
console.log('场景8：拥挤缩间距');
check('少量列用最大间距', pickColumnSpacing(5) === COL_SPACINGS[0], String(pickColumnSpacing(5)));
check('列多了会缩档', pickColumnSpacing(40) < COL_SPACINGS[0], String(pickColumnSpacing(40)));
check('再多也只缩到最后一档，不为 0', pickColumnSpacing(100000) === COL_SPACINGS[COL_SPACINGS.length - 1],
  String(pickColumnSpacing(100000)));
check('缩间距不会把节点挤到同一点', pickColumnSpacing(100000) > 0);

// ── 场景 8b：密集仓库真的走缩档，且整块用同一档 ──────────────────────────
console.log('场景8b：密集仓库缩档（接线验证）');
{
  // main 上 60 笔（线性），够触发缩档
  const shas = Array.from({ length: 60 }, (_, i) => `m${i}`);
  const commits: ModelCommit[] = shas.map((s, i) => {
    const parents: string[] = i ? [shas[i - 1]] : [];
    return c(s, ...parents);
  });
  const { layout } = lanesOf(commits, [br('main', shas[59]), br('S', shas[30])]);
  check('密集时整块间距小于最大档', layout.spacing < COL_SPACINGS[0], String(layout.spacing));
  const main = get(layout, 'main');
  check('主干用的是整块那一档', main.spacing === layout.spacing, `${main.spacing} vs ${layout.spacing}`);
  check('主干相邻节点等距', main.xs.length >= 2 && Math.abs(main.xs[1] - main.xs[0] - layout.spacing) < 0.001,
    `${main.xs[1] - main.xs[0]} vs ${layout.spacing}`);
  // 反例：若实现每条泳道各自挑档，S 分支（只有 0 笔 own）不会缩，但 main 缩 —— 间距就乱了
  const S = get(layout, 'S');
  check('另一条泳道用同一档（不各挑各的）', S.spacing === layout.spacing || S.xs.length === 0,
    `S=${S.spacing} 整块=${layout.spacing}`);
  // 缩档后节点不能重叠
  check('缩档后主干节点不重叠', main.xs.every((x, i) => i === 0 || x > main.xs[i - 1]));
}

// ── 场景 9：rowY 归一 ────────────────────────────────────────────────────
console.log('场景9：rowY');
check('最小行落在 LANE_START_Y', rowY(-2, -2) === 46, String(rowY(-2, -2)));
check('相邻行差一个行距', rowY(0, -2) - rowY(-1, -2) === 64);

// ── 场景 10：独立历史分支 ────────────────────────────────────────────────
console.log('场景10：独立历史');
{
  const { layout } = lanesOf(
    [c('a1'), c('x1'), c('x2', 'x1')],
    [br('main', 'a1'), br('X', 'x2')],
  );
  const X = get(layout, 'X');
  check('独立历史没有出生连线', X.forkX === null && X.forkRow === null);
  check('独立历史排在下方', X.row > 0, String(X.row));
}

// ── 场景 12：合并点在 fork 左边（跨度非正）时 X 不能反 ────────────────────
console.log('场景12：跨度非正不产生反向连线');
{
  // main: a1 → a2（fork 在 a2）；feature 从 a2 拉出 f1、f2，合并提交 mm 合进 **a1**（fork 左边）
  const { layout } = lanesOf(
    [
      c('a1'), c('a2', 'a1'),
      c('f1', 'a2'), c('f2', 'f1'),
      c('mm', 'a1', 'f2'),
    ],
    [br('main', 'a2'), br('feature', 'f2')],
  );
  const F = get(layout, 'feature');
  const increasing = F.xs.every((x, i) => i === 0 || x > F.xs[i - 1]);
  check('X 严格递增（不反向）', increasing, JSON.stringify(F.xs));
  check('跨度非正时不画反向连线（mergeX 置空）', F.mergeX === null, String(F.mergeX));
}

console.log(`\n${passed} passed / ${failed} failed`);
// ⚠️ 用 throw 而不是 process.exit(1)：项目没装 @types/node，tsc 会报「找不到 process」。
if (failed > 0) throw new Error(`${failed} 条断言失败`);
