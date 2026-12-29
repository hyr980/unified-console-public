import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { FolderGit2, FolderOpen, FolderSearch, GitBranch, Github, RefreshCw, Upload } from 'lucide-react';
import {
  addGitRepo,
  checkoutGitBranch,
  cloneGitRepo,
  createGitRepo,
  fetchGitAttribution,
  fetchGitBranchStatus,
  fetchGitGraph,
  fetchGitMergeState,
  fetchGitHubLinks,
  fetchGitHubRepoGraph,
  fetchGitHubRepos,
  fetchGitHubRelease,
  openExternalUrl,
  fetchGitHubStatus,
  fetchGitRepos,
  fetchGitStatus,
  fetchGitVersion,
  pickFolder,
  scanGitRepos,
  stashGitPop,
  stashGitPush,
} from '../api/client';
import type {
  GitAttributionBySha,
  GitBranchStatus,
  GitHubRemoteGraph,
  GitHubStatus,
  GitRepo,
  GitScanResult,
  GitStashEntry,
} from '../api/types';
import { GitCanvas, parseRemotePath, remotePath, type DragState } from '../components/GitCanvas';
import { usePresence } from '../hooks/usePresence';
import { GitHubRepoView } from '../components/GitHubRepoView';
import { GitHubSearchPanel } from '../components/GitHubSearchPanel';
import { GitWorktreePanel } from '../components/GitWorktreePanel';
import { layoutCanvas, type CanvasBranch, type CanvasCommit, type RepoOrigin } from '../components/gitCanvasLayout';
import { decideDrop } from '../components/gitDropDecision';
import { remoteLayerKey } from '../components/gitRemoteKey';
import {
  BranchCreateModal,
  CommitDetailDrawer,
  CreateTagModal,
  ConflictDrawer,
  MergeConfirmModal,
  MergeIntoCommitModal,
  MergeToModal,
  CompareCommitsModal,
  RollbackModal,
  SyncDrawer,
  UncommittedDrawer,
  gitErrorText,
} from '../components/GitPanels';

interface GitPageProps {
  navCollapsed: boolean;
  onNotify: (msg: string) => void;
  /**
   * 「我」的称呼（办公室里的自定义称呼，老大 2026-12-09 定案）。
   *
   * ⚠️ 人在 GUI 里点的操作一律署**自己**的身份（boss），名字用这个称呼 ——
   * Agent 的提交/推送走 MCP，那边才注入 Agent 身份。
   */
  bossName: string;
  /**
   * 办公室成员卡：署名显示用。
   *
   * 定案 #4696 / #4698：画布按稳定身份显示成员卡里的**当前**称呼，
   * 改名后新旧记录一起更新；卡不在（成员删了）就退回记录里的名字快照。
   */
  members?: { id: string; name: string }[];
  ghStatus?: GitHubStatus | null;
  onRefreshGitHub?: () => Promise<void> | void;
}

/** 某个仓库路径认到的操作身份 */
interface RepoActor {
  id: string;
  name: string;
}

/** 单个仓库的加载结果 */
interface RepoData {
  repo: GitRepo;
  graph: { commits: CanvasCommit[]; branches: CanvasBranch[]; hasRemoteRefs: boolean; canCreateTag?: boolean } | null;
  status: {
    branch: string;
    dirty: boolean;
    dirtyCount: number;
    stashes: GitStashEntry[];
    stashCount: number;
    ahead: number;
    behind: number;
    /** 上游分支；null = 还没推过（新分支首次推送靠它判断） */
    upstream: string | null;
    /** 本地提交总数（无上游时用来判断「有没有东西可首次推」） */
    commitCount: number;
  } | null;
  attribution: Record<string, GitAttributionBySha>;
  error: string | null;
}

/**
 * Git 板块（2026-12-09 重做）。
 *
 * ## 跟第一版的差别
 * 第一版是「仓库块列表 → 点开某仓库弹窗显示单仓库 DAG」，跟定案要的
 * 「一张无限画布摆所有仓库」是两种交互模型，所以整个重做了。
 *
 * ## 署名怎么来（老大 2026-12-09 定案）
 * UC 里提交/推送**必须带身份**，没身份就写不了 —— 跟记忆库条目一个口径。
 * 身份分两种来源：
 *   · **人在 GUI 里点** → 一律署「我」自己（`boss`），名字用办公室里的自定义称呼。
 *   · **Agent 走 MCP 调** → 由 console-mcp 注入它自己的成员身份（调用方传的一律覆盖）。
 * 「操作者未知」只留给走 UC 外面跑的 git —— 那些操作我们无从知道是谁。
 * 署名只存 UC 本地，Git 的 author 和 GitHub 上显示的仍是用户自己的账号。
 *
 * ## 画布透明底
 * 页面背景是 `transparent`，让全局那层带鼠标动效的点阵（UcSplashAndDots）透出来。
 */
export function GitPage({ navCollapsed, onNotify, bossName, members, ghStatus: externalGhStatus, onRefreshGitHub }: GitPageProps) {
  const [live, setLive] = useState<boolean | null>(null);
  const [version, setVersion] = useState<string | null>(null);
  const [repos, setRepos] = useState<GitRepo[]>([]);
  const [repoData, setRepoData] = useState<Map<string, RepoData>>(new Map());
  const [loading, setLoading] = useState(false);

  // 添加 / 扫描 / 克隆
  const [addPath, setAddPath] = useState('');
  const [picking, setPicking] = useState(false);
  const [scanRoot, setScanRoot] = useState('');
  const [scanResult, setScanResult] = useState<GitScanResult | null>(null);
  const [scanning, setScanning] = useState(false);
  const [addingScanPaths, setAddingScanPaths] = useState<Set<string>>(() => new Set());
  const [cloneUrl, setCloneUrl] = useState('');
  const [cloneDest, setCloneDest] = useState('');
  const [cloning, setCloning] = useState(false);

  // 交互态
  const [selected, setSelected] = useState<{ repo: string; sha: string } | null>(null);
  const [detail, setDetail] = useState<{ repo: string; sha: string; compact: boolean } | null>(null);
  const [uncommitted, setUncommitted] = useState<{ repo: string; action?: 'commit' | 'discard' } | null>(null);
  const [rollback, setRollback] = useState<{ repo: string; sha: string; branch: string } | null>(null);
  const [conflict, setConflict] = useState<{ repo: string; source: string; target: string; files: string[] } | null>(null);
  const [repoAction, setRepoAction] = useState<'add' | 'scan' | 'clone' | null>(null);
  const [dropTarget, setDropTarget] = useState<{ repo: string; source: string; targets: string[]; fromSha: string; targetSha: string } | null>(null);
  const repoActionPresence = usePresence(live ? repoAction : null, 145);
  const dropTargetPresence = usePresence(dropTarget, 170);
  const [mergeConfirm, setMergeConfirm] = useState<{ repo: string; source: string; target: string; fromSha: string; targetSha: string } | null>(null);
  /** 右键「合并到指定提交」：输入的提交/分支 + 源分支（#4751） */
  const [mergeTo, setMergeTo] = useState<{ repo: string; source: string } | null>(null);
  /** Shift 双选：两个节点（#4751） */
  const [compare, setCompare] = useState<{ repo: string; aSha: string; bSha: string } | null>(null);
  /** 落到历史中间节点的合并（会新建本地分支，定案 #4750） */
  const [mergeIntoCommit, setMergeIntoCommit] = useState<{
    repo: string;
    source: string;
    targetSha: string;
    targetShort: string;
    /** 被拖的那个节点（复制改动要的是具体提交） */
    fromSha: string;
  } | null>(null);
  const [tagCreate, setTagCreate] = useState<{ repo: string; sha: string } | null>(null);
  const [branchCreate, setBranchCreate] = useState<{ repo: string; fromSha: string } | null>(null);
  const [sync, setSync] = useState<string | null>(null);
  /** 节点右键时选的那条分支（不传就用当前分支）；推送必须按它来 */
  const [syncBranch, setSyncBranch] = useState<string | null>(null);
  /**
   * 每个仓库的远端名（origin / 别的名字 / 一个都没有）。
   *
   * ⚠️ 2026-12-10 R3 复审：原来推送写死 origin —— 仓库用别的远端名就推错地方，
   * 没有远端时还让用户点了确认才失败。远端名来自 git remote，跟登不登录无关。
   */
  const [githubTargetByRepo, setGitHubTargetByRepo] = useState<Map<string, { owner: string; name: string }>>(new Map());
  const [remotesByRepo, setRemotesByRepo] = useState<Map<string, string[]>>(new Map());
  /** 所选分支自己的上游（origin/main 这种）—— 推送远端名按它取，不看当前分支 */
  const [syncUpstream, setSyncUpstream] = useState<string | null>(null);
  /**
   * **所选分支自己**的完整同步状态（#4767①）。
   *
   * ⚠️ 不能拿 `repoData.get(sync).status` 顶替：那是页面当前分支的，
   * 右键推别的分支时会误禁用、按错误基线算笔数。拿不到就置 null（不确定就停）。
   */
  const [syncStatus, setSyncStatus] = useState<GitBranchStatus | null>(null);
  const [syncStatusError, setSyncStatusError] = useState<string | null>(null);
  /** 锁定的仓库（定案第 1 节「选择此仓库」）。null = 没锁。 */
  const [lockedRepo, setLockedRepo] = useState<string | null>(null);
  const [worktreeOpen, setWorktreeOpen] = useState(false);
  /**
   * 当前打开的冲突面板（用 ref 让 loadAll 读到最新值，又不必把它塞进依赖）。
   *
   * 关掉冲突弹窗不等于放弃合并（仓库仍停在 MERGING）：每次加载都要把还在合并的仓库捞回来，
   * 但已经在看的那个就别重复设，免得打断用户正在改的内容。
   */
  const conflictRef = useRef<{ repo: string; source: string; target: string; files: string[] } | null>(null);
  // 让 loadAll 读到「当前正开着哪个面板」（ref 不进依赖，避免 loadAll 反复重建）
  conflictRef.current = conflict;
  /** 防止连续点击临时搁置/恢复导致并发抢锁 */
  const stashBusyRef = useRef(false);

  // ── GitHub 侧（2026-12-10）───────────────────────────────────────────────
  const [localGhStatus, setLocalGhStatus] = useState<GitHubStatus | null>(null);
  const ghStatus = externalGhStatus !== undefined ? externalGhStatus : localGhStatus;
  const [searchOpen, setSearchOpen] = useState(false);
  /** 正在看的外部仓库（独立画布）。null = 没开。 */
  const [externalRepo, setExternalRepo] = useState<{ owner: string; name: string } | null>(null);
  /**
   * 纯远端仓库的提交图（登录且联网时才有）。key = `github://owner/name`。
   *
   * #4690：断网或未登录就**隐藏**远端层和纯远端仓库（不删仓库、不退出账号）。
   */
  const [remoteLayer, setRemoteLayer] = useState<{ key: string; graphs: Map<string, GitHubRemoteGraph> } | null>(null);

  const leftOffset = navCollapsed ? 96 : 244;

  // ── 身份认定：人在 GUI 里操作 = 「我」自己 ───────────────────────────────
  //
  // 老大 2026-12-09 定案：GUI 里点的操作一律署**自己**的身份（boss），
  // 名字用办公室里的自定义称呼（`settings.address`，没设过就是「老大」）。
  //
  // ⚠️ 原来那套「遍历成员卡看谁绑了这个仓库路径」撤了 ——
  // 那是给 Agent 用的口径，Agent 走 MCP 时由 console-mcp 注入自己的身份；
  // 人自己在界面上点，署的当然是人。
  const actorOf = useCallback((_repo: string): RepoActor | undefined => {
    const name = bossName.trim();
    return name ? { id: 'boss', name } : undefined;
  }, [bossName]);

  /**
   * 署名名字解析：gentId 查得到成员卡就用**当前**称呼（改名后新旧记录一起更新），
   * 查不到退回记录里的名字快照（成员卡删了也不让旧记录变空）。定案 #4696 / #4698。
   */
  const resolveActorName = useCallback(
    (agentId: string | null | undefined, snapshot: string): string => {
      const id = (agentId ?? '').trim();
      // 本人（boss）的稳定身份不在成员卡里：当前称呼就是设置里那个，
      // 改了称呼之后历史记录也要跟着显示新的（定案 #4696）。
      if (id === 'boss') return bossName.trim() || snapshot;
      if (id) {
        const card = (members ?? []).find((m) => m.id === id);
        const name = card?.name?.trim();
        if (name) return name;
      }
      return snapshot;
    },
    [members, bossName],
  );

  // ── 加载 ────────────────────────────────────────────────────────────────

  const loadOne = useCallback(async (repo: GitRepo): Promise<RepoData> => {
    const [g, s, a] = await Promise.all([
      fetchGitGraph(repo.path, 0),
      fetchGitStatus(repo.path),
      fetchGitAttribution(repo.path),
    ]);
    return {
      repo,
      graph: g.ok && g.graph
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
            // ⚠️ 后端没给 hasRemoteRefs 就按「没查过远端」处理，不能标「仅本地」
            hasRemoteRefs: g.graph.hasRemoteRefs ?? false,
            canCreateTag: g.graph.canCreateTag === true,
          }
        : null,
      status: s.ok && s.status
        ? {
            branch: s.status.branch,
            dirty: s.status.dirty,
            dirtyCount: s.status.staged.length + s.status.unstaged.length + s.status.untracked.length,
            stashes: s.status.stashes ?? [],
            stashCount: s.status.stashCount ?? s.status.stashes?.length ?? 0,
            ahead: s.status.ahead,
            behind: s.status.behind,
            // ⚠️ 无上游（新分支还没推过）时 ahead/behind 恒为 0 —— 不能只靠 ahead 判断能不能推
            upstream: s.status.upstream ?? null,
            commitCount: g.ok && g.graph ? g.graph.commits.length : 0,
          }
        : null,
      attribution: a.ok && a.attribution ? a.attribution.bySha : {},
      error: g.ok ? null : (g.error ?? '读提交图失败'),
    };
  }, []);

  /**
   * 刷新 GitHub 可用态（登录 / 联网 / gh 装没装）。
   *
   * ⚠️ 2026-12-10 R2 复审：原来只在挂载时查一次 —— 掉线再联网、或登录之后，
   * 远端层和推送禁用状态不会自己恢复。现在：挂载、定时（60s）、窗口重新聚焦都刷。
   *
   * ⚠️ #4768②：并发请求会互相覆盖（定时 + 聚焦 + 操作后各来一次，慢的先发后到
   * 就会把新状态盖回旧的）。这里用序号只认**最新一次**的结果，过期的直接丢。
   */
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


  // 打开同步面板时查「所选分支」自己的状态与上游（#4751 / #4767①：不能看页面当前分支）
  useEffect(() => {
    if (!sync) {
      setSyncUpstream(null);
      setSyncStatus(null);
      setSyncStatusError(null);
      return;
    }
    const b = syncBranch ?? repoData.get(sync)?.status?.branch ?? '';
    if (!b) {
      setSyncUpstream(null);
      setSyncStatus(null);
      setSyncStatusError('认不出这条分支，先别推');
      return;
    }
    let cancelled = false;
    setSyncStatus(null);
    setSyncStatusError(null);
    void (async () => {
      const r = await fetchGitBranchStatus(sync, b);
      if (cancelled) return;
      if (!r.ok || !r.status) {
        // ⚠️ 读不到就**不推**：宁可笑话说「先等状态」，也不拿别的分支的数字去凑
        setSyncStatus(null);
        setSyncStatusError(r.error ?? '读不到这条分支的状态');
        setSyncUpstream(null);
        return;
      }
      setSyncStatus(r.status);
      setSyncUpstream(r.status.upstream ?? null);
    })();
    return () => {
      cancelled = true;
    };
  }, [sync, syncBranch, repoData]);
  /** 读每个已登记仓库的远端名（只读 git remote，不联网）。 */
  const loadRemotes = useCallback(async () => {
    const r = await fetchGitHubLinks();
    if (!r.ok || !r.links) return;
    const m = new Map<string, string[]>();
    const targets = new Map<string, { owner: string; name: string }>();
    for (const l of r.links) {
      const githubRemotes = l.remotes.filter((remote) => remote.isGitHub && remote.owner && remote.repo);
      const unique = new Map(githubRemotes.map((remote) => [
        `${remote.owner}/${remote.repo}`.toLowerCase(), remote,
      ]));
      const target = unique.size === 1 ? githubRemotes[0] : githubRemotes.find((remote) => remote.name === 'origin');
      if (target?.owner && target.repo) targets.set(l.repo, { owner: target.owner, name: target.repo });
      m.set(
        l.repo,
        l.remotes.map((x) => x.name).filter((n) => n.length > 0),
      );
    }
    setGitHubTargetByRepo(targets);
    setRemotesByRepo(m);
  }, []);

  const repoLoadSeq = useRef(0);
  const foregroundBusy = useRef(false);
  const loadAll = useCallback(async () => {
    const sequence = ++repoLoadSeq.current;
    foregroundBusy.current = true;
    const stale = () => sequence !== repoLoadSeq.current;
    setLoading(true);
    try {
      const res = await fetchGitRepos();
      if (stale()) return;
      // 顺手刷新 GitHub 可用态：掉线/恢复、登录/退出都在这里跟上
      void loadGh();
        // 远端名（推送要用）也一起刷
        void loadRemotes();
      setLive(res.live);
      setRepos(res.repos);
      if (!res.live) {
        setRepoData(new Map());
        return;
      }
      const v = await fetchGitVersion();
      if (stale()) return;
      setVersion(v.version ?? null);

      const results = await Promise.all(res.repos.map((r) => loadOne(r)));
      if (stale()) return;
      setRepoData(new Map(results.map((r) => [r.repo.path, r])));
      const failed = results.filter((r) => r.error);
      if (failed.length > 0) {
        const first = failed[0];
        onNotify(
          failed.length === 1
            ? `读取本地仓库「${first.repo.name}」失败：${first.error}`
            : `有 ${failed.length} 个本地仓库读取失败（${first.repo.name}：${first.error}）`,
        );
      }

      // 恢复合并态：**每次都查**（刷新、掉线恢复、重进页面都要能找到），
      // 但不打扰已经打开的那个面板。关窗 ≠ 放弃合并，剩余 0 个文件也要能继续完成或取消。
      const states = await Promise.all(res.repos.map((r) => fetchGitMergeState(r.path)));
      if (stale()) return;
      for (let i = 0; i < states.length; i += 1) {
        const st = states[i];
        const s = st.ok ? st.state : undefined;
        if (!s?.merging) continue;
        const path = res.repos[i].path;
        // 已经在看这个仓库的冲突面板就别重复设（会打断用户当前的编辑）
        if (conflictRef.current?.repo === path) break;
        setConflict({
          repo: path,
          source: s.source || '（未知）',
          target: s.target || '（未知）',
          files: s.conflicted,
        });
        onNotify(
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
  }, [loadOne, loadGh, loadRemotes, onNotify]);

  useEffect(() => {
    void loadAll();
  }, [loadAll]);


  /** 推送能不能用：未登录或断网就禁用（#4720「离线/未登录禁用」）。 */
  const pushEnabled =
    ghStatus?.ghInstalled === true && ghStatus.loggedIn === true && ghStatus.online === true;
  function openLinkedGithub(repo: string) {
    const target = githubTargetByRepo.get(repo);
    if (!target || !pushEnabled) return;
    setDetail(null);
    setExternalRepo(target);
  }

  async function openTagRelease(repo: string, tag: string) {
    const target = githubTargetByRepo.get(repo);
    if (!target || !pushEnabled) return;
    const identity = remoteKeyRef.current;
    const result = await fetchGitHubRelease(target.owner, target.name, tag);
    if (remoteKeyRef.current !== identity) return;
    if (result.ok && result.url) {
      await openExternalUrl(result.url);
    } else {
      onNotify(result.ok ? '该标签尚无已发布版本' : (result.code === 'gh-forbidden' ? '找不到该标签的发布，或当前账号无权查看' : result.error));
    }
  }

  const pushDisabledReason = !ghStatus
    ? '正在确认 GitHub 状态…'
    : !ghStatus.ghInstalled
      ? '这台机器没找到 gh，推送不可用'
      : !ghStatus.loggedIn
        ? '还没登录 GitHub，不能推送'
        : !ghStatus.online
          ? '连不上 GitHub，不能推送'
          : undefined;

  /**
   * 远端层的**身份键**：账号 + 联网态（断网/未登录就是 'off'）。
   *
   * ⚠️ #4768②：原来刷新只依赖「可用/不可用」这个布尔值 —— 从账号 A 切到 B，
   * 布尔值一直是 true，effect 不重跑，画布上还挂着 A 的远端仓库。现在按身份键变。
   */
  const remoteKey = remoteLayerKey(ghStatus);
  const remoteKeyRef = useRef(remoteKey);
  remoteKeyRef.current = remoteKey;
  useEffect(() => setExternalRepo(null), [remoteKey]);

  /**
   * 刷新远端层：按 remote URL 把本地仓库和远端仓库对上，
   * 再把**没有本地副本**的本人远端仓库拉提交图摆上画布。
   *
   * 断网或未登录就整层隐藏（#4690：不删仓库、不退出账号）。
   *
   * ⚠️ #4768②：每个 await 之后都核对身份键 —— 换号/掉线期间返回的旧响应
   * 一律丢弃，不能把上一个账号的数据（或空结果）盖到当前画布上。
   */
  const remoteLoadSeq = useRef(0);
  const loadRemote = useCallback(async () => {
    const sequence = ++remoteLoadSeq.current;
    const key = remoteKey;
    if (key === 'off') {
      setRemoteLayer(null);
      return;
    }
    // 换号瞬间先清空，避免新号的画布上短暂挂着旧号的仓库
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
    // 一次最多拉 12 个，别把 GitHub 限流打爆；limit=0 分页拉全量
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
  }, [remoteKey]);

  useEffect(() => {
    void loadRemote();
  }, [loadRemote]);

  /**
   * 已添加的仓库实时更新（老大 2026-12-08 定案：「已添加进来的就实时更新」）。
   *
   * ⚠️ 静默刷新：不置 `loading`，否则刷新按钮一直转圈。也不跟手动的 loadAll 抢 ——
   * 上一轮还没跑完就跳过这一轮。
   */
  const pollingRef = useRef(false);
  const refreshSilently = useCallback(async () => {
    if (pollingRef.current || foregroundBusy.current) return;
    const sequence = ++repoLoadSeq.current;
    pollingRef.current = true;
    try {
      const res = await fetchGitRepos();
      if (sequence !== repoLoadSeq.current) return;
      setLive(res.live);
      // ⚠️ 2026-12-09 修：原先这里只刷 repoData，没刷 repos ——
      // 画布是按 repos 列表去 repoData 里取数据的，仓库登记/卸掉之后列表还是挂载时那份，
      // 取不到就一块都不画（表现：卸了真库、登记了测试库，画布空着）。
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
      const results = await Promise.all(res.repos.map((r) => loadOne(r)));
      if (sequence !== repoLoadSeq.current) return;
      setRepoData(new Map(results.map((r) => [r.repo.path, r])));
    } finally {
      pollingRef.current = false;
    }
  }, [loadOne]);

  useEffect(() => {
    const id = window.setInterval(() => void refreshSilently(), 20000);
    return () => window.clearInterval(id);
  }, [refreshSilently]);

  // ── 画布布局 ────────────────────────────────────────────────────────────

  const layoutOrigins = useRef(new Map<string, RepoOrigin>());
  const { blocks } = useMemo(() => {
    const inputs: Array<{
      path: string;
      name: string;
      branch: string;
      originNormalized?: string | null;
      commits: CanvasCommit[];
      branches: CanvasBranch[];
      dirty: boolean;
      dirtyCount: number;
      stashes?: GitStashEntry[];
      stashCount?: number;
      hasRemoteRefs: boolean;
    }> = [];
    for (const r of repos) {
      const d = repoData.get(r.path);
      if (!d || !d.graph) continue;
      inputs.push({
        path: r.path,
        name: r.name,
        branch: d.status?.branch ?? '',
        originNormalized: r.originNormalized,
        commits: remoteKey === 'off'
          ? d.graph.commits.map((commit) => ({ ...commit, state: undefined }))
          : d.graph.commits,
        branches: remoteKey === 'off' ? d.graph.branches.filter((branch) => !branch.remote) : d.graph.branches,
        dirty: d.status?.dirty ?? false,
        dirtyCount: d.status?.dirtyCount ?? 0,
        stashes: d.status?.stashes ?? [],
        stashCount: d.status?.stashCount ?? 0,
        hasRemoteRefs: remoteKey !== 'off' && d.graph.hasRemoteRefs,
        // ⚠️ conflictTips 已删（dot #4653 / #4709）：它只用来在画布上画冲突方框，
        //    方框整块废除了，冲突改走 ConflictDrawer 弹窗。
      });
    }
    // 纯远端仓库（没有本地副本的本人远端仓库）：摆上画布，只画远端提交图。
    const visibleRemoteGraphs = remoteKey !== 'off' && remoteLayer?.key === remoteKey ? remoteLayer.graphs : [];
    for (const [path, g] of visibleRemoteGraphs) {
      const parsed = parseRemotePath(path);
      if (!parsed) continue;
      inputs.push({
        path,
        name: `${parsed.owner}/${parsed.name}`,
        branch: g.branches[0]?.name ?? '',
        originNormalized: null,
        commits: g.commits.map((c) => ({
          sha: c.sha,
          short: c.short,
          parents: c.parents,
          author: c.author,
          authorEmail: c.authorEmail,
          date: c.date,
          subject: c.subject,
        })),
        branches: g.branches.map((b) => ({
          ref: `refs/heads/${b.name}`,
          name: b.name,
          head: b.head,
          remote: false,
        })),
        dirty: false,
        dirtyCount: 0,
        // 远端视图本身就是远端，不存在「没查过远端」
        hasRemoteRefs: true,
      });
    }
    return layoutCanvas(inputs, layoutOrigins.current);
  }, [repos, repoData, remoteKey, remoteLayer]);

  useEffect(() => {
    for (const block of blocks) {
      layoutOrigins.current.set(block.path, { x: block.x, y: block.y });
    }
    if (!live) return;
    const registered = new Set(repos.map((repo) => repo.path));
    for (const path of layoutOrigins.current.keys()) {
      if (!parseRemotePath(path) && !registered.has(path)) layoutOrigins.current.delete(path);
    }
    if (lockedRepo && !registered.has(lockedRepo)) {
      setLockedRepo(null);
      setWorktreeOpen(false);
    }
    setSelected((current) => current && !registered.has(current.repo) ? null : current);
    setDetail((current) => current && !registered.has(current.repo) ? null : current);
  }, [blocks, live, lockedRepo, repos]);

  /** 归因合并表（悬浮署名用） */
  const attributionFor = (repo: string, sha: string) => repoData.get(repo)?.attribution[sha];

  // ── 添加 / 扫描 ─────────────────────────────────────────────────────────

  async function handleAdd() {
    const p = addPath.trim();
    if (!p) {
      onNotify('请选择仓库目录');
      return;
    }
    const res = await addGitRepo(p);
    if (!res.ok) {
      onNotify(`添加失败：${res.error || '未知错误'}`);
      return;
    }
    onNotify(`已添加仓库：${res.path}`);
    setAddPath('');
    setRepoAction(null);
    await loadAll();
  }

  /**
   * 弹系统原生文件夹选择器，把选中的路径填进「手动添加」输入框（dot #4701）。
   *
   * ⚠️ 只填不提交：选完还得自己点「添加」。手填入口原样保留 —— 选择器调不起来时
   *    （插件没注册、权限没放行、网页版）提示一声，输入框照样能打字。
   */
  async function handlePickFolder() {
    setPicking(true);
    try {
      const picked = await pickFolder('选择要添加的 Git 仓库目录');
      if (picked) setAddPath(picked);
    } catch (e) {
      onNotify(`调不起系统文件夹选择器：${e instanceof Error ? e.message : String(e)}（可以直接手填路径）`);
    } finally {
      setPicking(false);
    }
  }

  async function handleScan() {
    const root = scanRoot.trim();
    if (!root) {
      onNotify('要填扫描起点 —— 全盘扫描是显式操作，默认不扫');
      return;
    }
    setScanning(true);
    try {
      const res = await scanGitRepos(root, 500);
      if (!res.ok || !res.result) {
        onNotify(`扫描失败：${res.error || '未知错误'}`);
        return;
      }
      setScanResult(res.result);
      onNotify(`扫到 ${res.result.count} 个仓库${res.result.truncated ? '（达到上限，没扫完）' : ''}`);
    } finally {
      setScanning(false);
    }
  }

  async function handleClone() {
    const url = cloneUrl.trim();
    const dest = cloneDest.trim();
    if (!url || !dest) {
      onNotify('要填远端地址和克隆到哪个目录');
      return;
    }
    setCloning(true);
    try {
      const res = await cloneGitRepo(url, dest);
      if (!res.ok) {
        onNotify(`克隆失败：${res.error || '未知错误'}`);
        return;
      }
      onNotify(`已克隆并登记：${res.path}${res.branch ? `（${res.branch}）` : ''}`);
      setCloneUrl('');
      setCloneDest('');
      setRepoAction(null);
      await loadAll();
    } finally {
      setCloning(false);
    }
  }

  const registeredSet = useMemo(() => new Set(repos.map((r) => r.path.toLowerCase())), [repos]);

  // ── 冲突处理（dot #4653 / #4709：冲突直接弹窗）──────────────────────────
  //
  // ⚠️ 2026-12-10 改：原来走「画布上画方框 + 节点抖动 + 点框里节点整份文件全选一边」，
  //    那条路违反定案「不默认整份文件全选一边」。现在合并一出冲突就直接弹
  //    ConflictDrawer —— 逐处选 A / 选 B / 自己改，全解完再「完成合并」。
  //    画布不再画框、不再抖、不再锁节点；取消合并在弹窗里点。
  //    「旧方框抖动废除」这条 #4653 也一并落实了。

  // ── 拖拽结束：分支还是合并 ──────────────────────────────────────────────

  /**
   * 拖拽落点判定走纯函数 decideDrop（可证伪断言在 gitDropDecision.check.ts）。
   *
   * ⚠️ 要点：
   *   · **跨仓库一律拒** —— 两个同源仓库（克隆/fork）有相同 SHA，不拦就会在自己库里
   *     合并掉用户以为落到别的库的那一下（2026-12-10 复审点名的「跨库误拖」）；
   *   · 落到谁身上谁接收：A 拖到 B ⇒ source=A、target=B；
   *   · 后端 merge 要「当前就在 target 分支上」且 target 是分支名，所以落点必须是本地分支末端。
   */
  const handleDragEnd = useCallback((drag: DragState | null) => {
    if (!drag) return;
    const d = decideDrop({
      dragKind: drag.kind === 'merge' ? 'merge' : 'branch',
      fromRepo: drag.fromRepo,
      fromSha: drag.fromSha,
      targetRepo: drag.targetRepo ?? null,
      targetSha: drag.targetSha ?? null,
      branchesOf: (repo) => repoData.get(repo)?.graph?.branches ?? [],
      commitsOf: (repo) => repoData.get(repo)?.graph?.commits ?? [],
    });
    if (d.kind === 'reject') {
      onNotify(d.reason);
    } else if (d.kind === 'branch') {
      // 老大 2026-12-09 定案：松手弹**居中弹窗**「确定新建分支」（不是右侧抽屉）
      setBranchCreate({ repo: d.repo, fromSha: d.fromSha });
    } else if (d.kind === 'choose-target') {
      if (drag.targetSha) setDropTarget({ ...d, fromSha: drag.fromSha, targetSha: drag.targetSha });
    } else if (d.kind === 'merge') {
      if (drag.targetSha) setMergeConfirm({ ...d, fromSha: drag.fromSha, targetSha: drag.targetSha });
    } else if (d.kind === 'merge-into-commit') {
      // 落到历史中间节点：会**另建一条本地分支**再合并，原分支一动不动（定案 #4750）
      setMergeIntoCommit({
        repo: d.repo,
        source: d.source,
        targetSha: d.targetSha,
        targetShort: d.targetShort,
        // 复制改动要的是具体提交：就是被拖的这个节点
        fromSha: drag.fromSha,
      });
    }
  }, [repoData, onNotify]);

  /** 节点显示用：所属的本地分支名，没有就短 SHA */
  const labelOfSha = useCallback(
    (repo: string, sha: string): string => {
      const branches = repoData.get(repo)?.graph?.branches ?? [];
      const b = branches.find((x) => !x.remote && x.head === sha);
      return b?.name ?? sha.slice(0, 7);
    },
    [repoData],
  );
  /**
   * 某个提交上有哪些**本地分支末端**（多条时让用户选，见 #4777③）。
   * 只认本地分支；远端跟踪分支不算「末端」。
   */
  const tipsAt = useCallback(
    (repo: string, sha: string): string[] =>
      (repoData.get(repo)?.graph?.branches ?? [])
        .filter((b) => !b.remote && b.head === sha)
        .map((b) => b.name),
    [repoData],
  );

  const anyDrawer = detail || uncommitted || sync || rollback || (worktreeOpen && lockedRepo);

  return (
    <div
      data-git-page
      style={{
        position: 'fixed',
        top: 48,
        bottom: 16,
        left: leftOffset,
        right: 16,
        overflow: 'hidden',
        // ⚠️ 透明：让全局点阵透出来
        background: 'transparent',
        zIndex: 'var(--z-page)',
        transition: 'left 0.26s var(--spring)',
      }}
    >
      {/* 顶部状态条 —— ⚠️ 不用玻璃卡：玻璃卡会盖住全局点阵 */}
      <div
        className="enter-top"
        style={{
          position: 'absolute',
          top: 0,
          left: 0,
          right: 0,
          padding: '10px 16px',
          display: 'flex',
          alignItems: 'center',
          justifyContent: 'space-between',
          gap: 12,
          zIndex: 'var(--z-page-sticky)',
          background: 'transparent',
        }}
      >
        <div style={{ display: 'flex', alignItems: 'center', gap: 10, minWidth: 0 }}>
          <FolderGit2 size={18} strokeWidth={1.8} />
          <span style={{ fontSize: 14, fontWeight: 600 }}>Git 画布</span>
          {live === false && (
            <span className="mono" style={{ fontSize: 11.5, color: 'var(--text-muted)' }}>
              Git 服务未连接
            </span>
          )}
          {live && version && (
            <span className="mono" style={{ fontSize: 11.5, color: 'var(--text-muted)' }}>
              git {version}
            </span>
          )}
        </div>
        <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
          {/* GitHub 侧入口（2026-12-10）：搜索 / 本人远端仓库；远端层只在登录且联网时可用 */}
          {live && <button type="button" className="ghost-btn" aria-expanded={repoAction !== null}
            onClick={() => setRepoAction((value) => value ? null : 'add')}>
            <FolderOpen size={14} aria-hidden /> 仓库
          </button>}
          <button type="button" className="ghost-btn" onClick={() => setSearchOpen((v) => !v)}>
            <Github size={14} strokeWidth={1.8} aria-hidden />
            GitHub
          </button>
          <button type="button" className="ghost-btn" disabled={loading} aria-busy={loading} onClick={() => void loadAll()}>
            <RefreshCw size={14} strokeWidth={1.8} className={loading ? 'uc-spin' : undefined} aria-hidden />
            {loading ? '刷新中…' : '刷新'}
          </button>
        </div>
      </div>

      {/* 添加与扫描 —— 同样不用玻璃卡 */}
      {repoActionPresence.present && repoActionPresence.value && (
        <div
          className="uc-menu-pop"
          data-closing={repoActionPresence.closing || undefined}
          style={{
            position: 'absolute',
            top: 56,
            left: 0,
            width: 420,
            maxWidth: '92%',
            padding: '10px 14px',
            display: 'flex',
            flexDirection: 'column',
            gap: 8,
            zIndex: 'var(--z-page-sticky)',
            background: 'var(--surface-input)',
            border: '1px solid var(--hairline)',
            borderRadius: 'var(--radius-card)',
          }}
          onKeyDown={(event) => { if (event.key === 'Escape') setRepoAction(null); }}
        >
          <div className="git-repo-actions">
            {([['add', '添加'], ['scan', '扫描'], ['clone', '克隆']] as const).map(([key, label]) => (
              <button key={key} type="button" className={`segmented-btn ${repoActionPresence.value === key ? 'active' : ''}`}
                aria-pressed={repoActionPresence.value === key} onClick={() => setRepoAction(key)}>{label}</button>
            ))}
          </div>
          {repoActionPresence.value === 'add' && <div className="enter-swap" style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
            <input
              className="mono"
              value={addPath}
              onChange={(e) => setAddPath(e.target.value)}
              aria-label="本地仓库目录"
              placeholder="仓库目录"
              onKeyDown={(e) => {
                if (e.key === 'Enter') void handleAdd();
              }}
              style={{
                flex: 1,
                minWidth: 0,
                padding: '6px 10px',
                borderRadius: 'var(--radius-sm)',
                background: 'var(--surface-input)',
                border: '1px solid var(--border-glass)',
                fontSize: 12.5,
              }}
            />
            {/* 原生文件夹选择器（dot #4701）：只把选中的路径填进上面的输入框，不直接添加。
                手填入口原样保留 —— 选择器调不起来时照样能打字。 */}
            <button
              type="button"
              className="ghost-btn"
              style={{ flexShrink: 0 }}
              disabled={picking}
              aria-busy={picking}
              onClick={() => void handlePickFolder()}
            >
              <FolderOpen size={14} strokeWidth={1.8} aria-hidden />
              {picking ? '选择中…' : '选择文件夹'}
            </button>
            <button type="button" className="primary-btn" style={{ flexShrink: 0 }} onClick={() => void handleAdd()}>
              添加
            </button>
          </div>}
          {repoActionPresence.value === 'scan' && <div className="enter-swap" style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
            <input
              className="mono"
              value={scanRoot}
              onChange={(e) => setScanRoot(e.target.value)}
              aria-label="扫描目录"
              placeholder="扫描目录"
              onKeyDown={(e) => {
                if (e.key === 'Enter') void handleScan();
              }}
              style={{
                flex: 1,
                padding: '6px 10px',
                borderRadius: 'var(--radius-sm)',
                background: 'var(--surface-input)',
                border: '1px solid var(--border-glass)',
                fontSize: 12.5,
              }}
            />
            <button type="button" className="ghost-btn" disabled={scanning} aria-busy={scanning} onClick={() => void handleScan()}>
              <FolderSearch size={14} strokeWidth={1.8} aria-hidden />
              {scanning ? '扫描中…' : '扫描'}
            </button>
          </div>}
          {/* 克隆（2026-12-09 补）：远端地址 + 克隆到哪个目录，克隆完自动登记 */}
          {repoActionPresence.value === 'clone' && <div className="enter-swap" style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
            <input
              className="mono"
              value={cloneUrl}
              onChange={(e) => setCloneUrl(e.target.value)}
              aria-label="克隆来源"
              placeholder="仓库地址"
              style={{
                flex: 1,
                minWidth: 0,
                padding: '6px 10px',
                borderRadius: 'var(--radius-sm)',
                background: 'var(--surface-input)',
                border: '1px solid var(--border-glass)',
                fontSize: 12.5,
              }}
            />
            <input
              className="mono"
              value={cloneDest}
              onChange={(e) => setCloneDest(e.target.value)}
              aria-label="克隆目标目录"
              placeholder="目标目录"
              onKeyDown={(e) => {
                if (e.key === 'Enter') void handleClone();
              }}
              style={{
                flex: 1,
                minWidth: 0,
                padding: '6px 10px',
                borderRadius: 'var(--radius-sm)',
                background: 'var(--surface-input)',
                border: '1px solid var(--border-glass)',
                fontSize: 12.5,
              }}
            />
            <button type="button" className="ghost-btn" disabled={cloning} aria-busy={cloning} onClick={() => void handleClone()}>
              {cloning ? '克隆中…' : '克隆'}
            </button>
          </div>}
          {repoAction === 'scan' && scanResult && (
            <div className="fade-in" style={{ display: 'flex', flexDirection: 'column', gap: 4, maxHeight: 160, overflowY: 'auto' }}>
              <div className="mono" style={{ fontSize: 11, color: 'var(--text-secondary)' }}>
                扫到 {scanResult.count} 个{scanResult.truncated && '（达到上限，没扫完）'}
              </div>
              {scanResult.repos.map((r) => (
                <div
                  key={r.path}
                  style={{
                    display: 'flex',
                    alignItems: 'center',
                    gap: 8,
                    padding: '4px 8px',
                    borderRadius: 'var(--radius-sm)',
                    background: 'var(--surface-subtle)',
                    fontSize: 11.5,
                  }}
                >
                  <span className="mono" style={{ flex: 1, minWidth: 0, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }} title={r.path}>
                    {r.path}
                  </span>
                  {registeredSet.has(r.path.toLowerCase()) ? (
                    <span style={{ fontSize: 10.5, color: 'var(--text-muted)' }}>已登记</span>
                  ) : (
                    <button
                      type="button"
                      className="ghost-btn"
                      disabled={addingScanPaths.has(r.path)}
                      style={{ fontSize: 11, padding: '2px 8px' }}
                      onClick={async () => {
                        if (addingScanPaths.has(r.path)) return;
                        setAddingScanPaths((prev) => {
                          const next = new Set(prev);
                          next.add(r.path);
                          return next;
                        });
                        try {
                          const res = await addGitRepo(r.path);
                          if (res.ok) {
                            onNotify(`已添加：${res.path}`);
                            await loadAll();
                          } else {
                            onNotify(`添加失败：${res.error || '未知错误'}`);
                          }
                        } finally {
                          setAddingScanPaths((prev) => {
                            const next = new Set(prev);
                            next.delete(r.path);
                            return next;
                          });
                        }
                      }}
                    >
                      {addingScanPaths.has(r.path) ? '添加中…' : '添加'}
                    </button>
                  )}
                </div>
              ))}
            </div>
          )}
        </div>
      )}

      {/* 画布 */}
      <div style={{ position: 'absolute', inset: 0, paddingTop: 56 }}>
        <div inert={!live} style={{ position: 'absolute', inset: 0 }}>
          <GitCanvas
            blocks={blocks}
            hasDockedDetail={detail?.compact === true}
            attributionFor={attributionFor}
            selectedCommit={selected}
            onSelect={(repo, sha) => setSelected({ repo, sha })}
            onOpenCommit={(repo, sha, compact = false) => setDetail({ repo, sha, compact })}
            onOpenUncommitted={(repo, action) => { setDetail(null); setUncommitted({ repo, action }); }}
            onDragEnd={handleDragEnd}
            onCheckoutBranch={(repo, name) => {
              void (async () => {
                const res = await tryCheckout(repo, name, actorOf(repo));
                onNotify(res.message);
                if (res.ok) await loadAll();
              })();
            }}
            // 空白处右键「添加已有仓库」：路径由画布菜单给，登记还是走后端（定案第 1 节）
            onAddRepo={(path) => {
              void (async () => {
                const res = await addGitRepo(path);
                if (res.ok) {
                  const key = res.path ?? path;
                  onNotify(`已添加仓库：${key}`);
                  await loadAll();
                } else {
                  onNotify(`添加失败：${res.error || '未知错误'}`);
                }
              })();
            }}
            onCreateRepo={(path) => {
              void (async () => {
                const res = await createGitRepo(path);
                if (res.ok) {
                  const key = res.path ?? path;
                  onNotify(`已新建仓库：${key}${res.branch ? `（${res.branch}）` : ''}`);
                  await loadAll();
                } else {
                  onNotify(`新建失败：${res.error || '未知错误'}`);
                }
              })();
            }}
            onScanRoot={(root) => {
              void (async () => {
                const res = await scanGitRepos(root, 500);
                if (!res.ok || !res.result) {
                  onNotify(`扫描失败：${res.error || '未知错误'}`);
                  return;
                }
                setScanRoot(root);
                setScanResult(res.result);
                setRepoAction('scan');
                onNotify(`扫到 ${res.result.count} 个仓库${res.result.truncated ? '（达到上限，没扫完）' : ''}`);
              })();
            }}
            lockedRepo={lockedRepo}
            onLockRepo={setLockedRepo}
            // 推送在节点右键（#4720）：画布只报「点了推」，确认与执行都在同步面板里
            // ⚠️ 必须把用户右键选的那条分支带出去：原来只带 repo，
            //    同步面板就退回「当前分支」，推的和选的对不上（R3 复审第 1 项）
            onPushBranch={(repo, branch) => {
              setSyncBranch(branch);
              setSync(repo);
            }}
            pushEnabled={pushEnabled}
            pushDisabledReason={pushDisabledReason}
            // 纯远端块的节点：打开外部仓库独立画布
            onOpenRemote={(owner, name) => setExternalRepo({ owner, name })}
            onOpenTag={(repo, tag) => void openTagRelease(repo, tag)}
            canOpenTag={(repo) => pushEnabled && githubTargetByRepo.has(repo)}
            // 署名名字：成员卡当前称呼优先，退回名字快照
            resolveActorName={resolveActorName}
            // Shift+点第二个节点 → 对比/合并（#4751）；第一个节点用当前选中的那个
            onShiftSelect={(repo, sha) => {
              const first = selected;
              if (!first) {
                onNotify('先点一下起点节点，再按住 Shift 点第二个节点');
                return;
              }
              if (first.repo !== repo) {
                onNotify('两个节点必须在同一个仓库里');
                return;
              }
              if (first.sha === sha) {
                onNotify('两个节点是同一个提交');
                return;
              }
              setDetail(null);
              setCompare({ repo, aSha: first.sha, bSha: sha });
            }}
            // 右键「合并到…」：走同一条真链路（落到分支末端/历史提交由后端落定）
            onMergeTo={(repo, branch) => setMergeTo({ repo, source: branch })}
            onCreateTag={lockedRepo && repoData.get(lockedRepo)?.graph?.canCreateTag
              ? (repo, sha) => setTagCreate({ repo, sha }) : undefined}
            onStashPush={(repo) => {
              if (stashBusyRef.current) return;
              stashBusyRef.current = true;
              void (async () => {
                try {
                  const res = await stashGitPush(repo);
                  if (!res.ok) {
                    onNotify(`临时搁置失败：${gitErrorText(res.code, res.error)}`);
                    return;
                  }
                  onNotify('已临时搁置工作区改动，节点已原位变灰');
                  await loadAll();
                } finally {
                  stashBusyRef.current = false;
                }
              })();
            }}
            onStashPop={(repo, stashRef) => {
              if (stashBusyRef.current) return;
              stashBusyRef.current = true;
              void (async () => {
                try {
                  const res = await stashGitPop(repo, stashRef);
                  if (!res.ok) {
                    onNotify(`恢复搁置失败：${gitErrorText(res.code, res.error)}`);
                    return;
                  }
                  onNotify('已恢复临时搁置的改动');
                  await loadAll();
                } finally {
                  stashBusyRef.current = false;
                }
              })();
            }}
            onRollbackCommit={(repo, sha) => {
              const branch = repoData.get(repo)?.status?.branch ?? '';
              setDetail(null);
              setRollback({ repo, sha, branch });
            }}
            onNotify={onNotify}
          />
        </div>
        {live && blocks.length === 0 && !loading && !repoAction && (
          <div className="git-empty-state fade-in">
            <span>暂无仓库</span>
            <button type="button" className="ghost-btn" onClick={() => setRepoAction('add')}>添加仓库</button>
          </div>
        )}
      </div>

      {/*
        锁定仓库后的侧栏常驻条（定案第 1 节「侧栏常驻当前仓库和『退出选择』」）。
        锁定后只对这个仓库开放具体 Git 操作，其他仓库变灰且不可操作。
      */}
      {lockedRepo && (
        <div
          className="glass-island-strong enter-bottom"
          style={{
            position: 'absolute',
            left: 16,
            bottom: 16,
            padding: '8px 12px',
            borderRadius: 'var(--radius-control)',
            display: 'flex',
            alignItems: 'center',
            gap: 10,
            fontSize: 12.5,
            zIndex: 'var(--z-page-float)',
          }}
        >
          <span style={{ color: 'var(--text-muted)' }}>当前仓库</span>
          <span className="mono" style={{ color: 'var(--text-primary)' }}>
            {repos.find((r) => r.path === lockedRepo)?.name ?? lockedRepo}
          </span>
          {!conflict && (
            <button type="button" className="ghost-btn" onClick={() => {
              setDetail(null);
              setSyncBranch(null);
              setWorktreeOpen(false);
              setSync(lockedRepo);
            }}>
              <Upload size={14} strokeWidth={1.8} aria-hidden />
              同步
            </button>
          )}
          <button type="button" className="ghost-btn" aria-pressed={worktreeOpen} onClick={() => {
            setDetail(null);
            setUncommitted(null);
            setRollback(null);
            setSync(null);
            setSyncBranch(null);
            setWorktreeOpen((v) => !v);
          }}>
            <GitBranch size={14} strokeWidth={1.8} aria-hidden />
            Worktree
          </button>
          <button type="button" className="ghost-btn" style={{ fontSize: 11.5, padding: '3px 10px' }} onClick={() => { setWorktreeOpen(false); setLockedRepo(null); }}>
            退出选择
          </button>
        </div>
      )}

      {/* 抽屉层 */}
      {anyDrawer && (
        <div style={{ position: 'absolute', inset: 0, zIndex: 'var(--z-panel)', pointerEvents: 'none' }}>
          <div style={{ position: 'absolute', inset: 0, pointerEvents: 'none' }}>
            {detail && (
              <CommitDetailDrawer
                key={`${detail.repo}:${detail.sha}`}
                repo={detail.repo}
                sha={detail.sha}
                compact={detail.compact}
                onOpenTag={pushEnabled && githubTargetByRepo.has(detail.repo) ? (tag) => void openTagRelease(detail.repo, tag) : undefined}
                onOpenGithub={pushEnabled && githubTargetByRepo.has(detail.repo) ? () => openLinkedGithub(detail.repo) : undefined}
                tags={repoData.get(detail.repo)?.graph?.commits.find((commit) => commit.sha === detail.sha)?.tags}
                onExpand={() => setDetail((current) => current && { ...current, compact: false })}
                attribution={attributionFor(detail.repo, detail.sha)}
                resolveActorName={resolveActorName}
                onClose={() => setDetail(null)}
              />
            )}
            {uncommitted && (
              <UncommittedDrawer
                repo={uncommitted.repo}
                initialAction={uncommitted.action}
                actor={actorOf(uncommitted.repo)}
                onClose={() => setUncommitted(null)}
                onCommitted={() => void loadAll()}
                onNotify={onNotify}
              />
            )}
            {rollback && (
              <RollbackModal
                repo={rollback.repo}
                sha={rollback.sha}
                branch={rollback.branch}
                actor={actorOf(rollback.repo)}
                onClose={() => setRollback(null)}
                onDone={() => void loadAll()}
                onNotify={onNotify}
              />
            )}
            {worktreeOpen && lockedRepo && (
              <GitWorktreePanel
                repo={lockedRepo}
                repoName={repos.find((r) => r.path === lockedRepo)?.name ?? lockedRepo}
                actor={actorOf(lockedRepo)}
                onClose={() => setWorktreeOpen(false)}
                onChanged={() => void loadAll()}
                onNotify={onNotify}
              />
            )}
            {sync && (() => {
              const d = repoData.get(sync);
              // ⚠️ 2026-12-10 收口复审（#4749）：不能只取第一个远端 ——
              // 当前分支的上游可能是别的远端（upstream 形如 `upstream/main`），按上游前缀匹配；
              // 没上游才退回第一个远端。
              // ⚠️ 用**所选分支**自己的上游（#4751 / #4767①），不看页面当前分支的 status
              const upRemote = syncUpstream?.split('/')[0] ?? '';
              const upstreamRemote =
                upRemote && (remotesByRepo.get(sync) ?? []).includes(upRemote) ? upRemote : undefined;
              const branchName = syncBranch ?? d?.status?.branch ?? '';
              return (
                <SyncDrawer
                  repo={sync}
                  branch={branchName}
                  // ⚠️ 状态只认「这条分支自己的」；读不到就传 null，面板会停下不让推
                  status={syncStatus && syncStatus.branch === branchName ? syncStatus : null}
                  statusError={syncStatusError}
                  actor={actorOf(sync)}
                  pushEnabled={pushEnabled}
                  pushDisabledReason={pushDisabledReason}
                  remote={upstreamRemote ?? remotesByRepo.get(sync)?.[0]}
                  noRemote={remotesByRepo.has(sync) && (remotesByRepo.get(sync)?.length ?? 0) === 0}
                  onClose={() => {
                    setSync(null);
                    setSyncBranch(null);
                  }}
                  onDone={() => void loadAll()}
                  onNotify={onNotify}
                />
              );
            })()}
          </div>
        </div>
      )}

      {/* 拖出分支松手后的居中弹窗（老大 2026-12-09 定案）。放最外层：盖在抽屉层之上 */}
      {tagCreate && (
        <CreateTagModal repo={tagCreate.repo} sha={tagCreate.sha} actor={actorOf(tagCreate.repo)}
          onClose={() => setTagCreate(null)} onCreated={(name) => {
            setTagCreate(null);
            onNotify(`已添加本地标签 ${name}`);
            void loadAll();
          }} />
      )}
      {branchCreate && (
        <BranchCreateModal
          repo={branchCreate.repo}
          fromSha={branchCreate.fromSha}
          actor={actorOf(branchCreate.repo)}
          onClose={() => setBranchCreate(null)}
          onCreated={() => void loadAll()}
          onNotify={onNotify}
        />
      )}

      {/* 合并确认：居中弹窗，取消 / 确定（老大 2026-12-09 定案） */}
      {dropTargetPresence.present && dropTargetPresence.value && (
        <div
          className="git-target-backdrop backdrop-in"
          data-closing={dropTargetPresence.closing || undefined}
          onClick={() => setDropTarget(null)}
        >
          <div className="glass-island-strong git-target-dialog modal-pop" role="dialog" aria-modal="true"
            aria-label="选择目标分支" onClick={(event) => event.stopPropagation()}
            onKeyDown={(event) => { if (event.key === 'Escape') setDropTarget(null); }}>
            <strong>选择目标分支</strong>
            {dropTargetPresence.value.targets.map((target) => (
              <button key={target} type="button" className="ghost-btn" onClick={() => {
                setMergeConfirm({ ...dropTargetPresence.value!, target });
                setDropTarget(null);
              }}>{target}</button>
            ))}
            <button type="button" autoFocus className="ghost-btn" onClick={() => setDropTarget(null)}>取消</button>
          </div>
        </div>
      )}
      {mergeConfirm && (
        <MergeConfirmModal
          repo={mergeConfirm.repo}
          source={mergeConfirm.source}
          target={mergeConfirm.target}
          targetSha={mergeConfirm.targetSha}
          fromSha={mergeConfirm.fromSha}
          actor={actorOf(mergeConfirm.repo)}
          onClose={() => setMergeConfirm(null)}
          onMerged={() => void loadAll()}
          onConflict={(files: string[]) => {
            setConflict({
              repo: mergeConfirm.repo,
              source: mergeConfirm.source,
              target: mergeConfirm.target,
              files,
            });
            // 冲突直接弹窗（dot #4653 / #4709）：合并确认关掉，ConflictDrawer 顶上。
            setMergeConfirm(null);
            void loadAll();
          }}
          onNotify={onNotify}
        />
      )}

      {/* 右键「合并到指定提交」：把源分支合到用户输入的提交上（#4751） */}
      {mergeTo && (
        <MergeToModal
          repo={mergeTo.repo}
          source={mergeTo.source}
          tipsAt={(value) => {
            const branches = (repoData.get(mergeTo.repo)?.graph?.branches ?? []).filter((branch) => !branch.remote);
            const named = branches.find((branch) => branch.name === value || branch.ref === value);
            if (named) return [named.name];
            if (!/^[0-9a-f]{4,64}$/i.test(value)) return [];
            const graph = repoData.get(mergeTo.repo)?.graph;
            const hashes = new Set([
              ...(graph?.commits ?? []).map((commit) => commit.sha),
              ...branches.map((branch) => branch.head),
            ].filter((sha) => sha.startsWith(value.toLowerCase())));
            return hashes.size === 1 ? tipsAt(mergeTo.repo, [...hashes][0]) : [];
          }}
          actor={actorOf(mergeTo.repo)}
          onClose={() => setMergeTo(null)}
          onMerged={() => void loadAll()}
          onConflict={(files, targetShort) => {
            setMergeTo(null);
            setConflict({ repo: mergeTo.repo, source: mergeTo.source, target: targetShort, files });
            void loadAll();
          }}
          onNotify={onNotify}
        />
      )}

      {/* Shift 双选：对比 / 合并（#4751） */}
      {compare && (
        <CompareCommitsModal
          repo={compare.repo}
          aSha={compare.aSha}
          bSha={compare.bSha}
          tipsAt={(sha) => tipsAt(compare.repo, sha)}
          aLabel={labelOfSha(compare.repo, compare.aSha)}
          bLabel={labelOfSha(compare.repo, compare.bSha)}
          actor={actorOf(compare.repo)}
          canWrite={lockedRepo === compare.repo}
          onClose={() => setCompare(null)}
          onMerged={() => void loadAll()}
          onConflict={(files, source, target) => {
            setCompare(null);
            setConflict({
              repo: compare.repo,
              source,
              target,
              files,
            });
            void loadAll();
          }}
          onNotify={onNotify}
        />
      )}
      {/* 落到历史中间节点：会**另建一条本地分支**再合并，原分支一动不动（定案 #4750） */}
      {mergeIntoCommit && (
        <MergeIntoCommitModal
          repo={mergeIntoCommit.repo}
          source={mergeIntoCommit.source}
          targetSha={mergeIntoCommit.targetSha}
          targetShort={mergeIntoCommit.targetShort}
          fromSha={mergeIntoCommit.fromSha}
          actor={actorOf(mergeIntoCommit.repo)}
          onClose={() => setMergeIntoCommit(null)}
          onMerged={() => void loadAll()}
          onConflict={(files) => {
            setMergeIntoCommit(null);
            setConflict({
              repo: mergeIntoCommit.repo,
              source: mergeIntoCommit.source,
              target: mergeIntoCommit.targetShort,
              files,
            });
            void loadAll();
          }}
          onNotify={onNotify}
        />
      )}


      {/*
        合并冲突：直接弹窗（dot #4653「有冲突直接弹窗」/ #4709）。
        ⚠️ 画布上的方框、抖动、只读锁整块废除了 —— 这里是唯一入口。
        逐处选 A / 选 B / 自己改；全解完点「完成合并」才长汇合节点；
        点「取消合并」仓库回到合并前，节点回原位、不留合并节点（定案第 3 节）。
      */}
      {conflict && (
        <ConflictDrawer
          repo={conflict.repo}
          source={conflict.source}
          target={conflict.target}
          conflicted={conflict.files}
          actor={actorOf(conflict.repo)}
          onClose={() => setConflict(null)}
          onResolved={() => void loadAll()}
          onNotify={onNotify}
        />
      )}

      {/* 切分支（任务二）：入口在画布右键节点菜单里，真正切的动作走 tryCheckout */}

      {/* GitHub 搜索 / 本人远端仓库（远端层只在登录且联网时可用，#4690） */}
      <GitHubSearchPanel
        key={remoteKey}
        open={searchOpen}
        status={ghStatus}
        onClose={() => setSearchOpen(false)}
        onOpen={(owner, name) => {
          setSearchOpen(false);
          setExternalRepo({ owner, name });
        }}
        onNotify={onNotify}
      />

      {/* 外部仓库：独立画布 + 侧栏（信息 / Star / Issues / PR / Fork） */}
      {externalRepo && remoteKey !== 'off' && (
        <GitHubRepoView
          key={`${remoteKey}:${externalRepo.owner}/${externalRepo.name}`}
          owner={externalRepo.owner}
          name={externalRepo.name}
          status={ghStatus}
          onClose={() => setExternalRepo(null)}
          onForked={() => {
            // Fork 完回到本人画布（#4720 / dot #4759）：不自动克隆到硬盘，
            // 只刷新远端层让 fork 出现在画布上；要落到本地用现有的手动克隆入口。
            void loadRemote();
            setExternalRepo(null);
            void loadGh();
            setSearchOpen(true);
          }}
          onNotify={onNotify}
        />
      )}
    </div>
  );
}

/** 切分支：dirty-worktree 要提示先提交或暂存，不替用户丢改动。 */
export async function tryCheckout(
  repo: string,
  name: string,
  actor: RepoActor | undefined,
): Promise<{ ok: boolean; message: string }> {
  if (!actor) {
    return { ok: false, message: '没有成员卡认领这个仓库，不能切分支' };
  }
  const res = await checkoutGitBranch(repo, name, actor.id, actor.name);
  if (res.ok) return { ok: true, message: `已切到 ${name}` };
  return { ok: false, message: gitErrorText(res.code, res.error) };
}
