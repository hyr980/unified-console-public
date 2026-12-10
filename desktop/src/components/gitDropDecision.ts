/**
 * 拖拽落点的判定（纯函数，不碰 DOM / 后端）。
 *
 * 从 GitPage 里抽出来的原因：这段逻辑决定「会不会改到别的仓库」，
 * 必须能写可证伪断言 —— 光靠肉眼点不出来（2026-12-10 复审点名的「跨库误拖」）。
 *
 * 定案：**落到谁身上谁就是接收方** —— A 拖到 B 就是把 A 合进 B、更新 B、A 不动。
 * 前提：两个节点必须属于**同一个仓库**。
 */

export type DropDecision =
  | { kind: 'none' }
  | { kind: 'branch'; repo: string; fromSha: string }
  /** 落到某条本地分支的末端：按老规矩更新那条分支 */
  | { kind: 'merge'; repo: string; source: string; target: string }
  /** 落到历史中间节点：**另建一条新本地分支**再合并（定案 #4750），原分支不动 */
  | { kind: 'merge-into-commit'; repo: string; source: string; targetSha: string; targetShort: string }
  | { kind: 'choose-target'; repo: string; source: string; targets: string[] }
  | { kind: 'reject'; reason: string };

export interface DropBranch {
  name: string;
  head: string;
  remote: boolean;
}

export interface DropInput {
  dragKind: 'branch' | 'merge';
  fromRepo: string;
  fromSha: string;
  /** 松手时压到的仓库（没压到任何块就是 null） */
  targetRepo?: string | null;
  /** 松手时压到的节点 sha（没压到节点就是 null） */
  targetSha?: string | null;
  /** 按仓库取分支列表（本地 + 远端都在里面，函数内部自己滤远端） */
  branchesOf: (repo: string) => DropBranch[];
  /** 按仓库取提交列表（判断落点是不是这个仓库的提交） */
  commitsOf: (repo: string) => { sha: string }[];
}

export function decideDrop(input: DropInput): DropDecision {
  const { dragKind, fromRepo, fromSha, targetRepo, targetSha, branchesOf, commitsOf } = input;

  if (dragKind === 'branch') {
    // 建分支只看「从哪个节点拉出来的」，落点不影响落哪个库
    return { kind: 'branch', repo: fromRepo, fromSha };
  }

  if (!targetSha || !targetRepo) {
    return { kind: 'reject', reason: '没落在任何节点上，取消这次合并' };
  }

  // ⚠️ 核心判据：跨仓库一律拒。
  //    不拦的话，两个同源仓库（克隆 / fork）会有**相同的 SHA**，
  //    「在 A 库里找 targetSha」会找到 A 自己的某个分支末端 —— 结果在 A 库里合并了，
  //    用户却以为合到了 B。
  if (targetRepo !== fromRepo) {
    return {
      kind: 'reject',
      reason: '不能跨仓库合并：拖拽的两端必须属于同一个仓库',
    };
  }

  const local = branchesOf(fromRepo).filter((b) => !b.remote);
  const sources = local.filter((b) => b.head === fromSha);
  const source = sources.length === 1 ? sources[0].name : fromSha;
  const targets = local.filter((b) => b.head === targetSha).map((b) => b.name);
  if (targets.length > 1) return { kind: 'choose-target', repo: fromRepo, source, targets };
  const [target] = targets;
  if (target) {
    // 落到分支末端：按老规矩更新那条分支
    return { kind: 'merge', repo: fromRepo, source, target };
  }
  // 落到历史中间节点：必须是这个仓库里真实存在的提交，然后**另建一条新本地分支**再合并
  // （定案 #4750：在历史提交上直接合并只会得到游离提交，刷新就没了）
  if (!commitsOf(fromRepo).some((c) => c.sha === targetSha)) {
    return { kind: 'reject', reason: '落点不是这个仓库里的提交' };
  }
  return {
    kind: 'merge-into-commit',
    repo: fromRepo,
    source,
    targetSha,
    targetShort: targetSha.slice(0, 7),
  };
}
