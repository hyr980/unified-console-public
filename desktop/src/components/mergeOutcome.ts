/**
 * 「合到某个提交」的结局话术（#4767③）—— 纯函数，断言在 mergeOutcome.check.ts。
 *
 * 为什么单独拎出来：三种结局必须分开说，混成一句会把「什么都没做」说成「做了事」。
 *   · 已经包含（alreadyMerged / mode=noop）→ 没建分支、没产生提交；
 *   · 目标是分支末端（mode=branch）→ 合进了那条正经分支；
 *   · 目标是历史提交（有 newBranch）→ 新建了临时分支，原分支没动。
 */

export interface MergeOutcomeLike {
  alreadyMerged?: boolean;
  mode?: 'noop' | 'branch';
  /** 中间点合并新建的临时分支名 */
  newBranch?: string;
  /** mode=branch 时合并进了哪条分支 */
  targetBranch?: string;
}

/** 把后端结果翻成一句话，说清到底做了什么（或什么都没做）。 */
export function mergeOutcomeText(
  result: MergeOutcomeLike | undefined,
  source: string,
  targetLabel: string,
): string {
  if (result?.alreadyMerged || result?.mode === 'noop') {
    return `${source} 已经在 ${targetLabel} 里了，不需要再合并（没建分支、没产生提交）`;
  }
  if (result?.mode === 'branch') {
    return `已把 ${source} 合并进分支 ${result.targetBranch ?? targetLabel}`;
  }
  return result?.newBranch
    ? `已新建分支 ${result.newBranch} 并把 ${source} 合进来（${targetLabel} 起的线；原分支没动）`
    : `已把 ${source} 合进来`;
}
