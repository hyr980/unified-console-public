/**
 * Git 画布的行分配与列排布（2026-12-10）。
 *
 * 纯函数、零 import、不碰 DOM —— 跟 gitBranchModel 一样能用
 * `node --experimental-strip-types` 直接跑断言验几何关系，不靠肉眼。
 *
 * 口径来源：
 *   · 定案第 2 节：main 固定一行从左往右、不上下移动；普通分支同样水平延伸；
 *     密集节点**不折叠**，拥挤时缩间距；合并后的分支与目标长度不同时，
 *     按可用跨度、原顺序重新均匀分布。
 *   · 定案第 3 节：合进目标末端形成闭环时，合完的那条分支移到实际合入的分支上方，
 *     出生连线保留（比如 A 拉出 B、B 拉出 C，C 合进 A 就移到 A 上方；
 *     C 的起点仍连 B，B 不跟着移）。未合并分支在下面。
 *   · 定案第 2 节：从节点向下拖建分支，新分支起点在该节点正下方；
 *     同一节点再拉一条放到再下一行；即使从已经翻到上方的分支重新拉，也往下。
 *   · dot #1285：未合并用默认间距；闭环后仅疏密不一致时，按原顺序在可用跨度内均匀排。
 *   · dot #1288：历史不足标「合并状态未判定」，别当未合并。
 */

import type { BranchEntity } from './gitBranchModel.ts';

// ── 几何常量 ───────────────────────────────────────────────────────────────

/** 默认列间距（像素，块内坐标） */
export const COL_START_X = 44;
/** 拥挤时逐档缩小的列间距；最后一档是下限，再挤也不折叠 */
export const COL_SPACINGS = [88, 66, 44, 22];
/** 一条泳道超过这个宽度就开始缩间距（不折叠、不截断） */
export const MAX_LANE_W = 1408;
export const LANE_START_Y = 46;
export const LANE_STEP_Y = 64;
export const NODE_R = 5.5;

/** 按最宽那条泳道的列数挑间距：能放下就用大的，放不下逐档缩 */
export function pickColumnSpacing(maxCols: number): number {
  const gaps = Math.max(0, maxCols - 1);
  for (const s of COL_SPACINGS) if (gaps * s <= MAX_LANE_W) return s;
  return COL_SPACINGS[COL_SPACINGS.length - 1];
}

export interface PlacedBranch {
  name: string;
  /** 行号；主干固定 0。闭环分支会移到目标上方，所以可能出现负数 */
  row: number;
  /** 本分支自己的提交在块内的 x（旧 → 新，与 ownShas 同序） */
  xs: number[];
  /** 出生连线起点：fork 那个提交在父分支上的 x；独立历史为 null */
  forkX: number | null;
  forkRow: number | null;
  /** 合入连线终点：合并提交在目标分支上的 x；没合为 null */
  mergeX: number | null;
  mergeRow: number | null;
  closed: boolean;
  /** 历史不足，合并状态判不出来 —— 界面要标「合并状态未判定」 */
  incomplete: boolean;
  /** 这条泳道实际用的列间距（闭环且疏密不一致时是按跨度均分的，不等于默认间距） */
  spacing: number;
  /** 闭环且疏密不一致 → 走了「按可用跨度均匀分布」 */
  evenDistributed: boolean;
}

export interface LaneLayout {
  branches: PlacedBranch[];
  minRow: number;
  maxRow: number;
  /** 本次布局用的默认列间距 */
  spacing: number;
}

/**
 * 给分支分配行与列。
 *
 * @param branches gitBranchModel.buildBranchModel 的结果（只看本地分支）
 * @param xOfCommit 可选：提交 sha → 它在块内的 x。合并提交若不在任何分支的 ownShas 里
 *                  （合进中间节点产生的悬空合并），用这个回调取它的 x；不传就按目标分支末端处理。
 */
export function layoutLanes(branches: BranchEntity[]): LaneLayout {
  const byName = new Map(branches.map((b) => [b.name, b]));

  // 全局统一挑一档间距（拥挤缩间距、不折叠不截断）。
  // ⚠️ 必须整个块用同一档：各泳道间距不同会让「同一列」在不同行错位，连线跟着歪。
  const maxOwn = branches.reduce((m, b) => Math.max(m, b.ownShas.length), 0);
  const baseSpacing = pickColumnSpacing(maxOwn);

  // 依赖顺序：父分支先于子分支；闭环分支还要等目标分支先摆好。
  const placed = new Map<string, PlacedBranch>();
  const usedRows = new Set<number>();
  const sameFork = new Map<string, number>(); // fork 提交 → 已从它拉出几条
  const aboveTarget = new Map<string, number>(); // 目标分支 → 已移到它上方的条数

  const trunk = branches.find((b) => b.name === 'main' || b.name === 'master') ?? branches[0];

  const placeTrunk = (b: BranchEntity) => {
    const xs = b.ownShas.map((_, i) => COL_START_X + i * baseSpacing);
    placed.set(b.name, {
      name: b.name,
      row: 0,
      xs,
      forkX: null,
      forkRow: null,
      mergeX: null,
      mergeRow: null,
      closed: false,
      incomplete: b.incomplete,
      spacing: baseSpacing,
      evenDistributed: false,
    });
    usedRows.add(0);
  };

  if (trunk) placeTrunk(trunk);

  const forkXOf = (b: BranchEntity): { x: number | null; row: number | null } => {
    if (!b.forkFrom || !b.forkBranch) return { x: null, row: null };
    const parent = placed.get(b.forkBranch);
    if (!parent) return { x: null, row: null };
    const parentEntity = byName.get(b.forkBranch)!;
    const idx = parentEntity.ownShas.indexOf(b.forkFrom);
    // fork 提交可能不在父分支的 ownShas 里（父分支自己也是空的）—— 那就接在父分支末端
    const x = idx >= 0 ? parent.xs[idx] : parent.xs.length ? parent.xs[parent.xs.length - 1] : COL_START_X;
    return { x, row: parent.row };
  };

  const place = (b: BranchEntity) => {
    const { x: forkX, row: forkRow } = forkXOf(b);
    const n = b.ownShas.length;

    // ── 行 ──
    let row: number;
    if (b.closed && b.mergedIntoBranch && placed.has(b.mergedIntoBranch)) {
      // 闭环：整条移到实际合入的分支上方（定案 3.9）
      const t = placed.get(b.mergedIntoBranch)!;
      row = t.row - 1 - (aboveTarget.get(b.mergedIntoBranch) ?? 0);
      while (usedRows.has(row)) row -= 1;
      aboveTarget.set(b.mergedIntoBranch, (aboveTarget.get(b.mergedIntoBranch) ?? 0) + 1);
    } else {
      // 未合并（含 incomplete）：在 fork 节点正下方；同一节点再拉一条再往下一行
      const base = forkRow ?? 0;
      row = base + 1 + (b.forkFrom ? (sameFork.get(b.forkFrom) ?? 0) : 0);
      if (b.forkFrom) sameFork.set(b.forkFrom, (sameFork.get(b.forkFrom) ?? 0) + 1);
      while (usedRows.has(row)) row += 1;
    }
    usedRows.add(row);

    // ── 列 ──
    const startX = forkX ?? COL_START_X;
    let xs: number[];
    let spacing = baseSpacing;
    let evenDistributed = false;
    let mergeX: number | null = null;
    let mergeRow: number | null = null;

    const target = b.mergedIntoBranch ? placed.get(b.mergedIntoBranch) : undefined;
    if (b.mergedInto && target) {
      const targetEntity = byName.get(b.mergedIntoBranch!)!;
      const idx = targetEntity.ownShas.indexOf(b.mergedInto);
      mergeX = idx >= 0 ? target.xs[idx] : target.xs.length ? target.xs[target.xs.length - 1] : null;
      mergeRow = target.row;
    }

    const naturalLast = startX + Math.max(0, n - 1) * baseSpacing;
    // ⚠️ 2026-12-10 R3 复审：均匀分布的跨度必须是**正的且够分**。
    //   合并点在 fork 点左边（或正好同一个位置）时 span <= 0：
    //   X 会递减（拓扑反了）或整列重合。这种情况退回默认间距，并放弃那条会反向的连线。
    const span = mergeX !== null ? mergeX - startX : 0;
    const canEven = b.closed && n > 0 && mergeX !== null && naturalLast !== mergeX && span > n;
    if (canEven) {
      // 闭环且疏密不一致：按可用跨度 [forkX, mergeX]、原顺序均匀分布（dot #1285）。
      // ⚠️ 断言抓到的坑：最后一个节点不能压在 mergeX 上 —— 那是合并提交自己的位置，
      //   压上去两个节点就重叠了。所以跨度切成 n+1 段，节点落在内部，末段留给合并提交。
      xs = b.ownShas.map((_, i) => startX + ((i + 1) * span) / (n + 1));
      spacing = span / (n + 1);
      evenDistributed = true;
    } else {
      xs = b.ownShas.map((_, i) => startX + i * baseSpacing);
      // 跨度不够均分时不画反向连线（合并点仍在目标上，但这条分支按默认间距摆）
      if (mergeX !== null && span <= n) mergeX = null;
    }

    placed.set(b.name, {
      name: b.name,
      row,
      xs,
      forkX,
      forkRow,
      mergeX,
      mergeRow,
      closed: b.closed,
      incomplete: b.incomplete,
      spacing,
      evenDistributed,
    });
  };

  // 反复扫到不能再摆：父分支/目标分支没摆好就跳过，下一轮再试
  let guard = 0;
  const order = [...branches].sort((a, b) => a.name.localeCompare(b.name));
  while (placed.size < branches.length && guard++ < 200) {
    let progressed = false;
    for (const b of order) {
      if (placed.has(b.name)) continue;
      if (b.forkBranch && !placed.has(b.forkBranch)) continue;
      if (b.closed && b.mergedIntoBranch && !placed.has(b.mergedIntoBranch)) continue;
      place(b);
      progressed = true;
    }
    if (!progressed) break; // 剩下的分支依赖链断了，别死循环
  }

  const list = branches.map((b) => placed.get(b.name)).filter((p): p is PlacedBranch => !!p);
  let minRow = 0;
  let maxRow = 0;
  for (const p of list) {
    minRow = Math.min(minRow, p.row);
    maxRow = Math.max(maxRow, p.row);
  }
  return { branches: list, minRow, maxRow, spacing: baseSpacing };
}

/** 行号 → 块内 y（把负行号归一到 0 起） */
export function rowY(row: number, minRow: number): number {
  return LANE_START_Y + (row - minRow) * LANE_STEP_Y;
}
