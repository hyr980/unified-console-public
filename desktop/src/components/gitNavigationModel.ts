import type {
  GitAttributionBySha,
  GitHubRemoteGraph,
  GitRepo,
  GitStashEntry,
} from '../api/types';
import type { CanvasBranch, CanvasCommit } from './gitCanvasLayout';

/** 单个仓库的完整加载数据（图、状态、归因、错误与变更指纹） */
export interface GitRepoSnapshot {
  repo: GitRepo;
  graph: {
    commits: CanvasCommit[];
    branches: CanvasBranch[];
    hasRemoteRefs: boolean;
    canCreateTag?: boolean;
  } | null;
  status: {
    branch: string;
    dirty: boolean;
    dirtyCount: number;
    stagedCount: number;
    unstagedCount: number;
    untrackedCount: number;
    stashes: GitStashEntry[];
    stashCount: number;
    ahead: number;
    behind: number;
    upstream: string | null;
    commitCount: number;
  } | null;
  attribution: Record<string, GitAttributionBySha>;
  /** 提交图读取失败原因（null 表示成功） */
  graphError: string | null;
  /** 状态读取失败原因（null 表示成功；失败时绝不能当成干净） */
  statusError: string | null;
  /** 综合错误提示（向后兼容展示） */
  error: string | null;
  /** 变化检测指纹：覆盖 HEAD、分支、标签、暂存、工作区、stash 与归因 */
  fingerprint: string;
}

export type RepoNavStatusKind = 'error' | 'status-unknown' | 'conflict' | 'dirty' | 'no-upstream' | 'clean';

export interface RepoNavItem {
  path: string;
  name: string;
  isRemote: boolean;
  branch: string;
  dirtyCount: number;
  stagedCount: number;
  unstagedCount: number;
  untrackedCount: number;
  stashCount: number;
  ahead: number;
  behind: number;
  upstream: string | null;
  hasConflict: boolean;
  statusKind: RepoNavStatusKind;
  graphError: string | null;
  statusError: string | null;
  hasGraph: boolean;
  /** 最近一次提交的时间戳（ms），无提交/读取失败时为 -Infinity，用于「最近提交优先」排序 */
  latestCommitAt: number;
}

/** 取提交列表里最新一次提交的时间戳（ms）；空列表或无效日期返回 -Infinity。 */
export function latestCommitTimestamp(commits?: ReadonlyArray<{ date?: string }> | null): number {
  if (!commits || commits.length === 0) return Number.NEGATIVE_INFINITY;
  let latest = Number.NEGATIVE_INFINITY;
  for (const c of commits) {
    if (!c.date) continue;
    const ms = Date.parse(c.date);
    if (Number.isFinite(ms) && ms > latest) latest = ms;
  }
  return latest;
}

export type CrossRepoSearchHitKind = 'repo' | 'branch' | 'tag' | 'commit';

export interface CrossRepoSearchHit {
  id: string;
  kind: CrossRepoSearchHitKind;
  repoPath: string;
  repoName: string;
  sha?: string;
  shortSha?: string;
  title: string;
  subtitle: string;
  isRemote: boolean;
}

/**
 * 计算仓库快照指纹：别只看 HEAD，覆盖分支、标签、暂存/未暂存/未跟踪、stash、ahead/behind、上游与归因。
 */
export function computeRepoSnapshotFingerprint(input: {
  graph: GitRepoSnapshot['graph'];
  status: GitRepoSnapshot['status'];
  attribution: Record<string, GitAttributionBySha>;
  graphError: string | null;
  statusError: string | null;
}): string {
  const g = input.graph;
  const s = input.status;
  const commitsPart = g
    ? `${g.commits.length}:${g.commits[0]?.sha ?? ''}:${g.commits.map((c) => (c.tags?.length ? `${c.short}=${c.tags.join(',')}` : '')).filter(Boolean).join('|')}`
    : `ERR:${input.graphError ?? ''}`;
  const branchesPart = g
    ? g.branches
        .map((b) => `${b.ref}@${b.head}:${b.remote ? 'r' : 'l'}:${b.ahead ?? 0}/${b.behind ?? 0}:${b.diverged ? 1 : 0}`)
        .join(';')
    : '';
  const statusPart = s
    ? `${s.branch}|up=${s.upstream ?? ''}|ab=${s.ahead}/${s.behind}|d=${s.dirty ? 1 : 0}:${s.stagedCount}/${s.unstagedCount}/${s.untrackedCount}|st=${s.stashCount}:${s.stashes.map((x) => x.ref).join(',')}`
    : `SERR:${input.statusError ?? ''}`;
  const attrKeys = Object.keys(input.attribution);
  const attrPart = `${attrKeys.length}:${attrKeys.slice(-5).map((k) => `${k}:${input.attribution[k]?.committed?.agentId ?? ''}:${input.attribution[k]?.pushed?.at ?? ''}`).join(',')}`;
  return `${commitsPart}##${branchesPart}##${statusPart}##${attrPart}`;
}

/**
 * 构建仓库导航条目：严格区分「读取失败」「状态未知」「冲突」「有改动」「无上游」「无改动」。
 */
export function buildRepoNavItems(
  repos: GitRepo[],
  repoData: Map<string, GitRepoSnapshot>,
  remoteGraphs?: Map<string, GitHubRemoteGraph>,
  conflictRepo?: string | null,
): RepoNavItem[] {
  const localItems: RepoNavItem[] = [];
  for (const repo of repos) {
    const snap = repoData.get(repo.path);
    const hasConflict = conflictRepo === repo.path;
    const graphError = snap?.graphError ?? null;
    const statusError = snap?.statusError ?? null;
    const status = snap?.status ?? null;
    const hasGraph = Boolean(snap?.graph);

    let statusKind: RepoNavStatusKind;
    if (graphError && !hasGraph) {
      statusKind = 'error';
    } else if (hasConflict) {
      statusKind = 'conflict';
    } else if (!status) {
      statusKind = statusError ? 'error' : 'status-unknown';
    } else if (status.dirty) {
      statusKind = 'dirty';
    } else if (!status.upstream) {
      statusKind = 'no-upstream';
    } else {
      statusKind = 'clean';
    }

    localItems.push({
      path: repo.path,
      name: repo.name,
      isRemote: false,
      branch: status?.branch ?? snap?.graph?.branches.find((b) => !b.remote)?.name ?? '',
      dirtyCount: status?.dirtyCount ?? 0,
      stagedCount: status?.stagedCount ?? 0,
      unstagedCount: status?.unstagedCount ?? 0,
      untrackedCount: status?.untrackedCount ?? 0,
      stashCount: status?.stashCount ?? 0,
      ahead: status?.ahead ?? 0,
      behind: status?.behind ?? 0,
      upstream: status?.upstream ?? null,
      hasConflict,
      statusKind,
      graphError,
      statusError,
      hasGraph,
      latestCommitAt: latestCommitTimestamp(snap?.graph?.commits),
    });
  }

  // 本地仓库按最近提交时间倒序（JS sort 为稳定排序，同时间保持原登记顺序）
  localItems.sort((a, b) => b.latestCommitAt - a.latestCommitAt);

  const remoteItems: RepoNavItem[] = [];
  if (remoteGraphs) {
    for (const [path, graph] of remoteGraphs) {
      const name = path.replace(/^github:\/\//, '');
      remoteItems.push({
        path,
        name,
        isRemote: true,
        branch: graph.branches[0]?.name ?? '',
        dirtyCount: 0,
        stagedCount: 0,
        unstagedCount: 0,
        untrackedCount: 0,
        stashCount: 0,
        ahead: 0,
        behind: 0,
        upstream: 'origin',
        hasConflict: false,
        statusKind: 'clean',
        graphError: null,
        statusError: null,
        hasGraph: true,
        latestCommitAt: latestCommitTimestamp(graph.commits),
      });
    }
  }
  remoteItems.sort((a, b) => b.latestCommitAt - a.latestCommitAt);
  return [...localItems, ...remoteItems];
}

/**
 * 首次进入页面时选择初始聚焦仓库（只定位，绝不自动锁定写权限）：
 * 1. 上次查看的可用本地仓库（或仍在列表中的可用仓库）；
 * 2. 否则选首个有未提交改动或冲突的可用本地仓库；
 * 3. 否则选首个可用本地仓库；
 * 4. 最后回退到首个可用远端仓库。
 */
export function pickInitialFocusRepo(
  items: RepoNavItem[],
  lastViewedPath: string | null | undefined,
): string | null {
  const usable = items.filter((item) => item.hasGraph);
  if (usable.length === 0) return null;

  if (lastViewedPath) {
    const matched = usable.find((item) => item.path === lastViewedPath);
    if (matched) return matched.path;
  }

  const localUsable = usable.filter((item) => !item.isRemote);
  const dirtyOrConflict = localUsable.find((item) => item.hasConflict || item.statusKind === 'dirty' || item.dirtyCount > 0);
  if (dirtyOrConflict) return dirtyOrConflict.path;

  if (localUsable.length > 0) return localUsable[0].path;
  return usable[0].path;
}

/**
 * 跨库搜索：库名、分支、标签、提交说明、作者、SHA。
 * 点结果只做画布定位，不自动改写或取得写权限。
 */
export function searchAcrossRepos(
  rawQuery: string,
  repos: GitRepo[],
  repoData: Map<string, GitRepoSnapshot>,
  remoteGraphs?: Map<string, GitHubRemoteGraph>,
  limit = 40,
): CrossRepoSearchHit[] {
  const q = rawQuery.trim().toLowerCase();
  if (!q) return [];
  const hits: CrossRepoSearchHit[] = [];
  const pushHit = (hit: CrossRepoSearchHit) => {
    if (hits.length < limit) hits.push(hit);
  };

  // 1. 本地仓库
  for (const repo of repos) {
    if (hits.length >= limit) break;
    const snap = repoData.get(repo.path);
    const graph = snap?.graph;
    if (repo.name.toLowerCase().includes(q) || repo.path.toLowerCase().includes(q)) {
      pushHit({
        id: `repo:${repo.path}`,
        kind: 'repo',
        repoPath: repo.path,
        repoName: repo.name,
        title: repo.name,
        subtitle: snap?.status?.branch ? `本地仓库 · ${snap.status.branch}` : '本地仓库',
        isRemote: false,
      });
    }
    if (!graph) continue;

    for (const branch of graph.branches) {
      if (hits.length >= limit) break;
      if (branch.name.toLowerCase().includes(q) || branch.ref.toLowerCase().includes(q)) {
        pushHit({
          id: `branch:${repo.path}:${branch.ref}`,
          kind: 'branch',
          repoPath: repo.path,
          repoName: repo.name,
          sha: branch.head,
          shortSha: branch.head.slice(0, 7),
          title: branch.name,
          subtitle: `${repo.name} · ${branch.remote ? '远端分支' : '本地分支'}`,
          isRemote: false,
        });
      }
    }

    for (const commit of graph.commits) {
      if (hits.length >= limit) break;
      if (commit.tags && commit.tags.length > 0) {
        for (const tag of commit.tags) {
          if (hits.length >= limit) break;
          if (tag.toLowerCase().includes(q)) {
            pushHit({
              id: `tag:${repo.path}:${tag}:${commit.sha}`,
              kind: 'tag',
              repoPath: repo.path,
              repoName: repo.name,
              sha: commit.sha,
              shortSha: commit.short,
              title: tag,
              subtitle: `${repo.name} · 标签 @ ${commit.short}`,
              isRemote: false,
            });
          }
        }
      }
      const matchSha = commit.sha.toLowerCase().startsWith(q) || commit.short.toLowerCase().includes(q);
      const matchSubject = commit.subject.toLowerCase().includes(q);
      const matchAuthor = commit.author.toLowerCase().includes(q);
      if (matchSha || matchSubject || matchAuthor) {
        pushHit({
          id: `commit:${repo.path}:${commit.sha}`,
          kind: 'commit',
          repoPath: repo.path,
          repoName: repo.name,
          sha: commit.sha,
          shortSha: commit.short,
          title: commit.subject || commit.short,
          subtitle: `${repo.name} · ${commit.short} · ${commit.author}`,
          isRemote: false,
        });
      }
    }
  }

  // 2. 纯远端仓库
  if (remoteGraphs) {
    for (const [path, graph] of remoteGraphs) {
      if (hits.length >= limit) break;
      const repoName = path.replace(/^github:\/\//, '');
      if (repoName.toLowerCase().includes(q)) {
        pushHit({
          id: `repo:${path}`,
          kind: 'repo',
          repoPath: path,
          repoName,
          title: repoName,
          subtitle: 'GitHub 远端仓库',
          isRemote: true,
        });
      }
      for (const branch of graph.branches) {
        if (hits.length >= limit) break;
        if (branch.name.toLowerCase().includes(q)) {
          pushHit({
            id: `branch:${path}:${branch.name}`,
            kind: 'branch',
            repoPath: path,
            repoName,
            sha: branch.head,
            shortSha: branch.head.slice(0, 7),
            title: branch.name,
            subtitle: `${repoName} · 远端分支`,
            isRemote: true,
          });
        }
      }
      for (const commit of graph.commits) {
        if (hits.length >= limit) break;
        if (
          commit.sha.toLowerCase().startsWith(q) ||
          commit.short.toLowerCase().includes(q) ||
          commit.subject.toLowerCase().includes(q) ||
          commit.author.toLowerCase().includes(q)
        ) {
          pushHit({
            id: `commit:${path}:${commit.sha}`,
            kind: 'commit',
            repoPath: path,
            repoName,
            sha: commit.sha,
            shortSha: commit.short,
            title: commit.subject || commit.short,
            subtitle: `${repoName} · ${commit.short} · ${commit.author}`,
            isRemote: true,
          });
        }
      }
    }
  }

  return hits;
}

/**
 * 画布 LOD 缩放分级：
 * - overview (< 0.45)：缩远仅保留库名和关键状态，隐藏提交文本
 * - normal (0.45 ~ 0.95)：显示分支、标签、近期提交摘要
 * - detail (>= 0.95)：放大额外显示作者、时间
 */
export type GitCanvasLod = 'overview' | 'normal' | 'detail';

export function resolveCanvasLod(zoom: number): GitCanvasLod {
  if (!Number.isFinite(zoom) || zoom < 0.45) return 'overview';
  if (zoom < 0.95) return 'normal';
  return 'detail';
}

/**
 * 锁库写权限守卫：
 * - 未锁定时允许（沿用页面自身规则）；
 * - 锁定 A 后对 B 发起任何写操作（提交、丢弃、搁置、同步、切分支、合并、回退等）一律拦截并给出明确提示。
 */
export function checkRepoWriteAccess(
  targetRepo: string,
  lockedRepo: string | null,
  resolveName?: (repoPath: string) => string,
): { allowed: true } | { allowed: false; lockedPath: string; lockedName: string; targetName: string; message: string } {
  if (!lockedRepo || lockedRepo === targetRepo) {
    return { allowed: true };
  }
  const lockedName = resolveName ? resolveName(lockedRepo) : lockedRepo;
  const targetName = resolveName ? resolveName(targetRepo) : targetRepo;
  return {
    allowed: false,
    lockedPath: lockedRepo,
    lockedName,
    targetName,
    message: `当前已锁定「${lockedName}」，不能对「${targetName}」执行写操作；请先退出选择或显式切换到「${targetName}」`,
  };
}
