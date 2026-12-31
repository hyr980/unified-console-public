import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react';
import { usePresence } from '../hooks/usePresence';
import { GitBranch, ArrowUpRight, FolderGit2, Cloud, Lock } from 'lucide-react';
import { BLOCK_HEADER_H, DRAG_BRANCH_THRESHOLD, LANE_START_Y, NODE_R, commitEdgePath, uncommittedNodePosition, type CanvasRepoBlock, type RepoOrigin } from './gitCanvasLayout';
import { ZOOM_MAX, ZOOM_MIN, buttonScale, centerOn, fitRect, isRectVisible, zoomAt, type Viewport } from './gitCanvasCamera';
import { resolveCanvasLod } from './gitNavigationModel';
import { GitNodeQuickBar } from './GitNodeQuickBar';
import type { GitAttributionBySha } from '../api/types';
import { type DragState, parseRemotePath, readableZoom } from './git/gitCanvasHelpers';
import { RepoBlock } from './git/GitRepoBlock';
import { BlankMenu, BranchMenu, WorkingNodeMenu } from './git/GitCanvasMenus';
import { AttributionTooltip, GitLegendPresence } from './git/GitCanvasOverlays';

export type { CanvasCommitVM, CanvasBranchVM, RepoBlockInput, DragState } from './git/gitCanvasHelpers';
export { remotePath, parseRemotePath } from './git/gitCanvasHelpers';
export { AttributionTooltip } from './git/GitCanvasOverlays';

interface GitCanvasProps {
  hasDockedDetail?: boolean;
  blocks: CanvasRepoBlock[];
  /** 归因：谁提交的、谁推送的（悬浮提示用） */
  attributionFor: (repo: string, sha: string) => GitAttributionBySha | undefined;
  selectedCommit: { repo: string; sha: string } | null;
  onSelect: (repo: string, sha: string) => void;
  onClearSelect?: () => void;
  onOpenCommit: (repo: string, sha: string, compact?: boolean) => void;
  onOpenUncommitted: (repo: string, action?: 'commit' | 'discard') => void;
  onStashPush?: (repo: string) => void;
  onStashPop?: (repo: string, stashRef?: string) => void;
  onRollbackCommit?: (repo: string, sha: string) => void;
  onDragEnd: (drop: DragState | null) => void;
  /**
   * 切分支（任务二，2026-12-09）。
   *
   * 画布只负责「用户选了哪个分支」，真正的 `git checkout` 由外层调 tryCheckout 做 ——
   * 这样身份认定、dirty-worktree 提示、刷新画布都留在 GitPage 里，画布不碰后端。
   */
  onCheckoutBranch: (repo: string, name: string) => void;

  /**
   * 节点右键「推送」（#4720：推送在节点右键）。
   *
   * 画布只负责「用户点了推」，真正的 `git push` 由外层做 ——
   * 二次确认、未登录/断网禁用、身份认定都留在 GitPage 里。
   */
  onPushBranch?: (repo: string, branch: string) => void;
  /** 推送是否可用：未登录或断网时为 false（#4720「离线/未登录禁用」） */
  pushEnabled?: boolean;
  pushDisabledReason?: string;

  /** 点纯远端块的节点：打开外部仓库独立画布（#4720） */
  onOpenRemote?: (owner: string, name: string) => void;
  /** 右键「合并到…」：把该节点所属分支合到用户输入的提交（#4751） */
  onCreateTag?: (repo: string, sha: string) => void;
  onOpenTag?: (repo: string, tag: string) => void;
  canOpenTag?: (repo: string) => boolean;
  onMergeTo?: (repo: string, sourceBranch: string) => void;
  /** Shift+点第二个节点：进入对比/合并（#4751） */
  onShiftSelect?: (repo: string, sha: string) => void;

  /**
   * 署名名字的解析：`agentId` 能在办公室成员卡里查到就用**当前**称呼，
   * 查不到退回记录里的名字快照（定案 #4696 / #4698）。
   *
   * 不传就一律用快照 —— 画布本身不查成员卡。
   */
  resolveActorName?: (agentId: string | null | undefined, snapshot: string) => string;

  // ⚠️ onOpenConflict / readonlyShas / conflictLock / onResolveConflict 已删除
  //    （dot #4653 / #4709：冲突直接弹窗，旧方框抖动与只读锁一并废除）。
  //    冲突期间不再锁画布 —— 弹窗是模态的，用户处理完才回得来。

  /**
   * 空白处右键「添加已有仓库」：外层拿路径去登记（画布不碰后端）。
   */
  onAddRepo: (path: string) => void;
  /** 空白处右键「新建 Git 仓库」：外层拿路径去 init 并登记（画布不碰后端） */
  onCreateRepo: (path: string) => void;
  /** 空白处右键「扫描本地仓库」：外层拿起点目录去扫 */
  onScanRoot: (root: string) => void;
  /**
   * 锁定的仓库（定案第 1 节「选择此仓库」）。
   *
   * 锁定后只对这个仓库开放具体 Git 操作，其他仓库变灰且不可操作；
   * 侧栏常驻当前仓库和「退出选择」（那一截在 GitPage 里画）。
   * null = 没锁。
   */
  lockedRepo: string | null;
  onLockRepo: (repo: string | null) => void;
  /** 提示条（跟 GitPage 的 onNotify 一个口径），聚焦看不全时用 */
  onNotify?: (msg: string) => void;
  /** 左侧停靠导航栏宽度，用于视口避让 */
  navLeftInset?: number;
  /** 外部发起的一次性相机指令（首屏聚焦 / 全部仓库 / 定位末端 / 定位提交） */
  cameraCommand?: {
    seq: number;
    kind: 'initial-focus' | 'fit-all' | 'locate-tip' | 'locate-commit';
    repo?: string;
    sha?: string;
  } | null;
  /** 弹窗/抽屉打开时抑制节点就近操作条，避免遮挡模态层 */
  suppressQuickBar?: boolean;
  lockSlot?: HTMLDivElement | null;
  /** 从选中节点快捷建分支 */
  onCreateBranchFromCommit?: (repo: string, sha: string) => void;
  /** 用户定位/点选某个仓库时通知外层记录“上次查看” */
  activeRepo?: string | null;
  onActiveRepoChange?: (repo: string) => void;
}

export function GitCanvas({
  hasDockedDetail = false,
  blocks,
  attributionFor,
  selectedCommit,
  onSelect,
  onClearSelect,
  onOpenCommit,
  onOpenUncommitted,
  onStashPush,
  onStashPop,
  onRollbackCommit,
  onDragEnd,
  onCheckoutBranch,
  onPushBranch,
  pushEnabled,
  pushDisabledReason,
  onOpenRemote,
  onMergeTo,
  onCreateTag,
  onOpenTag,
  canOpenTag,
  onShiftSelect,
  resolveActorName,
  onAddRepo,
  onCreateRepo,
  onScanRoot,
  lockedRepo,
  onLockRepo,
  onNotify,
  navLeftInset = 0,
  cameraCommand = null,
  suppressQuickBar = false,
  lockSlot,
  onCreateBranchFromCommit,
  activeRepo,
  onActiveRepoChange,
}: GitCanvasProps) {
  const wrapRef = useRef<HTMLDivElement | null>(null);
  const [view, setView] = useState({ zoom: 0.92, x: 16, y: 96 });
  /** 用户是否手动平移/缩放过画布：手动操作后，后台刷新与初始聚焦绝不抢镜头 */
  const userMovedCameraRef = useRef(false);
  const lastCameraSeqRef = useRef(0);
  const [hover, setHover] = useState<{ repo: string; sha: string; cx: number; cy: number } | null>(null);
  // 右键节点弹的切分支菜单（任务二）。null = 没开。
  const branchMenuOrigin = useRef<SVGElement | null>(null);
  const [branchMenu, setBranchMenu] = useState<{ repo: string; sha: string; x: number; y: number } | null>(null);
  const [workingMenu, setWorkingMenu] = useState<{
    repo: string;
    kind: 'uncommitted' | 'stashed';
    stashRef?: string;
    x: number;
    y: number;
  } | null>(null);
  const [panning, setPanning] = useState(false);
  const panRef = useRef<{ sx: number; sy: number; vx: number; vy: number } | null>(null);
  const dragRef = useRef<DragState | null>(null);
  const suppressNodeClick = useRef(false);

  // ── 整仓平移（定案第 1 节）──────────────────────────────────────────────
  //
  // 「长按拖动则整仓平移，节点、连线和标签相对位置不变，松手保留新位置，不改 Git」。
  // 记录绝对世界坐标，使后续的自动布局无法挪动用户手动摆好的仓库。
  // 块内部的东西一律不动 —— 相对位置天然不变。
  /** 用户手动摆放的仓库位置。 */
  const cameraAnimationRef = useRef(0);
  const [repoLocations, setRepoLocations] = useState<Record<string, { x: number; y: number }>>({});
  /** 正在长按拖动的仓库。null = 没在拖。 */
  const repoDragRef = useRef<{ path: string; sx: number; sy: number; ox: number; oy: number; active: boolean; moved: boolean; manualOrigin?: RepoOrigin } | null>(null);
  /** 长按计时器：按住够久才算「长按拖动」，否则算单击（展开简要信息）。 */
  const longPressRef = useRef<number | null>(null);
  /** 单击仓库名展开的简要信息（定案第 1 节「单击展开简要信息，详情在侧栏」）。 */
  const [infoRepo, setInfoRepo] = useState<string | null>(null);

  // ── 聚焦 / 锁定（定案第 1 节）──────────────────────────────────────────
  /** 聚焦的仓库：镜头居中 + 缩放到刚好看全，其他仓库变灰。null = 没聚焦。 */
  const [focusRepo, setFocusRepo] = useState<string | null>(null);
  /** 点卡片定位时对应轨道短暂高亮 */
  const [highlightedRepo, setHighlightedRepo] = useState<string | null>(null);
  const highlightTimerRef = useRef<number | null>(null);
  const pulseRepoTrack = useCallback((path: string) => {
    setHighlightedRepo(path);
    if (highlightTimerRef.current !== null) window.clearTimeout(highlightTimerRef.current);
    highlightTimerRef.current = window.setTimeout(() => {
      setHighlightedRepo((cur) => (cur === path ? null : cur));
      highlightTimerRef.current = null;
    }, 850);
  }, []);
  useEffect(() => () => {
    if (highlightTimerRef.current !== null) window.clearTimeout(highlightTimerRef.current);
  }, []);
  /** 空白处右键菜单在窗口中的位置。 */
  const [blankMenu, setBlankMenu] = useState<{ x: number; y: number; locateOnly?: boolean } | null>(null);
  /** 可开关图例侧栏（状态记住在 localStorage） */
  const [legendOpen, setLegendOpen] = useState<boolean>(() => {
    try {
      return window.localStorage.getItem('uc-git-legend-open') === '1';
    } catch {
      return false;
    }
  });
  const toggleLegend = useCallback(() => {
    setLegendOpen((prev) => {
      const next = !prev;
      try {
        window.localStorage.setItem('uc-git-legend-open', next ? '1' : '0');
      } catch {
        // ignore storage errors
      }
      return next;
    });
  }, []);

  // A drag preview never changes the commit positions.
  const [ghost, setGhost] = useState<{
    x: number; y: number; fromRepo: string; fromSha: string;
    targetRepo?: string; targetSha?: string; hint: string; blocked: boolean;
  } | null>(null);
  /** blocks 走 ref 读：window 监听只装一次，不能跟着 blocks 反复重装 */
  const blocksRef = useRef(blocks);
  blocksRef.current = blocks;

  /**
   * 某个块的提交图 SVG 的原点（画布世界坐标）。
   *
   * ⚠️ 2026-12-09 修：原先按「block.x + p.x」算节点位置，漏了 `<article>` 的 padding(16)
   * 和块头高度 + gap —— 虚线起点因此偏左上（老大：「虚线也不是对位置」）。
   * 块头高度是 `minHeight`，内容多了会变高，所以这里**从 DOM 量**，不猜常量。
   */
  const graphOrigin = useCallback((repo: string) => {
    const wrap = wrapRef.current;
    const svg = wrap?.querySelector<SVGSVGElement>(`[data-block-path="${CSS.escape(repo)}"] .git-repo-graph`);
    if (!wrap || !svg) return null;
    const wr = wrap.getBoundingClientRect();
    const r = svg.getBoundingClientRect();
    const v = viewRef.current;
    return {
      x: (r.left - wr.left - v.x) / v.zoom,
      y: (r.top - wr.top - v.y) / v.zoom,
    };
  }, []);

  /** 节点在画布上的家（世界坐标） */
  const homeOf = useCallback((repo: string, sha: string) => {
    const block = blocksRef.current.find((b) => b.path === repo);
    const p = block?.pos.get(sha);
    const origin = graphOrigin(repo);
    if (!block || !p || !origin) return null;
    return { x: origin.x + p.x, y: origin.y + p.y };
  }, [graphOrigin]);

  // 切分支菜单：Esc / 点外面关掉（跟全局 CustomContextMenu 一个口径）。
  // ⚠️ 菜单自己 onPointerDown stopPropagation，所以点菜单项不会把菜单关掉。
  useEffect(() => {
    if (!branchMenu) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        e.preventDefault();
        setBranchMenu(null);
        branchMenuOrigin.current?.focus();
      }
    };
    const onDown = () => setBranchMenu(null);
    window.addEventListener('keydown', onKey);
    window.addEventListener('pointerdown', onDown);
    return () => {
      window.removeEventListener('keydown', onKey);
      window.removeEventListener('pointerdown', onDown);
    };
  }, [branchMenu]);

  /** 屏幕坐标 → 世界坐标 */
  const toWorld = useCallback(
    (clientX: number, clientY: number) => {
      const rect = wrapRef.current?.getBoundingClientRect();
      if (!rect) return { x: clientX, y: clientY };
      return {
        x: (clientX - rect.left - view.x) / view.zoom,
        y: (clientY - rect.top - view.y) / view.zoom,
      };
    },
    [view],
  );

  // ── 聚焦 / 定位（定案第 1 节）──────────────────────────────────────────

  /** 块在世界里的矩形（算上用户拖出来的偏移）。 */
  const blockRect = useCallback(
    (path: string) => {
      const b = blocksRef.current.find((x) => x.path === path);
      if (!b) return null;
      const origin = repoLocationsRef.current[path] ?? b;
      return { x: origin.x, y: origin.y, width: b.width, height: b.height };
    },
    [],
  );

  /** 视口尺寸（从 DOM 量，扣掉展开导航、顶部栏与底部工具栏，不猜常量）。 */
  const viewportOf = useCallback((): Viewport => {
    const rect = wrapRef.current?.getBoundingClientRect();
    if (!rect) return { left: navLeftInset, top: 64, width: Math.max(320, 1200 - navLeftInset), height: 660 };
    const docked = wrapRef.current?.closest('[data-git-page]')?.querySelector('[data-git-docked]');
    const side = docked?.getBoundingClientRect();
    const top = Math.min(64, Math.max(48, rect.height / 8));
    const bottom = 68;
    const left = Math.max(0, navLeftInset);
    const right = side ? Math.max(rect.left + left + 200, side.left - 12) : rect.right;
    return {
      left,
      top,
      width: Math.max(120, right - rect.left - left),
      height: Math.max(120, rect.height - top - bottom),
    };
  }, [navLeftInset]);

  const moveCamera = useCallback((destination: { zoom: number; x: number; y: number }) => {
    cancelAnimationFrame(cameraAnimationRef.current);
    const reduced =
      document.documentElement.classList.contains('animations-off') ||
      (typeof window !== 'undefined' &&
        typeof window.matchMedia === 'function' &&
        window.matchMedia('(prefers-reduced-motion: reduce)').matches);
    if (reduced) {
      setView(destination);
      return;
    }
    const start = performance.now();
    const leavingOverview = resolveCanvasLod(viewRef.current.zoom) === 'overview' && destination.zoom >= 0.45;
    const vp = viewportOf();
    // Start over the destination, not the previous world position thousands of commits away.
    const origin = leavingOverview
      ? zoomAt(destination, 0.45 / destination.zoom, (vp.left ?? 0) + vp.width / 2, (vp.top ?? 0) + vp.height / 2)
      : viewRef.current;
    const tick = (now: number) => {
      const elapsed = Math.max(0, Math.min(1, (now - start) / (leavingOverview ? 320 : 220)));
      if (elapsed === 1 || document.documentElement.classList.contains('animations-off')) {
        setView(destination);
        return;
      }
      const progress = 1 - Math.pow(1 - elapsed, 3);
      setView({
        x: origin.x + (destination.x - origin.x) * progress,
        y: origin.y + (destination.y - origin.y) * progress,
        zoom: origin.zoom + (destination.zoom - origin.zoom) * progress,
      });
      cameraAnimationRef.current = requestAnimationFrame(tick);
    };
    cameraAnimationRef.current = requestAnimationFrame(tick);
  }, [viewportOf]);

  useEffect(() => () => cancelAnimationFrame(cameraAnimationRef.current), []);

  const overview = blocks.length > 0 && resolveCanvasLod(view.zoom) === 'overview';
  const overviewPresence = usePresence(overview, 250);
  const overviewPanel = useRef<HTMLElement>(null);
  function setOverviewOrigin(card: Element | null) {
    const panel = overviewPanel.current;
    if (!panel) return;
    const bounds = panel.getBoundingClientRect();
    const rect = card?.getBoundingClientRect();
    panel.style.transformOrigin = rect
      ? `${rect.left + rect.width / 2 - bounds.left}px ${rect.top + rect.height / 2 - bounds.top}px`
      : 'center';
  }
  useLayoutEffect(() => {
    if (overview) setOverviewOrigin(null);
  }, [overview]);
  const returnView = useRef(view);
  const lastZoomWheel = useRef(-Infinity);
  const lastListUp = useRef(-Infinity);
  const leaveGuard = useRef(0);
  useEffect(() => {
    if (!overview || suppressQuickBar || legendOpen || blankMenu || branchMenu) return;
    const escape = (event: KeyboardEvent) => {
      if (event.key !== 'Escape' || event.defaultPrevented ||
          (event.target instanceof Element && event.target.closest('input, textarea, [contenteditable], [role="dialog"], [role="menu"]'))) return;
      event.preventDefault();
      userMovedCameraRef.current = true;
      moveCamera(returnView.current);
    };
    window.addEventListener('keydown', escape);
    return () => window.removeEventListener('keydown', escape);
  }, [overview, suppressQuickBar, legendOpen, blankMenu, branchMenu, moveCamera]);
  function returnToGraph() {
    userMovedCameraRef.current = true;
    moveCamera(returnView.current);
  }
  useEffect(() => {
    if (!overview) return;
    lastListUp.current = -Infinity;
    setHover(null);
    setBranchMenu(null);
    setWorkingMenu(null);
    setBlankMenu(null);
    setFocusRepo(null);
  }, [overview]);

  function zoomFromCenter(factor: number) {
    returnView.current = viewRef.current;
    userMovedCameraRef.current = true;
    const viewport = viewportOf();
    moveCamera(zoomAt(viewRef.current, factor, (viewport.left ?? 0) + viewport.width / 2,
      (viewport.top ?? 0) + viewport.height / 2));
  }

  // 在概览内搜索或定位也需要恢复可读比例。
  const locatePoint = useCallback(
    (wx: number, wy: number) => {
      moveCamera(centerOn({ x: wx, y: wy }, readableZoom(viewRef.current.zoom), viewportOf()));
    },
    [moveCamera, viewportOf],
  );

  const locateCurrentCommit = useCallback(
    (path: string, targetZoom?: number, highlight = false) => {
      const b = blocksRef.current.find((x) => x.path === path);
      if (!b) return;
      onActiveRepoChange?.(path);
      if (highlight) pulseRepoTrack(path);
      const cur = b.branches.find((x) => !x.remote && x.name === b.branch);
      const tip = b.pos.get(cur?.head ?? b.commits[0]?.sha);
      const rect = blockRect(path);
      if (!rect) return;
      const origin = graphOrigin(path);
      const useZoom = targetZoom ?? readableZoom(viewRef.current.zoom);
      const vp = viewportOf();
      if (!tip || !origin) {
        moveCamera(centerOn({ x: rect.x + rect.width / 2, y: rect.y + rect.height / 2 }, useZoom, vp));
        return;
      }
      // 若该仓库有未提交改动，首屏聚焦时取分支末端与未提交入口中点，两者一并落入视野；
      // 同时限制纵向不要把第一行推到顶部栏下或把最后一行推到底部工具栏下。
      let wx = origin.x + tip.x;
      let wy = origin.y + tip.y;
      if (targetZoom !== undefined && b.dirty) {
        const pend = uncommittedNodePosition({
          dirty: b.dirty,
          branch: b.branch,
          commits: b.commits,
          branches: b.branches,
          pos: b.pos,
          spacing: b.spacing,
          currentLaneY: b.branchLaneY[b.branch],
        });
        if (pend) {
          wx = origin.x + (tip.x + pend.x) / 2;
          wy = origin.y + (tip.y + pend.y) / 2;
        }
      }
      const nextView = centerOn({ x: wx, y: wy }, useZoom, vp);
      // 纵向布局保护：优先按可用区顶部偏上排布，避免上半屏大片空白把末行挤到底部工具栏下
      if (blocksRef.current.length > 1) {
        let minY = Infinity;
        let maxY = -Infinity;
        for (const item of blocksRef.current) {
          const o = repoLocationsRef.current[item.path] ?? item;
          minY = Math.min(minY, o.y);
          maxY = Math.max(maxY, o.y + item.height);
        }
        const totalH = (maxY - minY) * useZoom;
        const vpTop = vp.top ?? 64;
        if (Number.isFinite(totalH) && totalH <= vp.height) {
          const pad = Math.max(8, Math.min(20, (vp.height - totalH) / 3));
          nextView.y = vpTop + pad - minY * useZoom;
        } else if (Number.isFinite(minY)) {
          // 目标块确保落在可用区内，且不让首块下移产生多余顶部黑洞
          const topBoundY = vpTop + 12 - minY * useZoom;
          const bottomBoundY = vpTop + vp.height - 12 - maxY * useZoom;
          nextView.y = Math.max(bottomBoundY, Math.min(topBoundY, nextView.y));
        }
      }
      moveCamera(nextView);
    },
    [blockRect, graphOrigin, moveCamera, onActiveRepoChange, pulseRepoTrack, viewportOf],
  );

  // Overview uses a fixed-size card grid, independent of the longest repository.
  const fitAllRepos = useCallback(() => {
    if (!blocksRef.current.length) return;
    userMovedCameraRef.current = true;
    setFocusRepo(null);
    const vp = viewportOf();
    if (viewRef.current.zoom >= 0.45) returnView.current = viewRef.current;
    moveCamera(zoomAt(viewRef.current, 0.4 / viewRef.current.zoom,
      (vp.left ?? 0) + vp.width / 2, (vp.top ?? 0) + vp.height / 2));
  }, [moveCamera, viewportOf]);

  /** 响应外部相机指令（首屏聚焦 / 全部仓库 / 定位分支末端 / 定位提交） */
  useEffect(() => {
    if (!cameraCommand || cameraCommand.seq === lastCameraSeqRef.current) return;
    if (blocks.length === 0) return;
    if (cameraCommand.kind === 'initial-focus' && userMovedCameraRef.current) {
      lastCameraSeqRef.current = cameraCommand.seq;
      return;
    }
    lastCameraSeqRef.current = cameraCommand.seq;
    const raf = requestAnimationFrame(() => {
      if (cameraCommand.kind === 'fit-all') {
        fitAllRepos();
        return;
      }
      if (cameraCommand.kind === 'initial-focus' && cameraCommand.repo) {
        if (userMovedCameraRef.current) return;
        locateCurrentCommit(cameraCommand.repo, 0.95, false);
        return;
      }
      if (cameraCommand.kind === 'locate-tip' && cameraCommand.repo) {
        locateCurrentCommit(cameraCommand.repo, undefined, true);
        return;
      }
      if (cameraCommand.kind === 'locate-commit' && cameraCommand.repo && cameraCommand.sha) {
        onActiveRepoChange?.(cameraCommand.repo);
        pulseRepoTrack(cameraCommand.repo);
        const pos = homeOf(cameraCommand.repo, cameraCommand.sha);
        if (pos) locatePoint(pos.x, pos.y);
        else locateCurrentCommit(cameraCommand.repo, undefined, true);
      }
    });
    return () => cancelAnimationFrame(raf);
  }, [blocks, cameraCommand, fitAllRepos, homeOf, locateCurrentCommit, locatePoint, onActiveRepoChange]);

  /**
   * 「聚焦仓库」：镜头居中 + 缩放到刚好看全，其他仓库变灰。
   *
   * ⚠️ 超宽块（间距到底档那种）缩放被 ZOOM_MIN 夹住，**看不全** ——
   *    这时如实告诉用户，不假装聚焦成功。
   */
  const focusOn = useCallback(
    (path: string) => {
      const rect = blockRect(path);
      if (!rect) return;
      const vp = viewportOf();
      const v = fitRect(rect, vp);
      setFocusRepo(path);
      if (resolveCanvasLod(v.zoom) === 'overview') {
        locateCurrentCommit(path, 1, true);
        return;
      }
      if (isRectVisible(v, rect, vp)) {
        moveCamera(v);
        return;
      }
      const block = blocksRef.current.find((item) => item.path === path);
      const tip = block?.branches.find((branch) => !branch.remote && branch.name === block.branch);
      const position = tip ? homeOf(path, tip.head) : null;
      if (position) {
        moveCamera(centerOn(position, v.zoom, vp));
        onNotify?.('仓库较长，已聚焦当前提交');
      } else {
        moveCamera(v);
      }
    },
    [blockRect, homeOf, locateCurrentCommit, moveCamera, onNotify, viewportOf],
  );

  /** 退出聚焦：恢复其他仓库颜色、收起按钮。缩放和位置不动。 */
  const exitFocus = useCallback(() => {
    setFocusRepo(null);
  }, []);

  const repoLocationsRef = useRef(repoLocations);
  repoLocationsRef.current = repoLocations;

  // 拖空白平移
  //
  // ⚠️ 2026-12-10（dot #4653 / #4709）：定案第 1 节写的是「**中键**拖画布」，
  //    所以平移只认中键（button === 1）。左键按在空白处不再平移 ——
  //    左键留给「点空白退出聚焦 / 收菜单」。
  const handleMouseDown = (e: React.MouseEvent) => {
    if (e.button === 1) {
      cancelAnimationFrame(cameraAnimationRef.current);
      userMovedCameraRef.current = true;
      // 中键默认是浏览器自动滚动，不拦住会跳
      e.preventDefault();
      panRef.current = { sx: e.clientX, sy: e.clientY, vx: view.x, vy: view.y };
      setPanning(true);
      return;
    }
    if (e.button !== 0) return;
    // 左键点空白：收起菜单并取消节点选中；没锁定时退出聚焦（定案第 1 节）。
    // ⚠️ 锁定后点空白只收菜单/取消节点选中、不退出选择。
    setBlankMenu(null);
    setBranchMenu(null);
    setWorkingMenu(null);
    setInfoRepo(null);
    onClearSelect?.();
    if (focusRepo && !lockedRepo) exitFocus();
  };

  /** 空白处右键：弹「新建 / 添加 / 扫描 / 定位当前提交 / 聚焦仓库」菜单。 */
  const openBlankMenu = (e: React.MouseEvent) => {
    if (e.button !== 2) return;
    e.preventDefault();
    e.stopPropagation();
    setHover(null);
    setBranchMenu(null);
    setWorkingMenu(null);
    setBlankMenu({ x: e.clientX, y: e.clientY });
  };

  // ⚠️ 事件监听只装一次：`view` 一变就卸载重装的话，拖拽途中会丢 mousemove/mouseup。
  // 所以最新的 view / 回调都走 ref 读，不进依赖数组。
  const viewRef = useRef(view);
  viewRef.current = view;
  const cbRef = useRef({ onDragEnd, toWorld, homeOf });
  cbRef.current = { onDragEnd, toWorld, homeOf };
  const onClearSelectRef = useRef(onClearSelect);
  onClearSelectRef.current = onClearSelect;

  useEffect(() => {
    const onMove = (e: MouseEvent) => {
      // ── 整仓平移（定案第 1 节：长按拖动）──
      // 松手保留新位置，所以直接把偏移写进 repoOffset；块内部相对位置不动。
      const rd = repoDragRef.current;
      if (rd) {
        if (!rd.active) return;
        const v = viewRef.current;
        const dx = (e.clientX - rd.sx) / v.zoom;
        const dy = (e.clientY - rd.sy) / v.zoom;
        if (!rd.moved && Math.hypot(e.clientX - rd.sx, e.clientY - rd.sy) < 4) return;
        rd.moved = true;
        setRepoLocations((prev) => ({ ...prev, [rd.path]: { x: rd.ox + dx, y: rd.oy + dy } }));
        return;
      }
      // ⚠️ 必须在判断时就把 pan 快照读出来：setView 的 updater 是**异步**执行的，
      // 到它真正跑时 mouseup 可能已经把 panRef.current 置成 null 了 ——
      // 在 updater 里读 `panRef.current!.vx` 会抛
      // "Cannot read properties of null (reading 'vx')"（2026-12-09 实撞，整页黑屏）。
      const pan = panRef.current;
      if (pan) {
        const nx = pan.vx + (e.clientX - pan.sx);
        const ny = pan.vy + (e.clientY - pan.sy);
        setView((v) => ({ ...v, x: nx, y: ny }));
        return;
      }
      const d = dragRef.current;
      if (!d) return;

      const moved = Math.hypot(e.clientX - d.fromX, e.clientY - d.fromY);
      if (!d.moved && moved < 6) return;
      const w = cbRef.current.toWorld(e.clientX, e.clientY);

      // 找鼠标下的节点（merge 目标）
      const el = document.elementFromPoint(e.clientX, e.clientY);
      const nodeEl = el?.closest('[data-node-sha]') as HTMLElement | null;
      const targetSha = nodeEl?.dataset.nodeSha;
      const targetRepo = nodeEl?.dataset.nodeRepo;
      const hit = targetSha && (targetRepo !== d.fromRepo || targetSha !== d.fromSha);
      const onAnotherRepo = blocksRef.current.some((block) => {
        if (block.path === d.fromRepo) return false;
        const origin = repoLocationsRef.current[block.path] ?? block;
        const x = w.x - origin.x;
        const y = w.y - origin.y;
        return x >= 0 && y >= 0 && x <= block.width && y <= block.height;
      });
      const opensBranch = !nodeEl && !onAnotherRepo && e.clientY - d.fromY > DRAG_BRANCH_THRESHOLD &&
        !el?.closest('button, input, [role="menu"], [role="dialog"]');
      const hint = hit
        ? (targetRepo === d.fromRepo ? '选择合并或复制改动' : '不能跨仓库操作')
        : (onAnotherRepo ? '不能跨仓库操作' : opensBranch ? '松手新建分支' : '向下拖动可新建分支');
      const blocked = hit ? targetRepo !== d.fromRepo : !opensBranch;
      const next: DragState = {
        ...d,
        kind: hit || !opensBranch ? 'merge' : 'branch',
        toX: w.x,
        toY: w.y,
        moved: true,
        targetSha: hit ? targetSha : undefined,
        targetRepo: hit ? targetRepo : undefined,
      };
      dragRef.current = next;
      const target = hit && !blocked && targetRepo && targetSha ? cbRef.current.homeOf(targetRepo, targetSha) : null;
      setGhost({ x: target?.x ?? w.x, y: target?.y ?? w.y, fromRepo: d.fromRepo, fromSha: d.fromSha,
        targetRepo: next.targetRepo, targetSha: next.targetSha, hint, blocked });
      setHover(null);
    };
    const onUp = (event: MouseEvent) => {
      if (event.button !== 0 && event.button !== 1) return;
      if (event.button === 1) {
        panRef.current = null;
        setPanning(false);
        return;
      }
      panRef.current = null;
      setPanning(false);
      // ── 整仓平移松手：保留新位置（定案第 1 节「松手保留新位置」）──
      const rd = repoDragRef.current;
      if (rd) {
        repoDragRef.current = null;
        if (longPressRef.current !== null) {
          window.clearTimeout(longPressRef.current);
          longPressRef.current = null;
        }
        if (!rd.active) {
          // 没拖动 ⇒ 这是单击：展开简要信息（定案第 1 节「单击展开简要信息」）
          if (Math.hypot(event.clientX - rd.sx, event.clientY - rd.sy) < 6) {
            setInfoRepo((cur) => (cur === rd.path ? null : rd.path));
          }
        }
        return;
      }
      if (dragRef.current?.moved) onMove(event);
      const d = dragRef.current;
      if (!d) return;
      dragRef.current = null;
      if (!d.moved) return;
      suppressNodeClick.current = true;
      setGhost(null);
      cbRef.current.onDragEnd(d);
    };
    const cancelGesture = () => {
      const rd = repoDragRef.current;
      if (dragRef.current?.moved) suppressNodeClick.current = true;
      if (rd?.moved) {
        setRepoLocations((prev) => {
          const restored = { ...prev };
          if (rd.manualOrigin) restored[rd.path] = rd.manualOrigin;
          else delete restored[rd.path];
          return restored;
        });
      }
      repoDragRef.current = null;
      if (longPressRef.current !== null) window.clearTimeout(longPressRef.current);
      longPressRef.current = null;
      panRef.current = null;
      setPanning(false);
      dragRef.current = null;
      setGhost(null);
      cbRef.current.onDragEnd(null);
    };
    const onKey = (event: KeyboardEvent) => {
      if (event.key !== 'Escape') return;
      if (resolveCanvasLod(viewRef.current.zoom) === 'overview') return;
      if (dragRef.current || repoDragRef.current || panRef.current) {
        cancelGesture();
        return;
      }
      onClearSelectRef.current?.();
    };
    window.addEventListener('blur', cancelGesture);
    window.addEventListener('keydown', onKey);
    window.addEventListener('mousemove', onMove);
    window.addEventListener('mouseup', onUp);
    return () => {
      if (longPressRef.current !== null) window.clearTimeout(longPressRef.current);
      window.removeEventListener('blur', cancelGesture);
      window.removeEventListener('keydown', onKey);
      window.removeEventListener('mousemove', onMove);
      window.removeEventListener('mouseup', onUp);
    };
    // (cbRef/viewRef/onClearSelectRef hold latest values so listeners stay mounted during drag)
  }, []);

  useEffect(() => {
    const canvas = wrapRef.current;
    if (!canvas) return;
    const onWheel = (event: WheelEvent) => {
      if (event.defaultPrevented) return;
      const now = performance.now();
      if (overview) {
        const panel = overviewPanel.current;
        const target = event.target instanceof Element ? event.target : null;
        if (!panel || !target || target.closest('.git-legend-panel, [role="menu"], .git-viewport-tools')) return;
        if (event.ctrlKey) event.preventDefault();
        if (!event.deltaY || Math.abs(event.deltaX) > Math.abs(event.deltaY)) return;
        const up = event.deltaY < 0;
        if (event.ctrlKey && !up) return;
        const atTop = panel.scrollTop <= 0;
        const continuing = now - lastListUp.current < 140;
        lastListUp.current = up ? now : -Infinity;
        if (!up || (!event.ctrlKey && !atTop)) {
          // The native list scrolls on cards and gaps alike. Forward margin gestures too.
          if (!panel.contains(target)) {
            event.preventDefault();
            panel.scrollTop += event.deltaY * (event.deltaMode === 1 ? 16 : event.deltaMode === 2 ? panel.clientHeight : 1);
          }
          return;
        }
        event.preventDefault();
        // A trackpad fling reaching the top must finish before a new upward gesture exits.
        if (now < leaveGuard.current || (!event.ctrlKey && continuing && event.deltaMode === 0 && Math.abs(event.deltaY) < 80)) return;
        leaveGuard.current = now + 320;
        lastZoomWheel.current = -Infinity;
        const card = target.closest<HTMLElement>('[data-overview-path]');
        setOverviewOrigin(card);
        userMovedCameraRef.current = true;
        if (card?.dataset.overviewPath) locateCurrentCommit(card.dataset.overviewPath, 1, true);
        else moveCamera(returnView.current);
        return;
      }
      if (overviewPresence.present || now < leaveGuard.current) {
        event.preventDefault();
        return;
      }
      if (event.defaultPrevented || (event.target instanceof Element &&
        event.target.closest('.git-overview, button, input, [role="menu"], [role="dialog"], .git-legend-panel'))) return;
      event.preventDefault();
      if (panRef.current || dragRef.current || repoDragRef.current) return;
      cancelAnimationFrame(cameraAnimationRef.current);
      userMovedCameraRef.current = true;
      const rect = canvas.getBoundingClientRect();
      const unit = event.deltaMode === 1 ? 16 : event.deltaMode === 2 ? rect.height : 1;
      const delta = Math.max(-160, Math.min(160, event.deltaY * unit));
      if (now - lastZoomWheel.current > 240 || delta < 0) returnView.current = viewRef.current;
      lastZoomWheel.current = now;
      const factor = Math.exp(-delta * 0.0015);
      const x = event.clientX - rect.left;
      const y = event.clientY - rect.top;
      setView((current) => zoomAt(current, factor, x, y));
    };
    canvas.addEventListener('wheel', onWheel, { passive: false });
    return () => canvas.removeEventListener('wheel', onWheel);
  }, [overview, overviewPresence.present, locateCurrentCommit, moveCamera]);

  // Record the drag origin; the preview appears after the pointer moves far enough.
  const startNodeDrag = (e: React.MouseEvent, repo: string, sha: string) => {
    if (e.button !== 0) return;
    e.stopPropagation();
    if (e.shiftKey || lockedRepo !== repo) return;
    cancelAnimationFrame(cameraAnimationRef.current);
    const w = toWorld(e.clientX, e.clientY);
    dragRef.current = {
      kind: 'branch',
      fromRepo: repo,
      fromSha: sha,
      fromX: e.clientX,
      fromY: e.clientY,
      toX: w.x,
      toY: w.y,
      moved: false,
    };
  };

  /**
   * 右键节点：弹切分支菜单（任务二）。
   *
   * ⚠️ 必须 `stopPropagation` —— 全局 CustomContextMenu 挂在 window 的 contextmenu 上，
   * 不拦住就会在节点上弹出那个「复制」菜单。`preventDefault` 挡住浏览器原生菜单。
   * 同时把 hover 清掉：悬浮署名提示就摆在鼠标旁边，会跟菜单叠在一起。
   */
  const openBranchMenu = (repo: string, sha: string, x: number, y: number, origin: SVGElement) => {
    branchMenuOrigin.current = origin;
    setHover(null);
    setBlankMenu(null);
    setWorkingMenu(null);
    setBranchMenu({ repo, sha, x, y });
  };

  const hoveredSha = hover?.sha ?? null;

  /**
   * 仓库名按钮按下：起长按计时器。
   *
   * 定案第 1 节：「单击展开简要信息，详情在侧栏；长按拖动则整仓平移」。
   * 按下先不动，等长按时长到了才进拖动；
   * 没拖就松手 = 单击，展开简要信息。
   */
  const startRepoDrag = (e: React.MouseEvent, path: string) => {
    if (e.button !== 0) return;
    e.stopPropagation();
    cancelAnimationFrame(cameraAnimationRef.current);
    const manualOrigin = repoLocationsRef.current[path];
    const origin = manualOrigin ?? blocksRef.current.find((block) => block.path === path);
    if (!origin) return;
    repoDragRef.current = {
      path, sx: e.clientX, sy: e.clientY, ox: origin.x, oy: origin.y, active: false, moved: false, manualOrigin,
    };
    if (longPressRef.current !== null) window.clearTimeout(longPressRef.current);
    longPressRef.current = window.setTimeout(() => {
      const rd = repoDragRef.current;
      if (rd && rd.path === path) rd.active = true;
      longPressRef.current = null;
    }, 260);
  };

  return (
    <div
      ref={wrapRef}
      onMouseDown={overview ? undefined : handleMouseDown}
      onContextMenu={openBlankMenu}
      onMouseDownCapture={() => { suppressNodeClick.current = false; }}
      onClickCapture={(event) => {
        if (!suppressNodeClick.current || event.detail === 0) return;
        suppressNodeClick.current = false;
        event.stopPropagation();
        event.preventDefault();
      }}
      style={{
        position: 'absolute',
        inset: 0,
        overflow: 'hidden',
        // ⚠️ 透明底：让全局点阵透出来，不能填色
        background: 'transparent',
        cursor: panning ? 'grabbing' : 'grab',
      }}
    >
      {/* Clip the graph below the header and above the controls, without changing camera coordinates. */}
      <div className="git-graph-layer" inert={overview} data-hidden={overview}
        style={{ position: 'absolute', inset: 0, clipPath: 'inset(48px 0 52px)' }}>
        <div style={{
          position: 'absolute', left: 0, top: 0, transformOrigin: '0 0',
          transform: `translate(${view.x}px, ${view.y}px) scale(${view.zoom})`,
        }}>
        {blocks.map((block) => {
          // 纯远端块（`github://owner/name`）：没有本地副本，本地交互一律屏蔽
          const remote = parseRemotePath(block.path);
          return (
            <RepoBlock
              key={block.path}
              block={block}
              screenTop={view.y + ((repoLocations[block.path] ?? block).y + BLOCK_HEADER_H + 8) * view.zoom}
              screenBottom={(wrapRef.current?.clientHeight ?? 800) - 52}
              remoteOnly={remote !== null}
              selectedSha={selectedCommit?.repo === block.path ? selectedCommit.sha : null}
              hoveredSha={hoveredSha}
              hoverRepo={hover?.repo ?? null}
              // 整仓平移的偏移（世界坐标）。块内部一律不动 ⇒ 相对位置不变。
              origin={repoLocations[block.path] ?? block}
              // 聚焦 / 锁定：非当前仓库变灰（定案第 1 节）
              dimmed={!!focusRepo && focusRepo !== block.path}
              lockedOut={!!lockedRepo && lockedRepo !== block.path}
              highlighted={highlightedRepo === block.path}
              showInfo={infoRepo === block.path}
              // 仓库名按钮在常用缩放区间内保持屏幕大小（定案第 1 节）
              nameScale={buttonScale(view.zoom)}
              onNameDown={startRepoDrag}
              onFocus={() => focusOn(block.path)}
              zoom={view.zoom}
              dropSha={!ghost?.blocked && ghost?.targetRepo === block.path ? ghost?.targetSha : undefined}
              dragSourceSha={ghost?.fromRepo === block.path ? ghost.fromSha : undefined}
              onHover={setHover}
              onShiftSelect={remote ? undefined : onShiftSelect}
              onSelect={remote ? () => {} : (repo, sha) => {
                onActiveRepoChange?.(repo);
                onSelect(repo, sha);
              }}
              onCheckoutEmptyBranch={remote ? undefined : (branchName) => {
                if (lockedRepo !== block.path) {
                  setFocusRepo(block.path);
                  onNotify?.('先点右上角「选择此仓库」后再切换分支');
                  return;
                }
                if (block.dirty) {
                  onNotify?.('当前有未提交改动，先提交、搁置或丢弃后再切分支');
                  return;
                }
                onCheckoutBranch(block.path, branchName);
              }}
              // 远端块点节点 → 打开外部仓库独立画布，不去查本地提交详情
              onOpenTag={canOpenTag?.(block.path) && onOpenTag ? (tag) => onOpenTag(block.path, tag) : undefined}
              onOpenCommit={remote ? () => onOpenRemote?.(remote.owner, remote.name) : onOpenCommit}
              onOpenUncommitted={remote ? () => {} : onOpenUncommitted}
              onStashPop={remote ? undefined : onStashPop}
              onWorkingMenu={remote ? undefined : (repo, kind, x, y, stashRef) => {
                setBranchMenu(null);
                setBlankMenu(null);
                setWorkingMenu({ repo, kind, stashRef, x, y });
              }}
              // 远端块不拖拽建分支（那会改本地 Git）
              onStartDrag={remote ? () => {} : startNodeDrag}
              // 远端块不弹切分支 / 推送菜单（没有本地分支可切、可推）
              onNodeMenu={remote ? undefined : openBranchMenu}
            />
          );
        })}

        {/* 阶段二：鼠标抓着的虚节点 + 一条虚线连回本来的节点（老大 2026-12-09 定案）。
            ⚠️ 虚线起点用节点的**家**，不用它正在弹回去的当前位置 —— 线不会跟着抖。 */}
        {ghost && (() => {
          const from = homeOf(ghost.fromRepo, ghost.fromSha);
          return (
            <svg
              style={{ position: 'absolute', left: 0, top: 0, overflow: 'visible', pointerEvents: 'none' }}
              width={1}
              height={1}
            >
              {from && (
                <path
                  d={commitEdgePath(from, ghost)}
                  className="git-commit-edge"
                  data-edge-style="preview"
                  style={{ stroke: ghost.blocked ? 'var(--git-sync-diverged)' : 'var(--git-sync-local)' }}
                />
              )}

              {!ghost.targetSha && <circle
                cx={ghost.x}
                cy={ghost.y}
                r={NODE_R + 2}
                className="git-node-virtual"
                style={{
                  fill: ghost.blocked ? 'var(--git-sync-diverged)' : 'var(--git-sync-local)',
                  stroke: ghost.blocked ? 'var(--git-sync-diverged)' : 'var(--git-sync-local)',
                }}
              />}
            </svg>
          );
        })()}
        </div>
      </div>
      {ghost && (
        <div className="git-drop-hint" data-blocked={ghost.blocked}
          style={{ left: ghost.x * view.zoom + view.x, top: ghost.y * view.zoom + view.y }}>
          {ghost.hint}
        </div>
      )}

      {/* 选中节点后就近浮动常用操作条 */}
      {!overview && selectedCommit && (!lockedRepo || selectedCommit.repo === lockedRepo) && !suppressQuickBar && !ghost && !branchMenu && !workingMenu && !blankMenu && (() => {
        const block = blocks.find((b) => b.path === selectedCommit.repo);
        if (!block || parseRemotePath(block.path)) return null;
        const pos = homeOf(block.path, selectedCommit.sha);
        if (!pos) return null;
        const sx = pos.x * view.zoom + view.x;
        const sy = pos.y * view.zoom + view.y;
        return (
          <GitNodeQuickBar
            lockSlot={lockSlot}
            block={block}
            sha={selectedCommit.sha}
            docked={hasDockedDetail}
            screenX={sx}
            screenY={sy}
            locked={lockedRepo === block.path}
            pushEnabled={pushEnabled ?? false}
            pushDisabledReason={pushDisabledReason}
            onClose={() => onClearSelect?.()}
            onLock={() => onLockRepo(block.path)}
            onOpenDetail={() => onOpenCommit(block.path, selectedCommit.sha, false)}
            onCreateBranch={onCreateBranchFromCommit ? () => onCreateBranchFromCommit(block.path, selectedCommit.sha) : undefined}
            onCheckoutBranch={(name) => onCheckoutBranch(block.path, name)}
            onPushBranch={onPushBranch ? (branch) => onPushBranch(block.path, branch) : undefined}
            onMergeTo={onMergeTo ? (branch) => onMergeTo(block.path, branch) : undefined}
            onRollback={onRollbackCommit ? () => onRollbackCommit(block.path, selectedCommit.sha) : undefined}
          />
        );
      })()}

      {/* 水平粘性库名标签：紧贴所属轨道上方，顶部空间不足时自动紧凑或换位，绝不压住节点圆点 */}
      <div className="git-graph-layer" inert={overview} data-hidden={overview}>
      {blocks.map((block) => {
        const origin = repoLocations[block.path] ?? block;
        const blockLeftScreen = origin.x * view.zoom + view.x;
        const blockRightScreen = (origin.x + block.width) * view.zoom + view.x;
        const blockTopScreen = origin.y * view.zoom + view.y;
        const blockBottomScreen = (origin.y + block.height) * view.zoom + view.y;
        const safeLeft = navLeftInset + 14;
        const wrapH = wrapRef.current?.clientHeight ?? 800;
        // 仅当原块头已经滚出左侧安全边界、且该仓库块仍有一部分落在当前视口内时显示粘性库名
        if (blockLeftScreen >= safeLeft - 8 || blockRightScreen <= safeLeft + 80) return null;
        if (blockBottomScreen < 52 || blockTopScreen > wrapH - 68) return null;

        // 精确读取真实 <svg> 轨道圆心的屏幕 Y，并预留出节点上方版本 Tag / 分支胶囊的高度，绝不互挡
        let minLaneY = LANE_START_Y;
        for (const p of block.pos.values()) {
          if (p.y < minLaneY) minLaneY = p.y;
        }
        const svgWorld = graphOrigin(block.path);
        const svgWorldY = svgWorld ? svgWorld.y : origin.y + 16 + (BLOCK_HEADER_H - 16) + 8;
        const topLaneScreenY = (svgWorldY + minLaneY) * view.zoom + view.y;
        const pillH = 28;
        // 节点圆点(NODE_R) + 版本Tag/分支胶囊高度(~24px) + 呼吸间距(8px)
        const clearance = Math.ceil((NODE_R + 2) * view.zoom) + 32;
        const aboveTop = topLaneScreenY - pillH - clearance;
        const topSafeBound = 54;
        const bottomSafeBound = wrapH - 76;

        let stickyTop: number;
        let compact = false;
        if (aboveTop >= topSafeBound) {
          stickyTop = Math.min(bottomSafeBound, aboveTop);
        } else if (topLaneScreenY - 24 - (clearance - 6) >= topSafeBound) {
          // 顶部略紧：紧凑模式贴 Tag 上方，隐藏次要分支名避免拥挤
          stickyTop = topLaneScreenY - 24 - (clearance - 6);
          compact = true;
        } else {
          // 轨道已紧贴顶部栏：换位到轨道下方安全区（避开圆点与摘要）
          stickyTop = Math.min(bottomSafeBound, topLaneScreenY + Math.ceil((NODE_R + 2) * view.zoom) + 22);
          compact = true;
        }

        const isLocked = lockedRepo === block.path;
        const isHighlighted = highlightedRepo === block.path;
        return (
          <button
            key={`sticky-${block.path}`}
            type="button"
            data-git-sticky-repo={block.name}
            data-active={activeRepo === block.path || undefined}
            className="git-sticky-repo-pill"
            data-locked={isLocked || undefined}
            data-compact={compact || undefined}
            data-highlighted={isHighlighted || undefined}
            style={{ left: safeLeft, top: stickyTop }}
            title={`定位到 ${block.name}（${block.branch || '未知分支'}）`}
            onMouseDown={(e) => e.stopPropagation()}
            onClick={() => locateCurrentCommit(block.path, undefined, true)}
          >
            <span className="git-sticky-repo-name">{block.name}</span>
            {!compact && block.branch && <span className="mono git-sticky-repo-branch">{block.branch}</span>}
            {block.dirty && (
              <span className="git-sticky-repo-dirty">{block.dirtyCount} 处改动</span>
            )}
          </button>
        );
      })}

      {/* 悬浮署名提示：跟鼠标走，只在悬浮时出现 */}
      </div>
      {!overview && hover && (() => {
        const block = blocks.find((b) => b.path === hover.repo);
        const commit = block?.commits.find((c) => c.sha === hover.sha);
        if (!commit) return null;
        return (
          <AttributionTooltip
            commit={commit}
            attribution={attributionFor(hover.repo, commit.sha)}
            // 名字显示：能查到成员卡就用办公室**当前**称呼（改名后新旧记录一起更新），
            // 查不到退回名字快照（成员卡删了也不让旧记录变空）
            resolveActorName={resolveActorName}
            // ⚠️ 2026-12-09 补：分支名标签整块删了之后，「已分叉/领先/落后」（第四态）
            // 没地方显示了 —— 挪进悬浮提示。平时节点仍然只是个干净圆点。
            branches={block ? block.branches.filter((b) => !b.remote && b.head === commit.sha) : []}
            hasRemoteRefs={block?.hasRemoteRefs ?? false}
            incompleteBranches={block?.incompleteBranches}
            x={hover.cx}
            y={hover.cy}
          />
        );
      })()}

      {/* 右键节点的切分支菜单（任务二）。放在变换层外面：菜单不跟着缩放。 */}
      {branchMenu && (() => {
        const block = blocks.find((b) => b.path === branchMenu.repo);
        if (!block) return null;
        return (
          <BranchMenu
            block={block}
            sha={branchMenu.sha}
            x={branchMenu.x}
            y={branchMenu.y}
            locked={lockedRepo === block.path}
            onLock={() => onLockRepo(block.path)}
            onClose={() => setBranchMenu(null)}
            onPick={(name) => {
              setBranchMenu(null);
              onCheckoutBranch(block.path, name);
            }}
            onPush={(branch) => {
              setBranchMenu(null);
              onPushBranch?.(block.path, branch);
            }}
            pushEnabled={pushEnabled ?? false}
            pushDisabledReason={pushDisabledReason}
            onCreateTag={onCreateTag ? () => {
              setBranchMenu(null);
              onCreateTag(block.path, branchMenu.sha);
            } : undefined}
            onMergeTo={(branch) => {
              setBranchMenu(null);
              onMergeTo?.(block.path, branch);
            }}
            onRollback={onRollbackCommit ? () => {
              setBranchMenu(null);
              onRollbackCommit(block.path, branchMenu.sha);
            } : undefined}
          />
        );
      })()}

      {/* 未提交 / 临时搁置节点右键菜单 */}
      {workingMenu && (
        <WorkingNodeMenu
          kind={workingMenu.kind}
          x={workingMenu.x}
          y={workingMenu.y}
          onClose={() => setWorkingMenu(null)}
          onCommit={() => {
            const repo = workingMenu.repo;
            setWorkingMenu(null);
            onOpenUncommitted(repo, 'commit');
          }}
          onDiscard={() => {
            const repo = workingMenu.repo;
            setWorkingMenu(null);
            onOpenUncommitted(repo, 'discard');
          }}
          onStashPush={onStashPush ? () => {
            const repo = workingMenu.repo;
            setWorkingMenu(null);
            onStashPush(repo);
          } : undefined}
          onStashPop={onStashPop ? () => {
            const repo = workingMenu.repo;
            const ref = workingMenu.stashRef;
            setWorkingMenu(null);
            onStashPop(repo, ref);
          } : undefined}
        />
      )}

      {/* 空白处右键菜单（定案第 1 节）。放变换层外面：不跟着缩放。 */}
      {blankMenu && (
        <BlankMenu
          x={blankMenu.x}
          y={blankMenu.y}
          locateOnly={blankMenu.locateOnly}
          repos={blocks.map((b) => ({ path: b.path, name: b.name }))}
          onClose={() => setBlankMenu(null)}
          onAdd={(path) => {
            setBlankMenu(null);
            onAddRepo(path);
          }}
          onCreate={(path) => {
            setBlankMenu(null);
            onCreateRepo(path);
          }}
          onScan={(root) => {
            setBlankMenu(null);
            onScanRoot(root);
          }}
          onLocate={(repo) => {
            setBlankMenu(null);
            locateCurrentCommit(repo);
          }}
          onFocus={(repo) => {
            setBlankMenu(null);
            focusOn(repo);
          }}
        />
      )}

      {(overview || overviewPresence.present) && (
        <section ref={overviewPanel} className="git-overview" aria-label="仓库概览"
          inert={!overview} data-exiting={!overview}
          style={{ left: navLeftInset + 16, right: hasDockedDetail ? 'calc(min(360px, 36vw) + 24px)' : 16 }}
          onMouseDown={e => e.stopPropagation()} onContextMenu={e => { e.preventDefault(); e.stopPropagation(); }}>
          <h2>仓库概览 <span>{blocks.length}</span></h2>
          <div className="git-overview-grid">
            {blocks.map(block => {
              const remote = Boolean(parseRemotePath(block.path));
              const head = block.branches.find(b => !b.remote && b.name === block.branch)?.head;
              const latest = block.commits.find(c => c.sha === head) ?? block.commits[0];
              const Icon = remote ? Cloud : FolderGit2;
              return (
                <button key={block.path} type="button" className="git-overview-card" data-overview-path={block.path}
                  title={block.path} aria-current={block.path === activeRepo || undefined}
                  onClick={event => {
                    setOverviewOrigin(event.currentTarget);
                    userMovedCameraRef.current = true;
                    locateCurrentCommit(block.path, 1, true);
                  }}>
                  <span className="git-overview-title"><Icon size={18} /><strong>{block.name}</strong>
                    {lockedRepo === block.path && <Lock size={14} />}<ArrowUpRight size={16} /></span>
                  <span className="git-overview-stats"><GitBranch size={14} /><b>{block.branch || '未识别分支'}</b>
                    <span className="git-nav-chip" data-tone={block.dirty ? 'amber' : 'muted'}>
                      {remote ? '远端' : block.dirty ? block.dirtyCount + ' 处改动' : block.branch ? '工作区干净' : '状态未知'}
                    </span></span>
                  <span className="git-overview-subject">{latest?.subject || '暂无提交'}</span>
                  <span className="git-overview-stats">{block.commits.length} 次提交 · {block.branches.filter(b => !b.remote).length} 个分支
                    <time>{latest?.date?.slice(0, 10)}</time></span>
                </button>
              );
            })}
          </div>
        </section>
      )}
      {blocks.length > 0 && (
        <div className="git-viewport-tools fade-in"
          onMouseDown={(event) => event.stopPropagation()}>
          {overview ? (
            <button type="button" className="ghost-btn" title="Esc" onClick={returnToGraph}>返回画布</button>
          ) : <>
          <button type="button" className="ghost-btn" title="缩小" aria-label="缩小画布"
            disabled={view.zoom <= ZOOM_MIN} onClick={() => zoomFromCenter(1 / 1.25)}>−</button>
          <button type="button" className="ghost-btn" title="缩放至 100%" aria-label={`缩放 ${Math.round(view.zoom * 100)}%，点此回到 100%`}
            onClick={() => zoomFromCenter(1 / viewRef.current.zoom)}>{Math.round(view.zoom * 100)}%</button>
          <button type="button" className="ghost-btn" title="放大" aria-label="放大画布"
            disabled={view.zoom >= ZOOM_MAX} onClick={() => zoomFromCenter(1.25)}>+</button>
          <button type="button" className="ghost-btn" onClick={() => fitAllRepos()}>全部仓库</button>
          </>}
          <button type="button" className="ghost-btn" aria-haspopup={blocks.length > 1 && !lockedRepo && !focusRepo ? 'menu' : undefined}
            onClick={(event) => {
              const repo = lockedRepo ?? focusRepo ?? (blocks.length === 1 ? blocks[0].path : null);
              if (repo) {
                locateCurrentCommit(repo);
                return;
              }
              const rect = event.currentTarget.getBoundingClientRect();
              setBranchMenu(null);
              setBlankMenu({ x: rect.left, y: rect.bottom + 4, locateOnly: true });
            }}>定位当前提交</button>
          {focusRepo && !lockedRepo && (
            <button type="button" className="primary-btn enter-swap" onClick={() => onLockRepo(focusRepo)}>
              选择此仓库
            </button>
          )}
          <button
            type="button"
            className="ghost-btn"
            aria-expanded={legendOpen}
            aria-controls="git-canvas-legend"
            title={legendOpen ? '收起图例侧栏' : '展开图例侧栏'}
            style={legendOpen ? { background: 'var(--surface-chip-active)', borderColor: 'var(--border-strong)' } : undefined}
            onClick={toggleLegend}
          >
            图例
          </button>
        </div>
      )}

      <GitLegendPresence open={blocks.length > 0 && legendOpen} docked={hasDockedDetail} onClose={() => setLegendOpen(false)} />

    </div>
  );
}
