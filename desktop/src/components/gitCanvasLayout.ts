/**
 * Git 无限画布的布局与格式化纯函数（2026-12-09）。
 *
 * 抽成纯函数的原因：布局要能脱离 React 单测，而且「轨道分配」这类逻辑
 * 写错了肉眼看不出来（节点会重叠或连线乱跳），必须有可证伪的判据。
 *
 * ⚠️ 这里**不做物理模拟**：节点固定不漂移，左旧右新，轨道按分支固定分配。
 *
 * ⚠️ 2026-12-10：行分配与列排布已挪到 gitBranchModel + gitLaneLayout。
 * 本文件保留几何常量、类型、时间格式化，以及把新布局输出摊成 GitCanvas
 * 在用的那个形状（pos / emptyGhosts / lanes）的 layoutRepoBlock / layoutCanvas。
 */

// ⚠️ 带 .ts 后缀：node --experimental-strip-types 的 ESM 解析要求显式扩展名，
//    tsconfig 开了 allowImportingTsExtensions，Vite 也能解析，所以两边都过。
import { buildBranchModel, type BranchModel } from './gitBranchModel.ts';
import { layoutLanes, rowY, type LaneLayout } from './gitLaneLayout.ts';
import {
  formatBranchSyncSuffix,
  resolveNodeSyncState,
  syncStateColor,
  syncStateLabel,
} from './gitVisualSystem.ts';

// ── 几何常量 ───────────────────────────────────────────────────────────────

/** 默认仓库列中相邻块的纵向间距（收紧单分支仓库之间的大片空白） */
export const REPO_GAP = 28;
/** 第一个仓库块的左上角 */
export const CANVAS_PAD_X = 80;
export const CANVAS_PAD_Y = 88;
/** 仓库块内部：提交列起点与步长（左旧右新，x 随列号递增） */
export const COL_START_X = 44;
export const COL_STEP_X = 88;
/** 轨道起点与行距 */
export const LANE_START_Y = 46;
export const LANE_STEP_Y = 64;
/** 节点半径 */
export const NODE_R = 5.5;
/** 拖出分支的触发阈值（像素，屏幕坐标） */
export const DRAG_BRANCH_THRESHOLD = 28;
/** 仓库块内边距 */
export const BLOCK_PAD = 16;
/** 块头高度 */
export const BLOCK_HEADER_H = 38;
/**
 * 每块最多画多少笔提交。
 *
 * ⚠️ 2026-12-09 实撞：不设上限时，一个 64 笔提交的仓库会排成 5.7 米宽的一条带，
 * 画布上挤成一条扁线、字全糊。所以这里截断，**并如实标出「还有多少笔没画」**
 * —— 不假装这就是全部。
 *
 * ⚠️ 2026-12-10：截断已去掉（定案第 2 节「密集节点不折叠」，拥挤时缩间距）。
 * 这个常量不再被任何地方使用，只留作历史记录；要删就整段删，别再引回去。
 */
export const MAX_COMMITS_PER_BLOCK = 24;

export interface CanvasCommit {
  tags?: string[];
  sha: string;
  short: string;
  parents: string[];
  author: string;
  authorEmail: string;
  date: string;
  subject: string;
  state?: 'both' | 'local' | 'remote';
}

export interface CanvasBranch {
  ref: string;
  name: string;
  head: string;
  remote: boolean;
  diverged?: boolean;
  ahead?: number;
  behind?: number;
}

export interface CanvasNodePos {
  x: number;
  y: number;
  lane: number;
  col: number;
}

export interface CanvasRepoBlock {
  /** 仓库路径（已登记的那个） */
  path: string;
  name: string;
  /** 当前分支 */
  branch: string;
  /** 本地路径展示串 */
  originNormalized?: string | null;
  commits: CanvasCommit[];
  branches: CanvasBranch[];
  /** 轨道名（按分配顺序），用于画轨道虚线 */
  lanes: string[];
  /** sha → 块内坐标 */
  pos: Map<string, CanvasNodePos>;
  /** 块在画布上的左上角 */
  x: number;
  y: number;
  width: number;
  height: number;
  /** 有未提交改动 → 画虚化节点 */
  dirty: boolean;
  /** 未提交文件数 */
  dirtyCount: number;
  /** 临时搁置列表（用于原位显示变灰的搁置节点及恢复） */
  stashes: Array<{ ref: string; branch: string; message: string }>;
  /** 临时搁置条数 */
  stashCount: number;
  /** 后端是否见过远端引用 —— false 时不标「仅本地」 */
  hasRemoteRefs: boolean;
  /** 本块实际用的列间距（拥挤时缩过档）；未提交节点位置要按它算 */
  spacing: number;
  /**
   * 没有分支主人的提交（合并第二父链带来的、只在远端分支上的、孤立提交）。
   *
   * 这些提交画在分支下面的兜底行里 —— **不能丢**，但也不该塞进任何分支行。
   */
  orphanShas: string[];
  /**
   * 「中间点合入后从目标哈希向右开的新延续」里的提交（定案 #4653 / #4743）。
   * 这些提交**不是孤儿**：它们属于目标分支的新延续，只是原分支不改、也不画闭环。
   */
  continuationShas: string[];
  /**
   * 分支名 → 该行在块内的 y 坐标。
   *
   * 未提交节点要落在**当前分支自己的行**上 —— 空分支的 head 指着父节点，
   * 直接用 tip.y 会把未提交节点画到父分支那一行、与父分支的后续节点重叠（#4749）。
   */
  branchLaneY: Record<string, number>;
  /** 冲突中的两个分支末端 sha（后端 merge-conflict 后填） */
  conflictTips?: [string, string];
  /** 超出 MAX_COMMITS_PER_BLOCK 被截掉的提交数（0 = 没截断，画的是全部） */
  truncatedCount: number;
  /**
   * 「还没有自己提交」的本地分支 + 它的虚化节点位置（块内坐标）。
   *
   * 老大 2026-12-09：从实节点拉出去一条线，末端一个虚节点；真提交第一笔才变实心。
   */
  emptyGhosts: Array<{ branch: CanvasBranch; fromX: number; fromY: number; x: number; y: number }>;
  /**
   * 新布局模型（gitBranchModel + gitLaneLayout）的原样输出，画布要用。
   *
   * ⚠️ 2026-12-10 补：这两个原先是 `as CanvasRepoBlock` 硬塞进去的，类型上不存在，
   * 画布读不到。现在写进接口，读的时候有类型。
   */
  branchModel: BranchModel;
  laneLayout: LaneLayout;
  /**
   * 历史不足（被后端 limit 截断）导致合并状态判不出来的分支名。
   *
   * dot #1288：标「合并状态未判定」，**不能当成未合并**。空数组 = 全部判得出来。
   */
  incompleteBranches: string[];
}

/**
 * 轨道分配：每个分支占一条道，同一提交的后继尽量留在同一条道。
 *
 * 规则：
 *   0. **main / master 独占 0 号道，并且它的第一父提交链整条都走 0 号道** ——
 *      老大 2026-12-09：main 分支只能是直的，不能因为别的分支先占了道就拐弯。
 *      （原来按分支名排序先到先得，`feat/...` 排在 `main` 前面，main 的旧提交就被挤到别的道上去了。）
 *   1. 其余分支头各分配独立轨道（按名字排序，保证每次渲染结果一致）
 *   2. 按时间从新到旧遍历：子节点已有轨道则父节点跟着走同一条，否则新开
 *   3. 合并提交的第一个父提交走主线，其余父提交开新道
 *
 * ⚠️ 必须按名字排序再分配：否则分支顺序一变轨道就换，节点会跳。
 */
export function assignLanes(commits: CanvasCommit[], branches: CanvasBranch[]): {
  laneOf: Map<string, number>;
  laneNames: string[];
  /** 分支名 → 它自己那条道的道号（空分支也有自己的道，不然就"没拉出去"） */
  branchLane: Map<string, number>;
} {
  const laneOf = new Map<string, number>();
  const laneNames: string[] = [];
  const branchLane = new Map<string, number>();
  const bySha = new Map(commits.map((c) => [c.sha, c]));

  // 0. main 先占 0 号道，并把它的第一父提交链整条钉在 0 号道上
  const main = branches.find((b) => !b.remote && isTrunkName(b.name));
  if (main) {
    laneOf.set(main.head, 0);
    laneNames.push(main.name);
    branchLane.set(main.name, 0);
    let cur = bySha.get(main.head);
    while (cur && cur.parents.length > 0) {
      const p = cur.parents[0];
      if (laneOf.has(p)) break;
      laneOf.set(p, 0);
      cur = bySha.get(p);
    }
  }

  // 1. 其余分支头各占一条道
  const sorted = [...branches].sort((a, b) => a.name.localeCompare(b.name));
  for (const b of sorted) {
    if (main && b.name === main.name) continue;
    if (!laneOf.has(b.head)) {
      const lane = laneNames.length;
      laneOf.set(b.head, lane);
      laneNames.push(b.name);
      branchLane.set(b.name, lane);
    } else if (!b.remote) {
      // ⚠️ 2026-12-09 修（老大：「拉出去…一个虚节点连着实节点」）：
      // 末端已经在别的道上的本地分支（新建的分支就是这种，它跟拉出来的那笔提交指向同一处），
      // 原来不给自己分道 —— 结果虚节点落在主干同一条道上，看着根本没"拉出去"。
      // 现在给它自己开一条道，末端那颗实节点不动。
      const lane = laneNames.length;
      laneNames.push(b.name);
      branchLane.set(b.name, lane);
    } else {
      // 远端分支跟着末端走，不额外开道（它不画虚节点）
      branchLane.set(b.name, laneOf.get(b.head)!);
    }
  }

  let next = laneNames.length;
  for (const c of commits) {
    if (!laneOf.has(c.sha)) {
      laneOf.set(c.sha, next++);
      // 新开的轨道没有名字，用提交短号占位
      if (laneNames.length < next) laneNames.push(c.short);
    }
    const myLane = laneOf.get(c.sha)!;
    c.parents.forEach((p, idx) => {
      if (!laneOf.has(p)) {
        laneOf.set(p, idx === 0 ? myLane : next++);
        if (laneNames.length < next) laneNames.push(p.slice(0, 7));
      }
    });
  }

  return { laneOf, laneNames, branchLane };
}

/** 主干分支名（main / master，不分大小写） */
export function isTrunkName(name: string): boolean {
  return /^(main|master)$/i.test(name.trim());
}

/** a 是不是 b 的祖先或就是 b（在给定的提交集合里沿着父提交找） */
export function isAncestorOrEqual(commits: CanvasCommit[], a: string, b: string): boolean {
  if (a === b) return true;
  const bySha = new Map(commits.map((c) => [c.sha, c]));
  const seen = new Set<string>();
  const queue = [b];
  while (queue.length > 0) {
    const cur = queue.shift()!;
    if (cur === a) return true;
    if (seen.has(cur)) continue;
    seen.add(cur);
    const c = bySha.get(cur);
    if (c) queue.push(...c.parents);
  }
  return false;
}

/**
 * 「还没有自己提交」的本地分支 —— 它的末端是别的本地分支末端的祖先（或就是同一个提交）。
 * 新建的分支就是这种：刚建时跟拉出来的那笔提交指向同一处。
 *
 * 主干（main/master）不算：它是主干线，不画虚化节点。
 *
 * 返回每条空分支的虚化节点位置：**末端右边一列、它自己那条道** ——
 * 老大 2026-12-09：「拉出去…一个虚节点连着实节点」，线是从实节点拉出来的另一条道，
 * 不是接着主干往右排。
 */
export function emptyBranchGhosts(
  commits: CanvasCommit[],
  branches: CanvasBranch[],
  pos: Map<string, CanvasNodePos>,
  branchLane: Map<string, number>,
): Array<{ branch: CanvasBranch; fromX: number; fromY: number; x: number; y: number }> {
  const locals = branches.filter((b) => !b.remote);
  const out: Array<{ branch: CanvasBranch; fromX: number; fromY: number; x: number; y: number }> = [];
  const taken = new Set<string>();
  // 已经被真节点占掉的格子：空分支的虚节点不能压在真节点上
  for (const p of pos.values()) taken.add(`${p.x}:${p.y}`);
  for (const b of locals) {
    if (isTrunkName(b.name)) continue;
    const p = pos.get(b.head);
    if (!p) continue; // 末端被截断没画出来，就不画虚节点
    const empty = locals.some((o) => o !== b && isAncestorOrEqual(commits, b.head, o.head));
    if (!empty) continue;
    const lane = branchLane.get(b.name) ?? p.lane;
    const x = COL_START_X + (p.col + 1) * COL_STEP_X;
    const y = LANE_START_Y + lane * LANE_STEP_Y;
    // 两条空分支落在同一个点上 —— 只画一个，别叠在一起
    const key = `${x}:${y}`;
    if (taken.has(key)) continue;
    taken.add(key);
    out.push({ branch: b, fromX: p.x, fromY: p.y, x, y });
  }
  return out;
}

/**
 * 排一个仓库块：算每笔提交的块内坐标、块尺寸、块在画布上的位置。
 *
 * ⚠️ 2026-12-10 接入新布局模型（gitBranchModel + gitLaneLayout）。
 * 旧实现是「每个提交一条固定道 + 全局按时间编列号」，没有分支实体，所以定案的
 * 「闭环后整条分支移到目标上方」「按可用跨度均匀分布」无处安放。
 * 现在行分配与列排布都走 gitLaneLayout，本函数只负责把它的输出摊成
 * GitCanvas 已经在用的那个形状（pos / emptyGhosts / lanes 等），导出签名不变。
 *
 * @param index 第几个块（决定 x 偏移）
 * @param previousRight 前面所有块的右边界（用于累加 x）
 */
export function layoutRepoBlock(input: {
  path: string;
  name: string;
  branch: string;
  originNormalized?: string | null;
  commits: CanvasCommit[];
  branches: CanvasBranch[];
  dirty: boolean;
  dirtyCount: number;
  stashes?: Array<{ ref: string; branch: string; message: string }>;
  stashCount?: number;
  hasRemoteRefs: boolean;
  conflictTips?: [string, string];
  index: number;
  previousRight: number;
  /**
   * 右键位置的世界 x ——「从右键位置向右展开」（定案第 1 节）。
   *
   * 给了就尽量让这个块从那儿开始摆；但**不压已有块**：
   * 实际 x = max(默认位置, anchorX)。所以右键点得比现有块靠右时新块从那儿展开，
   * 点在已有块中间时新块排到现有块右边（不叠在一起）。
   */
  anchorX?: number;
}): CanvasRepoBlock {
  // 不再截断：定案第 2 节「密集节点不折叠」，拥挤时缩间距（见 gitLaneLayout.pickColumnSpacing）。
  const visible = input.commits;
  const model = buildBranchModel(visible, input.branches);
  const laneLayout = layoutLanes(model.branches);

  // 分支实体 → 提交坐标。col 用「该分支内序号」，lane 用归一后的行号（负行号从 0 起）。
  const pos = new Map<string, CanvasNodePos>();
  const laneNames: string[] = [];
  const entityByName = new Map(model.branches.map((b) => [b.name, b]));
  for (const p of laneLayout.branches) {
    const entity = entityByName.get(p.name);
    if (!entity) continue;
    const lane = p.row - laneLayout.minRow;
    laneNames.push(p.name);
    entity.ownShas.forEach((sha, i) => {
      pos.set(sha, { x: p.xs[i], y: rowY(p.row, laneLayout.minRow), lane, col: i });
    });
  }

  // ── 中间点合入后的「新延续」（定案 #4653 / #4742 / #4743）─────────────────
  //
  // 场景：C 合进 main 的**中间节点**（不是末端）。合并提交 m 的第一父 p 在某分支链上，
  // 但 m 自己不在那条链上 ⇒ 它没有分支主人。
  // 定案要求：**从目标哈希 p 向右开一条新延续**，原目标分支不改、不画闭环。
  // ⚠️ 不能用下面的「孤立兜底行」代替 —— 兜底行只是不丢节点，不是这条语义。
  let nextLane =
    laneLayout.branches.length > 0
      ? Math.max(...laneLayout.branches.map((b) => b.row)) - laneLayout.minRow + 1
      : 0;
  const continuationShas = new Set<string>();
  for (const c of visible) {
    if (pos.has(c.sha)) continue; // 有分支主人
    if (c.parents.length < 2) continue; // 只看合并提交
    const p = pos.get(c.parents[0]);
    if (!p) continue; // 第一父没坐标（截断）→ 留给兜底行，不猜
    // 以 m 为第一父、继续往后接的提交也属于这条延续（同一行向右）
    const chain: CanvasCommit[] = [c];
    const seen = new Set<string>([c.sha]);
    let cursor = c.sha;
    for (;;) {
      const next = visible.find((x) => !seen.has(x.sha) && !pos.has(x.sha) && x.parents[0] === cursor);
      if (!next) break;
      seen.add(next.sha);
      chain.push(next);
      cursor = next.sha;
    }
    const lane = nextLane - laneLayout.minRow;
    chain.forEach((cc, i) => {
      pos.set(cc.sha, {
        // 从目标哈希的**右边一列**开始向右 —— 同一列是目标节点自己
        x: p.x + (i + 1) * laneLayout.spacing,
        y: rowY(nextLane + laneLayout.minRow, laneLayout.minRow),
        lane,
        col: i,
      });
      continuationShas.add(cc.sha);
    });
    nextLane += 1;
  }

  // ⚠️ 2026-12-10 R2 复审（第 5 项）：分支模型只给「本地分支第一条父链」上的提交分配主人。
  //    合并第二父链带进来的提交、只在远端分支上的提交、以及任何不在链上的孤立提交，
  //    原来在这里**没有坐标** —— 画布上直接消失，节点被吞掉。
  //    现在给它们一条兜底行（排在所有分支下面一行，按时间旧→新），既不丢节点，也不动分支行。
  const orphans = visible
    .filter((c) => !pos.has(c.sha))
    .sort((a, b) => (a.date ?? '').localeCompare(b.date ?? ''));
  // 孤儿兜底行排在「新延续」用掉的行之后，别和延续抢同一行
  const orphanLane = nextLane;
  orphans.forEach((c, i) => {
    pos.set(c.sha, {
      x: COL_START_X + i * laneLayout.spacing,
      y: rowY(orphanLane + laneLayout.minRow, laneLayout.minRow),
      lane: orphanLane,
      col: i,
    });
  });

  // 空分支的虚节点（拉出去还没提交过的分支）：在来源节点正下方占位，虚线连回 fork。
  // 与新分支第一笔真实提交的落点（gitLaneLayout startX = forkX）完全一致，
  // 从而保证虚线与实线几何完全统一，首提后原位变实不跳动。
  const emptyGhosts: CanvasRepoBlock['emptyGhosts'] = [];
  const taken = new Set<string>();
  for (const p of laneLayout.branches) {
    const entity = entityByName.get(p.name);
    if (!entity || entity.ownShas.length > 0) continue; // 有自己提交的分支不画虚节点
    if (p.forkX === null || p.forkRow === null) continue; // 独立历史没有出生点
    const x = p.forkX;
    const y = rowY(p.row, laneLayout.minRow);
    const key = `${x}:${y}`;
    if (taken.has(key)) continue; // 两条空分支落在同一点只画一个
    taken.add(key);
    const branch = input.branches.find((b) => b.name === p.name);
    if (!branch) continue;
    emptyGhosts.push({
      branch,
      fromX: p.forkX,
      fromY: rowY(p.forkRow, laneLayout.minRow),
      x,
      y,
    });
  }

  // 尺寸：按实际坐标算，不靠列数估算（均匀分布的泳道列距不等于默认间距）。
  let maxX = COL_START_X;
  let maxY = LANE_START_Y;
  for (const p of pos.values()) {
    maxX = Math.max(maxX, p.x);
    maxY = Math.max(maxY, p.y);
  }
  for (const g of emptyGhosts) {
    maxX = Math.max(maxX, g.x);
    maxY = Math.max(maxY, g.y);
  }
  // 未提交或临时搁置占位节点会再往右一列
  const stashCount = input.stashCount ?? input.stashes?.length ?? 0;
  if (input.dirty || stashCount > 0) maxX += laneLayout.spacing;

  const width = maxX + laneLayout.spacing + BLOCK_PAD;
  const isSingleRow = maxY <= LANE_START_Y;
  const graphHeight = maxY + (isSingleRow ? 30 : 40);
  const height = BLOCK_HEADER_H + graphHeight + BLOCK_PAD;

  const baseX = input.index === 0 ? CANVAS_PAD_X : input.previousRight + REPO_GAP;
  // 「从右键位置向右展开」：给 anchorX 就尽量从那儿开始，但不压已有块。
  const x = input.anchorX === undefined ? baseX : Math.max(baseX, input.anchorX);

  return {
    path: input.path,
    name: input.name,
    branch: input.branch,
    originNormalized: input.originNormalized ?? null,
    commits: visible,
    branches: input.branches,
    lanes: laneNames,
    pos,
    x,
    y: CANVAS_PAD_Y,
    width,
    height,
    dirty: input.dirty,
    dirtyCount: input.dirtyCount,
    stashes: input.stashes ?? [],
    stashCount,
    hasRemoteRefs: input.hasRemoteRefs,
    conflictTips: input.conflictTips,
    // 不再截断，这个字段恒为 0 —— 保留字段是因为 GitCanvas 还在读它。
    truncatedCount: 0,
    emptyGhosts,
    /** 本块实际用的列间距（拥挤时缩过档）—— 未提交节点要按它算，不能硬用默认列距 */
    spacing: laneLayout.spacing,
    orphanShas: orphans.map((c) => c.sha),
    continuationShas: [...continuationShas],
    branchLaneY: Object.fromEntries(
      laneLayout.branches.map((p) => [p.name, rowY(p.row, laneLayout.minRow)]),
    ),
    /** 新模型给画布的额外信息（旧的 CanvasRepoBlock 没有这几个字段） */
    laneLayout,
    branchModel: model,
    // 历史不足 ⇒ 合并状态判不出来（dot #1288）。只收判不出来的那些，closed/已合的分支不算。
    incompleteBranches: model.branches.filter((b) => b.incomplete).map((b) => b.name),
  };
}

export interface RepoOrigin {
  x: number;
  y: number;
}

/** Keep existing repository order; append new repositories below the current column. */
export function layoutCanvas(
  repos: Array<{
    path: string;
    name: string;
    branch: string;
    originNormalized?: string | null;
    commits: CanvasCommit[];
    branches: CanvasBranch[];
    dirty: boolean;
    dirtyCount: number;
    stashes?: Array<{ ref: string; branch: string; message: string }>;
    stashCount?: number;
    hasRemoteRefs: boolean;
    conflictTips?: [string, string];
  }>,
  previous: ReadonlyMap<string, RepoOrigin> = new Map(),
): { blocks: CanvasRepoBlock[]; width: number; height: number } {
  const existing = repos.filter((repo) => previous.has(repo.path))
    .sort((a, b) => previous.get(a.path)!.y - previous.get(b.path)!.y);
  const added = repos.filter((repo) => !previous.has(repo.path));
  let nextY = CANVAS_PAD_Y;
  const blocks = [...existing, ...added].map((repo) => {
    const block = layoutRepoBlock({ ...repo, index: 0, previousRight: 0 });
    block.x = CANVAS_PAD_X;
    block.y = nextY;
    nextY += block.height + REPO_GAP;
    return block;
  });
  const width = Math.max(CANVAS_PAD_X * 2, ...blocks.map((block) => block.x + block.width + CANVAS_PAD_X));
  const height = Math.max(400, ...blocks.map((block) => block.y + block.height + CANVAS_PAD_Y));
  return { blocks, width, height };
}

// ── 时间格式化 ─────────────────────────────────────────────────────────────

/**
 * 完整时间：`2026-12-08 16:20:34 UTC+08:00`。
 *
 * ⚠️ 老大要求「时间得全一点」—— 节点和悬浮都要到年月日时分秒 + 时区。
 * 后端给的是 ISO8601（`2026-12-08T16:20:34+08:00`），这里只做展示换算，不改语义。
 */
/** Each hit area stops before the midpoint to its closest visible neighbor. */
export function commitHitLimits(
  positions: ReadonlyMap<string, { x: number; y: number }>,
  otherNodes: ReadonlyArray<{ x: number; y: number }> = [],
): Map<string, number> {
  const limits = new Map<string, number>();
  const nodes = [...positions];
  for (let i = 0; i < nodes.length; i++) {
    const [sha, point] = nodes[i];
    let nearest = limits.get(sha) ?? Infinity;
    for (let j = i + 1; j < nodes.length; j++) {
      const [peer, position] = nodes[j];
      const distance = Math.hypot(point.x - position.x, point.y - position.y);
      nearest = Math.min(nearest, distance);
      limits.set(peer, Math.min(limits.get(peer) ?? Infinity, distance));
    }
    for (const position of otherNodes) {
      nearest = Math.min(nearest, Math.hypot(point.x - position.x, point.y - position.y));
    }
    limits.set(sha, nearest);
  }
  return limits;
}

export function commitHitRadius(nearest: number, zoom: number): number {
  return Math.max(0, Math.min(nearest / 2 - 0.75, Math.max(NODE_R + 2, 11 / zoom)));
}

/** Reserve screen space for the few visible captions, highest priority first. */
export function commitCaptions(
  commits: CanvasCommit[], positions: ReadonlyMap<string, { x: number; y: number }>,
  zoom: number, current: string | undefined, selected: string | null | undefined,
  hovered: string | null | undefined, pending: boolean,
  branchWidths: ReadonlyMap<string, number> = new Map(),
) {
  const labels = new Map<string, { subject: string; meta: string; end: boolean; offset: number }>();
  const occupied: Array<{ left: number; right: number; y: number }> = [];
  const recent = commits.slice(0, 3);
  const candidates = new Set([hovered, selected, current, ...recent.map(c => c.sha)]);
  for (const sha of candidates) {
    if (!sha) continue;
    const point = positions.get(sha);
    if (!point) continue;
    const c = recent.find(item => item.sha === sha) ?? commits.find(item => item.sha === sha);
    if (!c) continue;
    let end = sha === current && pending;
    const important = sha === current || sha === selected || sha === hovered;
    const chars = Array.from(c.subject.trim() || c.short);
    const limit = important ? 20 : 11;
    const subject = chars.length > limit ? chars.slice(0, limit - 1).join('') + '…' : chars.join('');
    const meta = important && zoom >= 1.05
      ? [Array.from(c.author).slice(0, 12).join(''), c.date?.slice(5, 16).replace('T', ' ')].filter(Boolean).join(' · ')
      : '';
    const width = Math.max(Array.from(subject).length * 13, meta.length * 9);
    const y = point.y * zoom;
    const x = point.x * zoom;
    let right = x + (end ? -5 : width / 2);
    // Leave room for the branch chip above the next row (including its tag).
    for (const [tip, chipWidth] of branchWidths) {
      const below = positions.get(tip);
      if (!below || below.y <= point.y || (below.y - point.y) * zoom > (meta ? 95 : 80)) continue;
      const edge = below.x * zoom - chipWidth / 2 - 8;
      if (edge < right && edge + chipWidth + 16 > right - width) {
        right = Math.min(x - 5, edge);
        end = true;
      }
    }
    if (right < x - 110) continue;
    const left = right - width;
    if (occupied.some(r => Math.abs(y - r.y) < 38 && left < r.right + 12 && right > r.left - 12)) continue;
    occupied.push({ left, right, y });
    labels.set(sha, { subject, meta, end, offset: end ? right - x : 0 });
  }
  return labels;
}

/** Route between rows near the child, leaving the parent lane readable. */
export function commitEdgePath(from: { x: number; y: number }, to: { x: number; y: number }): string {
  const start = `M ${from.x} ${from.y}`;
  if (from.y === to.y || from.x === to.x) return `${start} L ${to.x} ${to.y}`;

  const direction = Math.sign(to.x - from.x);
  const approach = Math.min(42, Math.abs(to.x - from.x));
  const bend = to.x - approach * direction;
  const mid = bend + approach * direction / 2;
  return `${start} H ${bend} C ${mid} ${from.y}, ${mid} ${to.y}, ${to.x} ${to.y}`;
}

export function formatFullTime(iso: string): string {
  if (!iso) return '';
  const m = /^(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2}):(\d{2})(.*)$/.exec(iso.trim());
  if (!m) return iso; // 认不出的格式原样返回，不猜
  const [, y, mo, d, h, mi, s, tz] = m;
  const offset = tz && tz !== 'Z' ? tz.replace(':', '') : '';
  const zone = offset ? `UTC${offset}` : tz === 'Z' ? 'UTC' : '';
  return `${y}-${mo}-${d} ${h}:${mi}:${s}${zone ? ` ${zone}` : ''}`;
}

// ── 同步状态配色与标签（统一走 gitVisualSystem） ───────────────────────────

export function nodeStateColor(
  state: CanvasCommit['state'],
  hasRemoteRefs: boolean,
  isDivergedTip = false,
): string {
  return syncStateColor(resolveNodeSyncState(state, hasRemoteRefs, isDivergedTip));
}

export function nodeStateLabel(
  state: CanvasCommit['state'],
  hasRemoteRefs: boolean,
  isDivergedTip = false,
): string {
  return syncStateLabel(resolveNodeSyncState(state, hasRemoteRefs, isDivergedTip));
}

export function branchStateSuffix(b: CanvasBranch): string {
  return formatBranchSyncSuffix(b);
}

/**
 * 未提交虚化节点的位置（块内坐标）。没有可画的（工作区干净）返回 null。
 *
 * ⚠️ 2026-12-10 复审抓到的真问题：原来在 commits.length === 0 时直接 return null，
 * 于是**空仓（刚 init 还没首提）有未跟踪文件时画不出未提交节点** —— 用户看不到「有东西可提交」。
 * 现在空仓放在第一列第一行。
 *
 * ⚠️ 另一处：位置按本块**实际列距**（拥挤时缩过档）算，不能硬用默认 COL_STEP_X，
 * 否则密集仓库里未提交节点会跑到别的列上。
 */
export function uncommittedNodePosition(input: {
  dirty: boolean;
  branch: string;
  commits: Array<{ sha: string }>;
  branches: Array<{ name: string; head: string; remote: boolean }>;
  /** 已排好的节点坐标（必须有 x/y —— 均匀分布时列距不等于默认列距） */
  pos: Map<string, { lane: number; col: number; x: number; y: number }>;
  /** 本块实际列间距 */
  spacing: number;
  /**
   * 当前分支**自己那一行**的 y（空分支时 tip 在父行，必须用它纠正）。
   */
  currentLaneY?: number;
}): { x: number; y: number } | null {
  if (!input.dirty) return null;

  // 空仓：没有提交可参照，放第一列第一行
  if (input.commits.length === 0) return { x: COL_START_X, y: LANE_START_Y };

  // ⚠️ 接**末端节点的真实坐标**（2026-12-10 R3 复审）：不能拿 col/lane 重算 ——
  //   闭环且疏密不一致时列距会被重新分配，重算出来的 x 会落在别的列上。
  const cur = input.branches.find((b) => !b.remote && b.name === input.branch);
  const tip = cur ? input.pos.get(cur.head) : undefined;
  // 空分支尚未产生自己的提交时（当前分支行 !== tip.y），未提交节点落在来源节点正下方（与虚节点及首提同位），
  // 已有独立提交时落在末端右侧一列。
  if (tip) {
    const laneY = input.currentLaneY ?? tip.y;
    const isEmptyBranch = laneY !== tip.y;
    return { x: isEmptyBranch ? tip.x : tip.x + input.spacing, y: laneY };
  }

  // 认不出当前分支（detached HEAD 之类）→ 退回「最右那笔提交」
  let maxX = Number.NEGATIVE_INFINITY;
  let maxY = LANE_START_Y;
  for (const c of input.commits) {
    const p = input.pos.get(c.sha);
    if (p && p.x > maxX) {
      maxX = p.x;
      maxY = p.y;
    }
  }
  if (!Number.isFinite(maxX)) return { x: COL_START_X, y: LANE_START_Y };
  return { x: maxX + input.spacing, y: maxY };
}
