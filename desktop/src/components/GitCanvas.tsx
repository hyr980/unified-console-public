import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { usePresence } from '../hooks/usePresence';
import {
  Archive,
  ArchiveRestore,
  CheckCircle2,
  Crosshair,
  Focus,
  FolderOpen,
  FolderPlus,
  GitBranch,
  ArrowUpRight,
  FolderGit2,
  Cloud,
  GitMerge,
  Lock,
  Radar,
  RotateCcw,
  Tag,
  Trash2,
  Upload,
  X,
} from 'lucide-react';
import {
  BLOCK_HEADER_H,
  COL_START_X,
  DRAG_BRANCH_THRESHOLD,
  LANE_START_Y,
  NODE_R,
  branchStateSuffix,
  commitCaptions,
  commitEdgePath,
  formatFullTime,
  nodeStateLabel,
  commitHitLimits,
  commitHitRadius,
  uncommittedNodePosition,
  type CanvasRepoBlock,
  type RepoOrigin,
} from './gitCanvasLayout';
import {
  EDGE_LEGEND,
  NODE_KIND_LEGEND,
  SYNC_STATE_LEGEND,
  resolveNodeSyncState,
  syncStateColor,
} from './gitVisualSystem';
import { ZOOM_MAX, ZOOM_MIN, buttonScale, centerOn, fitRect, isRectVisible, zoomAt, type Viewport } from './gitCanvasCamera';
import { resolveCanvasLod } from './gitNavigationModel';
import { GitNodeQuickBar } from './GitNodeQuickBar';
import { pickFolder } from '../api/client';
import type { GitAttributionBySha } from '../api/types';

// ── 传给画布的视图模型 ─────────────────────────────────────────────────────

export interface CanvasCommitVM {
  sha: string;
  short: string;
  parents: string[];
  author: string;
  date: string;
  subject: string;
  state?: 'both' | 'local' | 'remote';
  /** 归因：谁提交的、谁推送的（undefined = 外面跑的 git，显示「操作者未知」） */
  attribution?: GitAttributionBySha;
}

export interface CanvasBranchVM {
  ref: string;
  name: string;
  head: string;
  remote: boolean;
  diverged?: boolean;
  ahead?: number;
  behind?: number;
}

export interface RepoBlockInput {
  path: string;
  name: string;
  branch: string;
  originNormalized?: string | null;
  commits: CanvasCommitVM[];
  branches: CanvasBranchVM[];
  dirty: boolean;
  dirtyCount: number;
  hasRemoteRefs: boolean;
  /** 冲突中的两个分支末端 sha（后端 merge-conflict 后填） */
  conflictTips?: [string, string];
}

export interface DragState {
  kind: 'branch' | 'merge';
  fromRepo: string;
  fromSha: string;
  /**
   * 起点：**屏幕坐标（client）**，mousedown 时记下。
   *
   * ⚠️ 2026-12-09 修：这两个字段一直是 client 坐标（阈值判定要用同坐标系比），
   * 但预览线曾经直接拿它当画布世界坐标画 —— 起点就跑偏到屏幕右下角去了。
   * 画预览前必须先 `toWorld()` 换算。
   */
  fromX: number;
  fromY: number;
  /** 终点：**画布世界坐标**（跟鼠标走） */
  toX: number;
  toY: number;
  /**
   * 鼠标离开起点超过 `DRAG_BRANCH_THRESHOLD` 了没。
   *
   * false = 只是按在节点上（点一下），此时既不画预览也不上报给外层；
   * true 才算拖拽。原先一 mousedown 就上报，点一下节点也会弹「建分支」抽屉。
   */
  moved?: boolean;
  /** 落在哪个节点上（merge 才有） */
  targetSha?: string;
  targetRepo?: string;
}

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

/**
 * 纯远端块的 path 约定：`github://owner/name`（#4720 / #4690）。
 *
 * 用伪路径而不是本地路径：画布上「这个块没有本地副本」必须一眼分得清，
 * 否则本地那套交互（拖出分支、切分支、推送）会落到一个不存在的仓库上。
 */
export function remotePath(owner: string, name: string): string {
  return `github://${owner}/${name}`;
}

/** 认得出 `github://owner/name` 就返回 {owner, name}，否则 null（本地块）。 */
export function parseRemotePath(path: string): { owner: string; name: string } | null {
  const PREFIX = 'github://';
  if (!path.startsWith(PREFIX)) return null;
  const rest = path.slice(PREFIX.length);
  const i = rest.indexOf('/');
  if (i <= 0 || i === rest.length - 1) return null;
  return { owner: rest.slice(0, i), name: rest.slice(i + 1) };
}

/**
 * Git 无限画布（2026-12-09 重做）。
 *
 * ## 为什么用 SVG 而不是 canvas
 * 节点要能挂 hover / click / dblclick / 拖拽四种交互，SVG 每个节点是真实元素，
 * 命中判定和事件冒泡由浏览器负责；canvas 得自己算命中还要处理 DPR。
 * 节点数量级是「几个仓库 × 几十笔提交」，SVG 完全够用。
 *
 * ## 透明底（硬要求）
 * 画布**不画底色**，让全局那层带鼠标动效的点阵（UcSplashAndDots）透出来。
 * 同 VectorGraph3DCanvas 的做法 —— 那边踩过：画布不透明会把点阵和四色流光整个盖掉。
 *
 * ## 不套物理模拟
 * 老大明确「节点漂移就不要」。固定轨道、左旧右新、连线按真实父提交关系。
 */
function readableZoom(zoom: number) {
  return resolveCanvasLod(zoom) === 'overview' ? 1 : zoom;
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
  const cbRef = useRef({ onDragEnd, toWorld });
  cbRef.current = { onDragEnd, toWorld };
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
      const target = hit && !blocked && targetRepo && targetSha ? homeOf(targetRepo, targetSha) : null;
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
    // eslint-disable-next-line react-hooks/exhaustive-deps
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

// ── 空白处右键菜单 ─────────────────────────────────────────────────────────

/**
 * 空白处右键菜单（定案第 1 节）。
 *
 * 五项：新建 Git 仓库、添加已有仓库、扫描本地仓库、定位当前提交、聚焦仓库。
 *
 * 新建 / 添加都先弹**原生文件夹选择器**选位置（定案第 1 节）；选择器调不起来时
 * （插件没注册 / 权限没放行 / 网页版）退回手填输入框 —— 手填入口按 #4701 保留。
 *
 * 新建多一步**确认**（dot #4712「确认后仅在用户选的空目录执行」）：
 * 选完目录先把路径摆出来，用户点「确认新建」才真跑 git init。
 *
 * 「定位当前提交」和「聚焦仓库」都要选仓库：
 *   · 已聚焦 / 已锁定时直接作用于那个仓库，不再展开列表
 *   · 否则展开仓库列表（定案第 1 节「未聚焦且画布有多个仓库时，空白右键『定位当前提交』展开仓库列表」）
 */
function useGitMenuPosition(x: number, y: number) {
  const ref = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    const menu = ref.current;
    if (!menu) return;
    const update = () => {
      const { width, height } = menu.getBoundingClientRect();
      menu.style.left = `${Math.max(8, Math.min(x, window.innerWidth - width - 8))}px`;
      menu.style.top = `${Math.max(8, Math.min(y, window.innerHeight - height - 8))}px`;
    };
    update();
    const observer = new ResizeObserver(update);
    observer.observe(menu);
    window.addEventListener('resize', update);
    return () => {
      observer.disconnect();
      window.removeEventListener('resize', update);
    };
  }, [x, y]);
  return ref;
}

function navigateGitMenu(event: React.KeyboardEvent<HTMLDivElement>) {
  if (event.target instanceof HTMLInputElement || event.target instanceof HTMLTextAreaElement) return;
  if (!['ArrowUp', 'ArrowDown', 'Home', 'End'].includes(event.key)) return;
  const items = Array.from(event.currentTarget.querySelectorAll<HTMLButtonElement>('button:not(:disabled)'));
  if (!items.length) return;
  event.preventDefault();
  const current = items.indexOf(document.activeElement as HTMLButtonElement);
  const next = event.key === 'Home' ? 0 : event.key === 'End' ? items.length - 1
    : event.key === 'ArrowDown' ? (current + 1) % items.length
    : (current <= 0 ? items.length - 1 : current - 1);
  items[next]?.focus();
}

function BlankMenu({
  x,
  y,
  repos,
  locateOnly = false,
  onClose,
  onAdd,
  onCreate,
  onScan,
  onLocate,
  onFocus,
}: {
  x: number;
  y: number;
  repos: Array<{ path: string; name: string }>;
  locateOnly?: boolean;
  onClose: () => void;
  onAdd: (path: string) => void;
  onCreate: (path: string) => void;
  onScan: (root: string) => void;
  onLocate: (repo: string) => void;
  onFocus: (repo: string) => void;
}) {
  const menuRef = useGitMenuPosition(x, y);
  const [sub, setSub] = useState<'locate' | 'focus' | null>(null);
  const [adding, setAdding] = useState(false);
  const [scanning, setScanning] = useState(false);
  const [input, setInput] = useState('');
  /** 选好目录、等着用户确认的新建目标。null = 没在等确认 */
  const [pendingCreate, setPendingCreate] = useState<string | null>(null);
  /** 选择器调不起来时的提示（退到手填） */
  const [pickerNote, setPickerNote] = useState<string | null>(null);

  useEffect(() => {
    const first = menuRef.current?.querySelector<HTMLButtonElement>('button:not(:disabled)');
    first?.focus();
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') onClose();
    };
    const onDown = () => onClose();
    window.addEventListener('keydown', onKey);
    window.addEventListener('pointerdown', onDown);
    return () => {
      window.removeEventListener('keydown', onKey);
      window.removeEventListener('pointerdown', onDown);
    };
  }, [menuRef, onClose]);

  /** 弹原生文件夹选择器；取消返回 null，调不起来抛错（调用方退到手填）。 */
  const pick = async (title: string): Promise<string | null> => pickFolder(title);

  if (locateOnly) {
    return (
      <div ref={menuRef} onKeyDown={navigateGitMenu} className="glass-island-strong git-menu git-locate-menu uc-menu-pop"
        role="menu" aria-label="选择要定位的仓库" onPointerDown={(event) => event.stopPropagation()}>
        <div className="git-menu-header">选择要定位的仓库</div>
        {repos.map((repo) => (
          <button key={repo.path} type="button" role="menuitem" className="uc-menu-item git-menu-item"
            title={repo.path} onClick={() => onLocate(repo.path)}>
            <span className="git-menu-item-main">
              <Crosshair size={13} className="git-menu-icon" />
              <span style={{ overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>{repo.name}</span>
            </span>
          </button>
        ))}
      </div>
    );
  }

  return (
    <div
      ref={menuRef}
      onKeyDown={navigateGitMenu}
      className="glass-island-strong git-menu uc-menu-pop"
      role="menu"
      aria-label="画布操作"
      onPointerDown={(e) => e.stopPropagation()}
      onContextMenu={(e) => {
        e.preventDefault();
        e.stopPropagation();
      }}
      style={{
        position: 'fixed',
        left: x,
        top: y,
        width: 244,
        maxHeight: 'min(360px, calc(100vh - 16px))',
        overflowY: 'auto',
        zIndex: 'var(--z-menu)',
      }}
    >
      <div className="git-menu-header">画布操作</div>
      {/*
        新建 Git 仓库：先弹原生选择器选空目录，再让用户确认（dot #4712）。
        ⚠️ 后端只做最小 git init：目录必须已存在且为空，不覆盖文件、不做首提、不接远端。
      */}
      {pendingCreate === null ? (
        <button
          type="button"
          role="menuitem"
          className="uc-menu-item git-menu-item"
          onClick={() => {
            setSub(null);
            setAdding(false);
            setScanning(false);
            void (async () => {
              try {
                const picked = await pick('选择要新建仓库的空目录');
                // 取消 = 不留节点（定案第 1 节），什么都不做
                if (picked) setPendingCreate(picked);
              } catch (e) {
                setPickerNote(
                  `调不起系统文件夹选择器（${e instanceof Error ? e.message : String(e)}），下面手填`,
                );
                setAdding(true);
              }
            })();
          }}
        >
          <span className="git-menu-item-main">
            <FolderPlus size={13} className="git-menu-icon" />
            <span>新建 Git 仓库</span>
          </span>
        </button>
      ) : (
        <div style={{ display: 'flex', flexDirection: 'column', gap: 4, padding: '4px 6px' }}>
          <div style={{ fontSize: 11, color: 'var(--text-muted)' }}>将在这个空目录新建仓库：</div>
          <div
            className="mono"
            style={{
              fontSize: 11,
              color: 'var(--text-primary)',
              wordBreak: 'break-all',
              padding: '4px 6px',
              borderRadius: 'var(--radius-sm)',
              background: 'var(--surface-subtle)',
            }}
          >
            {pendingCreate}
          </div>
          <div style={{ fontSize: 10.5, color: 'var(--text-muted)' }}>
            目录必须是空的；已有仓库请用「添加已有仓库」。只建空仓库，不提交、不接远端。
          </div>
          <div style={{ display: 'flex', gap: 6 }}>
            <button
              type="button"
              className="primary-btn"
              style={{ fontSize: 11.5, padding: '4px 10px', flex: 1 }}
              onClick={() => onCreate(pendingCreate)}
            >
              确认新建
            </button>
            <button
              type="button"
              className="ghost-btn"
              style={{ fontSize: 11.5, padding: '4px 10px' }}
              onClick={() => setPendingCreate(null)}
            >
              取消
            </button>
          </div>
        </div>
      )}

      {!adding && !scanning && pendingCreate === null && (
        <button
          type="button"
          role="menuitem"
          className="uc-menu-item git-menu-item"
          onClick={() => {
            setSub(null);
            void (async () => {
              try {
                const picked = await pick('选择要添加的 Git 仓库目录');
                if (picked) onAdd(picked);
              } catch (e) {
                setPickerNote(
                  `调不起系统文件夹选择器（${e instanceof Error ? e.message : String(e)}），下面手填`,
                );
                setAdding(true);
              }
            })();
          }}
        >
          <span className="git-menu-item-main">
            <FolderOpen size={13} className="git-menu-icon" />
            <span>添加已有仓库</span>
          </span>
        </button>
      )}
      {adding && (
        <div style={{ display: 'flex', flexDirection: 'column', gap: 4, padding: '4px 6px' }}>
          <div style={{ fontSize: 11, color: 'var(--text-muted)' }}>仓库目录的绝对路径</div>
          {pickerNote && <div style={{ fontSize: 10.5, color: 'var(--accent-amber)' }}>{pickerNote}</div>}
          <input
            className="mono"
            autoFocus
            value={input}
            onChange={(e) => setInput(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === 'Enter' && input.trim()) onAdd(input.trim());
            }}
            placeholder="D:\path\to\repo"
            style={{
              padding: '5px 8px',
              borderRadius: 'var(--radius-sm)',
              background: 'var(--surface-input)',
              border: '1px solid var(--border-glass)',
              fontSize: 12,
            }}
          />
          <button
            type="button"
            className="primary-btn"
            style={{ fontSize: 11.5, padding: '4px 10px' }}
            disabled={!input.trim()}
            onClick={() => input.trim() && onAdd(input.trim())}
          >
            添加
          </button>
        </div>
      )}

      {!adding && !scanning && pendingCreate === null && (
        <button
          type="button"
          role="menuitem"
          className="uc-menu-item git-menu-item"
          onClick={() => {
            setSub(null);
            setScanning(true);
          }}
        >
          <span className="git-menu-item-main">
            <Radar size={13} className="git-menu-icon" />
            <span>扫描本地仓库</span>
          </span>
        </button>
      )}
      {scanning && (
        <div style={{ display: 'flex', flexDirection: 'column', gap: 4, padding: '4px 6px' }}>
          <div style={{ fontSize: 11, color: 'var(--text-muted)' }}>扫描起点（目录或盘符）</div>
          <input
            className="mono"
            autoFocus
            value={input}
            onChange={(e) => setInput(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === 'Enter' && input.trim()) onScan(input.trim());
            }}
            placeholder="D:\ 或 D:\work"
            style={{
              padding: '5px 8px',
              borderRadius: 'var(--radius-sm)',
              background: 'var(--surface-input)',
              border: '1px solid var(--border-glass)',
              fontSize: 12,
            }}
          />
          <button
            type="button"
            className="primary-btn"
            style={{ fontSize: 11.5, padding: '4px 10px' }}
            disabled={!input.trim()}
            onClick={() => input.trim() && onScan(input.trim())}
          >
            扫描
          </button>
        </div>
      )}

      <div className="hairline" style={{ margin: '2px 0' }} />

      {/* 定位当前提交 / 聚焦仓库：都要选仓库 */}
      {(['locate', 'focus'] as const).map((kind) => (
        <div key={kind}>
          <button
            type="button"
            role="menuitem"
            className="uc-menu-item git-menu-item"
            disabled={repos.length === 0}
            onClick={() => setSub((cur) => (cur === kind ? null : kind))}
          >
            <span className="git-menu-item-main">
              {kind === 'locate' ? <Crosshair size={13} className="git-menu-icon" /> : <Focus size={13} className="git-menu-icon" />}
              <span>{kind === 'locate' ? '定位当前提交' : '聚焦仓库'}</span>
            </span>
            <span style={{ fontSize: 10, color: 'var(--text-muted)' }}>{sub === kind ? '▴' : '▾'}</span>
          </button>
          {sub === kind && (
            <div className="enter-swap" style={{ display: 'flex', flexDirection: 'column', gap: 1 }}>
              {repos.map((r) => (
                <button
                  key={r.path}
                  type="button"
                  role="menuitem"
                  className="uc-menu-item git-menu-item"
                  style={{ paddingLeft: 28, fontSize: 12 }}
                  onClick={() => (kind === 'locate' ? onLocate(r.path) : onFocus(r.path))}
                >
                  <span style={{ overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }} title={r.path}>
                    {r.name}
                  </span>
                </button>
              ))}
            </div>
          )}
        </div>
      ))}
    </div>
  );
}

// ── 单个仓库块 ─────────────────────────────────────────────────────────────

interface RepoBlockProps {
  block: CanvasRepoBlock;
  selectedSha: string | null;
  hoveredSha: string | null;
  hoverRepo: string | null;
  /** 整仓平移的偏移（世界坐标）。块内部不动 ⇒ 节点、连线、标签相对位置不变。 */
  origin: RepoOrigin;
  /** 聚焦别的仓库时变灰（定案第 1 节「其他仓库显示为灰色」） */
  dimmed: boolean;
  /** 锁定了别的仓库：变灰且不可操作（定案第 1 节） */
  lockedOut: boolean;
  /** 点卡片定位时短暂高亮该仓库轨道 */
  highlighted?: boolean;
  /** 单击仓库名展开的简要信息（定案第 1 节「单击展开简要信息，详情在侧栏」） */
  showInfo: boolean;
  /** 仓库名按钮的缩放系数：常用区间内保持屏幕大小（定案第 1 节） */
  nameScale: number;
  /** 仓库名按钮按下（长按拖动整仓平移 / 单击展开简要信息） */
  onNameDown: (e: React.MouseEvent, repo: string) => void;
  /** 聚焦这个仓库 */
  onFocus: () => void;
  /** 被拖节点的视觉位置（块内坐标）。逻辑位置不变，只是画的时候挪一下。 */
  zoom: number;
  screenTop: number;
  screenBottom: number;
  dropSha?: string;
  dragSourceSha?: string;
  onHover: (h: { repo: string; sha: string; cx: number; cy: number } | null) => void;
  onSelect: (repo: string, sha: string) => void;
  onOpenTag?: (tag: string) => void;
  onOpenCommit: (repo: string, sha: string, compact?: boolean) => void;
  onOpenUncommitted: (repo: string, action?: 'commit' | 'discard') => void;
  onCheckoutEmptyBranch?: (branchName: string) => void;
  onStashPop?: (repo: string, stashRef?: string) => void;
  onWorkingMenu?: (repo: string, kind: 'uncommitted' | 'stashed', x: number, y: number, stashRef?: string) => void;
  /** 按住节点。越过阈值后由画布上报成拖拽 */
  onStartDrag: (e: React.MouseEvent, repo: string, sha: string) => void;
  /** 右键节点：弹切分支菜单（任务二） */
  onNodeMenu?: (repo: string, sha: string, x: number, y: number, origin: SVGElement) => void;
  /** Shift+点第二个节点（#4751：对比/合并） */
  onShiftSelect?: (repo: string, sha: string) => void;
  /**
   * 纯远端仓库块（path 形如 `github://owner/name`，#4720 / #4690）。
   *
   * 这种块**没有本地副本**：只画远端提交图，不拖拽建分支、不弹切分支/推送菜单、
   * 点节点打开的是外部仓库独立画布。
   */
  remoteOnly?: boolean;
}

function RepoBlock({
  block,
  selectedSha,
  hoveredSha,
  hoverRepo,
  origin,
  dimmed,
  lockedOut,
  highlighted = false,
  showInfo,
  nameScale,
  onNameDown,
  onFocus,
  zoom,
  screenTop,
  screenBottom,
  dropSha,
  dragSourceSha,
  onHover,
  onSelect,
  onOpenTag,
  onOpenCommit,
  onOpenUncommitted,
  onCheckoutEmptyBranch,
  onStashPop,
  onWorkingMenu,
  onStartDrag,
  onNodeMenu,
  onShiftSelect,
  remoteOnly = false,
}: RepoBlockProps) {
  const [keyboardSha, setKeyboardSha] = useState<string | null>(null);
  const focusedSha = keyboardSha && block.pos.has(keyboardSha) ? keyboardSha : null;
  const graphH = block.height - BLOCK_HEADER_H - 16;
  const isHoverRepo = hoverRepo === block.path;

  /** 某个 sha 的画点：被拖的那个用视觉位置，其余用布局位置。 */
  const at = (sha: string) => {
    const p = block.pos.get(sha);
    if (!p) return null;
    return p;
  };

  // ⚠️ 冲突方框整块删除（dot #4653 / #4709）：冲突直接弹窗，画布不再画框。

  // 未提交虚化节点的位置：**当前分支**末端右边一列
  // （⚠️ 2026-12-09 自查修：原来取的是「全局最新那笔提交」，远端分支更新时它会跑到别的道上去）
  const uncommittedPos = useMemo(
    () =>
      uncommittedNodePosition({
        dirty: block.dirty,
        branch: block.branch,
        commits: block.commits,
        branches: block.branches,
        pos: block.pos,
        // 用本块实际列距（拥挤时缩过档），不是默认列距
        spacing: block.spacing,
        // 当前分支自己那一行（空分支时纠正「落在父行」的重叠）
        currentLaneY: block.branchLaneY[block.branch],
      }),
    [block],
  );

  /**
   * 「还没有自己提交」的本地分支（新建的分支就是这种）：自己一条道、末端右边一列放虚化节点，
   * 虚线连回末端那颗实节点。老大 2026-12-09：真提交第一笔才变成实心。
   */
  const currentBranch = block.branches.find((branch) => !branch.remote && branch.name === block.branch);
  const tabStopSha = focusedSha || selectedSha || currentBranch?.head || block.commits[0]?.sha;
  const currentTip = currentBranch ? block.pos.get(currentBranch.head) : undefined;
  const tipsBySha = useMemo(() => {
    const tips = new Map<string, typeof block.branches>();
    for (const branch of block.branches) {
      if (branch.remote) continue;
      const group = tips.get(branch.head);
      if (group) group.push(branch);
      else tips.set(branch.head, [branch]);
    }
    return tips;
  }, [block.branches]);
  const emptyGhosts = block.emptyGhosts.filter((ghost) => !uncommittedPos || ghost.branch.name !== block.branch);
  const divergedTips = useMemo(() => {
    const s = new Set<string>();
    for (const b of block.branches) {
      if (!b.remote && (b.diverged || ((b.ahead ?? 0) > 0 && (b.behind ?? 0) > 0))) {
        s.add(b.head);
      }
    }
    return s;
  }, [block.branches]);
  const conflictSet = useMemo(() => new Set(block.conflictTips ?? []), [block.conflictTips]);
  const stashedEntry = useMemo(() => {
    if (block.dirty || block.stashCount <= 0) return null;
    return block.stashes.find((s) => s.branch === block.branch) ?? block.stashes[0] ?? null;
  }, [block.dirty, block.stashCount, block.stashes, block.branch]);

  const stashedPos = useMemo(() => {
    if (!stashedEntry) return null;
    return uncommittedNodePosition({
      dirty: true,
      branch: block.branch,
      commits: block.commits,
      branches: block.branches,
      pos: block.pos,
      spacing: block.spacing,
      currentLaneY: block.branchLaneY[block.branch],
    });
  }, [stashedEntry, block]);

  const workingNodeColor = block.hasRemoteRefs ? 'var(--git-sync-local)' : 'var(--git-sync-offline)';
  const showEmptyRoot = block.commits.length === 0 && !block.dirty && !stashedPos;
  const lod = resolveCanvasLod(zoom);
  const branchWidths = useMemo(() => {
    const widths = new Map<string, number>();
    for (const [sha, tips] of tipsBySha) {
      const label = tips.length > 1 ? tips[0].name + ' +' + (tips.length - 1) : tips[0].name;
      const chars = Array.from(label).slice(0, 16);
      widths.set(sha, Math.max(32, chars.reduce((w, ch) => w + (ch.codePointAt(0)! > 255 ? 11 : 7), 12)));
    }
    return widths;
  }, [tipsBySha]);
  const hasPending = Boolean(uncommittedPos || stashedPos);
  const hoveredCommit = isHoverRepo ? hoveredSha : null;
  const captions = useMemo(() => lod === 'overview' ? null : commitCaptions(
    block.commits, block.pos, zoom, currentBranch?.head, selectedSha, hoveredCommit, hasPending, branchWidths,
  ), [lod, block.commits, block.pos, zoom, currentBranch?.head, selectedSha, hoveredCommit, hasPending, branchWidths]);
  const hitLimits = useMemo(
    () => commitHitLimits(block.pos, [
      ...block.emptyGhosts.filter((ghost) => !uncommittedPos || ghost.branch.name !== block.branch),
      ...(uncommittedPos ? [uncommittedPos] : []),
      ...(stashedPos ? [stashedPos] : []),
    ]),
    [block.pos, block.emptyGhosts, block.branch, uncommittedPos, stashedPos],
  );

  return (
    // ⚠️ 故意**不用** glass-island / 任何卡片底色：仓库块直接浮在全局点阵上，
    // 跟向量图谱一个做法（那边是 clearRect 清成透明，节点直接浮着）。
    // 套了玻璃卡就会把点阵和鼠标四色流光盖掉 —— 老大 2026-12-09 明确要求背景是圆点矩阵。
    <article
      className="git-repo-block fade-in"
      data-block-path={block.path}
      data-dimmed={dimmed || lockedOut}
      data-highlighted={highlighted || undefined}
      style={{
        position: 'absolute',
        // 整仓平移：只挪块的外框，块内部一律不动（定案第 1 节「相对位置不变」）
        left: origin.x,
        top: origin.y,
        width: block.width,
        height: block.height,
        padding: 16,
        display: 'flex',
        flexDirection: 'column',
        gap: 8,
        background: 'transparent',
        pointerEvents: lockedOut ? 'none' : undefined,
      }}
    >
      {/* 块头：仓库名（按钮）+ 本地路径 + 当前分支 */}
      <header
        style={{
          display: 'flex',
          alignItems: 'flex-start',
          justifyContent: 'space-between',
          gap: 10,
          paddingBottom: 8,
          position: 'relative',
          minHeight: BLOCK_HEADER_H - 16,
        }}
      >
        <div style={{ minWidth: 0, flex: 1 }}>
          {/*
            仓库名做成按钮，不用图案（定案第 1 节）。
            · 单击 → 展开简要信息（详情在侧栏）
            · 长按拖动 → 整仓平移（松手保留新位置，不改 Git）
            · 常用缩放区间内保持屏幕大小（nameScale 反向缩放）
          */}
          <button
            type="button"
            className="ghost-btn"
            onMouseDown={(e) => onNameDown(e, block.path)}
            onKeyDown={(e) => {
              if (e.key === 'Enter' || e.key === ' ') {
                e.preventDefault();
                onFocus();
              }
            }}
            title={block.path}
            style={{
              // 文字按钮：不要 ghost-btn 的边框底色，只要字
              padding: 0,
              border: 'none',
              background: 'transparent',
              fontSize: 13.5,
              fontWeight: 600,
              color: 'var(--text-primary)',
              cursor: 'grab',
              // 反向缩放 → 常用区间内屏幕大小恒定
              transform: `scale(${nameScale})`,
              transformOrigin: '0 0',
              maxWidth: '100%',
              overflow: 'hidden',
              textOverflow: 'ellipsis',
              whiteSpace: 'nowrap',
              display: 'block',
            }}
          >
            {block.name}
          </button>
          {/*
            单击展开的简要信息（定案第 1 节「单击展开简要信息，详情在侧栏」）。
            ⚠️ 这里只给概览：当前分支、提交数、分支数、有没有未提交改动。
               完整详情在侧栏（点节点打开 CommitDetailDrawer）。
          */}
          {showInfo && (
            <div
              className="mono fade-in"
              style={{
                position: 'absolute',
                top: 26,
                left: 0,
                zIndex: 2,
                padding: '6px 8px',
                borderRadius: 'var(--radius-sm)',
                background: 'var(--surface-chip)',
                border: '1px solid var(--hairline)',
                fontSize: 11,
                color: 'var(--text-secondary)',
                lineHeight: 1.7,
                // 简要信息跟着名字一起保持屏幕大小
                transform: `scale(${nameScale})`,
                transformOrigin: '0 0',
                width: 'max-content',
              }}
            >
              <div>当前分支：{block.branch || '（未知）'}</div>
              <div>提交 {block.commits.length} 笔 · 本地分支 {block.branches.filter((b) => !b.remote).length} 条</div>
              <div>{block.dirty ? `有 ${block.dirtyCount} 个文件未提交` : '工作区干净'}</div>
            </div>
          )}
        </div>
        <div style={{ display: 'flex', alignItems: 'center', gap: 6, flexShrink: 0 }}>
          {/* 纯远端仓库：没有本地副本，只画远端提交图（#4690 / #4720） */}
          {remoteOnly && (
            <span
              className="mono"
              title="纯远端仓库：没有本地副本。点节点打开独立画布看详情。"
              style={{
                fontSize: 11,
                padding: '3px 8px',
                borderRadius: 'var(--radius-pill)',
                background: 'var(--surface-chip)',
                border: '1px solid var(--hairline)',
                color: 'var(--text-muted)',
                whiteSpace: 'nowrap',
              }}
            >
              远端
            </span>
          )}
          {/*
            合并状态未判定（dot #1288：历史不足时标出来，**不能当成未合并**）。
            ⚠️ 只在真有分支判不出来时才画 —— 平时块头不留多余文字。
            节点上不标（老大 2026-12-09：「这种废话都不要」），具体是哪条分支在悬浮提示里给。
          */}
          {block.incompleteBranches.length > 0 && (
            <span
              className="mono"
              title={`这些分支的历史被截断，合并状态判不出来：${block.incompleteBranches.join('、')}`}
              style={{
                fontSize: 11,
                padding: '3px 8px',
                borderRadius: 'var(--radius-pill)',
                background: 'var(--accent-amber-soft)',
                border: '1px solid var(--hairline)',
                color: 'var(--accent-amber)',
                whiteSpace: 'nowrap',
              }}
            >
              合并状态未判定 · {block.incompleteBranches.length}
            </span>
          )}
          {/* 仅在缩远 overview（隐藏节点分支胶囊）或空仓时在块头右上角显示分支名，避免与节点上的分支胶囊重复出现两个 main */}
          {(resolveCanvasLod(zoom) === 'overview' || block.commits.length === 0) && (
            <span
              className="mono"
              style={{
                flexShrink: 0,
                fontSize: 11,
                padding: '3px 8px',
                borderRadius: 'var(--radius-pill)',
                background: 'var(--surface-chip)',
                border: '1px solid var(--hairline)',
                color: 'var(--accent-blue)',
              }}
            >
              {block.branch || '（未知分支）'}
            </span>
          )}
        </div>
      </header>

      {/* 提交图 */}
      <svg className="git-repo-graph" width={block.width - 32} height={graphH} style={{ overflow: 'visible', display: 'block' }}>
        {/* ⚠️ 轨道虚线删了（老大 2026-12-09：「会有那条线也不要」）。
            只留节点和按真实父提交关系连的贝塞尔线。 */}

        {/* ⚠️ 冲突框整块删除（dot #4653 / #4709）：冲突直接弹窗，画布不再画框。 */}

        {/* 连线：按真实父提交关系，贝塞尔 */}
        {block.commits.map((c) => {
          const p2 = at(c.sha);
          if (!p2) return null;
          return c.parents.map((parent) => {
            const p1 = at(parent);
            if (!p1) return null;
            const activeRow = block.branchLaneY[block.branch];
            const active = p1.y === activeRow && p2.y === activeRow;
            const related = (isHoverRepo && (hoveredSha === c.sha || hoveredSha === parent))
              || selectedSha === c.sha || selectedSha === parent;
            return (
              <path
                key={`${parent}->${c.sha}`}
                d={commitEdgePath(p1, p2)}
                className="git-commit-edge"
                data-edge-style="solid"
                data-active={active}
                data-related={related}
                data-merge={parent !== c.parents[0]}
              />
            );
          });
        })}

        {block.commits.map((commit) => {
          const tags = commit.tags;
          const pos = tags?.length ? block.pos.get(commit.sha) : undefined;
          if (!tags?.length || !pos) return null;
          const first = Array.from(tags[0]);
          const dense = block.spacing * zoom < 38;
          const condensed = dense && selectedSha !== commit.sha && hoveredCommit !== commit.sha;
          // 展开显示时至少保留 8 字符（如 v0.5.0 完整可读，不再被截成 v0…）
          const limit = Math.max(8, Math.min(18, Math.floor((block.spacing * zoom - 10) / 6.5)));
          const label = first.length > limit ? first.slice(0, limit - 1).join('') + '…' : tags[0];
          const text = tags.length > 1 ? `${label} +${tags.length - 1}` : label;
          // A neighboring branch chip can cover a dense tag. Lift expanded tags above that row.
          const lift = dense && !condensed && !tipsBySha.has(commit.sha) ? 22 : 0;
          const width = Math.max(38, Array.from(text).reduce((sum, char) => sum + (char.codePointAt(0)! > 255 ? 10 : 6.4), 16));
          return (
            <g key={commit.sha} className="git-version-tag" data-action={!!onOpenTag}
              onMouseDown={(event) => { if (onOpenTag && event.button === 0) event.stopPropagation(); }}
              onClick={(event) => {
                if (!onOpenTag) return;
                event.stopPropagation();
                onOpenTag(tags[0]);
              }}
              transform={`translate(${pos.x} ${pos.y - NODE_R - (6 + lift) / zoom}) scale(${1 / zoom})`}>
              {condensed ? <rect x={-4} y={-6} width={8} height={3.5} rx={1.75} className="git-version-tag-marker" />
                : <><rect x={-width / 2} y={-19} width={width} height={18} rx={9} />
                    <text x={0} y={-6.5} textAnchor="middle">{text}</text></>}

            </g>
          );
        })}

        {/* 空仓起点：无提交且无改动时的半透明占位 */}
        {showEmptyRoot && (
          <g
            data-empty-root={block.path}
            style={{ cursor: 'default' }}
            onMouseEnter={(e) => onHover({ repo: block.path, sha: '__empty_root__', cx: e.clientX, cy: e.clientY })}
            onMouseMove={(e) => onHover({ repo: block.path, sha: '__empty_root__', cx: e.clientX, cy: e.clientY })}
            onMouseLeave={() => onHover(null)}
          >
            <circle cx={COL_START_X} cy={LANE_START_Y} r={NODE_R + 0.5} className="git-node-empty-root" />
            {isHoverRepo && hoveredSha === '__empty_root__' && (
              <text
                x={COL_START_X}
                y={LANE_START_Y + 18}
                textAnchor="middle"
                fontSize={11}
                fontFamily="var(--font-mono, monospace)"
                fill="var(--text-secondary)"
                style={{ pointerEvents: 'none' }}
              >
                空仓起点
              </text>
            )}
          </g>
        )}

        {/* 节点 */}
        {block.commits.map((c) => {
          const p = at(c.sha);
          if (!p) return null;
          const isSelected = selectedSha === c.sha;
          const isHovered = isHoverRepo && hoveredSha === c.sha;
          const isDiverged = divergedTips.has(c.sha);
          const isConflict = conflictSet.has(c.sha);
          const syncState = resolveNodeSyncState(c.state, block.hasRemoteRefs, isDiverged);
          const color = syncStateColor(syncState);
          const isCurrent = currentBranch?.head === c.sha;
          const isDrop = dropSha === c.sha;
          const hitRadius = commitHitRadius(hitLimits.get(c.sha) ?? Infinity, zoom);
          const cx = p.x;
          const cy = p.y;
          const localBranchesHere = tipsBySha.get(c.sha) ?? [];
          const screenY = screenTop + cy * zoom;
          const caption = screenY > 96 && screenY + 32 < screenBottom ? captions?.get(c.sha) : undefined;
          const tagged = Boolean(c.tags?.length);
          const coreRadius = Math.min(hitRadius, NODE_R + (isCurrent ? 1.5 : tagged ? 1 : 0.5));
          const showHalo = lod !== 'overview' && (isCurrent || tagged) &&
            !isConflict && !isDiverged && !isSelected && !isHovered && !isDrop;

          return (
            <g
              key={c.sha}
              data-node-sha={c.sha}
              data-node-repo={block.path}
              className="git-commit-node"
              role="button"
              tabIndex={c.sha === tabStopSha && !lockedOut ? 0 : -1}
              onFocus={() => setKeyboardSha(c.sha)}
              aria-label={c.short + ' ' + c.subject}
              aria-pressed={isSelected}
              onKeyDown={(event) => {
                if (event.key === 'ContextMenu' || (event.shiftKey && event.key === 'F10')) {
                  event.preventDefault();
                  const rect = event.currentTarget.getBoundingClientRect();
                  onNodeMenu?.(block.path, c.sha, rect.right, rect.bottom, event.currentTarget);
                  return;
                }
                const direction = event.key === 'ArrowLeft' ? [-1, 0] : event.key === 'ArrowRight' ? [1, 0]
                  : event.key === 'ArrowUp' ? [0, -1] : event.key === 'ArrowDown' ? [0, 1] : null;
                if (direction) {
                  event.preventDefault();
                  let nearest = '';
                  let distance = Infinity;
                  for (const [sha, point] of block.pos) {
                    const dx = point.x - cx;
                    const dy = point.y - cy;
                    const forward = dx * direction[0] + dy * direction[1];
                    if (forward <= 0) continue;
                    const lateral = Math.abs(dx * direction[1] + dy * direction[0]);
                    const score = forward + lateral * 3;
                    if (score < distance) {
                      distance = score;
                      nearest = sha;
                    }
                  }
                  if (nearest) event.currentTarget.ownerSVGElement
                    ?.querySelector<SVGElement>(`[data-node-sha="${CSS.escape(nearest)}"]`)?.focus();
                  return;
                }
                if (event.key !== 'Enter' && event.key !== ' ') return;
                event.preventDefault();
                if (event.shiftKey && onShiftSelect) onShiftSelect(block.path, c.sha);
                else if (event.key === 'Enter') {
                  onSelect(block.path, c.sha);
                  onOpenCommit(block.path, c.sha);
                }
                else onSelect(block.path, c.sha);
              }}
              onMouseEnter={(e) => onHover({ repo: block.path, sha: c.sha, cx: e.clientX, cy: e.clientY })}
              onMouseMove={(e) => onHover({ repo: block.path, sha: c.sha, cx: e.clientX, cy: e.clientY })}
              onMouseLeave={() => onHover(null)}
              onClick={(e) => {
                e.stopPropagation();
                // Shift+点：进入「对比 / 合并」的第二个节点（#4751）
                if (e.shiftKey && onShiftSelect) {
                  onShiftSelect(block.path, c.sha);
                  return;
                }
                onSelect(block.path, c.sha);
                if (e.detail <= 1) onOpenCommit(block.path, c.sha, true);
              }}
              onDoubleClick={(e) => {
                e.stopPropagation();
                onOpenCommit(block.path, c.sha);
              }}
              onMouseDown={(e) => onStartDrag(e, block.path, c.sha)}
              onContextMenu={(e) => {
                e.preventDefault();
                e.stopPropagation();
                onNodeMenu?.(block.path, c.sha, e.clientX, e.clientY, e.currentTarget);
              }}
            >
              {showHalo && (
                <circle className="git-tip-halo" cx={cx} cy={cy} r={Math.min(hitRadius, coreRadius + 2.5)}
                  stroke={tagged ? 'var(--accent-amber)' : 'var(--accent-blue)'} />
              )}
              <circle cx={cx} cy={cy} r={hitRadius} fill="transparent" />
              {isDiverged && !isConflict && (
                <circle className="git-node-diverged-ring" cx={cx} cy={cy} r={NODE_R + 3.2} />
              )}
              {isConflict && (
                <circle className="git-node-conflict-ring" cx={cx} cy={cy} r={NODE_R + 3.8} />
              )}
              <circle
                className="git-commit-ring"
                data-visible={isSelected || isHovered || isDrop}
                data-drop={isDrop}
                cx={cx} cy={cy}
                r={NODE_R + 4.5}
              />
              <circle
                className="git-commit-core"
                cx={cx} cy={cy}
                r={coreRadius}
                fill={color}
                data-current={isCurrent}
                data-source={dragSourceSha === c.sha}
                data-sync={syncState}
              />

              {/* LOD 分级标注：normal 显示分支胶囊与近期摘要，detail 额外显示作者与时间，overview 仅留点与块头 */}
              {lod !== 'overview' && screenY > (tagged ? 102 : 86) && screenY < screenBottom && localBranchesHere.length > 0 && (
                <g
                  transform={`translate(${cx} ${cy - NODE_R - (tagged ? 26 : 10) / zoom}) scale(${1 / zoom})`}
                  style={{ pointerEvents: 'none' }}
                >
                  {(() => {
                    const branchLabel = localBranchesHere.length > 1
                      ? `${localBranchesHere[0].name} +${localBranchesHere.length - 1}`
                      : localBranchesHere[0].name;
                    const clipped = branchLabel.length > 16 ? `${branchLabel.slice(0, 15)}…` : branchLabel;
                    const w = branchWidths.get(c.sha) ?? 32;
                    const isHeadBranch = localBranchesHere.some((b) => b.name === block.branch);
                    return (
                      <>
                        <rect
                          x={-w / 2}
                          y={-18}
                          width={w}
                          height={18}
                          rx={9}
                          fill={isHeadBranch ? 'var(--accent-blue-soft, rgba(59,130,246,0.18))' : 'var(--surface-chip, rgba(128,128,128,0.14))'}
                          stroke={isHeadBranch ? 'var(--accent-blue)' : 'var(--border-glass)'}
                          strokeWidth={1}
                        />
                        <text
                          x={0}
                          y={-5.5}
                          textAnchor="middle"
                          fontSize={10.5}
                          fontWeight={isHeadBranch ? 600 : 500}
                          fontFamily="var(--font-mono, monospace)"
                          fill={isHeadBranch ? 'var(--accent-blue)' : 'var(--text-primary)'}
                        >
                          {clipped}
                        </text>
                      </>
                    );
                  })()}
                </g>
              )}

              {caption && (
                <g
                  transform={`translate(${cx + caption.offset / zoom} ${cy + coreRadius + 18 / zoom}) scale(${1 / zoom})`}
                  style={{ pointerEvents: 'none' }}
                >
                  <text
                    x={0}
                    y={0}
                    textAnchor={caption.end ? 'end' : 'middle'}
                    fontSize={12.5}
                    fontWeight={isCurrent || isSelected ? 600 : 500}
                    fill="var(--text-primary)"
                  >
                    {caption.subject}
                  </text>
                  {caption.meta && screenY + 48 < screenBottom && (
                    <text
                      x={0}
                      y={16}
                      textAnchor={caption.end ? 'end' : 'middle'}
                      fontSize={11}
                      fill="var(--text-secondary)"
                    >
                      {caption.meta}
                    </text>
                  )}
                </g>
              )}
            </g>
          );
        })}

        {/* 空分支：从来源节点正下方占位，与实线共享完全一致的几何路径，仅以虚线区分 */}
        {emptyGhosts.map((g) => {
          const hoverKey = `__empty__:${g.branch.name}`;
          const hovered = isHoverRepo && hoveredSha === hoverKey;
          const isActiveGhost = g.branch.name === block.branch;
          const canSwitchGhost = !remoteOnly && !isActiveGhost && !!onCheckoutEmptyBranch;
          return (
            <g
              key={`empty-${g.branch.ref}`}
              data-empty-branch={g.branch.name}
              className="git-commit-node"
              role={canSwitchGhost ? 'button' : undefined}
              tabIndex={canSwitchGhost && !lockedOut ? 0 : undefined}
              aria-label={canSwitchGhost ? `切换到新分支 ${g.branch.name}` : `当前空分支 ${g.branch.name}`}
              style={{ cursor: canSwitchGhost ? 'pointer' : 'default' }}
              onMouseEnter={(e) => onHover({ repo: block.path, sha: hoverKey, cx: e.clientX, cy: e.clientY })}
              onMouseMove={(e) => onHover({ repo: block.path, sha: hoverKey, cx: e.clientX, cy: e.clientY })}
              onMouseLeave={() => onHover(null)}
              onKeyDown={(e) => {
                if (!canSwitchGhost || (e.key !== 'Enter' && e.key !== ' ')) return;
                e.preventDefault();
                onCheckoutEmptyBranch?.(g.branch.name);
              }}
              onClick={(e) => {
                if (!canSwitchGhost) return;
                e.stopPropagation();
                onCheckoutEmptyBranch?.(g.branch.name);
              }}
            >
              <path
                d={commitEdgePath({ x: g.fromX, y: g.fromY }, g)}
                className="git-commit-edge"
                data-edge-style="dashed"
                data-active={isActiveGhost}
                style={{ stroke: isActiveGhost ? undefined : workingNodeColor }}
              />
              <circle
                cx={g.x}
                cy={g.y}
                r={Math.max(NODE_R + 4, Math.min(block.spacing / 2 - 1, 10 / zoom))}
                fill="transparent"
              />
              <circle
                cx={g.x}
                cy={g.y}
                r={NODE_R}
                className="git-node-virtual"
                style={{ fill: workingNodeColor, stroke: workingNodeColor }}
              />
              {hovered && (
                <text
                  x={g.x}
                  y={g.y + 18}
                  textAnchor="middle"
                  fontSize={11}
                  fontFamily="var(--font-mono, monospace)"
                  fill={workingNodeColor}
                  style={{ pointerEvents: 'none' }}
                >
                  {canSwitchGhost ? `${g.branch.name}（点击切换）` : `${g.branch.name}（尚无提交）`}
                </text>
              )}
            </g>
          );
        })}

        {/* 未提交：半透半实（实线外环 + 半透填充 + 实心内核），与虚线共享统一几何 */}
        {uncommittedPos && (
          <g
            data-uncommitted-repo={block.path}
            className='git-commit-node'
            role='button'
            tabIndex={lockedOut ? -1 : 0}
            aria-label='查看未提交改动'
            onMouseEnter={(e) => onHover({ repo: block.path, sha: '__uncommitted__', cx: e.clientX, cy: e.clientY })}
            onMouseMove={(e) => onHover({ repo: block.path, sha: '__uncommitted__', cx: e.clientX, cy: e.clientY })}
            onMouseLeave={() => onHover(null)}
            onKeyDown={(e) => {
              if (e.key !== 'Enter' && e.key !== ' ') return;
              e.preventDefault();
              onOpenUncommitted(block.path);
            }}
            onClick={(e) => {
              e.stopPropagation();
              onOpenUncommitted(block.path, 'commit');
            }}
            onContextMenu={(e) => {
              if (!onWorkingMenu || lockedOut) return;
              e.preventDefault();
              e.stopPropagation();
              onWorkingMenu(block.path, 'uncommitted', e.clientX, e.clientY);
            }}
          >
            {currentTip && (
              <path
                className="git-commit-edge"
                data-edge-style="dashed"
                data-active="true"
                d={commitEdgePath(currentTip, uncommittedPos)}
              />
            )}
            <circle cx={uncommittedPos.x} cy={uncommittedPos.y}
              r={Math.max(NODE_R + 3, Math.min(block.spacing / 2 - 1, 10 / zoom))} fill="transparent" />
            <circle
              cx={uncommittedPos.x}
              cy={uncommittedPos.y}
              r={NODE_R + 0.4}
              className="git-node-uncommitted-outer"
              style={{ fill: workingNodeColor, stroke: workingNodeColor }}
            />
            <circle
              cx={uncommittedPos.x}
              cy={uncommittedPos.y}
              r={2.3}
              className="git-node-uncommitted-inner"
              style={{ fill: workingNodeColor }}
            />
            {isHoverRepo && hoveredSha === '__uncommitted__' && (
              <text
                x={uncommittedPos.x}
                y={uncommittedPos.y + 18}
                textAnchor="middle"
                fontSize={11}
                fontFamily="var(--font-mono, monospace)"
                fill={workingNodeColor}
                style={{ pointerEvents: 'none' }}
              >
                {block.dirtyCount > 0 ? `未提交 · ${block.dirtyCount}` : '未提交'}
              </text>
            )}
          </g>
        )}

        {/* 临时搁置：原位变灰占位，点击或右键可恢复未提交样式 */}
        {stashedPos && stashedEntry && (
          <g
            data-stashed-repo={block.path}
            className="git-commit-node"
            role="button"
            tabIndex={lockedOut ? -1 : 0}
            aria-label="恢复临时搁置的改动"
            onMouseEnter={(e) => onHover({ repo: block.path, sha: '__stashed__', cx: e.clientX, cy: e.clientY })}
            onMouseMove={(e) => onHover({ repo: block.path, sha: '__stashed__', cx: e.clientX, cy: e.clientY })}
            onMouseLeave={() => onHover(null)}
            onKeyDown={(e) => {
              if (e.key !== 'Enter' && e.key !== ' ') return;
              e.preventDefault();
              onStashPop?.(block.path, stashedEntry.ref);
            }}
            onClick={(e) => {
              e.stopPropagation();
              onStashPop?.(block.path, stashedEntry.ref);
            }}
            onContextMenu={(e) => {
              if (!onWorkingMenu || lockedOut) return;
              e.preventDefault();
              e.stopPropagation();
              onWorkingMenu(block.path, 'stashed', e.clientX, e.clientY, stashedEntry.ref);
            }}
          >
            {currentTip && (
              <path
                className="git-commit-edge"
                data-edge-style="dashed"
                d={commitEdgePath(currentTip, stashedPos)}
              />
            )}
            <circle cx={stashedPos.x} cy={stashedPos.y}
              r={Math.max(NODE_R + 3, Math.min(block.spacing / 2 - 1, 10 / zoom))} fill="transparent" />
            <circle
              cx={stashedPos.x}
              cy={stashedPos.y}
              r={NODE_R + 0.2}
              className="git-node-stashed"
            />
            {isHoverRepo && hoveredSha === '__stashed__' && (
              <text
                x={stashedPos.x}
                y={stashedPos.y + 18}
                textAnchor="middle"
                fontSize={11}
                fontFamily="var(--font-mono, monospace)"
                fill="var(--git-node-stash)"
                style={{ pointerEvents: 'none' }}
              >
                {block.stashCount > 1 ? `已搁置 · ${block.stashCount}（点此恢复）` : '已搁置（点此恢复）'}
              </text>
            )}
          </g>
        )}
      </svg>
    </article>
  );
}

// ── 右键节点：切分支菜单（任务二）────────────────────────────────────────

/**
 * 右键节点弹的切分支菜单。
 *
 * ## 为什么是右键菜单
 * 上一轮定案「平时节点就是个干净圆点」（分支名标签整块删了），任何常驻文字或按钮
 * 都会破坏这个观感。右键不占常驻像素，入口仍然落在每个节点上。
 *
 * ## 只列本地分支
 * 后端 `branch_checkout` 先查 `refs/heads/<name>`，拿 `origin/main` 去切会被判「分支不存在」。
 * 所以这里过滤掉 `remote === true` 的引用。
 *
 * 菜单本身只负责「用户选了哪个分支」，checkout 由 GitPage 调 tryCheckout 做
 * （身份认定、dirty-worktree 提示、刷新画布都在那边）。
 */
function BranchMenu({
  block,
  sha,
  x,
  y,
  onClose,
  locked,
  onLock,
  onPick,
  onPush,
  pushEnabled,
  pushDisabledReason,
  onMergeTo,
  onCreateTag,
  onRollback,
}: {
  block: CanvasRepoBlock;
  sha: string;
  x: number;
  y: number;
  onClose: () => void;
  locked: boolean;
  onLock: () => void;
  onPick: (name: string) => void;
  onPush: (branch: string) => void;
  pushEnabled: boolean;
  pushDisabledReason?: string;
  onMergeTo: (branch: string) => void;
  onCreateTag?: () => void;
  onRollback?: () => void;
}) {
  const menuRef = useGitMenuPosition(x, y);
  /** 右键的这个节点若是某条本地分支的末端，就是它 —— 推送 / 合并到都按它来 */
  const tips = block.branches.filter((branch) => !branch.remote && branch.head === sha);
  const nodeBranchName = tips.length === 1 ? tips[0].name : null;

  // 打开后把焦点移进第一个可用项，键盘用户不用先 Tab 一圈。
  useEffect(() => {
    const first = menuRef.current?.querySelector<HTMLButtonElement>('button:not(:disabled)');
    first?.focus();
  }, [menuRef]);

  const locals = useMemo(
    () => block.branches.filter((b) => !b.remote).sort((a, b) => a.name.localeCompare(b.name)),
    [block.branches],
  );

  return (
    <div
      ref={menuRef}
      onKeyDown={navigateGitMenu}
      className="glass-island-strong git-menu uc-menu-pop"
      role="menu"
      aria-label="切分支"
      // ⚠️ 点菜单内部不能触发外层的「点外面就关」
      onPointerDown={(e) => e.stopPropagation()}
      // 菜单上再右键：别让全局 CustomContextMenu 弹「复制」盖住它
      onContextMenu={(e) => {
        e.preventDefault();
        e.stopPropagation();
      }}
      style={{
        position: 'fixed',
        left: x,
        top: y,
        width: 236,
        maxHeight: 'min(360px, calc(100vh - 16px))',
        overflowY: 'auto',
        zIndex: 'var(--z-menu)',
      }}
    >
      <div className="git-menu-header">
        <span>提交节点</span>
        <span className="git-menu-pill mono">{sha.slice(0, 7)}</span>
      </div>

      {!locked && (
        <button type="button" role="menuitem" className="uc-menu-item git-menu-item" onClick={onLock}>
          <span className="git-menu-item-main">
            <Lock size={13} className="git-menu-icon" />
            <span>选择此仓库</span>
          </span>
        </button>
      )}

      {locals.length === 0 && (
        <div style={{ fontSize: 11.5, color: 'var(--text-muted)', padding: '6px 9px' }}>
          这个仓库没有本地分支
        </div>
      )}

      {locals.map((b) => {
        const isCurrent = b.name === block.branch;
        const atThisCommit = b.head === sha;
        const switchDisabled = !locked || isCurrent || block.dirty;
        return (
          <button
            key={b.ref}
            type="button"
            role="menuitem"
            className="uc-menu-item git-menu-item"
            disabled={switchDisabled}
            title={
              block.dirty && !isCurrent
                ? '当前有未提交改动，请先提交或清理后再切换分支'
                : b.name
            }
            onClick={() => onPick(b.name)}
          >
            <span className="git-menu-item-main">
              <GitBranch size={13} className="git-menu-icon" />
              <span
                className="mono"
                style={{ minWidth: 0, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}
              >
                {b.name}
              </span>
            </span>
            {isCurrent ? (
              <span className="git-menu-pill" data-tone="blue">当前</span>
            ) : atThisCommit ? (
              <span className="git-menu-pill">在此提交</span>
            ) : null}
          </button>
        );
      })}

      <div className="hairline" style={{ margin: '3px 0' }} />

      {/*
        推送（#4720：推送在节点右键）。
        ⚠️ 未登录或断网时禁用 —— 远端凭据走 gh，没登录就没有票。
        ⚠️ 这里只负责「用户点了推」，二次确认在 GitPage 里弹（画布不碰后端）。
      */}
      {(() => {
        // ⚠️ 2026-12-10 收口复审（#4749）：推送要按**右键的这个节点**所属的分支来，
        //    不能一律递当前分支 —— 右键一个 feature 末端却推了 main，推的内容和点的不一致。
        const nodeBranch = nodeBranchName;
        const canPushThis = locked && pushEnabled && tips.length > 0;
        return (
          <button
            type="button"
            role="menuitem"
            className="uc-menu-item git-menu-item"
            disabled={!canPushThis || !nodeBranch}
            title={
              !nodeBranch
                ? (tips.length ? '选择要推送的本地分支' : '仅分支末端可推送')
                : canPushThis
                  ? ''
                  : (pushDisabledReason ?? '未登录或断网，不能推送')
            }
            onClick={() => nodeBranchName && onPush(nodeBranchName)}
          >
            <span className="git-menu-item-main">
              <Upload size={13} className="git-menu-icon" />
              <span style={{ overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                {nodeBranchName ? `推送 ${nodeBranchName}` : tips.length ? '推送到远端…' : '推送到远端'}
              </span>
            </span>
          </button>
        );
      })()}

      {tips.length > 1 && locked && pushEnabled && tips.map((branch) => (
        <button key={branch.ref} type="button" role="menuitem" className="uc-menu-item git-menu-item"
          onClick={() => onPush(branch.name)}>
          <span className="git-menu-item-main">
            <Upload size={13} className="git-menu-icon" />
            <span>推送 {branch.name}</span>
          </span>
        </button>
      ))}

      {/*
        合并到…（#4751）：把这个节点所属的分支合到用户输入的提交上。
        与拖到历史节点同一条真链路（落到分支末端就是那条分支，落到历史提交就新建分支）。
      */}
      <button
        type="button"
        role="menuitem"
        className="uc-menu-item git-menu-item"
        disabled={!locked}
        onClick={() => onMergeTo(sha)}
      >
        <span className="git-menu-item-main">
          <GitMerge size={13} className="git-menu-icon" />
          <span>合并到指定提交…</span>
        </span>
      </button>

      {locked && onCreateTag && (
        <button type="button" role="menuitem" className="uc-menu-item git-menu-item" onClick={onCreateTag}>
          <span className="git-menu-item-main">
            <Tag size={13} className="git-menu-icon" />
            <span>添加版本标签…</span>
          </span>
        </button>
      )}

      {onRollback && (
        <button
          type="button"
          role="menuitem"
          className="uc-menu-item git-menu-item"
          data-danger="true"
          disabled={!locked || block.dirty}
          title={block.dirty ? '当前有未提交改动，请先提交、搁置或丢弃后再退回' : '选择「生成新提交」或「恢复当时提交」'}
          onClick={onRollback}
        >
          <span className="git-menu-item-main">
            <RotateCcw size={13} className="git-menu-icon" />
            <span>退回到这次提交…</span>
          </span>
        </button>
      )}

      <div className="hairline" style={{ margin: '3px 0' }} />

      <button
        type="button"
        role="menuitem"
        className="uc-menu-item git-menu-item"
        onClick={onClose}
      >
        <span className="git-menu-item-main">
          <X size={13} className="git-menu-icon" />
          <span>取消</span>
        </span>
      </button>
    </div>
  );
}

/** 未提交 / 临时搁置节点右键菜单 */
function WorkingNodeMenu({
  kind,
  x,
  y,
  onClose,
  onCommit,
  onDiscard,
  onStashPush,
  onStashPop,
}: {
  kind: 'uncommitted' | 'stashed';
  x: number;
  y: number;
  onClose: () => void;
  onCommit: () => void;
  onDiscard: () => void;
  onStashPush?: () => void;
  onStashPop?: () => void;
}) {
  const menuRef = useGitMenuPosition(x, y);

  useEffect(() => {
    const first = menuRef.current?.querySelector<HTMLButtonElement>('button:not(:disabled)');
    first?.focus();
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') onClose();
    };
    const onDown = () => onClose();
    window.addEventListener('keydown', onKey);
    window.addEventListener('pointerdown', onDown);
    return () => {
      window.removeEventListener('keydown', onKey);
      window.removeEventListener('pointerdown', onDown);
    };
  }, [menuRef, onClose]);

  return (
    <div
      ref={menuRef}
      onKeyDown={navigateGitMenu}
      className="glass-island-strong git-menu uc-menu-pop"
      role="menu"
      aria-label={kind === 'uncommitted' ? '未提交改动操作' : '临时搁置操作'}
      onPointerDown={(e) => e.stopPropagation()}
      onContextMenu={(e) => {
        e.preventDefault();
        e.stopPropagation();
      }}
      style={{
        position: 'fixed',
        left: x,
        top: y,
        width: 204,
        zIndex: 'var(--z-menu)',
      }}
    >
      <div className="git-menu-header">
        <span>{kind === 'uncommitted' ? '未提交改动' : '临时搁置'}</span>
      </div>
      {kind === 'uncommitted' ? (
        <>
          <button type="button" role="menuitem" className="uc-menu-item git-menu-item" onClick={onCommit}>
            <span className="git-menu-item-main">
              <CheckCircle2 size={13} className="git-menu-icon" />
              <span>提交改动…</span>
            </span>
          </button>
          {onStashPush && (
            <button type="button" role="menuitem" className="uc-menu-item git-menu-item" onClick={onStashPush}>
              <span className="git-menu-item-main">
                <Archive size={13} className="git-menu-icon" />
                <span>临时搁置改动</span>
              </span>
            </button>
          )}
          <button type="button" role="menuitem" className="uc-menu-item git-menu-item" data-danger="true" onClick={onDiscard}>
            <span className="git-menu-item-main">
              <Trash2 size={13} className="git-menu-icon" />
              <span>丢弃改动…</span>
            </span>
          </button>
        </>
      ) : (
        onStashPop && (
          <button type="button" role="menuitem" className="uc-menu-item git-menu-item" onClick={onStashPop}>
            <span className="git-menu-item-main">
              <ArchiveRestore size={13} className="git-menu-icon" />
              <span>恢复搁置改动</span>
            </span>
          </button>
        )
      )}
      <div className="hairline" style={{ margin: '3px 0' }} />
      <button type="button" role="menuitem" className="uc-menu-item git-menu-item" onClick={onClose}>
        <span className="git-menu-item-main">
          <X size={13} className="git-menu-icon" />
          <span>取消</span>
        </span>
      </button>
    </div>
  );
}

// ── 悬浮署名提示（画布外层用）──────────────────────────────────────────────

/**
 * 节点悬浮提示。
 *
 * 老大定案：**悬浮只看署名** —— `提交：猫猫 · 推送：大肥鱼`；
 * 没有推送记录就只显示 `提交：猫猫`。时间标全（年月日时分秒 + 时区）。
 * 归因缺失（外面直接跑的 git）显示「操作者未知」，不靠 GitHub 署名硬猜。
 */
export function AttributionTooltip({
  commit,
  attribution,
  resolveActorName,
  branches,
  hasRemoteRefs = false,
  incompleteBranches,
  x,
  y,
}: {
  commit: CanvasCommitVM | null;
  attribution?: GitAttributionBySha;
  /** 名字解析（成员卡当前称呼 → 名字快照）。不传就一律用快照 */
  resolveActorName?: (agentId: string | null | undefined, snapshot: string) => string;
  /** 指向这笔提交的本地分支（2026-12-09 补：分叉/领先/落后在这里给） */
  branches?: CanvasBranchVM[];
  hasRemoteRefs?: boolean;
  /** 历史不足、合并状态判不出来的分支名（dot #1288）。给了就在分支名后标出来 */
  incompleteBranches?: string[];
  /** 屏幕坐标（跟鼠标走，不固定在角落） */
  x?: number;
  y?: number;
}) {
  if (!commit) return null;
  const known = attribution?.known ?? false;
  const committed = attribution?.committed ?? null;
  const pushed = attribution?.pushed ?? null;
  const isDiverged = (branches ?? []).some((b) => b.diverged || ((b.ahead ?? 0) > 0 && (b.behind ?? 0) > 0));
  const syncState = resolveNodeSyncState(commit.state, hasRemoteRefs, isDiverged);
  const syncColor = syncStateColor(syncState);
  const syncText = nodeStateLabel(commit.state, hasRemoteRefs, isDiverged);
  // ⚠️ 形状要点（2026-12-10 对齐）：`committedBy` 是**名字字符串**（兼容字段），
  //    结构化署名在 `committed` / `pushed`。原来这里读 `committedBy.agentName`
  //    永远是 undefined —— 署名一直不显示。
  const pick = (actor: typeof committed, fallback?: string): string => {
    const snapshot = actor?.agentName || fallback || '';
    if (!snapshot) return '';
    return resolveActorName ? resolveActorName(actor?.agentId ?? null, snapshot) : snapshot;
  };
  // 没记录时不拿兼容字段兜底（见 GitPanels 同款说明）：完全没记录时由 known 分支说一次
  const committedBy = committed ? pick(committed, attribution?.committedBy) : '';
  const pushedBy = pushed ? pick(pushed, attribution?.pushedBy) : '';

  return (
    <div
      className="glass-island-strong fade-in"
      style={{
        position: 'fixed',
        left: Math.max(8, Math.min((x ?? 0) + 14, window.innerWidth - 292)),
        top: (y ?? 0) > window.innerHeight - 150 ? undefined : (y ?? 0) + 14,
        bottom: (y ?? 0) > window.innerHeight - 150 ? window.innerHeight - (y ?? 0) + 10 : undefined,
        padding: '6px 10px',
        borderRadius: 'var(--radius-control)',
        fontSize: 11.5,
        pointerEvents: 'none',
        maxWidth: 280,
        zIndex: 'var(--z-popover)',
      }}
    >
      <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 8 }}>
        <div style={{ fontWeight: 600, color: 'var(--text-primary)', minWidth: 0, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
          {commit.subject || commit.short}
        </div>
        <span
          className="mono"
          style={{
            flexShrink: 0,
            display: 'inline-flex',
            alignItems: 'center',
            gap: 4,
            fontSize: 10.5,
            color: syncColor,
          }}
        >
          <span style={{ width: 6, height: 6, borderRadius: '50%', background: syncColor, display: 'inline-block' }} />
          {syncText}
        </span>
      </div>
      <div className="mono" style={{ color: 'var(--text-secondary)', marginTop: 3 }}>
        {commit.author || '未知作者'} · {commit.short} · {formatFullTime(commit.date)}
      </div>
      {known && (committedBy || pushedBy) && (
        <div style={{ fontSize: 11, color: 'var(--text-muted)', marginTop: 2 }}>
          UC 署名：{[committedBy && `提交 ${committedBy}`, pushedBy && `推送 ${pushedBy}`].filter(Boolean).join(' · ')}
        </div>
      )}
      {pushed?.at && (
        <div className="mono" style={{ color: 'var(--text-secondary)', marginTop: 1 }}>
          推送 {formatFullTime(pushed.at)}
        </div>
      )}
      {/* 分支名 + 第四态：两边各有对方没有的新提交才叫「已分叉」，只是多走几步是领先/落后 */}
      {branches && branches.length > 0 && (
        <div className="mono" style={{ color: 'var(--text-secondary)', marginTop: 3 }}>
          {branches.map((b, i) => {
            const suffix = branchStateSuffix(b);
            // 历史不足 ⇒ 合并状态判不出来（dot #1288），不能当未合并，标出来。
            // ⚠️ head 不在提交集里的分支（比 limit 还新）悬浮不到任何节点，
            //    那种只在块头的「合并状态未判定」标记里给名字。
            const unknown = incompleteBranches?.includes(b.name) ?? false;
            return (
              <span key={b.ref}>
                {i > 0 && ' · '}
                <span style={{ color: suffix === '已分叉' || unknown ? 'var(--accent-amber)' : 'var(--accent-blue)' }}>
                  {b.name}
                </span>
                {suffix && `（${suffix}）`}
                {unknown && '（合并状态未判定）'}
              </span>
            );
          })}
        </div>
      )}
    </div>
  );
}

// ── 可开关图例侧栏 ─────────────────────────────────────────────────────────

function GitLegendPresence({ open, docked, onClose }: { open: boolean; docked: boolean; onClose: () => void }) {
  const { present, closing } = usePresence(open, 145);
  if (!present) return null;
  return <GitLegendPanel docked={docked} closing={closing} onClose={onClose} />;
}

function GitLegendPanel({ docked, closing, onClose }: { docked: boolean; closing?: boolean; onClose: () => void }) {
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        e.preventDefault();
        onClose();
      }
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [onClose]);

  return (
    <aside
      id="git-canvas-legend"
      className="glass-island-strong git-legend-panel uc-menu-pop"
      data-docked={docked}
      data-closing={closing || undefined}
      aria-label="画布节点与连线图例"
      onMouseDown={(e) => e.stopPropagation()}
      onContextMenu={(e) => {
        e.preventDefault();
        e.stopPropagation();
      }}
    >
      <div className="git-legend-header">
        <span style={{ fontSize: 12.5, fontWeight: 600, color: 'var(--text-primary)' }}>画布图例</span>
        <button
          type="button"
          className="ghost-btn"
          style={{ padding: '2px 7px', fontSize: 11 }}
          onClick={onClose}
        >
          收起
        </button>
      </div>

      <div className="hairline" style={{ flexShrink: 0 }} />

      <div className="git-legend-body">
        <div className="git-legend-section">
          <div className="git-legend-title">节点形态（提交与工作状态）</div>
          <div className="git-legend-row">
            <svg className="git-legend-swatch" viewBox="0 0 28 16" aria-hidden="true">
              <circle cx={7} cy={8} r={6} className="git-tip-halo" stroke="var(--accent-blue)" />
              <circle cx={21} cy={8} r={6} className="git-tip-halo" stroke="var(--accent-amber)" />
            </svg>
            <span>蓝圈为当前提交，金圈表示带标签</span>
          </div>
          {NODE_KIND_LEGEND.map((item) => (
            <div key={item.kind} className="git-legend-row">
              <svg className="git-legend-swatch" viewBox="0 0 28 16" aria-hidden="true">
                {item.kind === 'committed' && (
                  <circle cx={14} cy={8} r={5.2} className="git-commit-core" fill="var(--git-sync-synced)" />
                )}
                {item.kind === 'uncommitted' && (
                  <>
                    <circle
                      cx={14}
                      cy={8}
                      r={5.4}
                      className="git-node-uncommitted-outer"
                      style={{ fill: 'var(--git-sync-local)', stroke: 'var(--git-sync-local)' }}
                    />
                    <circle cx={14} cy={8} r={2.2} className="git-node-uncommitted-inner" style={{ fill: 'var(--git-sync-local)' }} />
                  </>
                )}
                {item.kind === 'virtual-branch' && (
                  <circle
                    cx={14}
                    cy={8}
                    r={5.2}
                    className="git-node-virtual"
                    style={{ fill: 'var(--git-sync-local)', stroke: 'var(--git-sync-local)' }}
                  />
                )}
                {item.kind === 'empty-root' && (
                  <circle cx={14} cy={8} r={5.2} className="git-node-empty-root" />
                )}
                {item.kind === 'stashed' && (
                  <circle cx={14} cy={8} r={5.2} className="git-node-stashed" />
                )}
                {item.kind === 'conflict' && (
                  <>
                    <circle cx={14} cy={8} r={7.2} className="git-node-conflict-ring" />
                    <circle cx={14} cy={8} r={4.4} fill="var(--git-sync-diverged)" fillOpacity={0.75} />
                  </>
                )}
              </svg>
              <div style={{ minWidth: 0 }}>
                <div className="git-legend-label">{item.label}</div>
                <div className="git-legend-desc">{item.desc}</div>
              </div>
            </div>
          ))}
        </div>

        <div className="hairline" />

        <div className="git-legend-section">
          <div className="git-legend-title">节点颜色（本地 / 远端同步）</div>
          {SYNC_STATE_LEGEND.map((item) => (
            <div key={item.state} className="git-legend-row">
              <svg className="git-legend-swatch" viewBox="0 0 28 16" aria-hidden="true">
                {item.state === 'diverged' && (
                  <circle cx={14} cy={8} r={7.2} className="git-node-diverged-ring" />
                )}
                <circle cx={14} cy={8} r={5} fill={item.colorVar} />
              </svg>
              <div style={{ minWidth: 0 }}>
                <div className="git-legend-label">{item.label}</div>
                <div className="git-legend-desc">{item.desc}</div>
              </div>
            </div>
          ))}
        </div>

        <div className="hairline" />

        <div className="git-legend-section">
          <div className="git-legend-title">连线样式（同几何、实虚分态）</div>
          {EDGE_LEGEND.map((item) => (
            <div key={item.id} className="git-legend-row">
              <svg className="git-legend-swatch" viewBox="0 0 28 16" aria-hidden="true">
                <path
                  d="M 2 11 C 10 11, 16 5, 26 5"
                  className="git-commit-edge"
                  data-edge-style={item.style}
                  data-active={item.active ? 'true' : 'false'}
                  style={item.style === 'preview' ? { stroke: 'var(--git-sync-local)' } : undefined}
                />
              </svg>
              <div style={{ minWidth: 0 }}>
                <div className="git-legend-label">{item.label}</div>
                <div className="git-legend-desc">{item.desc}</div>
              </div>
            </div>
          ))}
        </div>
      </div>
    </aside>
  );
}
