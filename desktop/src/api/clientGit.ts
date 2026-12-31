import type {
  GitAttribution,
  GitBranchCheckoutResult,
  GitBranchCreateResult,
  GitBranchStatus,
  GitCommitResult,
  GitDiff,
  GitFetchResult,
  GitFile,
  GitGraph,
  GitHubCommitDetail,
  GitHubIssue,
  GitHubLoginSession,
  GitHubPr,
  GitHubRemoteGraph,
  GitHubRemoteLink,
  GitHubRepo,
  GitHubSearchRepo,
  GitHubStatus,
  GitMergePreview,
  GitMergeResolveResult,
  GitMergeResult,
  GitMergeState,
  GitPullDiverged,
  GitPullResult,
  GitPushExpectation,
  GitPushResult,
  GitRepo,
  GitScanResult,
  GitShow,
  GitStatus,
  GitWorktree,
  GitWorktreeAddResult,
  GitWorktreeListResult,
  GitWorktreeRemoveResult,
} from './types';
import { requestBackend } from './clientTransport';

export async function fetchGitRepos(): Promise<{ live: boolean; repos: GitRepo[] }> {
  const res = await requestBackend<{ ok?: boolean; repos?: GitRepo[] }>('git', '/api/repos', { timeoutMs: 6000 });
  if (!res.ok || res.data?.ok === false) return { live: false, repos: [] };
  return { live: true, repos: res.data?.repos ?? [] };
}

export async function addGitRepo(path: string): Promise<{ ok: boolean; path?: string; error?: string }> {
  const res = await requestBackend<{ ok?: boolean; path?: string; error?: string }>('git', '/api/repos/add', {
    method: 'POST',
    body: { path },
    timeoutMs: 10000,
  });
  return {
    ok: res.ok && res.data?.ok !== false,
    path: res.data?.path,
    error: res.data?.error ?? res.error ?? undefined,
  };
}

/**
 * 在**用户选定的空目录**里新建仓库并登记（dot #4712）。
 *
 * ⚠️ 后端只做最小 `git init`：目录必须已存在且为空，不替你建目录、不覆盖文件；
 * 已有仓库的目录会被拒（那种情况走 `addGitRepo`）；仓库内的路径会被拒；
 * 不做首提、不接远端。
 */
export async function createGitRepo(
  path: string,
): Promise<{ ok: boolean; path?: string; branch?: string; error?: string }> {
  const res = await requestBackend<{ ok?: boolean; path?: string; branch?: string; error?: string }>(
    'git',
    '/api/repos/init',
    {
      method: 'POST',
      body: { path },
      timeoutMs: 30000,
    },
  );
  return {
    ok: res.ok && res.data?.ok !== false,
    path: res.data?.path,
    branch: res.data?.branch,
    error: res.data?.error ?? res.error ?? undefined,
  };
}

/**
 * 克隆远端仓库到本机并直接登记（2026-12-09 补）。
 *
 * ⚠️ 目标目录必须不存在或为空 —— 后端会拒，不替用户清理。
 */
export async function cloneGitRepo(
  url: string,
  dest: string,
): Promise<{ ok: boolean; path?: string; head?: string; branch?: string; error?: string }> {
  const res = await requestBackend<{
    ok?: boolean;
    path?: string;
    head?: string;
    branch?: string;
    error?: string;
  }>('git', '/api/repos/clone', {
    method: 'POST',
    body: { url, dest },
    // 克隆要走网络，给足时间
    timeoutMs: 300000,
  });
  return {
    ok: res.ok && res.data?.ok !== false,
    path: res.data?.path,
    head: res.data?.head,
    branch: res.data?.branch,
    error: res.data?.error ?? res.error ?? undefined,
  };
}

export async function scanGitRepos(
  root: string,
  maxRepos = 500,
): Promise<{ ok: boolean; result?: GitScanResult; error?: string }> {
  const res = await requestBackend<GitScanResult & { ok?: boolean; error?: string }>('git', '/api/repos/scan', {
    method: 'POST',
    body: { root, maxRepos },
    // 扫目录可能慢，给足时间
    timeoutMs: 120000,
  });
  if (!res.ok || res.data?.ok === false) {
    return { ok: false, error: res.data?.error ?? res.error ?? '扫描失败' };
  }
  return { ok: true, result: res.data ?? undefined };
}

export async function fetchGitGraph(
  repo: string,
  limit = 0,
): Promise<{ ok: boolean; graph?: GitGraph; error?: string }> {
  const res = await requestBackend<GitGraph & { ok?: boolean; error?: string }>(
    'git',
    `/api/graph?repo=${encodeURIComponent(repo)}&limit=${limit}`,
    { timeoutMs: 60000 },
  );
  if (!res.ok || res.data?.ok === false) {
    return { ok: false, error: res.data?.error ?? res.error ?? '读提交图失败' };
  }
  return { ok: true, graph: res.data ?? undefined };
}

export async function fetchGitStatus(repo: string): Promise<{ ok: boolean; status?: GitStatus; error?: string }> {
  const res = await requestBackend<{ ok?: boolean; status?: GitStatus; error?: string }>(
    'git',
    `/api/status?repo=${encodeURIComponent(repo)}`,
    { timeoutMs: 15000 },
  );
  if (!res.ok || res.data?.ok === false) {
    return { ok: false, error: res.data?.error ?? res.error ?? '读状态失败' };
  }
  return { ok: true, status: res.data?.status };
}

export async function fetchGitShow(
  repo: string,
  sha: string,
  maxBytes = 512 * 1024,
  /** 合并提交看哪一边：1 = 目标分支那边，2 = 带进来的那边；不给走后端默认 */
  parent?: number,
): Promise<{ ok: boolean; show?: GitShow; error?: string }> {
  const res = await requestBackend<GitShow & { ok?: boolean; error?: string }>(
    'git',
    `/api/show?repo=${encodeURIComponent(repo)}&sha=${encodeURIComponent(sha)}&maxBytes=${maxBytes}` +
      (parent ? `&parent=${parent}` : ''),
    { timeoutMs: 30000 },
  );
  if (!res.ok || res.data?.ok === false) {
    return { ok: false, error: res.data?.error ?? res.error ?? '读改动失败' };
  }
  return { ok: true, show: res.data ?? undefined };
}

export async function fetchGitVersion(): Promise<{ live: boolean; version?: string; bin?: string }> {
  const res = await requestBackend<{ ok?: boolean; version?: string; bin?: string }>('git', '/api/version', {
    timeoutMs: 5000,
  });
  if (!res.ok || res.data?.ok === false) return { live: false };
  return { live: true, version: res.data?.version, bin: res.data?.bin };
}

// ── Git 写操作与归因（2026-12-09）──────────────────────────────────────────
//
// ⚠️ 全部返回 `{ ok, code?, error?, ... }`，**不抛异常** —— 调用方要按 code 分支：
//   no-identity     没成员卡认领这个仓库 → UC 里提交/推送必须带身份（跟记忆库条目一个口径）
//   dirty-worktree  有未提交改动挡住切分支 → 提示先提交或暂存，**不替用户丢改动**
//   merge-conflict  合并冲突 → 走冲突面板，conflicted 是文件列表
//   diverged        pull 时两边各有新提交 → 告知分叉，走合并流程，**不偷偷改历史**
//   push-rejected   推送被拒 → 说明原因，**不自动强推**
//   not-registered  仓库没登记过

/** 统一错误码 —— 前端按这个分支，别按 error 文案匹配 */
export type GitErrorCode =
  | 'bad-args'
  | 'not-found'
  | 'not-a-repo'
  | 'forbidden-path'
  | 'git-unavailable'
  | 'not-registered'
  | 'no-identity'
  | 'dirty-worktree'
  | 'merge-conflict'
  | 'diverged'
  | 'push-rejected'
  | 'git-failed'
  // GitHub 侧（gh CLI 那一层）
  | 'gh-not-installed'
  | 'gh-not-logged-in'
  | 'gh-offline'
  | 'gh-forbidden'
  | 'gh-rate-limited'
  | 'gh-failed'
  | 'need-confirm'
  /** 预览之后目标/提交变了：重新预览再确认（#4767①） */
  | 'stale-preview'
  /** 真推之前没给预览基线（#4777①） */
  | 'need-preview'
  /** 多条本地分支同指一个提交，必须明确选一条（#4777③） */
  | 'ambiguous-target'
  /** 已经停在没解完的合并 / cherry-pick 里（#4777④） */
  | 'conflict-pending'
  /** 试图把合并提交当普通提交复制（#4777④） */
  | 'merge-commit'
  /** 写接口缺本机凭条或凭条对不上（2026-12-11 复审 H1） */
  | 'need-internal'
  /** worktree 目标嵌套在已有仓库/工作树内 */
  | 'worktree-nested'
  /** worktree 处于锁定状态，需先解锁 */
  | 'locked-worktree'
  | 'unknown';

/**
 * 从失败响应里取出错误码和文案。
 *
 * ⚠️ 参数类型故意写宽（`data?: unknown`）而不是 `ProxyResponse<T>` 或具体接口类型：
 * `ProxyResponse<T>` 的 `data` 是 `T | null`、`error` 是 `string | null`（必填可空，不是可选），
 * 各接口的具体类型（`GitAttribution & { ok?: boolean }` 等）既不能赋给 `Record<string, unknown>`，
 * 也不满足带 `code`/`error` 字段的泛型约束 —— 写死任何一种都会全量报 TS2345。
 * 所以这里只读两个字段，形状在函数内部收窄。
 */
export function gitError(res: { ok: boolean; data?: unknown; error?: string | null }): {
  code: GitErrorCode;
  error: string;
} {
  const data = (res.data ?? {}) as { code?: unknown; error?: unknown };
  const raw = typeof data.code === 'string' ? data.code : '';
  const known: GitErrorCode[] = [
    'bad-args',
    'not-found',
    'not-a-repo',
    'forbidden-path',
    'git-unavailable',
    'not-registered',
    'no-identity',
    'dirty-worktree',
    'merge-conflict',
    'diverged',
    'push-rejected',
    'git-failed',
    'gh-not-installed',
    'gh-not-logged-in',
    'gh-offline',
    'gh-forbidden',
    'gh-rate-limited',
    'gh-failed',
    'need-confirm',
    'stale-preview',
    'need-preview',
    'ambiguous-target',
    'conflict-pending',
    'merge-commit',
    'need-internal',
    'worktree-nested',
    'locked-worktree',
  ];
  const code = (known.find((k) => k === raw) ?? 'unknown') as GitErrorCode;
  const error = (typeof data.error === 'string' ? data.error : null) ?? res.error ?? '未知错误';
  return { code, error };
}

/**
 * 读工作区文件全文（只读）。
 *
 * 冲突「自己改」用它做底稿：按冲突标记范围替换，保留未冲突行。
 * ⚠️ 返回的 `truncated` 为 true 时内容不全，**不能拿去写回**（调用方要拦）。
 */
export async function fetchGitFile(
  repo: string,
  path: string,
): Promise<{ ok: boolean; file?: GitFile; code?: GitErrorCode; error?: string }> {
  const res = await requestBackend<GitFile & { ok?: boolean }>(
    'git',
    `/api/file?repo=${encodeURIComponent(repo)}&path=${encodeURIComponent(path)}`,
    { timeoutMs: 15000 },
  );
  if (!res.ok || res.data?.ok === false) return { ok: false, ...gitError(res) };
  return { ok: true, file: res.data ?? undefined };
}

/**
 * 历史中间点合并（定案 #4750）：以 `targetSha` 为起点**另建一条本地分支**再合并。
 *
 * 原分支与其后续提交不动；冲突时返回 `merge-conflict` + 文件列表并停在合并中。
 */
export async function mergeGitIntoCommit(
  repo: string,
  targetSha: string,
  source: string,
  agentId: string,
  agentName: string,
  /** 多条分支同指这个提交时**必须明确给一条**（#4777③）；只有一条时可省略 */
  targetBranch?: string,
): Promise<{
  ok: boolean;
  result?: {
    /** 只有真建了临时分支才有 */
    newBranch?: string;
    originalBranch?: string;
    target?: string;
    source?: string;
    createdBranch?: boolean;
    /** `noop` = 已经包含、什么都没做；`branch` = 目标是分支末端，走普通合并（#4767③） */
    mode?: 'noop' | 'branch';
    alreadyMerged?: boolean;
    targetBranch?: string;
  };
  conflicted?: string[];
  code?: GitErrorCode;
  error?: string;
}> {
  const res = await requestBackend<{
    ok?: boolean;
    code?: string;
    error?: string;
    conflicted?: string[];
    newBranch?: string;
    originalBranch?: string;
    target?: string;
    source?: string;
    createdBranch?: boolean;
    mode?: string;
    alreadyMerged?: boolean;
    targetBranch?: string;
  }>('git', '/api/merge/into-commit', {
    method: 'POST',
    body: { repo, targetSha, source, agentId, agentName, ...(targetBranch ? { targetBranch } : {}) },
    timeoutMs: 120000,
  });
  if (!res.ok || res.data?.ok === false) {
    const d = res.data;
    if (d?.code === 'merge-conflict') {
      return {
        ok: false,
        code: 'merge-conflict',
        error: d.error ?? '合并有冲突',
        conflicted: d.conflicted ?? [],
      };
    }
    return { ok: false, ...gitError(res) };
  }
  const mode = res.data?.mode;
  return {
    ok: true,
    result: {
      newBranch: res.data?.newBranch || undefined,
      originalBranch: res.data?.originalBranch ?? '',
      target: res.data?.target ?? '',
      source: res.data?.source ?? '',
      createdBranch: res.data?.createdBranch ?? false,
      mode: mode === 'noop' || mode === 'branch' ? mode : undefined,
      alreadyMerged: res.data?.alreadyMerged ?? false,
      targetBranch: res.data?.targetBranch,
    },
  };
}

/** 按文件丢弃未提交改动（必须显式传 paths 与 confirm:true，不默认全丢） */
export async function discardGitChanges(
  repo: string,
  paths: string[],
): Promise<{ ok: boolean; result?: import('./types').GitDiscardResult; code?: GitErrorCode; error?: string }> {
  const res = await requestBackend<{
    ok?: boolean;
    code?: string;
    error?: string;
    discarded?: string[];
    remainingDirty?: boolean;
  }>('git', '/api/discard', {
    method: 'POST',
    body: { repo, paths, confirm: true },
    timeoutMs: 120000,
  });
  if (!res.ok || res.data?.ok === false) {
    return { ok: false, ...gitError(res) };
  }
  return {
    ok: true,
    result: {
      discarded: res.data?.discarded ?? paths,
      remainingDirty: Boolean(res.data?.remainingDirty),
    },
  };
}

/** 临时搁置当前工作区改动（git stash push -u） */
export async function stashGitPush(
  repo: string,
  message?: string,
): Promise<{ ok: boolean; result?: import('./types').GitStashPushResult; code?: GitErrorCode; error?: string }> {
  const res = await requestBackend<{
    ok?: boolean;
    code?: string;
    error?: string;
    stashed?: boolean;
    branch?: string;
    stashCount?: number;
    stashes?: import('./types').GitStashEntry[];
  }>('git', '/api/stash/push', {
    method: 'POST',
    body: message ? { repo, message } : { repo },
    timeoutMs: 120000,
  });
  if (!res.ok || res.data?.ok === false) {
    return { ok: false, ...gitError(res) };
  }
  return {
    ok: true,
    result: {
      stashed: Boolean(res.data?.stashed),
      branch: res.data?.branch ?? '',
      stashCount: res.data?.stashCount ?? 0,
      stashes: res.data?.stashes ?? [],
    },
  };
}

/** 恢复临时搁置的改动（git stash pop） */
export async function stashGitPop(
  repo: string,
  stashRef?: string,
): Promise<{ ok: boolean; result?: import('./types').GitStashPopResult; code?: GitErrorCode; error?: string }> {
  const res = await requestBackend<{
    ok?: boolean;
    code?: string;
    error?: string;
    restored?: boolean;
    branch?: string;
    stashCount?: number;
    stashes?: import('./types').GitStashEntry[];
  }>('git', '/api/stash/pop', {
    method: 'POST',
    body: stashRef ? { repo, stashRef } : { repo },
    timeoutMs: 120000,
  });
  if (!res.ok || res.data?.ok === false) {
    return { ok: false, ...gitError(res) };
  }
  return {
    ok: true,
    result: {
      restored: Boolean(res.data?.restored),
      branch: res.data?.branch ?? '',
      stashCount: res.data?.stashCount ?? 0,
      stashes: res.data?.stashes ?? [],
    },
  };
}

/** 退回到指定历史提交：明确区分「生成新提交（revert）」与「恢复当时提交（reset）」 */
export async function rollbackGitCommit(
  repo: string,
  sha: string,
  mode: 'revert' | 'reset',
  agentId: string,
  agentName: string,
): Promise<{ ok: boolean; result?: import('./types').GitRollbackResult; code?: GitErrorCode; error?: string }> {
  const res = await requestBackend<{
    ok?: boolean;
    code?: string;
    error?: string;
    mode?: 'revert' | 'reset';
    branch?: string;
    before?: string;
    after?: string;
    short?: string;
    target?: string;
  }>('git', '/api/rollback', {
    method: 'POST',
    body: { repo, sha, mode, confirm: true, agentId, agentName },
    timeoutMs: 120000,
  });
  if (!res.ok || res.data?.ok === false) {
    return { ok: false, ...gitError(res) };
  }
  return {
    ok: true,
    result: {
      mode: res.data?.mode ?? mode,
      branch: res.data?.branch ?? '',
      before: res.data?.before ?? '',
      after: res.data?.after ?? sha,
      short: res.data?.short ?? sha.slice(0, 7),
      target: res.data?.target ?? sha,
    },
  };
}

/**
 * 复制**单个提交**到某个历史提交上（真 cherry-pick，定案 #4752）。
 *
 * 只复制选中的那一个提交、不合并整条分支；以 target 为起点另建本地分支，原分支不动。
 * 冲突时返回 `merge-conflict` + 文件列表并停在 cherry-pick 中。
 */
export async function cherryPickCommit(
  repo: string,
  targetSha: string,
  commitSha: string,
  agentId: string,
  agentName: string,
  targetBranch?: string,
): Promise<{
  ok: boolean;
  result?: {
    /** 只有真建了临时分支才有 */
    newBranch?: string;
    targetBranch?: string;
    cleanupWarning?: string;
    originalBranch: string;
    target: string;
    picked: string;
    cherryPicked: boolean;
    /** 这一笔的改动已经在目标里，什么都没做（#4767「空 cherry-pick 别卡」） */
    alreadyApplied?: boolean;
    mode?: 'noop';
  };
  conflicted?: string[];
  code?: GitErrorCode;
  error?: string;
}> {
  const res = await requestBackend<{
    ok?: boolean;
    code?: string;
    error?: string;
    conflicted?: string[];
    newBranch?: string;
    targetBranch?: string;
    cleanupWarning?: string;
    originalBranch?: string;
    target?: string;
    picked?: string;
    cherryPicked?: boolean;
    alreadyApplied?: boolean;
    mode?: string;
  }>('git', '/api/cherry-pick', {
    method: 'POST',
    body: { repo, targetSha, commitSha, agentId, agentName, targetBranch },
    timeoutMs: 120000,
  });
  if (!res.ok || res.data?.ok === false) {
    const d = res.data;
    if (d?.code === 'merge-conflict') {
      return {
        ok: false,
        code: 'merge-conflict',
        error: d.error ?? '复制改动有冲突',
        conflicted: d.conflicted ?? [],
      };
    }
    return { ok: false, ...gitError(res) };
  }
  return {
    ok: true,
    result: {
      newBranch: res.data?.newBranch || undefined,
      targetBranch: res.data?.targetBranch || undefined,
      cleanupWarning: res.data?.cleanupWarning || undefined,
      originalBranch: res.data?.originalBranch ?? '',
      target: res.data?.target ?? '',
      picked: res.data?.picked ?? '',
      cherryPicked: res.data?.cherryPicked ?? false,
      alreadyApplied: res.data?.alreadyApplied ?? false,
      mode: res.data?.mode === 'noop' ? 'noop' : undefined,
    },
  };
}

/** 两个提交之间的差异（Shift 双选 → 对比用）。 */
export async function fetchGitDiffBetween(
  repo: string,
  from: string,
  to: string,
): Promise<{
  ok: boolean;
  result?: { from: string; to: string; files: { path: string; oldPath: string | null; status?: string }[]; patch: string; truncated: boolean; totalBytes: number };
  code?: GitErrorCode;
  error?: string;
}> {
  const res = await requestBackend<{
    ok?: boolean;
    from?: string;
    to?: string;
    files?: { path: string; oldPath: string | null; status?: string }[];
    patch?: string;
    truncated?: boolean;
    totalBytes?: number;
  }>('git', `/api/diff-between?repo=${encodeURIComponent(repo)}&from=${encodeURIComponent(from)}&to=${encodeURIComponent(to)}`, {
    timeoutMs: 30000,
  });
  if (!res.ok || res.data?.ok === false) return { ok: false, ...gitError(res) };
  return {
    ok: true,
    result: {
      from: res.data?.from ?? '',
      to: res.data?.to ?? '',
      files: res.data?.files ?? [],
      patch: res.data?.patch ?? '',
      truncated: res.data?.truncated ?? false,
      totalBytes: res.data?.totalBytes ?? 0,
    },
  };
}
/** 某条分支的上游（`origin/main`）；没有就是 null。推送远端要按**所选分支**的上游取。 */
export async function fetchGitBranchUpstream(
  repo: string,
  branch: string,
): Promise<{ ok: boolean; upstream?: string | null }> {
  const res = await requestBackend<{ ok?: boolean; upstream?: string | null }>(
    'git',
    `/api/branch/upstream?repo=${encodeURIComponent(repo)}&branch=${encodeURIComponent(branch)}`,
    { timeoutMs: 10000 },
  );
  if (!res.ok || res.data?.ok === false) return { ok: false };
  return { ok: true, upstream: res.data?.upstream ?? null };
}

/**
 * **某条分支自己**的同步状态（ahead/behind/上游/提交数）。
 *
 * ⚠️ 同步面板打开时用它，别拿页面当前分支的 `git status` 顶替（#4767①）。
 */
export async function fetchGitBranchStatus(
  repo: string,
  branch: string,
): Promise<{ ok: boolean; status?: GitBranchStatus; code?: GitErrorCode; error?: string }> {
  const res = await requestBackend<GitBranchStatus & { ok?: boolean }>(
    'git',
    `/api/branch/status?repo=${encodeURIComponent(repo)}&branch=${encodeURIComponent(branch)}`,
    { timeoutMs: 15000 },
  );
  if (!res.ok || res.data?.ok === false) return { ok: false, ...gitError(res) };
  return { ok: true, status: res.data ?? undefined };
}

/** 读合并态：还在合并吗、还剩哪些文件、源和目标是谁（重进页面恢复用）。 */
export async function fetchGitMergeState(
  repo: string,
): Promise<{ ok: boolean; state?: GitMergeState; code?: GitErrorCode; error?: string }> {
  const res = await requestBackend<{ ok?: boolean; state?: GitMergeState }>(
    'git',
    `/api/merge/state?repo=${encodeURIComponent(repo)}`,
    { timeoutMs: 10000 },
  );
  if (!res.ok || res.data?.ok === false) return { ok: false, ...gitError(res) };
  return { ok: true, state: res.data?.state };
}

/** 读某仓库的归因记录（谁提交的、谁推送的）。 */
export async function fetchGitAttribution(
  repo: string,
): Promise<{ ok: boolean; attribution?: GitAttribution; code?: GitErrorCode; error?: string }> {
  const res = await requestBackend<GitAttribution & { ok?: boolean }>(
    'git',
    `/api/attribution?repo=${encodeURIComponent(repo)}`,
    { timeoutMs: 15000 },
  );
  if (!res.ok || res.data?.ok === false) return { ok: false, ...gitError(res) };
  return { ok: true, attribution: res.data ?? undefined };
}

/** 读某个文件的工作区改动（未提交虚化节点双击打开用）。 */
export async function fetchGitDiff(
  repo: string,
  path: string,
  maxBytes = 256 * 1024,
  stagedOnly = false,
): Promise<{ ok: boolean; diff?: GitDiff; code?: GitErrorCode; error?: string }> {
  const res = await requestBackend<GitDiff & { ok?: boolean }>(
    'git',
    `/api/diff?repo=${encodeURIComponent(repo)}&path=${encodeURIComponent(path)}&maxBytes=${maxBytes}${stagedOnly ? '&stagedOnly=1' : ''}`,
    { timeoutMs: 20000 },
  );
  if (!res.ok || res.data?.ok === false) return { ok: false, ...gitError(res) };
  return { ok: true, diff: res.data ?? undefined };
}

/**
 * 提交勾选的文件。⚠️ `paths` 必填且不默认全选 —— 空数组后端会拒。
 * 提交不自动推送。
 */
export interface GitStagedCommitSnapshot {
  branch: string;
  head: string;
  entries: Array<{
    path: string;
    status: string;
    oldPath: string | null;
    mode: string;
    blob: string;
  }>;
}

export async function commitGit(
  repo: string,
  paths: string[],
  message: string,
  agentId: string,
  agentName: string,
  stagedOnly = false,
  snapshot?: GitStagedCommitSnapshot,
): Promise<{ ok: boolean; result?: GitCommitResult; code?: GitErrorCode; error?: string }> {
  const res = await requestBackend<GitCommitResult & { ok?: boolean }>('git', '/api/commit', {
    method: 'POST',
    body: {
      repo,
      paths,
      message,
      agentId,
      agentName,
      ...(stagedOnly ? { stagedOnly: true } : {}),
      ...(stagedOnly && snapshot ? { snapshot } : {}),
    },
    timeoutMs: 30000,
  });
  if (!res.ok || res.data?.ok === false) return { ok: false, ...gitError(res) };
  return { ok: true, result: res.data ?? undefined };
}

export async function createGitTag(
  repo: string, sha: string, name: string, agentId: string, agentName: string,
): Promise<{ ok: boolean; error?: string }> {
  const res = await requestBackend<{ ok?: boolean }>('git', '/api/tag/create', {
    method: 'POST',
    body: { repo, sha, name, agentId, agentName },
    timeoutMs: 15000,
  });
  return res.ok && res.data?.ok !== false ? { ok: true } : { ok: false, ...gitError(res) };
}

/** 从任意已有提交建分支（不一定从最新那笔）。 */
export async function createGitBranch(
  repo: string,
  fromSha: string,
  name: string,
  checkout: boolean,
  agentId: string,
  agentName: string,
): Promise<{ ok: boolean; result?: GitBranchCreateResult; code?: GitErrorCode; error?: string }> {
  const res = await requestBackend<GitBranchCreateResult & { ok?: boolean }>('git', '/api/branch/create', {
    method: 'POST',
    body: { repo, fromSha, name, checkout, agentId, agentName },
    timeoutMs: 20000,
  });
  if (!res.ok || res.data?.ok === false) return { ok: false, ...gitError(res) };
  return { ok: true, result: res.data ?? undefined };
}

/** 切分支。⚠️ 未提交改动挡住时后端返 `dirty-worktree`，前端提示先提交或暂存。 */
export async function checkoutGitBranch(
  repo: string,
  name: string,
  agentId: string,
  agentName: string,
): Promise<{ ok: boolean; result?: GitBranchCheckoutResult; code?: GitErrorCode; error?: string }> {
  const res = await requestBackend<GitBranchCheckoutResult & { ok?: boolean }>('git', '/api/branch/checkout', {
    method: 'POST',
    body: { repo, name, agentId, agentName },
    timeoutMs: 20000,
  });
  if (!res.ok || res.data?.ok === false) return { ok: false, ...gitError(res) };
  return { ok: true, result: res.data ?? undefined };
}

/** 合并预览：只读，列出会带进去的提交和文件，不执行合并。 */
export async function previewGitMerge(
  repo: string,
  source: string,
  target: string,
): Promise<{ ok: boolean; preview?: GitMergePreview; code?: GitErrorCode; error?: string }> {
  const res = await requestBackend<GitMergePreview & { ok?: boolean }>('git', '/api/merge/preview', {
    method: 'POST',
    body: { repo, source, target },
    timeoutMs: 30000,
  });
  if (!res.ok || res.data?.ok === false) return { ok: false, ...gitError(res) };
  return { ok: true, preview: res.data ?? undefined };
}

/**
 * 执行合并：source 合进 target（target 是接收方被更新，source 不动）。
 * ⚠️ 冲突时 `code === 'merge-conflict'` 且 `conflicted` 是文件列表 —— 前端据此开冲突面板。
 */
export async function mergeGit(
  repo: string,
  source: string,
  target: string,
  agentId: string,
  agentName: string,
): Promise<{
  ok: boolean;
  result?: GitMergeResult;
  conflicted?: string[];
  code?: GitErrorCode;
  error?: string;
}> {
  const res = await requestBackend<GitMergeResult & { ok?: boolean; conflicted?: string[] }>('git', '/api/merge', {
    method: 'POST',
    body: { repo, source, target, agentId, agentName },
    timeoutMs: 60000,
  });
  if (!res.ok || res.data?.ok === false) {
    const e = gitError(res);
    return { ok: false, ...e, conflicted: res.data?.conflicted };
  }
  return { ok: true, result: res.data ?? undefined };
}

/** 逐文件解冲突。⚠️ `manual` 会整份覆盖文件，`content` 必须是完整内容。 */
export async function resolveGitMerge(
  repo: string,
  file: string,
  choice: 'ours' | 'theirs' | 'manual',
  content?: string,
): Promise<{ ok: boolean; result?: GitMergeResolveResult; code?: GitErrorCode; error?: string }> {
  const res = await requestBackend<GitMergeResolveResult & { ok?: boolean }>('git', '/api/merge/resolve', {
    method: 'POST',
    body: { repo, file, choice, ...(content !== undefined ? { content } : {}) },
    timeoutMs: 20000,
  });
  if (!res.ok || res.data?.ok === false) return { ok: false, ...gitError(res) };
  return { ok: true, result: res.data ?? undefined };
}

/** 取消合并，回到合并前状态。 */
interface GitAbortResult {
  ok?: boolean;
  aborted?: boolean;
  pendingBranch?: string;
  warning?: string;
}

export async function abortGitMerge(repo: string): Promise<{
  ok: boolean; result?: GitAbortResult; code?: GitErrorCode; error?: string;
}> {
  const res = await requestBackend<GitAbortResult>('git', '/api/merge/abort', {
    method: 'POST',
    body: { repo },
    timeoutMs: 20000,
  });
  if (!res.ok || res.data?.ok === false) return { ok: false, ...gitError(res) };
  return { ok: true, result: res.data ?? undefined };
}

/**
 * 冲突全解完后真正完成合并（2026-12-09 补）。
 *
 * ⚠️ 逐文件 resolve 只是把文件暂存，仓库还停在 MERGING；不调这个就没有合并提交，
 * 画布上也不会长出那颗汇合节点。
 */
export async function finishGitMerge(
  repo: string,
  agentId: string,
  agentName: string,
): Promise<{ ok: boolean; result?: { sha?: string; short?: string; branch?: string }; code?: GitErrorCode; error?: string }> {
  const res = await requestBackend<{ sha?: string; short?: string; branch?: string; ok?: boolean }>(
    'git',
    '/api/merge/finish',
    {
      method: 'POST',
      body: { repo, agentId, agentName },
      timeoutMs: 30000,
    },
  );
  if (!res.ok || res.data?.ok === false) return { ok: false, ...gitError(res) };
  return { ok: true, result: res.data ?? undefined };
}

/** 只更新远端引用，**不碰工作区**。 */
export async function fetchGitRemote(
  repo: string,
  remote = 'origin',
): Promise<{ ok: boolean; result?: GitFetchResult; code?: GitErrorCode; error?: string }> {
  const res = await requestBackend<GitFetchResult & { ok?: boolean }>('git', '/api/fetch', {
    method: 'POST',
    body: { repo, remote },
    timeoutMs: 120000,
  });
  if (!res.ok || res.data?.ok === false) return { ok: false, ...gitError(res) };
  return { ok: true, result: res.data ?? undefined };
}

/**
 * 把远端改动带回本地。
 * ⚠️ 分叉时后端返 `code:'diverged'` + `diverged` 两侧信息，**不偷偷改历史** ——
 * 前端要告知用户并走合并流程。
 */
export async function pullGit(
  repo: string,
  agentId: string,
  agentName: string,
  remote = 'origin',
): Promise<{
  ok: boolean;
  result?: GitPullResult;
  diverged?: GitPullDiverged;
  code?: GitErrorCode;
  error?: string;
}> {
  const res = await requestBackend<GitPullResult & { ok?: boolean } & Partial<GitPullDiverged>>('git', '/api/pull', {
    method: 'POST',
    body: { repo, remote, agentId, agentName },
    timeoutMs: 120000,
  });
  if (!res.ok || res.data?.ok === false) {
    const e = gitError(res);
    const d = res.data;
    return {
      ok: false,
      ...e,
      diverged:
        e.code === 'diverged'
          ? {
              ahead: d?.ahead ?? 0,
              behind: d?.behind ?? 0,
              localOnly: d?.localOnly ?? [],
              remoteOnly: d?.remoteOnly ?? [],
            }
          : undefined,
    };
  }
  return { ok: true, result: res.data ?? undefined };
}

/**
 * 推送。⚠️ 被拒时返 `push-rejected`，**不自动强推**。
 *
 * `confirmed` 必须是 `true` 才真发 —— 推送是写操作，调用方必须先弹二次确认
 * （后端也拦一道：缺 `confirm:true` 返 `need-confirm`）。
 *
 * 只推**已提交**的内容：工作区未提交的改动不会被带走，响应里的 `uncommitted`
 * 如实告诉前端「有未提交改动没推上去」。
 */
/**
 * 推送预览（dryRun）：只算「要推什么」，**不发任何写请求**（定案 #4759 两段式第一步）。
 */
export async function previewGitPush(
  repo: string,
  agentId: string,
  agentName: string,
  remote = 'origin',
  branch?: string,
): Promise<{
  ok: boolean;
  result?: {
    remote: string;
    branch: string;
    /** 远端那边这条分支叫什么（异名上游时跟本地名不同） */
    targetBranch: string;
    head: string;
    shas: string[];
    /** 这次一共多少笔（`shas` 超过 500 会被截断） */
    total: number;
    truncated: boolean;
    firstPush: boolean;
    uncommitted: boolean;
  };
  code?: GitErrorCode;
  error?: string;
}> {
  const res = await requestBackend<{
    ok?: boolean;
    remote?: string;
    branch?: string;
    targetBranch?: string;
    head?: string;
    shas?: string[];
    total?: number;
    truncated?: boolean;
    firstPush?: boolean;
    uncommitted?: boolean;
  }>('git', '/api/push', {
    method: 'POST',
    body: { repo, remote, ...(branch ? { branch } : {}), agentId, agentName, dryRun: true },
    timeoutMs: 30000,
  });
  if (!res.ok || res.data?.ok === false) return { ok: false, ...gitError(res) };
  return {
    ok: true,
    result: {
      remote: res.data?.remote ?? '',
      branch: res.data?.branch ?? '',
      targetBranch: res.data?.targetBranch ?? res.data?.branch ?? '',
      head: res.data?.head ?? '',
      shas: res.data?.shas ?? [],
      total: res.data?.total ?? res.data?.shas?.length ?? 0,
      truncated: res.data?.truncated ?? false,
      firstPush: res.data?.firstPush ?? false,
      uncommitted: res.data?.uncommitted ?? false,
    },
  };
}
export async function pushGit(
  repo: string,
  agentId: string,
  agentName: string,
  remote = 'origin',
  branch?: string,
  confirmed = false,
  /** 预览时看到的目标与提交：后端核一遍，对不上就报预览过期（#4767①） */
  expect?: GitPushExpectation,
): Promise<{
  ok: boolean;
  result?: GitPushResult;
  uncommitted?: boolean;
  code?: GitErrorCode;
  error?: string;
}> {
  if (!confirmed) {
    return { ok: false, code: 'need-confirm', error: '推送要先二次确认。' };
  }
  const res = await requestBackend<GitPushResult & { ok?: boolean; uncommitted?: boolean }>('git', '/api/push', {
    method: 'POST',
    body: {
      repo,
      remote,
      ...(branch ? { branch } : {}),
      agentId,
      agentName,
      confirm: true,
      ...(expect?.head ? { expectHead: expect.head } : {}),
      ...(expect?.branch ? { expectBranch: expect.branch } : {}),
      ...(expect?.remote ? { expectRemote: expect.remote } : {}),
      ...(expect?.targetBranch ? { expectTarget: expect.targetBranch } : {}),
    },
    timeoutMs: 180000,
  });
  if (!res.ok || res.data?.ok === false) {
    return { ok: false, ...gitError(res), uncommitted: res.data?.uncommitted };
  }
  return { ok: true, result: res.data ?? undefined, uncommitted: res.data?.uncommitted };
}

// ── GitHub 侧（2026-12-10）──────────────────────────────────────────────────
//
// 全部经后端 → gh CLI。**远端层只在「已登录且联网」时显示**（#4690）：
// 断网或未登录就隐藏远端层和纯远端仓库，不删仓库、不退出账号，本地 Git 照常。

/** gh 装没装、联网没、登录没。 */
export async function fetchGitHubStatus(): Promise<{
  ok: boolean;
  status?: GitHubStatus;
  code?: GitErrorCode;
  error?: string;
}> {
  const res = await requestBackend<GitHubStatus & { ok?: boolean }>('git', '/api/github/status', {
    timeoutMs: 15000,
  });
  if (!res.ok || res.data?.ok === false) return { ok: false, ...gitError(res) };
  return { ok: true, status: res.data ?? undefined };
}

/**
 * 发起 GitHub 登录（设备码流程）。
 *
 * 返回一次性码和授权 URL；用户去浏览器输码，前端轮询 `fetchGitHubLoginStatus`。
 * ⚠️ 已知副作用：gh 会把一次性码复制到用户剪贴板。
 */
export async function startGitHubLogin(): Promise<{
  ok: boolean;
  session?: GitHubLoginSession;
  code?: GitErrorCode;
  error?: string;
}> {
  const res = await requestBackend<GitHubLoginSession & { ok?: boolean }>('git', '/api/github/login/start', {
    method: 'POST',
    body: {},
    timeoutMs: 20000,
  });
  if (!res.ok || res.data?.ok === false) return { ok: false, ...gitError(res) };
  return { ok: true, session: res.data ?? undefined };
}

export async function fetchGitHubLoginStatus(): Promise<{ ok: boolean; session?: GitHubLoginSession }> {
  const res = await requestBackend<GitHubLoginSession & { ok?: boolean }>('git', '/api/github/login/status', {
    timeoutMs: 8000,
  });
  if (!res.ok || res.data?.ok === false) return { ok: false };
  return { ok: true, session: res.data ?? undefined };
}

export async function cancelGitHubLogin(): Promise<{ ok: boolean; session?: GitHubLoginSession }> {
  const res = await requestBackend<GitHubLoginSession & { ok?: boolean }>('git', '/api/github/login/cancel', {
    method: 'POST',
    body: {},
    timeoutMs: 8000,
  });
  if (!res.ok || res.data?.ok === false) return { ok: false };
  return { ok: true, session: res.data ?? undefined };
}

export async function logoutGitHub(): Promise<{ ok: boolean; error?: string }> {
  const res = await requestBackend<{ ok?: boolean; loggedOut?: boolean; error?: string }>('git', '/api/github/logout', {
    method: 'POST',
    body: {},
    timeoutMs: 20000,
  });
  if (!res.ok || res.data?.ok === false) {
    return { ok: false, error: res.data?.error ?? res.error ?? '退出登录失败' };
  }
  return { ok: true };
}

/** 本地仓库 ↔ 远端仓库的关联（按 remote URL 归一化，不按路径）。 */
export async function fetchGitHubLinks(): Promise<{
  ok: boolean;
  links?: GitHubRemoteLink[];
  code?: GitErrorCode;
  error?: string;
}> {
  const res = await requestBackend<{ ok?: boolean; links?: GitHubRemoteLink[] }>('git', '/api/github/links', {
    timeoutMs: 15000,
  });
  if (!res.ok || res.data?.ok === false) return { ok: false, ...gitError(res) };
  return { ok: true, links: res.data?.links ?? [] };
}

/** 本人账号下能看到的仓库。 */
export async function fetchGitHubRepos(limit = 50): Promise<{
  ok: boolean;
  repos?: GitHubRepo[];
  code?: GitErrorCode;
  error?: string;
}> {
  const res = await requestBackend<{ ok?: boolean; repos?: GitHubRepo[] }>(
    'git',
    `/api/github/repos?limit=${limit}`,
    { timeoutMs: 30000 },
  );
  if (!res.ok || res.data?.ok === false) return { ok: false, ...gitError(res) };
  return { ok: true, repos: res.data?.repos ?? [] };
}

/** GitHub 风格仓库搜索。 */
export async function searchGitHubRepos(
  query: string,
  limit = 20,
): Promise<{ ok: boolean; results?: GitHubSearchRepo[]; code?: GitErrorCode; error?: string }> {
  const res = await requestBackend<{ ok?: boolean; results?: GitHubSearchRepo[] }>(
    'git',
    `/api/github/search?q=${encodeURIComponent(query)}&limit=${limit}`,
    { timeoutMs: 30000 },
  );
  if (!res.ok || res.data?.ok === false) return { ok: false, ...gitError(res) };
  return { ok: true, results: res.data?.results ?? [] };
}

/** 仓库详情（外部仓库也用它）。 */
export async function fetchGitHubRepo(
  owner: string,
  name: string,
): Promise<{ ok: boolean; repo?: GitHubRepo; code?: GitErrorCode; error?: string }> {
  const res = await requestBackend<{ ok?: boolean; repo?: GitHubRepo }>(
    'git',
    `/api/github/repo?owner=${encodeURIComponent(owner)}&name=${encodeURIComponent(name)}`,
    { timeoutMs: 30000 },
  );
  if (!res.ok || res.data?.ok === false) return { ok: false, ...gitError(res) };
  return { ok: true, repo: res.data?.repo };
}

/** 远端提交图（不克隆）—— 外部仓库独立画布用（默认 limit=0 拉全量）。 */
export async function fetchGitHubRepoGraph(
  owner: string,
  name: string,
  limit = 0,
): Promise<{ ok: boolean; graph?: GitHubRemoteGraph; code?: GitErrorCode; error?: string }> {
  const res = await requestBackend<GitHubRemoteGraph & { ok?: boolean }>(
    'git',
    `/api/github/repo/graph?owner=${encodeURIComponent(owner)}&name=${encodeURIComponent(name)}&limit=${limit}`,
    { timeoutMs: 120000 },
  );
  if (!res.ok || res.data?.ok === false) return { ok: false, ...gitError(res) };
  return { ok: true, graph: res.data ?? undefined };
}

/** 远端单笔提交详情与文件级红绿 Diff。 */
export async function fetchGitHubRepoCommit(
  owner: string,
  name: string,
  sha: string,
): Promise<{ ok: boolean; commit?: GitHubCommitDetail; code?: GitErrorCode; error?: string }> {
  const res = await requestBackend<{ ok?: boolean; commit?: GitHubCommitDetail }>(
    'git',
    `/api/github/repo/commit?owner=${encodeURIComponent(owner)}&name=${encodeURIComponent(name)}&sha=${encodeURIComponent(sha)}`,
    { timeoutMs: 60000 },
  );
  if (!res.ok || res.data?.ok === false) return { ok: false, ...gitError(res) };
  return { ok: true, commit: res.data?.commit };
}

/** PR 列表。同仓分支 vs Fork 看 `isCrossRepository`；源/目标是 `headRefName` / `baseRefName`。 */
export async function fetchGitHubPrs(
  owner: string,
  name: string,
  state: 'open' | 'closed' | 'all' = 'open',
  limit = 30,
): Promise<{ ok: boolean; prs?: GitHubPr[]; code?: GitErrorCode; error?: string }> {
  const res = await requestBackend<{ ok?: boolean; prs?: GitHubPr[] }>(
    'git',
    `/api/github/repo/prs?owner=${encodeURIComponent(owner)}&name=${encodeURIComponent(name)}&state=${state}&limit=${limit}`,
    { timeoutMs: 30000 },
  );
  if (!res.ok || res.data?.ok === false) return { ok: false, ...gitError(res) };
  return { ok: true, prs: res.data?.prs ?? [] };
}

export async function fetchGitHubPr(
  owner: string,
  name: string,
  number: number,
): Promise<{ ok: boolean; pr?: GitHubPr; code?: GitErrorCode; error?: string }> {
  const res = await requestBackend<{ ok?: boolean; pr?: GitHubPr }>(
    'git',
    `/api/github/repo/pr?owner=${encodeURIComponent(owner)}&name=${encodeURIComponent(name)}&number=${number}`,
    { timeoutMs: 30000 },
  );
  if (!res.ok || res.data?.ok === false) return { ok: false, ...gitError(res) };
  return { ok: true, pr: res.data?.pr };
}

export async function fetchGitHubIssues(
  owner: string,
  name: string,
  state: 'open' | 'closed' | 'all' = 'open',
  limit = 30,
): Promise<{ ok: boolean; issues?: GitHubIssue[]; code?: GitErrorCode; error?: string }> {
  const res = await requestBackend<{ ok?: boolean; issues?: GitHubIssue[] }>(
    'git',
    `/api/github/repo/issues?owner=${encodeURIComponent(owner)}&name=${encodeURIComponent(name)}&state=${state}&limit=${limit}`,
    { timeoutMs: 30000 },
  );
  if (!res.ok || res.data?.ok === false) return { ok: false, ...gitError(res) };
  return { ok: true, issues: res.data?.issues ?? [] };
}

export async function fetchGitHubIssue(
  owner: string,
  name: string,
  number: number,
): Promise<{ ok: boolean; issue?: GitHubIssue; code?: GitErrorCode; error?: string }> {
  const res = await requestBackend<{ ok?: boolean; issue?: GitHubIssue }>(
    'git',
    `/api/github/repo/issue?owner=${encodeURIComponent(owner)}&name=${encodeURIComponent(name)}&number=${number}`,
    { timeoutMs: 30000 },
  );
  if (!res.ok || res.data?.ok === false) return { ok: false, ...gitError(res) };
  return { ok: true, issue: res.data?.issue };
}

/** Star / 取消 Star（**写操作**，调用方必须先二次确认）。 */
export async function setGitHubStar(
  owner: string,
  name: string,
  on: boolean,
  confirmed = false,
): Promise<{ ok: boolean; starred?: boolean; code?: GitErrorCode; error?: string }> {
  if (!confirmed) return { ok: false, code: 'need-confirm', error: 'Star 是写操作，要先确认。' };
  const res = await requestBackend<{ ok?: boolean; starred?: boolean }>('git', '/api/github/repo/star', {
    method: 'POST',
    body: { owner, name, on, confirm: true },
    timeoutMs: 30000,
  });
  if (!res.ok || res.data?.ok === false) return { ok: false, ...gitError(res) };
  return { ok: true, starred: res.data?.starred };
}

/**
 * Fork 到本人账号（**写操作**，调用方必须先二次确认）。
 *
 * 不自动克隆、不加 remote；Fork 完前端回到本人画布刷新。
 */
// ── Git Worktree（Office v2，对齐 console-git /api/worktree/{list,add,remove}）──

/** 列出仓库全部 worktree（含主工作树；第一项恒为主工作树）。 */
export async function fetchGitWorktrees(
  repo: string,
): Promise<{ ok: boolean; result?: GitWorktreeListResult; worktrees?: GitWorktree[]; code?: GitErrorCode; error?: string }> {
  const res = await requestBackend<GitWorktreeListResult & { ok?: boolean }>(
    'git',
    `/api/worktree/list?repo=${encodeURIComponent(repo)}`,
    { timeoutMs: 20000 },
  );
  if (!res.ok || res.data?.ok === false || !res.data) return { ok: false, ...gitError(res) };
  return { ok: true, result: res.data, worktrees: res.data.worktrees };
}

/**
 * 新建 worktree（`git worktree add -b <branch> <path> <fromSha|HEAD>`）。
 * ⚠️ 若 `result.attributionError` 非空，表示 Git 操作已成功但归因写入失败，UI 应显示警告。
 */
export async function addGitWorktree(
  params: {
    repo: string;
    path: string;
    branch: string;
    fromSha?: string | null;
    confirm: boolean;
    agentId: string;
    agentName: string;
  },
): Promise<{ ok: boolean; result?: GitWorktreeAddResult; code?: GitErrorCode; error?: string }> {
  if (!params.confirm) {
    return { ok: false, code: 'need-confirm', error: '创建 worktree 是写操作，要先确认。' };
  }
  const body: Record<string, unknown> = {
    repo: params.repo,
    path: params.path,
    branch: params.branch,
    confirm: params.confirm,
    agentId: params.agentId,
    agentName: params.agentName,
  };
  if (params.fromSha && params.fromSha.trim()) {
    body.fromSha = params.fromSha.trim();
  }
  const res = await requestBackend<GitWorktreeAddResult & { ok?: boolean }>('git', '/api/worktree/add', {
    method: 'POST',
    body,
    timeoutMs: 60000,
  });
  if (!res.ok || res.data?.ok === false || !res.data) return { ok: false, ...gitError(res) };
  return { ok: true, result: res.data };
}

/**
 * 移除 worktree（不删分支、不动主工作树）。
 * ⚠️ `force` 必须由调用方显式传入布尔值，永不默认设为 `true`。
 * ⚠️ 若 `result.attributionError` 非空，表示 Git 操作已成功但归因写入失败，UI 应显示警告。
 */
export async function removeGitWorktree(
  params: {
    repo: string;
    path: string;
    force: boolean;
    confirm: boolean;
    agentId: string;
    agentName: string;
  },
): Promise<{ ok: boolean; result?: GitWorktreeRemoveResult; code?: GitErrorCode; error?: string }> {
  if (!params.confirm) {
    return { ok: false, code: 'need-confirm', error: '移除 worktree 是写操作，要先确认。' };
  }
  const res = await requestBackend<GitWorktreeRemoveResult & { ok?: boolean }>('git', '/api/worktree/remove', {
    method: 'POST',
    body: {
      repo: params.repo,
      path: params.path,
      force: Boolean(params.force),
      confirm: params.confirm,
      agentId: params.agentId,
      agentName: params.agentName,
    },
    timeoutMs: 60000,
  });
  if (!res.ok || res.data?.ok === false || !res.data) return { ok: false, ...gitError(res) };
  return { ok: true, result: res.data };
}

export async function forkGitHubRepo(
  owner: string,
  name: string,
  confirmed = false,
): Promise<{ ok: boolean; output?: string; code?: GitErrorCode; error?: string }> {
  if (!confirmed) return { ok: false, code: 'need-confirm', error: 'Fork 是写操作，要先确认。' };
  const res = await requestBackend<{ ok?: boolean; output?: string }>('git', '/api/github/repo/fork', {
    method: 'POST',
    body: { owner, name, confirm: true },
    timeoutMs: 120000,
  });
  if (!res.ok || res.data?.ok === false) return { ok: false, ...gitError(res) };
  return { ok: true, output: res.data?.output };
}
