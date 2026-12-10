import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  BLOCK_HEADER_H,
  DRAG_BRANCH_THRESHOLD,
  NODE_R,
  branchStateSuffix,
  formatFullTime,
  nodeStateColor,
  nodeStateLabel,
  uncommittedNodePosition,
  type CanvasRepoBlock,
} from './gitCanvasLayout';
import { advanceSpring, type SpringMotion } from './graphPhysics';
import { buttonScale, centerOn, fitRect, isRectVisible, zoomAt } from './gitCanvasCamera';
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
  blocks: CanvasRepoBlock[];
  /** 归因：谁提交的、谁推送的（悬浮提示用） */
  attributionBySha: Record<string, GitAttributionBySha>;
  selectedSha: string | null;
  onSelect: (repo: string, sha: string) => void;
  onOpenCommit: (repo: string, sha: string) => void;
  onOpenUncommitted: (repo: string) => void;
  onDragStart: (d: DragState) => void;
  onDragMove: (d: DragState) => void;
  onDragEnd: () => void;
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
   *
   * `anchorX` 是右键位置的世界 x —— 定案第 1 节「从右键位置向右展开」，
   * 新块从那儿往右摆（不压已有块）。
   */
  onAddRepo: (path: string, anchorX: number) => void;
  /** 空白处右键「新建 Git 仓库」：外层拿路径去 init 并登记（画布不碰后端） */
  onCreateRepo: (path: string, anchorX: number) => void;
  /** 空白处右键「扫描本地仓库」：外层拿起点目录去扫 */
  onScanRoot: (root: string, anchorX: number) => void;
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
export function GitCanvas({
  blocks,
  attributionBySha,
  selectedSha,
  onSelect,
  onOpenCommit,
  onOpenUncommitted,
  onDragStart,
  onDragMove,
  onDragEnd,
  onCheckoutBranch,
  onPushBranch,
  pushEnabled,
  pushDisabledReason,
  onOpenRemote,
  onMergeTo,
  onShiftSelect,
  resolveActorName,
  onAddRepo,
  onCreateRepo,
  onScanRoot,
  lockedRepo,
  onLockRepo,
  onNotify,
}: GitCanvasProps) {
  const wrapRef = useRef<HTMLDivElement | null>(null);
  // ⚠️ 初始缩放取 0.62：24 列的块宽约 2200px，1396 宽的窗口要缩到能看全
  const [view, setView] = useState({ zoom: 0.62, x: 16, y: 96 });
  const [hover, setHover] = useState<{ repo: string; sha: string; cx: number; cy: number } | null>(null);
  // 右键节点弹的切分支菜单（任务二）。null = 没开。
  const [branchMenu, setBranchMenu] = useState<{ repo: string; sha: string; x: number; y: number } | null>(null);
  const panRef = useRef<{ sx: number; sy: number; vx: number; vy: number } | null>(null);
  const dragRef = useRef<DragState | null>(null);

  // ── 整仓平移（定案第 1 节）──────────────────────────────────────────────
  //
  // 「长按拖动则整仓平移，节点、连线和标签相对位置不变，松手保留新位置，不改 Git」。
  // 所以偏移量存在画布这一层（世界坐标），渲染时加到 block.x / block.y 上，
  // 块内部的东西一律不动 —— 相对位置天然不变。
  /** 仓库路径 → 用户拖出来的偏移（世界坐标）。没拖过的不在里面。 */
  const [repoOffset, setRepoOffset] = useState<Record<string, { x: number; y: number }>>({});
  /** 正在长按拖动的仓库。null = 没在拖。 */
  const repoDragRef = useRef<{ path: string; sx: number; sy: number; ox: number; oy: number; active: boolean } | null>(null);
  /** 长按计时器：按住够久才算「长按拖动」，否则算单击（展开简要信息）。 */
  const longPressRef = useRef<number | null>(null);
  /** 单击仓库名展开的简要信息（定案第 1 节「单击展开简要信息，详情在侧栏」）。 */
  const [infoRepo, setInfoRepo] = useState<string | null>(null);

  // ── 聚焦 / 锁定（定案第 1 节）──────────────────────────────────────────
  /** 聚焦的仓库：镜头居中 + 缩放到刚好看全，其他仓库变灰。null = 没聚焦。 */
  const [focusRepo, setFocusRepo] = useState<string | null>(null);
  /** 聚焦后鼠标旁浮出的两个按钮的位置（屏幕坐标）。null = 不显示。 */
  const [focusBtns, setFocusBtns] = useState<{ x: number; y: number } | null>(null);
  /** 空白处右键菜单。wx/wy 是右键位置的世界坐标（「从右键位置向右展开」要用）。 */
  const [blankMenu, setBlankMenu] = useState<{ x: number; y: number; wx: number; wy: number } | null>(null);

  // ── 拖拽手感（老大 2026-12-09 定案）────────────────────────────────────
  //
  // 阶段一「跟手」：按住节点在一定范围内拖，原节点跟着鼠标走；松手弹回去，弹弹弹。
  // 阶段二「拉出分支」：拖过阈值，原节点弹回去（同样是物理模拟），鼠标底下出一个虚节点
  //   跟着鼠标；松手才弹「确定新建分支」。
  //
  // 弹簧直接复用向量图谱那套 `advanceSpring`（frequency 25 / damping 0.69，跟它松手一样）。
  /** 被拖节点的**视觉**位置（画布世界坐标）。逻辑位置永远不动，动的只是画面。 */
  const [dragVis, setDragVis] = useState<{ repo: string; sha: string; x: number; y: number } | null>(null);
  /** 阶段二的虚节点：跟着鼠标（画布世界坐标），记着它是从哪个节点拉出来的 */
  const [ghost, setGhost] = useState<{ x: number; y: number; fromRepo: string; fromSha: string } | null>(null);
  const springRef = useRef<{
    repo: string;
    sha: string;
    home: { x: number; y: number };
    motion: SpringMotion;
    last: number;
  } | null>(null);
  const [springOn, setSpringOn] = useState(false);
  /** 阶段：跟手 / 已经拉出虚节点 */
  const phaseRef = useRef<'idle' | 'follow' | 'ghost'>('idle');
  /** 抓的时候节点中心跟鼠标的偏移（不让节点在按下的瞬间跳一下） */
  const grabOffsetRef = useRef<{ x: number; y: number }>({ x: 0, y: 0 });
  /** 鼠标速度（松手时带给弹簧，才有「甩出去再弹回来」的手感） */
  const pointerMotionRef = useRef<{ x: number; y: number; vx: number; vy: number; time: number }>({
    x: 0,
    y: 0,
    vx: 0,
    vy: 0,
    time: 0,
  });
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
    const svg = wrap?.querySelector<SVGSVGElement>(`[data-block-path="${CSS.escape(repo)}"] svg`);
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

  /** 从当前位置弹回家。已经在家里就什么都不做（顺手把视觉位置清掉，别让它一直挂着）。 */
  const startRebound = useCallback((repo: string, sha: string, vx: number, vy: number) => {
    const home = homeOf(repo, sha);
    const cur = dragVisRef.current;
    if (!home || !cur) return;
    if (Math.abs(cur.x - home.x) < 0.01 && Math.abs(cur.y - home.y) < 0.01 && vx === 0 && vy === 0) {
      setDragVis(null);
      return;
    }
    springRef.current = {
      repo,
      sha,
      home,
      motion: { x: cur.x, y: cur.y, vx, vy },
      last: performance.now(),
    };
    setSpringOn(true);
  }, [homeOf]);

  const dragVisRef = useRef(dragVis);
  dragVisRef.current = dragVis;

  // 弹簧动画：只在真有节点在弹的时候跑 rAF
  useEffect(() => {
    if (!springOn) return;
    let raf = 0;
    const tick = () => {
      const s = springRef.current;
      if (!s) {
        setSpringOn(false);
        return;
      }
      const now = performance.now();
      const dt = Math.max(0, (now - s.last) / 1000);
      s.last = now;
      advanceSpring(s.motion, s.home.x, s.home.y, dt, 25, 0.69);
      const stopped =
        Math.hypot(s.motion.x - s.home.x, s.motion.y - s.home.y) < 0.12 &&
        Math.hypot(s.motion.vx, s.motion.vy) < 2;
      if (stopped) {
        springRef.current = null;
        setDragVis(null);
        setSpringOn(false);
        return;
      }
      setDragVis({ repo: s.repo, sha: s.sha, x: s.motion.x, y: s.motion.y });
      raf = requestAnimationFrame(tick);
    };
    raf = requestAnimationFrame(tick);
    return () => cancelAnimationFrame(raf);
  }, [springOn]);

  // ⚠️ 冲突方框与节点抖动已整块删除（dot #4653 / #4709）：
  //    「有冲突直接弹窗」「旧方框抖动废除」。冲突由 GitPage 直接弹 ConflictDrawer
  //    （逐处选 A / 选 B / 自己改），画布上不再画框、不再抖、不再锁节点。

  const applyTransform = useCallback((v: { zoom: number; x: number; y: number }) => {
    setView(v);
  }, []);

  // 切分支菜单：Esc / 点外面关掉（跟全局 CustomContextMenu 一个口径）。
  // ⚠️ 菜单自己 onPointerDown stopPropagation，所以点菜单项不会把菜单关掉。
  useEffect(() => {
    if (!branchMenu) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        e.preventDefault();
        setBranchMenu(null);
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
      const off = repoOffsetRef.current[path] ?? { x: 0, y: 0 };
      return { x: b.x + off.x, y: b.y + off.y, width: b.width, height: b.height };
    },
    [],
  );

  /** 视口尺寸（从 DOM 量，不猜常量）。 */
  const viewportOf = useCallback(() => {
    const rect = wrapRef.current?.getBoundingClientRect();
    return rect ? { width: rect.width, height: rect.height } : { width: 1200, height: 800 };
  }, []);

  /**
   * 「定位」：镜头把某个世界点挪到正中，**缩放不变**（定案第 1 节）。
   * 画布顶上的「定位」键也走这个。
   */
  const locatePoint = useCallback(
    (wx: number, wy: number) => {
      setView((v) => centerOn({ x: wx, y: wy }, v.zoom, viewportOf()));
    },
    [viewportOf],
  );

  /** 定位「当前提交」：把该仓库当前分支末端那颗节点挪到正中。 */
  const locateCurrentCommit = useCallback(
    (path: string) => {
      const b = blocksRef.current.find((x) => x.path === path);
      if (!b) return;
      const cur = b.branches.find((x) => !x.remote && x.name === b.branch);
      const tip = cur ? b.pos.get(cur.head) : undefined;
      const rect = blockRect(path);
      if (!rect) return;
      // 节点坐标是块内坐标；块有 16 内边距 + 块头，SVG 原点不在块左上角，
      // 这里用 graphOrigin 从 DOM 量出来的原点换算，不猜常量。
      const origin = graphOrigin(path);
      if (!tip || !origin) {
        // 认不出末端（detached HEAD 之类）就退回块中心
        locatePoint(rect.x + rect.width / 2, rect.y + rect.height / 2);
        return;
      }
      locatePoint(origin.x + tip.x, origin.y + tip.y);
    },
    [blockRect, graphOrigin, locatePoint],
  );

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
      setView(v);
      setFocusRepo(path);
      setFocusBtns(null);
      if (!isRectVisible(v, rect, vp)) {
        onNotify?.(`这个仓库太宽了，缩到最小也看不全 —— 横向滚或用「定位当前提交」跳过去`);
      }
    },
    [blockRect, onNotify, viewportOf],
  );

  /** 退出聚焦：恢复其他仓库颜色、收起按钮。缩放和位置不动。 */
  const exitFocus = useCallback(() => {
    setFocusRepo(null);
    setFocusBtns(null);
  }, []);

  const repoOffsetRef = useRef(repoOffset);
  repoOffsetRef.current = repoOffset;

  // 拖空白平移
  //
  // ⚠️ 2026-12-10（dot #4653 / #4709）：定案第 1 节写的是「**中键**拖画布」，
  //    所以平移只认中键（button === 1）。左键按在空白处不再平移 ——
  //    左键留给「点空白退出聚焦 / 收菜单」。
  const handleMouseDown = (e: React.MouseEvent) => {
    if (e.button === 1) {
      // 中键默认是浏览器自动滚动，不拦住会跳
      e.preventDefault();
      panRef.current = { sx: e.clientX, sy: e.clientY, vx: view.x, vy: view.y };
      return;
    }
    if (e.button !== 0) return;
    // 左键点空白：收起菜单；没锁定时退出聚焦（定案第 1 节）。
    // ⚠️ 锁定后点空白只收菜单、不退出选择。
    setBlankMenu(null);
    setInfoRepo(null);
    if (focusRepo && !lockedRepo) exitFocus();
  };

  /** 空白处右键：弹「新建 / 添加 / 扫描 / 定位当前提交 / 聚焦仓库」菜单。 */
  const openBlankMenu = (e: React.MouseEvent) => {
    if (e.button !== 2) return;
    e.preventDefault();
    e.stopPropagation();
    const w = toWorld(e.clientX, e.clientY);
    setHover(null);
    setBlankMenu({ x: e.clientX, y: e.clientY, wx: w.x, wy: w.y });
  };

  // ⚠️ 事件监听只装一次：`view` 一变就卸载重装的话，拖拽途中会丢 mousemove/mouseup。
  // 所以最新的 view / 回调都走 ref 读，不进依赖数组。
  const viewRef = useRef(view);
  viewRef.current = view;
  const cbRef = useRef({ onDragStart, onDragMove, onDragEnd, toWorld, startRebound });
  cbRef.current = { onDragStart, onDragMove, onDragEnd, toWorld, startRebound };

  useEffect(() => {
    const onMove = (e: MouseEvent) => {
      // ── 整仓平移（定案第 1 节：长按拖动）──
      // 松手保留新位置，所以直接把偏移写进 repoOffset；块内部相对位置不动。
      const rd = repoDragRef.current;
      if (rd) {
        const moved = Math.hypot(e.clientX - rd.sx, e.clientY - rd.sy);
        // 还没到长按时长、也没挪开：先不动（等长按计时器或超过阈值）
        if (!rd.active && moved < 6) return;
        if (!rd.active) {
          // 挪开了就算拖动（不用等长按计时器），顺手把定时器收掉
          if (longPressRef.current !== null) {
            window.clearTimeout(longPressRef.current);
            longPressRef.current = null;
          }
          rd.active = true;
        }
        const v = viewRef.current;
        const dx = (e.clientX - rd.sx) / v.zoom;
        const dy = (e.clientY - rd.sy) / v.zoom;
        setRepoOffset((prev) => ({ ...prev, [rd.path]: { x: rd.ox + dx, y: rd.oy + dy } }));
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

      const w = cbRef.current.toWorld(e.clientX, e.clientY);
      const now = performance.now();

      // 记鼠标速度（跟 graphPhysics.movePinned 同一套平滑），松手时带给弹簧
      const pm = pointerMotionRef.current;
      const dt = (now - pm.time) / 1000;
      if (dt >= 0.004) {
        const gain = 1 - Math.exp(-dt / 0.022);
        const dx = e.clientX - pm.x;
        const dy = e.clientY - pm.y;
        const scale = Math.min(1 / dt, 1400 / Math.max(1, Math.hypot(dx, dy)));
        pm.vx += (dx * scale - pm.vx) * gain;
        pm.vy += (dy * scale - pm.vy) * gain;
        pm.x = e.clientX;
        pm.y = e.clientY;
        pm.time = now;
      }

      const moved = Math.hypot(e.clientX - d.fromX, e.clientY - d.fromY);

      // ── 阶段一：还在范围内 → 原节点跟着鼠标走 ──
      if (moved <= DRAG_BRANCH_THRESHOLD) {
        if (phaseRef.current === 'follow') {
          setDragVis({
            repo: d.fromRepo,
            sha: d.fromSha,
            x: w.x + grabOffsetRef.current.x,
            y: w.y + grabOffsetRef.current.y,
          });
        }
        return;
      }

      // ── 阶段二：拖过阈值 → 原节点弹回去，鼠标底下出虚节点 ──
      if (phaseRef.current === 'follow') {
        phaseRef.current = 'ghost';
        // 弹回时带上鼠标速度（跟向量图谱松手一样：0.85 的动量）
        const carry = 0.85 * Math.exp(-Math.max(0, now - pm.time) / 32);
        cbRef.current.startRebound(d.fromRepo, d.fromSha, pm.vx * carry, pm.vy * carry);
      }

      // 找鼠标下的节点（merge 目标）
      const el = document.elementFromPoint(e.clientX, e.clientY);
      const nodeEl = el?.closest('[data-node-sha]') as HTMLElement | null;
      const targetSha = nodeEl?.dataset.nodeSha;
      const targetRepo = nodeEl?.dataset.nodeRepo;
      const hit = targetSha && targetSha !== d.fromSha;
      const next: DragState = {
        ...d,
        kind: hit ? 'merge' : 'branch',
        toX: w.x,
        toY: w.y,
        moved: true,
        targetSha: hit ? targetSha : undefined,
        targetRepo: hit ? targetRepo : undefined,
      };
      const first = !d.moved;
      dragRef.current = next;
      setGhost({ x: w.x, y: w.y, fromRepo: d.fromRepo, fromSha: d.fromSha });
      if (first) cbRef.current.onDragStart(next);
      else cbRef.current.onDragMove(next);
    };
    const onUp = () => {
      panRef.current = null;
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
          setInfoRepo((cur) => (cur === rd.path ? null : rd.path));
        }
        return;
      }
      const d = dragRef.current;
      if (!d) return;
      dragRef.current = null;
      if (phaseRef.current === 'follow') {
        // 没拖出去：只是点了一下 / 在范围内晃了晃 → 弹回家，不上报
        phaseRef.current = 'idle';
        const pm = pointerMotionRef.current;
        const carry = 0.85 * Math.exp(-Math.max(0, performance.now() - pm.time) / 32);
        cbRef.current.startRebound(d.fromRepo, d.fromSha, pm.vx * carry, pm.vy * carry);
        return;
      }
      // 阶段二松手：虚节点消失，交给外层弹「确定新建分支」/ 合并确认
      phaseRef.current = 'idle';
      setGhost(null);
      cbRef.current.onDragEnd();
    };
    window.addEventListener('mousemove', onMove);
    window.addEventListener('mouseup', onUp);
    return () => {
      window.removeEventListener('mousemove', onMove);
      window.removeEventListener('mouseup', onUp);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const handleWheel = (e: React.WheelEvent) => {
    e.preventDefault();
    // 滚轮以鼠标指着的位置缩放（定案第 1 节）：锚点下的世界坐标钉住不动。
    // 数学抽在 gitCanvasCamera.zoomAt，有断言（锚点不动 / 顶到上限仍不动）。
    const rect = wrapRef.current?.getBoundingClientRect();
    if (!rect) return;
    const factor = e.deltaY < 0 ? 1.08 : 0.92;
    applyTransform(zoomAt(view, factor, e.clientX - rect.left, e.clientY - rect.top));
  };

  /**
   * 节点 mousedown：按住节点。
   *
   * 老大 2026-12-09 定案的手感：
   *   · 按住 → 阶段一「跟手」：节点跟着鼠标走（记下抓取偏移，按下瞬间不跳）
   *   · 松手 / 拖过阈值 → 节点弹回家（物理模拟，弹弹弹）
   *   · 拖过阈值后鼠标底下出虚节点，松手才弹「确定新建分支」
   */
  const startNodeDrag = (e: React.MouseEvent, repo: string, sha: string) => {
    if (e.button !== 0) return;
    e.stopPropagation();
    const w = toWorld(e.clientX, e.clientY);
    const home = homeOf(repo, sha);
    // 抓取偏移 = 节点中心 - 鼠标。跟着鼠标走时加上它，节点不会在按下的瞬间跳到光标上。
    grabOffsetRef.current = home ? { x: home.x - w.x, y: home.y - w.y } : { x: 0, y: 0 };
    pointerMotionRef.current = { x: e.clientX, y: e.clientY, vx: 0, vy: 0, time: performance.now() };
    phaseRef.current = 'follow';
    // 正在弹回去的节点被重新抓住：停掉弹簧
    springRef.current = null;
    setSpringOn(false);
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
    if (home) setDragVis({ repo, sha, x: home.x, y: home.y });
  };

  /**
   * 右键节点：弹切分支菜单（任务二）。
   *
   * ⚠️ 必须 `stopPropagation` —— 全局 CustomContextMenu 挂在 window 的 contextmenu 上，
   * 不拦住就会在节点上弹出那个「复制」菜单。`preventDefault` 挡住浏览器原生菜单。
   * 同时把 hover 清掉：悬浮署名提示就摆在鼠标旁边，会跟菜单叠在一起。
   */
  const openBranchMenu = (e: React.MouseEvent, repo: string, sha: string) => {
    e.preventDefault();
    e.stopPropagation();
    setHover(null);
    setBranchMenu({ repo, sha, x: e.clientX, y: e.clientY });
  };

  const hoveredSha = hover?.sha ?? null;

  /**
   * 仓库名按钮按下：起长按计时器。
   *
   * 定案第 1 节：「单击展开简要信息，详情在侧栏；长按拖动则整仓平移」。
   * 所以按下先不动，等长按时长到了（或鼠标挪开超过 6px）才进拖动；
   * 没拖就松手 = 单击，展开简要信息。
   */
  const startRepoDrag = (e: React.MouseEvent, path: string) => {
    if (e.button !== 0) return;
    e.stopPropagation();
    const off = repoOffsetRef.current[path] ?? { x: 0, y: 0 };
    repoDragRef.current = { path, sx: e.clientX, sy: e.clientY, ox: off.x, oy: off.y, active: false };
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
      onMouseDown={handleMouseDown}
      onWheel={handleWheel}
      onContextMenu={openBlankMenu}
      onMouseMove={(e) => {
        // 聚焦后鼠标旁浮出「定位当前提交」「选择此仓库」（定案第 1 节）
        if (focusRepo) setFocusBtns({ x: e.clientX, y: e.clientY });
      }}
      style={{
        position: 'absolute',
        inset: 0,
        overflow: 'hidden',
        // ⚠️ 透明底：让全局点阵透出来，不能填色
        background: 'transparent',
        cursor: panRef.current ? 'grabbing' : 'grab',
      }}
    >
      <div
        style={{
          position: 'absolute',
          left: 0,
          top: 0,
          transformOrigin: '0 0',
          transform: `translate(${view.x}px, ${view.y}px) scale(${view.zoom})`,
        }}
      >
        {blocks.map((block) => {
          // 纯远端块（`github://owner/name`）：没有本地副本，本地交互一律屏蔽
          const remote = parseRemotePath(block.path);
          return (
            <RepoBlock
              key={block.path}
              block={block}
              remoteOnly={remote !== null}
              selectedSha={selectedSha}
              hoveredSha={hoveredSha}
              hoverRepo={hover?.repo ?? null}
              // 整仓平移的偏移（世界坐标）。块内部一律不动 ⇒ 相对位置不变。
              offsetX={repoOffset[block.path]?.x ?? 0}
              offsetY={repoOffset[block.path]?.y ?? 0}
              // 聚焦 / 锁定：非当前仓库变灰（定案第 1 节）
              dimmed={!!focusRepo && focusRepo !== block.path}
              lockedOut={!!lockedRepo && lockedRepo !== block.path}
              showInfo={infoRepo === block.path}
              // 仓库名按钮在常用缩放区间内保持屏幕大小（定案第 1 节）
              nameScale={buttonScale(view.zoom)}
              onNameDown={startRepoDrag}
              onFocus={() => focusOn(block.path)}
              // 被拖节点的视觉位置（世界坐标 → 块内 SVG 坐标）。没拖就是 null。
              dragNode={
                dragVis && dragVis.repo === block.path
                  ? (() => {
                      const origin = graphOrigin(block.path);
                      return origin
                        ? { sha: dragVis.sha, x: dragVis.x - origin.x, y: dragVis.y - origin.y }
                        : null;
                    })()
                  : null
              }
              onHover={setHover}
              onShiftSelect={remote ? undefined : onShiftSelect}
              onSelect={remote ? () => {} : onSelect}
              // 远端块点节点 → 打开外部仓库独立画布，不去查本地提交详情
              onOpenCommit={remote ? () => onOpenRemote?.(remote.owner, remote.name) : onOpenCommit}
              onOpenUncommitted={remote ? () => {} : onOpenUncommitted}
              // 远端块不拖拽建分支（那会改本地 Git）
              onStartDrag={remote ? () => {} : startNodeDrag}
              // 远端块不弹切分支 / 推送菜单（没有本地分支可切、可推）
              onContextMenu={
                remote
                  ? (e) => {
                      e.preventDefault();
                      e.stopPropagation();
                    }
                  : openBranchMenu
              }
            />
          );
        })}

        {/* 阶段二：鼠标抓着的虚节点 + 一条虚线连回本来的节点（老大 2026-12-09 定案）。
            ⚠️ 虚线起点用节点的**家**，不用它正在弹回去的当前位置 —— 线不会跟着抖。 */}
        {ghost && (() => {
          const from = homeOf(ghost.fromRepo, ghost.fromSha);
          const midX = from ? (from.x + ghost.x) / 2 : ghost.x;
          return (
            <svg
              style={{ position: 'absolute', left: 0, top: 0, overflow: 'visible', pointerEvents: 'none' }}
              width={1}
              height={1}
            >
              {from && (
                <path
                  d={`M ${from.x} ${from.y} C ${midX} ${from.y}, ${midX} ${ghost.y}, ${ghost.x} ${ghost.y}`}
                  fill="none"
                  stroke="var(--accent-amber)"
                  strokeWidth={1.25}
                  strokeDasharray="4 3"
                />
              )}
              {/* 柔光：跟节点悬停那圈一个做法，只是换成琥珀色 */}
              <circle cx={ghost.x} cy={ghost.y} r={(NODE_R + 2) * 3.4} fill="var(--accent-amber-soft)" opacity={0.5} />
              <circle
                cx={ghost.x}
                cy={ghost.y}
                r={NODE_R + 2}
                fill="var(--accent-amber)"
                fillOpacity={0.28}
                stroke="var(--accent-amber)"
                strokeWidth={1.6}
                strokeDasharray="2.5 2"
              />
            </svg>
          );
        })()}
      </div>

      {/* 悬浮署名提示：跟鼠标走，只在悬浮时出现 */}
      {hover && (() => {
        const block = blocks.find((b) => b.path === hover.repo);
        const commit = block?.commits.find((c) => c.sha === hover.sha);
        if (!commit) return null;
        return (
          <AttributionTooltip
            commit={commit}
            attribution={attributionBySha[commit.sha]}
            // 名字显示：能查到成员卡就用办公室**当前**称呼（改名后新旧记录一起更新），
            // 查不到退回名字快照（成员卡删了也不让旧记录变空）
            resolveActorName={resolveActorName}
            // ⚠️ 2026-12-09 补：分支名标签整块删了之后，「已分叉/领先/落后」（第四态）
            // 没地方显示了 —— 挪进悬浮提示。平时节点仍然只是个干净圆点。
            branches={block ? block.branches.filter((b) => !b.remote && b.head === commit.sha) : []}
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
            onMergeTo={(branch) => {
              setBranchMenu(null);
              onMergeTo?.(block.path, branch);
            }}
          />
        );
      })()}

      {/* 空白处右键菜单（定案第 1 节）。放变换层外面：不跟着缩放。 */}
      {blankMenu && (
        <BlankMenu
          x={blankMenu.x}
          y={blankMenu.y}
          repos={blocks.map((b) => ({ path: b.path, name: b.name }))}
          onClose={() => setBlankMenu(null)}
          onAdd={(path) => {
            setBlankMenu(null);
            onAddRepo(path, blankMenu.wx);
          }}
          onCreate={(path) => {
            setBlankMenu(null);
            onCreateRepo(path, blankMenu.wx);
          }}
          onScan={(root) => {
            setBlankMenu(null);
            onScanRoot(root, blankMenu.wx);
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

      {/*
        聚焦后鼠标旁浮出的两个按钮（定案第 1 节）：
        「定位当前提交」定位所聚焦仓库当前提交；「选择此仓库」锁定它。
        ⚠️ 没锁定时左键点空白退出聚焦 —— 见 handleMouseDown。
      */}
      {focusRepo && focusBtns && !lockedRepo && (
        <div
          style={{
            position: 'fixed',
            left: focusBtns.x + 16,
            top: focusBtns.y + 16,
            display: 'flex',
            gap: 6,
            zIndex: 'var(--z-popover)',
            pointerEvents: 'auto',
          }}
        >
          <button
            type="button"
            className="ghost-btn"
            style={{ fontSize: 11.5, padding: '4px 10px' }}
            onClick={() => locateCurrentCommit(focusRepo)}
          >
            定位当前提交
          </button>
          <button
            type="button"
            className="primary-btn"
            style={{ fontSize: 11.5, padding: '4px 10px' }}
            onClick={() => {
              onLockRepo(focusRepo);
              setFocusBtns(null);
            }}
          >
            选择此仓库
          </button>
        </div>
      )}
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
function BlankMenu({
  x,
  y,
  repos,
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
  onClose: () => void;
  onAdd: (path: string) => void;
  onCreate: (path: string) => void;
  onScan: (root: string) => void;
  onLocate: (repo: string) => void;
  onFocus: (repo: string) => void;
}) {
  const menuRef = useRef<HTMLDivElement | null>(null);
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
  }, [onClose]);

  /** 弹原生文件夹选择器；取消返回 null，调不起来抛错（调用方退到手填）。 */
  const pick = async (title: string): Promise<string | null> => pickFolder(title);

  const itemStyle = (disabled = false): React.CSSProperties => ({
    display: 'flex',
    alignItems: 'center',
    justifyContent: 'space-between',
    gap: 8,
    width: '100%',
    padding: '7px 10px',
    borderRadius: 'var(--radius-sm)',
    fontSize: 12.5,
    color: disabled ? 'var(--text-muted)' : 'var(--text-primary)',
    opacity: disabled ? 0.5 : 1,
    cursor: disabled ? 'default' : 'pointer',
    textAlign: 'left',
  });

  const hover = (e: React.MouseEvent<HTMLButtonElement>, on: boolean) => {
    if (!e.currentTarget.disabled) e.currentTarget.style.background = on ? 'var(--bg-hover)' : 'transparent';
  };

  return (
    <div
      ref={menuRef}
      className="glass-island-strong"
      role="menu"
      aria-label="画布操作"
      onPointerDown={(e) => e.stopPropagation()}
      onContextMenu={(e) => {
        e.preventDefault();
        e.stopPropagation();
      }}
      style={{
        position: 'fixed',
        left: Math.max(8, Math.min(x, window.innerWidth - 260)),
        top: Math.max(8, Math.min(y, window.innerHeight - 280)),
        width: 240,
        maxHeight: 320,
        overflowY: 'auto',
        padding: 5,
        borderRadius: 'var(--radius-control)',
        zIndex: 'var(--z-menu)',
        display: 'flex',
        flexDirection: 'column',
        gap: 2,
      }}
    >
      {/*
        新建 Git 仓库：先弹原生选择器选空目录，再让用户确认（dot #4712）。
        ⚠️ 后端只做最小 git init：目录必须已存在且为空，不覆盖文件、不做首提、不接远端。
      */}
      {pendingCreate === null ? (
        <button
          type="button"
          role="menuitem"
          style={itemStyle()}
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
          onMouseEnter={(e) => hover(e, true)}
          onMouseLeave={(e) => hover(e, false)}
        >
          <span>新建 Git 仓库</span>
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
          style={itemStyle()}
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
          onMouseEnter={(e) => hover(e, true)}
          onMouseLeave={(e) => hover(e, false)}
        >
          <span>添加已有仓库</span>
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
          style={itemStyle()}
          onClick={() => {
            setSub(null);
            setScanning(true);
          }}
          onMouseEnter={(e) => hover(e, true)}
          onMouseLeave={(e) => hover(e, false)}
        >
          <span>扫描本地仓库</span>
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
            style={itemStyle(repos.length === 0)}
            disabled={repos.length === 0}
            onClick={() => setSub((cur) => (cur === kind ? null : kind))}
            onMouseEnter={(e) => hover(e, true)}
            onMouseLeave={(e) => hover(e, false)}
          >
            <span>{kind === 'locate' ? '定位当前提交' : '聚焦仓库'}</span>
            <span style={{ fontSize: 10, color: 'var(--text-muted)' }}>{sub === kind ? '▴' : '▾'}</span>
          </button>
          {sub === kind &&
            repos.map((r) => (
              <button
                key={r.path}
                type="button"
                role="menuitem"
                style={{ ...itemStyle(), paddingLeft: 22, fontSize: 12 }}
                onClick={() => (kind === 'locate' ? onLocate(r.path) : onFocus(r.path))}
                onMouseEnter={(e) => hover(e, true)}
                onMouseLeave={(e) => hover(e, false)}
              >
                <span style={{ overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }} title={r.path}>
                  {r.name}
                </span>
              </button>
            ))}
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
  offsetX: number;
  offsetY: number;
  /** 聚焦别的仓库时变灰（定案第 1 节「其他仓库显示为灰色」） */
  dimmed: boolean;
  /** 锁定了别的仓库：变灰且不可操作（定案第 1 节） */
  lockedOut: boolean;
  /** 单击仓库名展开的简要信息（定案第 1 节「单击展开简要信息，详情在侧栏」） */
  showInfo: boolean;
  /** 仓库名按钮的缩放系数：常用区间内保持屏幕大小（定案第 1 节） */
  nameScale: number;
  /** 仓库名按钮按下（长按拖动整仓平移 / 单击展开简要信息） */
  onNameDown: (e: React.MouseEvent, repo: string) => void;
  /** 聚焦这个仓库 */
  onFocus: () => void;
  /** 被拖节点的视觉位置（块内坐标）。逻辑位置不变，只是画的时候挪一下。 */
  dragNode: { sha: string; x: number; y: number } | null;
  onHover: (h: { repo: string; sha: string; cx: number; cy: number } | null) => void;
  onSelect: (repo: string, sha: string) => void;
  onOpenCommit: (repo: string, sha: string) => void;
  onOpenUncommitted: (repo: string) => void;
  /** 按住节点。越过阈值后由画布上报成拖拽 */
  onStartDrag: (e: React.MouseEvent, repo: string, sha: string) => void;
  /** 右键节点：弹切分支菜单（任务二） */
  onContextMenu: (e: React.MouseEvent, repo: string, sha: string) => void;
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
  offsetX,
  offsetY,
  dimmed,
  lockedOut,
  showInfo,
  nameScale,
  onNameDown,
  onFocus,
  dragNode,
  onHover,
  onSelect,
  onOpenCommit,
  onOpenUncommitted,
  onStartDrag,
  onContextMenu,
  onShiftSelect,
  remoteOnly = false,
}: RepoBlockProps) {
  const graphH = block.height - BLOCK_HEADER_H - 16;
  const isHoverRepo = hoverRepo === block.path;

  /** 某个 sha 的画点：被拖的那个用视觉位置，其余用布局位置。 */
  const at = (sha: string) => {
    const p = block.pos.get(sha);
    if (!p) return null;
    if (dragNode && dragNode.sha === sha) return { ...p, x: dragNode.x, y: dragNode.y };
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
  const emptyGhosts = block.emptyGhosts;

  return (
    // ⚠️ 故意**不用** glass-island / 任何卡片底色：仓库块直接浮在全局点阵上，
    // 跟向量图谱一个做法（那边是 clearRect 清成透明，节点直接浮着）。
    // 套了玻璃卡就会把点阵和鼠标四色流光盖掉 —— 老大 2026-12-09 明确要求背景是圆点矩阵。
    <article
      data-block-path={block.path}
      style={{
        position: 'absolute',
        // 整仓平移：只挪块的外框，块内部一律不动（定案第 1 节「相对位置不变」）
        left: block.x + offsetX,
        top: block.y + offsetY,
        width: block.width,
        height: block.height,
        padding: 16,
        display: 'flex',
        flexDirection: 'column',
        gap: 8,
        background: 'transparent',
        // 聚焦 / 锁定别的仓库时变灰（定案第 1 节）。锁定时连操作一起禁掉。
        opacity: dimmed || lockedOut ? 0.32 : 1,
        pointerEvents: lockedOut ? 'none' : undefined,
        transition: 'opacity 160ms ease-out',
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
          borderBottom: '1px solid var(--hairline)',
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
            title="单击看简要信息 · 长按拖动整仓平移"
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
          <div
            className="mono"
            title={block.path}
            style={{
              fontSize: 11.5,
              color: 'var(--text-muted)',
              overflow: 'hidden',
              textOverflow: 'ellipsis',
              whiteSpace: 'nowrap',
              marginTop: 2,
            }}
          >
            {block.path}
          </div>
          {/*
            单击展开的简要信息（定案第 1 节「单击展开简要信息，详情在侧栏」）。
            ⚠️ 这里只给概览：当前分支、提交数、分支数、有没有未提交改动。
               完整详情在侧栏（点节点打开 CommitDetailDrawer）。
          */}
          {showInfo && (
            <div
              className="mono"
              style={{
                marginTop: 6,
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
                width: `${100 / nameScale}%`,
              }}
            >
              <div>当前分支：{block.branch || '（未知）'}</div>
              <div>提交 {block.commits.length} 笔 · 本地分支 {block.branches.filter((b) => !b.remote).length} 条</div>
              <div>{block.dirty ? `有 ${block.dirtyCount} 个文件未提交` : '工作区干净'}</div>
              <div style={{ color: 'var(--text-muted)' }}>点节点看提交详情</div>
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
        </div>
      </header>

      {/* 提交图 */}
      <svg width={block.width - 32} height={graphH} style={{ overflow: 'visible', display: 'block' }}>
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
            const dx = (p2.x - p1.x) * 0.5;
            const d = `M ${p1.x} ${p1.y} C ${p1.x + dx} ${p1.y}, ${p2.x - dx} ${p2.y}, ${p2.x} ${p2.y}`;
            const related = isHoverRepo && (hoveredSha === c.sha || hoveredSha === parent);
            const dimmed = hoveredSha !== null && isHoverRepo && !related;
            return (
              <path
                key={`${parent}->${c.sha}`}
                d={d}
                fill="none"
                stroke={related ? 'var(--accent-blue)' : 'var(--text-muted)'}
                strokeWidth={related ? 1.5 : 0.85}
                opacity={dimmed ? 0.3 : 1}
                style={{ transition: 'opacity 120ms ease-out, stroke 120ms ease-out' }}
              />
            );
          });
        })}

        {/* 节点 */}
        {block.commits.map((c) => {
          const p = at(c.sha);
          if (!p) return null;
          const isSelected = selectedSha === c.sha;
          const isHovered = isHoverRepo && hoveredSha === c.sha;
          const color = nodeStateColor(c.state, block.hasRemoteRefs);
          const stateLabel = nodeStateLabel(c.state, block.hasRemoteRefs);
          // ⚠️ 抖动与只读锁已删除（dot #4653 / #4709）：冲突走弹窗，画布节点不再抖、不再锁。
          const cx = p.x;
          const cy = p.y;
          const r = NODE_R + (isHovered ? 2 : 0);

          return (
            <g
              key={c.sha}
              data-node-sha={c.sha}
              data-node-repo={block.path}
              style={{ cursor: 'pointer' }}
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
              }}
              onDoubleClick={(e) => {
                e.stopPropagation();
                onOpenCommit(block.path, c.sha);
              }}
              onMouseDown={(e) => onStartDrag(e, block.path, c.sha)}
              onContextMenu={(e) => onContextMenu(e, block.path, c.sha)}
            >
              {/* ⚠️ 分支名标签整块删了（老大 2026-12-09：「这种废话都不要」）。
                  平时节点就是个干净圆点，分支名和分叉状态在悬浮提示里给。 */}

              {/* 选中环 */}
              {isSelected && (
                <circle cx={cx} cy={cy} r={NODE_R + 4} fill="none" stroke="var(--accent-blue)" strokeWidth={1.5} />
              )}

              {/* 悬停柔光 */}
              {isHovered && (
                <circle cx={cx} cy={cy} r={r * 3.4} fill="var(--accent-blue-soft)" opacity={0.5} />
              )}

              {/* 节点本体 */}
              <circle
                cx={cx}
                cy={cy}
                r={r}
                fill={color}
                style={{
                  transition: 'r 120ms ease-out',
                  filter: isHovered ? 'drop-shadow(0 0 6px var(--accent-blue))' : undefined,
                }}
              />

              {/* ⚠️ 只读锁已删除（dot #4653 / #4709）：冲突走弹窗，画布节点不再上锁。 */}

              {/* 提交号 / 时间 / 状态：**只在悬浮时显示**。
                  老大 2026-12-09：「鼠标悬浮才是显示提交号，不然就是一个节点而已」。
                  完整信息在悬浮提示里（署名 + 完整时间），节点上不留常驻文字。 */}
              {isHovered && (
                <g style={{ pointerEvents: 'none' }}>
                  <text
                    x={p.x}
                    y={p.y + 18}
                    textAnchor="middle"
                    fontSize={11}
                    fontFamily="var(--font-mono, monospace)"
                    fill="var(--text-primary)"
                  >
                    {c.short}
                  </text>
                  {stateLabel && (
                    <text
                      x={p.x}
                      y={p.y + 31}
                      textAnchor="middle"
                      fontSize={9}
                      fill={color}
                    >
                      {stateLabel}
                    </text>
                  )}
                </g>
              )}
            </g>
          );
        })}

        {/* 空分支：拉出来还没提交过的分支，末端右边一列放虚化节点，虚线连回末端。
            老大 2026-12-09：真提交第一笔才变成实心。悬浮只显示分支名（平时就是个虚线圈）。 */}
        {emptyGhosts.map((g) => {
          const hoverKey = `__empty__:${g.branch.name}`;
          const hovered = isHoverRepo && hoveredSha === hoverKey;
          const midX = (g.fromX + g.x) / 2;
          return (
            <g
              key={`empty-${g.branch.ref}`}
              data-empty-branch={g.branch.name}
              style={{ cursor: 'default' }}
              onMouseEnter={(e) => onHover({ repo: block.path, sha: hoverKey, cx: e.clientX, cy: e.clientY })}
              onMouseMove={(e) => onHover({ repo: block.path, sha: hoverKey, cx: e.clientX, cy: e.clientY })}
              onMouseLeave={() => onHover(null)}
            >
              <path
                d={`M ${g.fromX} ${g.fromY} C ${midX} ${g.fromY}, ${midX} ${g.y}, ${g.x} ${g.y}`}
                fill="none"
                stroke="var(--accent-amber)"
                strokeWidth={1.1}
                strokeDasharray="4 3"
                opacity={0.75}
                style={{ pointerEvents: 'none' }}
              />
              <circle
                cx={g.x}
                cy={g.y}
                r={NODE_R + (hovered ? 2 : 0)}
                fill="var(--accent-amber)"
                fillOpacity={0.18}
                stroke="var(--accent-amber)"
                strokeWidth={1.4}
                strokeDasharray="2.5 2"
              />
              {hovered && (
                <text
                  x={g.x}
                  y={g.y + 18}
                  textAnchor="middle"
                  fontSize={11}
                  fontFamily="var(--font-mono, monospace)"
                  fill="var(--accent-amber)"
                  style={{ pointerEvents: 'none' }}
                >
                  {g.branch.name}
                </text>
              )}
            </g>
          );
        })}

        {/* 未提交：虚化节点。文字只在悬浮时显示（平时就是个虚线圈） */}
        {uncommittedPos && (
          <g
            data-uncommitted-repo={block.path}
            style={{ cursor: 'pointer' }}
            onMouseEnter={(e) => onHover({ repo: block.path, sha: '__uncommitted__', cx: e.clientX, cy: e.clientY })}
            onMouseMove={(e) => onHover({ repo: block.path, sha: '__uncommitted__', cx: e.clientX, cy: e.clientY })}
            onMouseLeave={() => onHover(null)}
            onDoubleClick={(e) => {
              e.stopPropagation();
              onOpenUncommitted(block.path);
            }}
          >
            <circle
              cx={uncommittedPos.x}
              cy={uncommittedPos.y}
              r={NODE_R}
              fill="var(--accent-amber)"
              fillOpacity={0.14}
              stroke="var(--accent-amber)"
              strokeWidth={1.4}
              strokeDasharray="2.5 2"
            />
            {isHoverRepo && hoveredSha === '__uncommitted__' && (
              <text
                x={uncommittedPos.x}
                y={uncommittedPos.y + 18}
                textAnchor="middle"
                fontSize={11}
                fontFamily="var(--font-mono, monospace)"
                fill="var(--accent-amber)"
                style={{ pointerEvents: 'none' }}
              >
                未提交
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
  onPick,
  onPush,
  pushEnabled,
  pushDisabledReason,
  onMergeTo,
}: {
  block: CanvasRepoBlock;
  sha: string;
  x: number;
  y: number;
  onClose: () => void;
  onPick: (name: string) => void;
  onPush: (branch: string) => void;
  pushEnabled: boolean;
  pushDisabledReason?: string;
  onMergeTo: (branch: string) => void;
}) {
  const menuRef = useRef<HTMLDivElement | null>(null);
  /** 右键的这个节点若是某条本地分支的末端，就是它 —— 推送 / 合并到都按它来 */
  const nodeBranchName = block.branches.find((b) => !b.remote && b.head === sha)?.name ?? null;

  // 打开后把焦点移进第一个可用项，键盘用户不用先 Tab 一圈。
  useEffect(() => {
    const first = menuRef.current?.querySelector<HTMLButtonElement>('button:not(:disabled)');
    first?.focus();
  }, []);

  const locals = useMemo(
    () => block.branches.filter((b) => !b.remote).sort((a, b) => a.name.localeCompare(b.name)),
    [block.branches],
  );

  const itemStyle = (disabled = false): React.CSSProperties => ({
    display: 'flex',
    alignItems: 'center',
    justifyContent: 'space-between',
    gap: 8,
    width: '100%',
    padding: '7px 10px',
    borderRadius: 'var(--radius-sm)',
    fontSize: 12.5,
    color: disabled ? 'var(--text-muted)' : 'var(--text-primary)',
    opacity: disabled ? 0.5 : 1,
    cursor: disabled ? 'default' : 'pointer',
    textAlign: 'left',
  });

  return (
    <div
      ref={menuRef}
      className="glass-island-strong"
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
        left: Math.max(8, Math.min(x, window.innerWidth - 216)),
        top: Math.max(8, Math.min(y, window.innerHeight - 220)),
        width: 200,
        maxHeight: 300,
        overflowY: 'auto',
        padding: 5,
        borderRadius: 'var(--radius-control)',
        zIndex: 'var(--z-menu)',
        display: 'flex',
        flexDirection: 'column',
        gap: 2,
      }}
    >
      <div
        className="mono"
        style={{ fontSize: 10.5, color: 'var(--text-muted)', padding: '3px 8px 4px' }}
      >
        切分支 · {sha.slice(0, 7)}
      </div>

      {locals.length === 0 && (
        <div style={{ fontSize: 11.5, color: 'var(--text-muted)', padding: '6px 8px' }}>
          这个仓库没有本地分支
        </div>
      )}

      {locals.map((b) => {
        const isCurrent = b.name === block.branch;
        const atThisCommit = b.head === sha;
        return (
          <button
            key={b.ref}
            type="button"
            role="menuitem"
            disabled={isCurrent}
            style={itemStyle(isCurrent)}
            onClick={() => onPick(b.name)}
            onMouseEnter={(e) => !e.currentTarget.disabled && (e.currentTarget.style.background = 'var(--bg-hover)')}
            onMouseLeave={(e) => (e.currentTarget.style.background = 'transparent')}
          >
            <span
              className="mono"
              style={{ minWidth: 0, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}
              title={b.name}
            >
              {b.name}
            </span>
            {isCurrent ? (
              <span style={{ flexShrink: 0, fontSize: 10, color: 'var(--accent-blue)' }}>当前</span>
            ) : atThisCommit ? (
              <span style={{ flexShrink: 0, fontSize: 10, color: 'var(--text-muted)' }}>在此提交</span>
            ) : null}
          </button>
        );
      })}

      <div className="hairline" style={{ margin: '2px 0' }} />

      {/*
        推送（#4720：推送在节点右键）。
        ⚠️ 未登录或断网时禁用 —— 远端凭据走 gh，没登录就没有票。
        ⚠️ 这里只负责「用户点了推」，二次确认在 GitPage 里弹（画布不碰后端）。
      */}
      {(() => {
        // ⚠️ 2026-12-10 收口复审（#4749）：推送要按**右键的这个节点**所属的分支来，
        //    不能一律递当前分支 —— 右键一个 feature 末端却推了 main，推的内容和点的不一致。
        const nodeBranch = nodeBranchName;
        const canPushThis = pushEnabled && !!nodeBranch;
        return (
          <button
            type="button"
            role="menuitem"
            disabled={!canPushThis}
            title={
              !nodeBranch
                ? '这个节点不是某个本地分支的末端 —— 没有可推的分支'
                : canPushThis
                  ? ''
                  : (pushDisabledReason ?? '未登录或断网，不能推送')
            }
            style={itemStyle(!canPushThis)}
            onClick={() => nodeBranchName && onPush(nodeBranchName)}
            onMouseEnter={(e) => !e.currentTarget.disabled && (e.currentTarget.style.background = 'var(--bg-hover)')}
            onMouseLeave={(e) => (e.currentTarget.style.background = 'transparent')}
          >
            <span>{nodeBranchName ? `推送 ${nodeBranchName} 到远端` : '推送（此节点不是分支末端）'}</span>
          </button>
        );
      })()}

      {/*
        合并到…（#4751）：把这个节点所属的分支合到用户输入的提交上。
        与拖到历史节点同一条真链路（落到分支末端就是那条分支，落到历史提交就新建分支）。
      */}
      <button
        type="button"
        role="menuitem"
        disabled={!nodeBranchName}
        title={nodeBranchName ? '' : '这个节点不是某个本地分支的末端 —— 不知道要合什么'}
        style={itemStyle(!nodeBranchName)}
        onClick={() => nodeBranchName && onMergeTo(nodeBranchName)}
        onMouseEnter={(e) => !e.currentTarget.disabled && (e.currentTarget.style.background = 'var(--bg-hover)')}
        onMouseLeave={(e) => (e.currentTarget.style.background = 'transparent')}
      >
        <span>合并到指定提交…</span>
      </button>

      <button
        type="button"
        role="menuitem"
        style={itemStyle(false)}
        onClick={onClose}
        onMouseEnter={(e) => (e.currentTarget.style.background = 'var(--bg-hover)')}
        onMouseLeave={(e) => (e.currentTarget.style.background = 'transparent')}
      >
        <span>取消</span>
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
      className="glass-island-strong"
      style={{
        position: 'fixed',
        left: (x ?? 0) + 14,
        top: (y ?? 0) + 14,
        padding: '6px 10px',
        borderRadius: 'var(--radius-control)',
        fontSize: 11.5,
        pointerEvents: 'none',
        maxWidth: 360,
        zIndex: 'var(--z-popover)',
      }}
    >
      <div style={{ fontWeight: 600, color: 'var(--text-primary)' }}>
        {!known && '操作者未知'}
        {known && committedBy && `提交：${committedBy}`}
        {known && pushedBy && ` · 推送：${pushedBy}`}
      </div>
      <div className="mono" style={{ color: 'var(--text-secondary)', marginTop: 3 }}>
        {commit.short} · {formatFullTime(commit.date)}
      </div>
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
