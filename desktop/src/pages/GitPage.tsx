import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { AlertTriangle, FolderGit2, FolderOpen, FolderSearch, GitBranch, Github, PanelLeft, RefreshCw, Upload } from 'lucide-react';
import {
  addGitRepo,
  checkoutGitBranch,
  cloneGitRepo,
  createGitRepo,
  fetchGitBranchStatus,
  fetchGitHubRelease,
  openExternalUrl,
  pickFolder,
  scanGitRepos,
  stashGitPop,
  stashGitPush,
} from '../api/client';
import type {
  GitBranchStatus,
  GitHubStatus,
  GitScanResult,
  GitStashEntry,
} from '../api/types';
import { GitCanvas, parseRemotePath, type DragState } from '../components/GitCanvas';
import { usePresence } from '../hooks/usePresence';
import { useGitWorkspaceData } from '../hooks/useGitWorkspaceData';
import { GitRepoNav } from '../components/GitRepoNav';
import {
  buildRepoNavItems,
  checkRepoWriteAccess,
  latestCommitTimestamp,
  pickInitialFocusRepo,
  searchAcrossRepos,
} from '../components/gitNavigationModel';
import { GitHubRepoView } from '../components/GitHubRepoView';
import { GitHubSearchPanel } from '../components/GitHubSearchPanel';
import { GitWorktreePanel } from '../components/GitWorktreePanel';
import { layoutCanvas, type CanvasBranch, type CanvasCommit, type RepoOrigin } from '../components/gitCanvasLayout';
import { decideDrop } from '../components/gitDropDecision';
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
  UncommittedDrawer, InlinePush,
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
  // 导航与跨库搜索
  const [narrowWindow, setNarrowWindow] = useState(() => (typeof window !== 'undefined' ? window.innerWidth < 1040 : false));
  const [navOpen, setNavOpen] = useState(() => (typeof window !== 'undefined' ? window.innerWidth >= 1040 : true));
  const [navSearch, setNavSearch] = useState('');
  const [activeRepo, setActiveRepo] = useState<string | null>(() => {
    try {
      return window.localStorage.getItem('uc-git-last-repo');
    } catch {
      return null;
    }
  });
  const [cameraCommand, setCameraCommand] = useState<{
    seq: number;
    kind: 'initial-focus' | 'fit-all' | 'locate-tip' | 'locate-commit';
    repo?: string;
    sha?: string;
  } | null>(null);
  const cameraSeqRef = useRef(0);
  const initialFocusTriggeredRef = useRef(false);

  const issueCamera = useCallback(
    (kind: 'initial-focus' | 'fit-all' | 'locate-tip' | 'locate-commit', repo?: string, sha?: string) => {
      cameraSeqRef.current += 1;
      setCameraCommand({ seq: cameraSeqRef.current, kind, repo, sha });
    },
    [],
  );

  const rememberActiveRepo = useCallback((path: string) => {
    setActiveRepo(path);
    try {
      window.localStorage.setItem('uc-git-last-repo', path);
    } catch {
      // ignore storage errors
    }
  }, []);

  useEffect(() => {
    const onResize = () => {
      const isNarrow = window.innerWidth < 1040;
      setNarrowWindow((prev) => {
        if (prev !== isNarrow && isNarrow) setNavOpen(false);
        return isNarrow;
      });
    };
    window.addEventListener('resize', onResize);
    return () => window.removeEventListener('resize', onResize);
  }, []);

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
  const [lockSlot, setLockSlot] = useState<HTMLDivElement | null>(null);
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
  const [searchOpen, setSearchOpen] = useState(false);
  /** 正在看的外部仓库（独立画布）。null = 没开。 */
  const [externalRepo, setExternalRepo] = useState<{ owner: string; name: string } | null>(null);

  const handleConflictDetected = useCallback(
    (info: { repo: string; source: string; target: string; files: string[] }, notice: string) => {
      setConflict(info);
      onNotify(notice);
    },
    [onNotify],
  );

  const {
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
  } = useGitWorkspaceData({
    externalGhStatus,
    onRefreshGitHub,
    conflictRef,
    onConflictDetected: handleConflictDetected,
    onNotify,
  });

  const repoActionPresence = usePresence(live ? repoAction : null, 145);
  const dropTargetPresence = usePresence(dropTarget, 170);

  const leftOffset = navCollapsed ? 96 : 244;

  // 零 Agent / 离线 / 未配置办公室称呼时，人工在 GUI 操作仍应独立可用
  const actorOf = useCallback((_repo: string): RepoActor => {
    const name = bossName.trim() || '本地用户';
    return { id: 'boss', name };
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

  useEffect(() => setExternalRepo(null), [remoteKey]);

  const visibleRemoteMap = useMemo(
    () => (remoteKey !== 'off' && remoteLayer?.key === remoteKey ? remoteLayer.graphs : undefined),
    [remoteKey, remoteLayer],
  );

  const navItems = useMemo(
    () => buildRepoNavItems(repos, repoData, visibleRemoteMap, conflict?.repo ?? null),
    [repos, repoData, visibleRemoteMap, conflict?.repo],
  );

  const navSearchHits = useMemo(
    () => searchAcrossRepos(navSearch, repos, repoData, visibleRemoteMap),
    [navSearch, repos, repoData, visibleRemoteMap],
  );

  // 首次进入页面时自动定位到上次查看/首个有改动/首个可用仓库的当前分支末端与未提交入口（不自动锁定写权限）
  useEffect(() => {
    if (initialFocusTriggeredRef.current) return;
    const target = pickInitialFocusRepo(navItems, activeRepo);
    if (!target) return;
    initialFocusTriggeredRef.current = true;
    rememberActiveRepo(target);
    issueCamera('initial-focus', target);
  }, [activeRepo, issueCamera, navItems, rememberActiveRepo]);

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
    const localInputs: typeof inputs = [];
    for (const r of repos) {
      const d = repoData.get(r.path);
      if (!d || !d.graph) continue;
      localInputs.push({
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
    localInputs.sort((a, b) => latestCommitTimestamp(b.commits) - latestCommitTimestamp(a.commits));
    inputs.push(...localInputs);

    // 纯远端仓库（没有本地副本的本人远端仓库）：按最近提交倒序摆上画布。
    const visibleRemoteGraphs = remoteKey !== 'off' && remoteLayer?.key === remoteKey ? remoteLayer.graphs : [];
    const remoteInputs: typeof inputs = [];
    for (const [path, g] of visibleRemoteGraphs) {
      const parsed = parseRemotePath(path);
      if (!parsed) continue;
      remoteInputs.push({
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
    remoteInputs.sort((a, b) => latestCommitTimestamp(b.commits) - latestCommitTimestamp(a.commits));
    inputs.push(...remoteInputs);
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

  const repoNameOf = useCallback(
    (repoPath: string) => repos.find((r) => r.path === repoPath)?.name ?? repoPath,
    [repos],
  );

  const guardWrite = useCallback(
    (targetRepo: string): boolean => {
      const check = checkRepoWriteAccess(targetRepo, lockedRepo, repoNameOf);
      if (!check.allowed) {
        onNotify(check.message);
        return false;
      }
      return true;
    },
    [lockedRepo, onNotify, repoNameOf],
  );

  function renderPush(path: string, branch: string, disabled = false, refresh?: () => void) {
    const remotes = remotesByRepo.get(path) ?? [];
    const actor = actorOf(path);
    const reason = disabled || conflict || (lockedRepo && lockedRepo !== path) ? '当前无法推送'
      : !pushEnabled ? pushDisabledReason || '推送不可用'
      : !branch || !remotes.length ? '缺少分支或远端' : undefined;
    return <InlinePush key={JSON.stringify([path, branch, actor, remotes])} repo={path} branch={branch}
      actor={actor} remotes={remotes} disabledReason={reason} onNotify={onNotify}
      onDone={() => { refresh?.(); void loadAll(); }} />;
  }

  function openLocalSync(path: string) {
    if (!guardWrite(path) || conflict) return;
    setExternalRepo(null);
    setDetail(null);
    setUncommitted(null);
    setRollback(null);
    setWorktreeOpen(false);
    rememberActiveRepo(path);
    setSyncBranch(null);
    setSync(path);
  }

  const linkedRepos = externalRepo ? navItems.filter(item => {
    const target = githubTargetByRepo.get(item.path);
    return !item.isRemote && target && target.owner.toLowerCase() === externalRepo.owner.toLowerCase()
      && target.name.toLowerCase() === externalRepo.name.toLowerCase();
  }) : [];
  const linked = linkedRepos.length === 1 ? linkedRepos[0] : linkedRepos.find(item => item.path === lockedRepo);
  const activeLocal = navItems.find(item => !item.isRemote && item.path === (lockedRepo ?? activeRepo));

  const anyDrawer = detail || uncommitted || sync || rollback || (worktreeOpen && lockedRepo);
  // 右侧停靠的简要详情（detail.compact === true）是非模态侧卡，不能冻结画布，
  // 否则用户无法 Shift+点第二个节点对比差异或继续在画布上点选/平移。
  const anyBlockingModalOpen = Boolean(
    (detail && !detail.compact) ||
      uncommitted ||
      sync ||
      rollback ||
      (worktreeOpen && lockedRepo) ||
      conflict ||
      mergeConfirm ||
      branchCreate ||
      tagCreate ||
      compare ||
      mergeTo ||
      mergeIntoCommit ||
      dropTarget ||
      searchOpen ||
      externalRepo,
  );

  const navDockOffset = live && navOpen && !narrowWindow ? 280 : 0;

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
      {/* 顶部状态条 —— 宽屏侧栏展开时对齐在侧栏右侧，不悬在侧栏头顶 */}
      <div
        className="enter-top"
        style={{
          position: 'absolute',
          top: 0,
          left: navDockOffset,
          right: 0,
          padding: '10px 16px',
          display: 'flex',
          alignItems: 'center',
          justifyContent: 'space-between',
          gap: 12,
          zIndex: 'var(--z-page-sticky)',
          background: 'transparent',
          transition: 'left 0.28s var(--spring)',
        }}
      >
        <div style={{ display: 'flex', alignItems: 'center', gap: 10, minWidth: 0 }}>
          {live && !navOpen && (
            <button
              type="button"
              className="ghost-btn"
              aria-expanded={false}
              title="展开仓库导航"
              onClick={() => setNavOpen(true)}
              style={{ padding: '4px 8px' }}
            >
              <PanelLeft size={14} strokeWidth={1.8} aria-hidden />
              导航
            </button>
          )}
          <FolderGit2 size={18} strokeWidth={1.8} />
          <span style={{ fontSize: 14, fontWeight: 600 }}>Git 画布</span>
          {live === false && (
            <span className="mono" style={{ fontSize: 11.5, color: 'var(--text-muted)' }}>
              Git 服务未连接
            </span>
          )}
          {live && !lockedRepo && activeLocal && activeLocal.ahead > 0 && !activeLocal.hasConflict && !conflict ? (
            <button type="button" className="primary-btn"
              title={`${activeLocal.name} · ${activeLocal.branch} → ${activeLocal.upstream}`}
              onClick={() => openLocalSync(activeLocal.path)}>
              <Upload size={14} aria-hidden /> 推送 {activeLocal.ahead} 笔
            </button>
          ) : live && version && (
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
          <button type="button" className="ghost-btn" disabled={loading} aria-busy={loading} onClick={() => void loadAll({ includeRemote: true })}>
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

      {/* 可收起仓库导航（宽屏左侧停靠，窄窗抽屉浮层） */}
      {live && (
        <GitRepoNav
          open={navOpen}
          narrow={narrowWindow}
          items={navItems}
          activeRepo={activeRepo}
          lockedRepo={lockedRepo}
          retryingRepos={retryingRepos}
          searchQuery={navSearch}
          searchHits={navSearchHits}
          onSearchChange={setNavSearch}
          onClose={() => setNavOpen(false)}
          onLocateRepo={(path) => {
            rememberActiveRepo(path);
            issueCamera('locate-tip', path);
          }}
          onLocateCommit={(repoPath, sha) => {
            rememberActiveRepo(repoPath);
            issueCamera('locate-commit', repoPath, sha);
          }}
          onOpenUncommitted={(path) => {
            rememberActiveRepo(path);
            setDetail(null);
            setUncommitted({ repo: path, action: 'commit' });
          }}
          onRetryRepo={(path) => void retryRepo(path)}
          renderPush={renderPush}
        />
      )}

      {/* 画布：宽屏侧栏展开时位于侧栏右侧独立区域，画布线不从侧栏下方穿透 */}
      <div
        style={{
          position: 'absolute',
          top: 0,
          right: 0,
          bottom: 0,
          left: navDockOffset,
          paddingTop: 56,
          overflow: 'hidden',
          transition: 'left 0.28s var(--spring)',
        }}
      >
        <div inert={!live || anyBlockingModalOpen} style={{ position: 'absolute', inset: 0 }}>
          <GitCanvas
            blocks={blocks}
            hasDockedDetail={detail?.compact === true}
            navLeftInset={0}
            cameraCommand={cameraCommand}
            lockSlot={lockSlot}
            suppressQuickBar={anyBlockingModalOpen}
            activeRepo={activeRepo}
            onActiveRepoChange={rememberActiveRepo}
            onCreateBranchFromCommit={(repo, sha) => {
              if (!guardWrite(repo)) return;
              setBranchCreate({ repo, fromSha: sha });
            }}
            attributionFor={attributionFor}
            selectedCommit={selected}
            onSelect={(repo, sha) => setSelected({ repo, sha })}
            onClearSelect={() => {
              setSelected(null);
              setDetail((cur) => (cur?.compact ? null : cur));
            }}
            onOpenCommit={(repo, sha, compact = false) => setDetail({ repo, sha, compact })}
            onOpenUncommitted={(repo, action) => {
              setDetail(null);
              setUncommitted({ repo, action });
            }}
            onDragEnd={(drag) => {
              if (drag && !guardWrite(drag.fromRepo)) return;
              handleDragEnd(drag);
            }}
            onCheckoutBranch={(repo, name) => {
              if (!guardWrite(repo)) return;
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
            onLockRepo={(path) => {
              setLockedRepo(path);
              if (path) setNavOpen(prev => narrowWindow ? false : prev);
            }}
            // 推送在节点右键（#4720）：画布只报「点了推」，确认与执行都在同步面板里
            // ⚠️ 必须把用户右键选的那条分支带出去：原来只带 repo，
            //    同步面板就退回「当前分支」，推的和选的对不上（R3 复审第 1 项）
            onPushBranch={(repo, branch) => {
              if (!guardWrite(repo)) return;
              setDetail(null);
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
            onMergeTo={(repo, branch) => {
              if (!guardWrite(repo)) return;
              setMergeTo({ repo, source: branch });
            }}
            onCreateTag={lockedRepo && repoData.get(lockedRepo)?.graph?.canCreateTag
              ? (repo, sha) => {
                  if (!guardWrite(repo)) return;
                  setTagCreate({ repo, sha });
                }
              : undefined}
            onStashPush={(repo) => {
              if (!guardWrite(repo)) return;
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
              if (!guardWrite(repo)) return;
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
              if (!guardWrite(repo)) return;
              const branch = repoData.get(repo)?.status?.branch ?? '';
              setDetail(null);
              setRollback({ repo, sha, branch });
            }}
            onNotify={onNotify}
          />
        </div>
        {/* 只有真空列表才引导添加；已登记仓库全部读取失败时逐库展示错误原因与重试 */}
        {live && repos.length === 0 && blocks.length === 0 && !loading && !repoAction && (
          <div className="git-empty-state fade-in">
            <span>暂无仓库</span>
            <button type="button" className="ghost-btn" onClick={() => setRepoAction('add')}>添加仓库</button>
          </div>
        )}
        {live && repos.length > 0 && blocks.length === 0 && !loading && !repoAction && (
          <div className="git-error-state glass-island-strong fade-in">
            <div style={{ display: 'flex', alignItems: 'center', gap: 8, fontWeight: 600, fontSize: 13.5 }}>
              <AlertTriangle size={16} style={{ color: 'var(--accent-red)' }} aria-hidden />
              <span>已登记的 {repos.length} 个本地仓库暂时全部读取失败</span>
            </div>
            <div style={{ display: 'flex', flexDirection: 'column', gap: 6, width: '100%' }}>
              {repos.map((r) => {
                const snap = repoData.get(r.path);
                const errMsg = snap?.graphError ?? snap?.statusError ?? '未能读取仓库数据';
                const retrying = retryingRepos.has(r.path);
                return (
                  <div key={r.path} className="git-error-state-row">
                    <div style={{ minWidth: 0, flex: 1 }}>
                      <div style={{ fontSize: 12.5, fontWeight: 500 }}>{r.name}</div>
                      <div className="mono" style={{ fontSize: 11, color: 'var(--accent-red)', wordBreak: 'break-all' }}>{errMsg}</div>
                    </div>
                    <button
                      type="button"
                      className="ghost-btn"
                      disabled={retrying}
                      onClick={() => void retryRepo(r.path)}
                    >
                      <RefreshCw size={12} className={retrying ? 'uc-spin' : undefined} aria-hidden />
                      {retrying ? '重试中…' : '重试'}
                    </button>
                  </div>
                );
              })}
            </div>
          </div>
        )}
      </div>

      {lockedRepo && !(narrowWindow && navOpen) && (
        <div className="git-lock-area" style={{
          left: navDockOffset,
          right: detail?.compact ? 'calc(min(360px, 36vw) + 16px)' : 0,
        }}>
        <div className="glass-island-strong enter-top git-lock-bar">
          <span className="git-nav-chip" data-tone="blue">已锁定</span>
          <span className="mono" title={lockedRepo}>
            {repos.find((r) => r.path === lockedRepo)?.name ?? lockedRepo}
            {repoData.get(lockedRepo)?.status?.branch ? ` · ${repoData.get(lockedRepo)?.status?.branch}` : ''}
          </span>
          <div ref={setLockSlot} className="git-lock-actions" />
          {!conflict && (
            <button type="button" className="ghost-btn" onClick={() => {
              setDetail(null);
              setSyncBranch(null);
              setWorktreeOpen(false);
              setSync(lockedRepo);
            }}>
              <Upload size={14} strokeWidth={1.8} aria-hidden />
              推送 / 同步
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
                localOnly={repoData.get(detail.repo)?.graph?.commits.find(c => c.sha === detail.sha)?.state === 'local'}
                resolveActorName={resolveActorName}
                onClose={() => {
                  setDetail(null);
                  setSelected(null);
                }}
              />
            )}
            {uncommitted && (
              <UncommittedDrawer
                repo={uncommitted.repo}
                repoName={repoNameOf(uncommitted.repo)}
                initialAction={uncommitted.action}
                actor={actorOf(uncommitted.repo)}
                lockedByOtherRepo={
                  lockedRepo && lockedRepo !== uncommitted.repo
                    ? { path: lockedRepo, name: repoNameOf(lockedRepo) }
                    : null
                }
                onUnlockOther={() => {
                  setLockedRepo(null);
                  setWorktreeOpen(false);
                }}
                onSwitchLockToThis={() => {
                  setWorktreeOpen(false);
                  setLockedRepo(uncommitted.repo);
                }}
                renderPush={(branch, disabled, refresh) => renderPush(uncommitted.repo, branch, disabled, refresh)}
                onClose={() => setUncommitted(null)}
                onCommitted={() => {
                  rememberActiveRepo(uncommitted.repo);
                  void loadAll();
                }}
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
          local={linked}
          syncBlocked={Boolean(conflict || (lockedRepo && lockedRepo !== linked?.path))}
          onOpenSync={openLocalSync}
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
