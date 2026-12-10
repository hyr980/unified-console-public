/**
 * Git 画布的分支实体模型（2026-12-10）。
 *
 * 抽出来的原因：定案要「闭环后整条分支移到实际合入的分支上方」「合入中间节点从目标
 * 哈希开新延续」，这些都以「分支」为单位；而旧布局只有 Map<sha, lane>，没有分支实体。
 *
 * ⚠️ 本文件是纯函数、零 import、不碰 DOM —— 这样能用
 * `node --experimental-strip-types` 直接跑断言验几何关系，不靠肉眼。
 *
 * 口径来源：
 *   · dot #1285：未合并分支用默认间距；闭环后仅疏密不一致时按原顺序在可用跨度内均匀排。
 *   · dot #1288：本轮不改后端；历史不足（被 limit 截断）时标「合并状态未判定」，
 *     **不能当成未合并**。
 */

/** 只取本模块用得到的字段，调用方传更宽的对象没问题 */
export interface ModelCommit {
  sha: string;
  parents: string[];
}

export interface ModelBranch {
  name: string;
  head: string;
  remote: boolean;
}

export interface BranchEntity {
  name: string;
  remote: boolean;
  head: string;
  /** 本分支自己的提交，从旧到新（不含 fork 点，那属于父分支） */
  ownShas: string[];
  /** 从哪个提交拉出来的（属于父分支）；主干或独立历史为 null */
  forkFrom: string | null;
  /** 父分支名；null 表示主干或独立历史 */
  forkBranch: string | null;
  /** 合进了哪个合并提交；null = 没合，或历史不足判不出来（看 incomplete） */
  mergedInto: string | null;
  /** 合入的目标分支名 */
  mergedIntoBranch: string | null;
  /** 合进目标末端形成闭环（目标分支 head 恰好等于那个合并提交） */
  closed: boolean;
  /** 历史被截断，合并状态判不出来 —— 界面要标「合并状态未判定」，不能当未合并 */
  incomplete: boolean;
}

export interface BranchModel {
  branches: BranchEntity[];
  /** sha → 拥有它的分支名 */
  ownerOf: Map<string, string>;
  /** sha → 提交 */
  bySha: Map<string, ModelCommit>;
  /** 提交集里有没有父提交缺失（= 历史被 limit 截断） */
  truncated: boolean;
}

/** 主干分支名（main / master，不分大小写） */
export function isTrunkName(name: string): boolean {
  return /^(main|master)$/i.test(name.trim());
}

/**
 * 从提交图算出每个分支的实体。
 *
 * 归属规则（多分支共享的提交归谁）：
 *   沿各分支的**第一父链**从 head 往回走；某个提交同时出现在多条链上时，
 *   归「离自己 head 最近」的那条链（步数最少）。理由：C 从 B 拉出来时，
 *   共享的那段 B 的提交离 B.head 更近，所以归 B；C 只拿到自己那段。
 *   步数相同时主干优先，再按分支名排序，保证每次渲染结果一致。
 *
 * 合并判定：找 parents.length > 1 的合并提交 M，若分支 B 的 head 能从 M 的
 * **非第一父**走到、却不能从第一父走到，就说明 B 被合进了 M。
 * closed = 目标分支的 head 恰好等于 M（合进末端形成闭环）。
 */
export function buildBranchModel(commits: ModelCommit[], branches: ModelBranch[]): BranchModel {
  const bySha = new Map(commits.map((c) => [c.sha, c]));
  const truncated = commits.some((c) => c.parents.some((p) => !bySha.has(p)));

  // 只给本地分支建实体；远端分支这轮不做（dot #1276：本轮只画本地）。
  const locals = branches.filter((b) => !b.remote);

  // 每条分支的第一父链（从 head 往旧），记下每个提交在链上的步数。
  const chainOf = new Map<string, string[]>();
  const stepOf = new Map<string, Map<string, number>>();
  for (const b of locals) {
    const chain: string[] = [];
    const steps = new Map<string, number>();
    let cur = bySha.get(b.head);
    while (cur && !steps.has(cur.sha)) {
      steps.set(cur.sha, chain.length);
      chain.push(cur.sha);
      const p = cur.parents[0];
      if (!p) break;
      const next = bySha.get(p);
      if (!next) break; // 截断或到根
      cur = next;
    }
    chainOf.set(b.name, chain);
    stepOf.set(b.name, steps);
  }

  // 归属：主干先占满自己的链，其余分支只能填空缺（同分按名字，保证渲染稳定）。
  // ⚠️ 2026-12-10 断言抓到的坑：原先按「离自己 head 步数最少」抢，结果分支 head 落后于
  //   主干时（B 还指着 main 的旧提交 a2），B 会把 a1/a2 整段从 main 手里抢走 ——
  //   B 不空了、forkFrom 也没了。主干必须先占。
  const ownerOf = new Map<string, string>();
  const order = [...locals].sort((a, b) => {
    const ta = isTrunkName(a.name) ? 0 : 1;
    const tb = isTrunkName(b.name) ? 0 : 1;
    if (ta !== tb) return ta - tb;
    return a.name.localeCompare(b.name);
  });
  for (const b of order) {
    const steps = stepOf.get(b.name)!;
    for (const sha of steps.keys()) {
      if (ownerOf.has(sha)) continue;
      ownerOf.set(sha, b.name);
    }
  }

  // 从 sha 出发能走到哪些提交（含自己）。
  const reachable = (start: string | null | undefined): Set<string> => {
    const seen = new Set<string>();
    if (!start) return seen;
    const queue = [start];
    while (queue.length > 0) {
      const cur = queue.shift()!;
      if (seen.has(cur)) continue;
      seen.add(cur);
      const c = bySha.get(cur);
      if (c) queue.push(...c.parents);
    }
    return seen;
  };

  // 合并提交：按「离目标分支 head 的步数」排，近的优先（末端那个合并最要紧）。
  const mergeCommits = commits.filter((c) => c.parents.length > 1);
  const headOf = new Map(locals.map((b) => [b.name, b.head]));

  const entities: BranchEntity[] = locals.map((b) => {
    const chain = chainOf.get(b.name) ?? [];
    const own = chain.filter((sha) => ownerOf.get(sha) === b.name).reverse(); // 旧 → 新

    // fork 点：链上第一个不属于自己的提交
    let forkFrom: string | null = null;
    let forkBranch: string | null = null;
    for (const sha of chain) {
      const owner = ownerOf.get(sha);
      if (owner && owner !== b.name) {
        forkFrom = sha;
        forkBranch = owner;
        break;
      }
    }

    // 合并：git merge B 产生的合并提交，其第二父**恰好是** B 当时的 head。
    // ⚠️ 2026-12-10 断言抓到的坑：原先只判「head 能从第二父走到、不能从第一父走到」，
    //   结果 A 拉出 B、B 拉出 C、C 合进 A 时，B 的 head 是 C 的祖先，也满足这个条件
    //   ⇒ B 被误判成被合入的分支。定案 3.9 明确「C 的起点仍连 B，B 不跟着移」，
    //   所以必须是「第二父 === 本分支 head」才算这笔合并是合它的。
    //   另外若 head 已经是第一父的祖先，说明早就合进目标了，这笔不是它带来的。
    let mergedInto: string | null = null;
    let mergedIntoBranch: string | null = null;
    let bestStep = Number.POSITIVE_INFINITY;
    for (const m of mergeCommits) {
      if (m.parents[1] !== b.head) continue;
      if (reachable(m.parents[0]).has(b.head)) continue;
      // 目标分支 = **第一父**（被合入的那一侧）所属的分支。
      // ⚠️ 2026-12-10 断言抓到的第二个坑：不能看合并提交自己归谁。合进中间节点时
      //   （定案 3.8「从目标哈希开新延续」），合并提交落在新延续线上、可能归 B 自己，
      //   看它就判不出「合进 main」。第一父才是目标侧。
      //   兜底：若第一父不在提交集里（被截断），退回看合并提交自己。
      const owner = ownerOf.get(m.parents[0]) ?? ownerOf.get(m.sha) ?? null;
      if (!owner || owner === b.name) continue;
      const step = stepOf.get(owner)?.get(m.sha) ?? stepOf.get(owner)?.get(m.parents[0]) ?? Number.POSITIVE_INFINITY;
      if (step < bestStep) {
        bestStep = step;
        mergedInto = m.sha;
        mergedIntoBranch = owner;
      }
    }

    // 已闭环 = 这笔合并提交在目标分支的链上（合并确实发生过）。
    // ⚠️ 2026-12-10 R3 复审：原来判「合并提交 === 目标当前 head」，
    //   目标在这笔合并之后又提交时 head 就前移了，已经闭环的分支会被翻回下方 ——
    //   历史事实不该因为目标继续前进而撤销。
    const targetHead = mergedIntoBranch ? (headOf.get(mergedIntoBranch) ?? null) : null;
    const closed =
      mergedInto !== null && mergedIntoBranch !== null && targetHead !== null
        ? reachable(targetHead).has(mergedInto)
        : false;

    // 历史不足且没找到合并提交 ⇒ 判不出来（不能当未合并）。
    // head 根本不在提交集里（分支比 limit 还新）同样算判不出来。
    // ⚠️ 主干不算「合并未判定」：它本来就不是被合入的那一方，永远没有 mergedInto。
    const headMissing = !bySha.has(b.head);
    const incomplete = !isTrunkName(b.name) && ((truncated && mergedInto === null) || headMissing);

    return {
      name: b.name,
      remote: b.remote,
      head: b.head,
      ownShas: own,
      forkFrom,
      forkBranch,
      mergedInto,
      mergedIntoBranch,
      closed,
      incomplete,
    };
  });

  return { branches: entities, ownerOf, bySha, truncated };
}
