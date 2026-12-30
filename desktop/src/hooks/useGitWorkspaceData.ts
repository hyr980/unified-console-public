import { useCallback, useEffect, useRef, useState } from 'react';
import {
  fetchGitAttribution,
  fetchGitGraph,
  fetchGitHubLinks,
  fetchGitHubRepoGraph,
  fetchGitHubRepos,
  fetchGitHubStatus,
  fetchGitMergeState,
  fetchGitRepos,
  fetchGitStatus,
  fetchGitVersion,
} from '../api/client';
import type { GitHubRemoteGraph, GitHubStatus, GitRepo } from '../api/types';
import { remotePath } from '../components/GitCanvas';
import { remoteLayerKey } from '../components/gitRemoteKey';
import {
  computeRepoSnapshotFingerprint,
  type GitRepoSnapshot,
} from '../components/gitNavigationModel';

interface ConflictInfo {
  repo: string;
  source: string;
  target: string;
  files: string[];
}

interface UseGitWorkspaceDataOptions {
  externalGhStatus?: GitHubStatus | null;
  onRefreshGitHub?: () => Promise<void> | void;
  conflictRef: React.MutableRefObject<ConflictInfo | null>;
  onConflictDetected: (conflict: ConflictInfo, notice: string) => void;
  onNotify: (msg: string) => void;
}

/**
 * Git 页面数据刷新与缓存 Hook（从 GitPage 按职责拆分）：
 * - 逐库流式落盘：快库先显示，不因慢库或坏库拖死全盘；
 * - 逐库保留 graphError / statusError，绝不把读取失败当成「暂无仓库」或「干净」；
 * - 20 秒静默轮询按完整 fingerprint（HEAD/分支/标签/暂存/未暂存/未跟踪/stash/归因）跳过未变库，
 *   保留原对象引用，避免无意义布局重排，并防旧响应覆盖新状态；
 * - 手动刷新同步覆盖远端图，且严格校验 remoteKey 防切号串数据。
 */
export function useGitWorkspaceData({
  externalGhStatus,
  onRefreshGitHub,
  conflictRef,
  onConflictDetected,
  onNotify,
}: UseGitWorkspaceDataOptions) {
  const [live, setLive] = useState<boolean | null>(null);
  const [version, setVersion] = useState<string | null>(null);
  const [repos, setRepos] = useState<GitRepo[]>([]);
  const [repoData, setRepoData] = useState<Map<string, GitRepoSnapshot>>(new Map());
  const [loading, setLoading] = useState(false);
  const [retryingRepos, setRetryingRepos] = useState<Set<string>>(() => new Set());
  const [githubTargetByRepo, setGitHubTargetByRepo] = useState<Map<string, { owner: string; name: string }>>(new Map());
  const [remotesByRepo, setRemotesByRepo] = useState<Map<string, string[]>>(new Map());

  const [localGhStatus, setLocalGhStatus] = useState<GitHubStatus | null>(null);
  const ghStatus = externalGhStatus !== undefined ? externalGhStatus : localGhStatus;
  const [remoteLayer, setRemoteLayer] = useState<{ key: string; graphs: Map<string, GitHubRemoteGraph> } | null>(null);

  const remoteKey = remoteLayerKey(ghStatus);
  const remoteKeyRef = useRef(remoteKey);
  remoteKeyRef.current = remoteKey;

  const loadOne = useCallback(async (repo: GitRepo): Promise<GitRepoSnapshot> => {
    const [g, s, a] = await Promise.all([
      fetchGitGraph(repo.path, 0),
      fetchGitStatus(repo.path),
      fetchGitAttribution(repo.path),
    ]);
    const graph =
      g.ok && g.graph
        ? {
            commits: g.graph.commits.map((c) => ({
              sha: c.sha,
              short: c.short,
              parents: c.parents,
              author: c.author,
              authorEmail: c.authorEmail,
              date: c.date,
              subject: c.subject,
              state: c.state,
              tags: c.tags,
            })),
            branches: g.graph.branches,
            hasRemoteRefs: g.graph.hasRemoteRefs ?? false,
            canCreateTag: g.graph.canCreateTag === true,
          }
        : null;
    const status =
      s.ok && s.status
        ? {
            branch: s.status.branch,
            dirty: s.status.dirty,
            dirtyCount: s.status.staged.length + s.status.unstaged.length + s.status.untracked.length,
            stagedCount: s.status.staged.length,
            unstagedCount: s.status.unstaged.length,
            untrackedCount: s.status.untracked.length,
            stashes: s.status.stashes ?? [],
            stashCount: s.status.stashCount ?? s.status.stashes?.length ?? 0,
            ahead: s.status.ahead,
            behind: s.status.behind,
            upstream: s.status.upstream ?? null,
            commitCount: graph ? graph.commits.length : 0,
          }
        : null;
    const attribution = a.ok && a.attribution ? a.attribution.bySha : {};
    const graphError = g.ok ? null : (g.error ?? '读提交图失败');
    const statusError = s.ok ? null : (s.error ?? '读工作区状态失败');
    const fingerprint = computeRepoSnapshotFingerprint({
      graph,
      status,
      attribution,
      graphError,
      statusError,
    });
    return {
      repo,
      graph,
      status,
      attribution,
      graphError,
      statusError,
      error: graphError ?? statusError,
      fingerprint,
    };
  }, []);

  const ghSeqRef = useRef(0);
  const loadGh = useCallback(async () => {
    if (onRefreshGitHub) {
      await onRefreshGitHub();
      return;
    }
    const seq = ++ghSeqRef.current;
    const r = await fetchGitHubStatus();
    if (seq !== ghSeqRef.current) return;
    setLocalGhStatus(r.ok && r.status ? r.status : null);
  }, [onRefreshGitHub]);

  useEffect(() => {
    if (onRefreshGitHub) return;
    void loadGh();
    const id = window.setInterval(() => void loadGh(), 60000);
    const onFocus = () => void loadGh();
    window.addEventListener('focus', onFocus);
    return () => {
      window.clearInterval(id);
      window.removeEventListener('focus', onFocus);
    };
  }, [loadGh, onRefreshGitHub]);

  const loadRemotes = useCallback(async () => {
    const r = await fetchGitHubLinks();
    if (!r.ok || !r.links) return;
    const m = new Map<string, string[]>();
    const targets = new Map<string, { owner: string; name: string }>();
    for (const l of r.links) {
      const githubRemotes = l.remotes.filter((remote) => remote.isGitHub && remote.owner && remote.repo);
      const unique = new Map(githubRemotes.map((remote) => [`${remote.owner}/${remote.repo}`.toLowerCase(), remote]));
      const target = unique.size === 1 ? githubRemotes[0] : githubRemotes.find((remote) => remote.name === 'origin');
      if (target?.owner && target.repo) targets.set(l.repo, { owner: target.owner, name: target.repo });
      m.set(l.repo, l.remotes.map((x) => x.name).filter((n) => n.length > 0));
    }
    setGitHubTargetByRepo(targets);
    setRemotesByRepo(m);
  }, []);

  const remoteLoadSeq = useRef(0);
  const loadRemote = useCallback(async () => {
    const sequence = ++remoteLoadSeq.current;
    const key = remoteKeyRef.current;
    if (key === 'off') {
      setRemoteLayer(null);
      return;
    }
    const stale = () => remoteLoadSeq.current !== sequence || remoteKeyRef.current !== key;
    const [linksRes, reposRes] = await Promise.all([fetchGitHubLinks(), fetchGitHubRepos(50)]);
    if (stale()) return;
    const links = linksRes.ok && linksRes.links ? linksRes.links : [];
    const mine = reposRes.ok && reposRes.repos ? reposRes.repos : [];
    const linked = new Set<string>();
    for (const l of links) {
      for (const r of l.remotes) {
        if (r.isGitHub && r.owner && r.repo) {
          linked.add(`${r.owner.toLowerCase()}/${r.repo.toLowerCase()}`);
        }
      }
    }
    const pure = mine.filter((r) => !linked.has(r.nameWithOwner.toLowerCase()));
    const graphs = new Map<string, GitHubRemoteGraph>();
    const loaded = await Promise.all(
      pure.slice(0, 12).map(async (r) => ({
        path: remotePath(r.owner.login, r.name),
        result: await fetchGitHubRepoGraph(r.owner.login, r.name, 0),
      })),
    );
    if (stale()) return;
    for (const { path, result } of loaded) {
      if (result.ok && result.graph) graphs.set(path, result.graph);
    }
    setRemoteLayer({ key, graphs });
  }, []);

  useEffect(() => {
    // 账号切换或离线瞬间立刻清空旧账号远端层，防止串数据
    setRemoteLayer((prev) => (prev && prev.key !== remoteKey ? null : prev));
    void loadRemote();
  }, [remoteKey, loadRemote]);

  const repoLoadSeq = useRef(0);
  const foregroundBusy = useRef(false);

  const mergeRepoSnap = useCallback((snap: GitRepoSnapshot) => {
    setRepoData((prev) => {
      const existing = prev.get(snap.repo.path);
      if (existing && existing.fingerprint === snap.fingerprint) return prev;
      const next = new Map(prev);
      next.set(snap.repo.path, snap);
      return next;
    });
  }, []);

  const loadAll = useCallback(
    async (opts?: { includeRemote?: boolean }) => {
      const sequence = ++repoLoadSeq.current;
      foregroundBusy.current = true;
      const stale = () => sequence !== repoLoadSeq.current;
      setLoading(true);
      try {
        const res = await fetchGitRepos();
        if (stale()) return;
        void loadGh();
        void loadRemotes();
        if (opts?.includeRemote) {
          void loadRemote();
        }
        setLive(res.live);
        setRepos(res.repos);
        if (!res.live) {
          setRepoData(new Map());
          return;
        }
        // 清理已移除的仓库缓存，同时保留尚在列表中的仓库避免闪烁
        const validSet = new Set(res.repos.map((r) => r.path));
        setRepoData((prev) => {
          let changed = false;
          const next = new Map(prev);
          for (const key of next.keys()) {
            if (!validSet.has(key)) {
              next.delete(key);
              changed = true;
            }
          }
          return changed ? next : prev;
        });

        const v = await fetchGitVersion();
        if (stale()) return;
        setVersion(v.version ?? null);

        // 快库先显示：每个仓库完成后立即按指纹合并进 state
        const results = await Promise.all(
          res.repos.map(async (r) => {
            const snap = await loadOne(r);
            if (!stale()) mergeRepoSnap(snap);
            return snap;
          }),
        );
        if (stale()) return;

        const failed = results.filter((r) => r.error);
        if (failed.length > 0) {
          const first = failed[0];
          onNotify(
            failed.length === 1
              ? `读取本地仓库「${first.repo.name}」失败：${first.error}`
              : `有 ${failed.length} 个本地仓库读取失败（${first.repo.name}：${first.error}）`,
          );
        }

        const states = await Promise.all(res.repos.map((r) => fetchGitMergeState(r.path)));
        if (stale()) return;
        for (let i = 0; i < states.length; i += 1) {
          const st = states[i];
          const s = st.ok ? st.state : undefined;
          if (!s?.merging) continue;
          const path = res.repos[i].path;
          if (conflictRef.current?.repo === path) break;
          onConflictDetected(
            {
              repo: path,
              source: s.source || '（未知）',
              target: s.target || '（未知）',
              files: s.conflicted,
            },
            s.conflicted.length > 0
              ? `这个仓库还在合并中（还剩 ${s.conflicted.length} 个文件），已把冲突面板打开`
              : '这个仓库还在合并中（文件都解完了，只差完成或取消），已把面板打开',
          );
          break;
        }
      } finally {
        if (!stale()) {
          foregroundBusy.current = false;
          setLoading(false);
        }
      }
    },
    [conflictRef, loadGh, loadOne, loadRemote, loadRemotes, mergeRepoSnap, onConflictDetected, onNotify],
  );

  const retryRepo = useCallback(
    async (path: string) => {
      const repo = repos.find((r) => r.path === path);
      if (!repo) return;
      setRetryingRepos((prev) => new Set(prev).add(path));
      try {
        const snap = await loadOne(repo);
        mergeRepoSnap(snap);
        if (snap.error) {
          onNotify(`重试读取「${repo.name}」仍失败：${snap.error}`);
        } else {
          onNotify(`已恢复读取「${repo.name}」`);
        }
      } finally {
        setRetryingRepos((prev) => {
          const next = new Set(prev);
          next.delete(path);
          return next;
        });
      }
    },
    [loadOne, mergeRepoSnap, onNotify, repos],
  );

  useEffect(() => {
    void loadAll();
  }, [loadAll]);

  // 20 秒静默轮询：防旧响应覆盖、逐库比对指纹、未变库保留引用不重排
  const pollingRef = useRef(false);
  const refreshSilently = useCallback(async () => {
    if (pollingRef.current || foregroundBusy.current) return;
    const sequence = ++repoLoadSeq.current;
    pollingRef.current = true;
    try {
      const res = await fetchGitRepos();
      if (sequence !== repoLoadSeq.current) return;
      setLive(res.live);
      setRepos((prev) => {
        const same =
          prev.length === res.repos.length &&
          prev.every((p, i) => p.path === res.repos[i].path && p.name === res.repos[i].name);
        return same ? prev : res.repos;
      });
      if (!res.live) {
        setRepoData(new Map());
        return;
      }
      const validSet = new Set(res.repos.map((r) => r.path));
      setRepoData((prev) => {
        let changed = false;
        const next = new Map(prev);
        for (const key of next.keys()) {
          if (!validSet.has(key)) {
            next.delete(key);
            changed = true;
          }
        }
        return changed ? next : prev;
      });
      await Promise.all(
        res.repos.map(async (r) => {
          const snap = await loadOne(r);
          if (sequence !== repoLoadSeq.current) return;
          mergeRepoSnap(snap);
        }),
      );
    } finally {
      pollingRef.current = false;
    }
  }, [loadOne, mergeRepoSnap]);

  useEffect(() => {
    const id = window.setInterval(() => void refreshSilently(), 20000);
    return () => window.clearInterval(id);
  }, [refreshSilently]);

  return {
    live,
    version,
    repos,
    repoData,
    loading,
    retryingRepos,
    ghStatus,
    remoteKey,
    remoteKeyRef,
    remoteLayer,
    githubTargetByRepo,
    remotesByRepo,
    loadAll,
    loadGh,
    loadRemote,
    retryRepo,
  };
}
