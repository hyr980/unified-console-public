import { graphCoordinate } from './graphProjection';
import { easingStep, wheelScale } from './graphMotion';
import { graphSearchText, isColdGraphNode } from './graphVisibility';
import { forwardRef, useEffect, useImperativeHandle, useRef, useState } from 'react';
import { Minus, Plus, RotateCcw, Search, X } from 'lucide-react';
import type { GraphMemoryEdge, GraphMemoryNode } from '../api/types';
import { GraphPhysics } from './graphPhysics';
import { fadeCanvasOnThemeTransition } from '../styles/themeMix';

export interface Camera2DState {
  x: number;
  y: number;
  zoom: number;
  fitted: boolean;
}

export interface VectorGraph2DHandle {
  zoomBy: (delta: number) => void;
  reset: () => void;
  focusNodeById: (id: number) => void;
}

interface VectorGraphCanvasProps {
  visibleIds?: ReadonlySet<number>;
  nodes: GraphMemoryNode[];
  edges: GraphMemoryEdge[];
  onOpenNode: (node: GraphMemoryNode) => void;
  searchQuery?: string;
  onSearchQueryChange?: (q: string) => void;
  selectedNodeId?: number | null;
  onSelectNode?: (id: number | null) => void;
  initialCamera?: Camera2DState | null;
  onCameraChange?: (camera: Camera2DState) => void;
  onZoomPctChange?: (pct: number) => void;
  hideControls?: boolean;
}

/** 渲染用的节点包装：坐标存在 GraphPhysics 的扁平数组里，这里只留静态属性。 */
interface SimNode {
  data: GraphMemoryNode;
  index: number;
  baseRadius: number;
  isHub: boolean;
  sunk: boolean;
}

// Restrained neutral monochrome + subtle cool-silver palette matching UC obsidian aesthetic
const DARK_CLUSTER = [
  { core: 'rgba(236, 240, 248, 0.88)', halo: 'rgba(236, 240, 248, 0.14)' },
  { core: 'rgba(186, 212, 246, 0.85)', halo: 'rgba(159, 202, 255, 0.15)' },
  { core: 'rgba(204, 208, 222, 0.82)', halo: 'rgba(204, 208, 222, 0.12)' },
  { core: 'rgba(176, 198, 224, 0.84)', halo: 'rgba(176, 198, 224, 0.14)' },
];

// High-contrast daylight slate & deep-cobalt palette for light theme
const LIGHT_CLUSTER = [
  { core: 'rgba(15, 23, 42, 0.86)', halo: 'rgba(15, 23, 42, 0.14)' },
  { core: 'rgba(37, 99, 235, 0.86)', halo: 'rgba(37, 99, 235, 0.18)' },
  { core: 'rgba(51, 65, 85, 0.84)', halo: 'rgba(51, 65, 85, 0.14)' },
  { core: 'rgba(15, 118, 110, 0.84)', halo: 'rgba(15, 118, 110, 0.16)' },
];

/** 遗忘区：暖褐灰（暗色）/ 冷灰（浅色）。刻意不用 cluster 调色板。 */
const SUNK_DARK = 'rgba(120, 106, 96, 0.72)';
const SUNK_LIGHT = 'rgba(120, 113, 108, 0.75)';

/**
 * ⭐ 布局缓存：跨组件卸载复用。
 *
 * 用户从图谱切到"竞争档"再切回来时，组件会重新挂载。没有缓存的话，
 * 每次都要重新跑一遍物理（虽然已经只要 16 帧），而且画面会"重落位"一次。
 * 缓存命中时直接播种最终坐标 + alpha=0，**一帧物理都不跑**，打开即终态。
 */
let layoutCache: { sig: string; xs: Float64Array; ys: Float64Array } | null = null;

function layoutSignature(nodes: GraphMemoryNode[], edges: GraphMemoryEdge[]): string {
  const n = nodes.length;
  if (n === 0) return 'empty';
  return JSON.stringify([
    nodes.map(({ id, x, y, layoutLocked }) => [id, x, y, layoutLocked]),
    edges.map(({ src, dst, kind, weight }) => [src, dst, kind, weight]),
  ]);
}

function truncateLabel(text: string, maxChars: number): string {
  if (text.length <= maxChars) return text;
  return `${text.slice(0, maxChars - 1)}…`;
}

export const VectorGraphCanvas = forwardRef<VectorGraph2DHandle, VectorGraphCanvasProps>(function VectorGraphCanvas(
  {
    nodes,
    edges,
    visibleIds,
    onOpenNode,
    searchQuery: controlledSearch,
    onSearchQueryChange,
    selectedNodeId: controlledSelectedId,
    onSelectNode,
    initialCamera,
    onCameraChange,
    onZoomPctChange,
    hideControls = false,
  },
  ref,
) {
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const [internalSearch, setInternalSearch] = useState('');
  const searchQuery = controlledSearch !== undefined ? controlledSearch : internalSearch;
  const setSearchQuery = (q: string) => {
    if (onSearchQueryChange) onSearchQueryChange(q);
    else setInternalSearch(q);
  };
  const [zoomPct, setZoomPct] = useState(82);

  const visibilityRef = useRef(visibleIds);
  visibilityRef.current = visibleIds;
  const searchRef = useRef(searchQuery);
  searchRef.current = searchQuery.trim().toLowerCase();

  const onOpenRef = useRef(onOpenNode);
  onOpenRef.current = onOpenNode;

  const onSelectRef = useRef(onSelectNode);
  onSelectRef.current = onSelectNode;

  const onCameraChangeRef = useRef(onCameraChange);
  onCameraChangeRef.current = onCameraChange;

  const onZoomPctChangeRef = useRef(onZoomPctChange);
  onZoomPctChangeRef.current = onZoomPctChange;

  const initialCameraRef = useRef(initialCamera);
  initialCameraRef.current = initialCamera;

  const controlledSelectedRef = useRef<number | null | undefined>(controlledSelectedId);
  controlledSelectedRef.current = controlledSelectedId;

  const cameraCtrlRef = useRef<{
    zoomBy: (delta: number) => void;
    reset: () => void;
    refresh: () => void;
    focusNodeById: (id: number) => void;
    syncSelected: (id: number | null) => void;
  } | null>(null);

  useImperativeHandle(
    ref,
    () => ({
      zoomBy: (delta: number) => cameraCtrlRef.current?.zoomBy(delta),
      reset: () => cameraCtrlRef.current?.reset(),
      focusNodeById: (id: number) => cameraCtrlRef.current?.focusNodeById(id),
    }),
    [],
  );

  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;
    const ctx = canvas.getContext('2d');
    if (!ctx) return;

    let W = 1;
    let H = 1;
    let dpr = Math.min(window.devicePixelRatio || 1, 2);

    // Canvas backing size and the pointer coordinates share the same CSS-pixel space.
    let rafId = 0;
    let dirty = true;
    let lastFrame = 0;
    const reduced = window.matchMedia('(prefers-reduced-motion: reduce)');
    let loopRef: ((now: number) => void) | null = null;

    function markDirty() {
      dirty = true;
      if (!document.hidden && !rafId && loopRef) rafId = requestAnimationFrame(loopRef);
    }

    let refit: (() => void) | null = null;

    function resize() {
      W = Math.max(1, canvas!.clientWidth);
      H = Math.max(1, canvas!.clientHeight);
      dpr = Math.min(window.devicePixelRatio || 1, 2);
      canvas!.width = Math.floor(W * dpr);
      canvas!.height = Math.floor(H * dpr);
      ctx!.setTransform(dpr, 0, 0, dpr, 0, 0);
      refit?.();
      markDirty();
    }

    const isLarge = nodes.length > 40;
    const spread = isLarge ? 1000 : 410;
    // A projected dataset already has a layout. Fit the camera, not the axes.
    const lockedCount = nodes.filter((n) => n.layoutLocked).length;
    const layoutLocked = lockedCount * 2 >= nodes.length && nodes.length > 0;

    const hubIds = new Set<number>();
    const seenCluster = new Set<number>();
    for (const n of nodes) {
      if (!seenCluster.has(n.cluster)) {
        seenCluster.add(n.cluster);
        hubIds.add(n.id);
      }
    }

    const sig = layoutSignature(nodes, edges);
    const useCache = layoutCache !== null && layoutCache.sig === sig && layoutCache.xs.length === nodes.length;

    const xs = new Float64Array(nodes.length);
    const ys = new Float64Array(nodes.length);
    const simNodes: SimNode[] = new Array(nodes.length);

    for (let i = 0; i < nodes.length; i++) {
      const n = nodes[i];
      if (useCache) {
        xs[i] = layoutCache!.xs[i];
        ys[i] = layoutCache!.ys[i];
      } else {
        xs[i] = graphCoordinate(n.x, spread);
        ys[i] = graphCoordinate(n.y, spread);
      }
      const isHub = hubIds.has(n.id);
      const sunk = isColdGraphNode(n);
      simNodes[i] = {
        data: n,
        index: i,
        baseRadius: isLarge ? (isHub ? 5.2 : 2.3 + (n.heat / 100) * 1.6) : isHub ? 6.0 : 3.6 + (n.heat / 100) * 2.4,
        isHub,
        sunk,
      };
    }

    /**
     * ⭐ 按**局部密度**收缩节点半径。
     * 真实向量投影中心天然很密，强行拉开会骗人；能做的是视觉降噪：
     * 密集处的点画小一点，眼睛才分得清"这里是一团"而不是"这里是一坨白"。
     */
    if (simNodes.length > 200) {
      const CELL = 60;
      const cellCount = new Map<string, number>();
      for (let i = 0; i < simNodes.length; i++) {
        const k = `${Math.floor(xs[i] / CELL)},${Math.floor(ys[i] / CELL)}`;
        cellCount.set(k, (cellCount.get(k) || 0) + 1);
      }
      const counts = [...cellCount.values()].sort((a, b) => a - b);
      const median = counts[Math.floor(counts.length / 2)] || 1;
      for (let i = 0; i < simNodes.length; i++) {
        const k = `${Math.floor(xs[i] / CELL)},${Math.floor(ys[i] / CELL)}`;
        const c = cellCount.get(k) || 1;
        const scale = Math.max(0.55, Math.min(1.25, Math.sqrt(median / c)));
        simNodes[i].baseRadius *= scale;
      }
    }

    const physics = new GraphPhysics({
      ids: nodes.map((n) => n.id),
      x: xs,
      y: ys,
      edges,
      ticks: 16,
      layoutLocked,
    });
    if (useCache || layoutLocked) {
      // Keep the original projection at rest. Local dragging and rebounds still run.
      physics.alpha = 0;
      physics.settled = true;
    }

    const savedCam = initialCameraRef.current;
    const cam = savedCam
      ? { x: savedCam.x, y: savedCam.y, tx: savedCam.x, ty: savedCam.y, zoom: savedCam.zoom, tzoom: savedCam.zoom }
      : { x: 0, y: 0, tx: 0, ty: 0, zoom: 1, tzoom: 1 };
    let fitted = savedCam ? savedCam.fitted : true;
    let firstFit = !savedCam;
    const minZoom = 0.12;
    const maxZoom = 2.6;

    const emitZoom = (z: number) => {
      const pct = Math.round(z * 100);
      setZoomPct(pct);
      onZoomPctChangeRef.current?.(pct);
    };
    const emitCamera = () => {
      onCameraChangeRef.current?.({ x: cam.tx, y: cam.ty, zoom: cam.tzoom, fitted });
    };
    if (savedCam) emitZoom(savedCam.zoom);

    function fitGraph() {
      let left = 0, right = 0, top = 0, bottom = 0;
      if (simNodes.length) {
        left = right = physics.px[0];
        top = bottom = physics.py[0];
        for (let i = 1; i < simNodes.length; i++) {
          left = Math.min(left, physics.px[i]); right = Math.max(right, physics.px[i]);
          top = Math.min(top, physics.py[i]); bottom = Math.max(bottom, physics.py[i]);
        }
      }
      const margin = 80;
      const zoom = Math.max(minZoom, Math.min(
        isLarge ? 0.78 : 1.05,
        W / Math.max(1, right - left + margin * 2),
        H / Math.max(1, bottom - top + margin * 2),
      ));
      cam.tx = -(left + right) * zoom / 2;
      cam.ty = -(top + bottom) * zoom / 2;
      cam.tzoom = zoom;
      if (firstFit) {
        cam.x = cam.tx; cam.y = cam.ty; cam.zoom = zoom;
        firstFit = false;
      }
      fitted = true;
      emitZoom(zoom);
      emitCamera();
      markDirty();
    }

    refit = () => { if (fitted) fitGraph(); };

    let layoutSaved = useCache;
    const persistLayout = () => {
      if (!layoutSaved && !physics.hasMotion && !nodeDrag) {
        layoutCache = { sig, xs: Float64Array.from(physics.px), ys: Float64Array.from(physics.py) };
        layoutSaved = true;
      }
    };

    // ---- 交互状态 ----
    let rawHoveredId: number | null = null;
    let rawHoverSince = 0;
    let settledFocusId: number | null = null;
    let dimProgress = 0;

    let selectedId: number | null = controlledSelectedRef.current ?? null;
    let pan: { id: number; mx: number; my: number; cx: number; cy: number } | null = null;
    let press: { id: number; x: number; y: number; sx: number; sy: number; node: SimNode | null } | null = null;
    let nodeDrag: { id: number; node: SimNode; offsetX: number; offsetY: number } | null = null;
    let lastClick = { id: -1, ts: 0 };

    function screenToWorld(sx: number, sy: number) {
      return {
        x: (sx - W / 2 - cam.x) / cam.zoom,
        y: (sy - H / 2 - cam.y) / cam.zoom,
      };
    }

    const visible = (id: number) => visibilityRef.current?.has(id) ?? true;

    function pickNode(sx: number, sy: number): SimNode | null {
      const p = screenToWorld(sx, sy);
      let best: SimNode | null = null;
      let bestD = Infinity;
      const px = physics.px;
      const py = physics.py;
      for (let i = 0; i < simNodes.length; i++) {
        const s = simNodes[i];
        if (!visible(s.data.id)) continue;
        const hitR = s.baseRadius + 7 / cam.zoom;
        // ⚠️ 先做单轴早退：绝大多数节点在 x 方向就已经出局，
        //    省掉一次 Math.hypot（2707 次全量 hypot 在每次 pointermove 上很浪费）。
        const dx = p.x - px[i];
        if (dx > hitR || dx < -hitR) continue;
        const dy = p.y - py[i];
        if (dy > hitR || dy < -hitR) continue;
        const d = Math.sqrt(dx * dx + dy * dy);
        if (d <= hitR && d < bestD) {
          best = s;
          bestD = d;
        }
      }
      return best;
    }

    function updateHover(hit: SimNode | null) {
      const id = hit?.data.id ?? null;
      if (id !== rawHoveredId) {
        rawHoveredId = id;
        rawHoverSince = performance.now();
        markDirty();
      }
      canvas!.style.cursor = pan || nodeDrag ? 'grabbing' : hit ? 'pointer' : 'grab';
    }

    const onPointerDown = (e: PointerEvent) => {
      if (pan || nodeDrag) return;
      if (e.button === 1) {
        // Do not hit-test here: middle drag works even directly over a node.
        e.preventDefault();
        press = null;
        lastClick = { id: -1, ts: 0 };
        pan = { id: e.pointerId, mx: e.clientX, my: e.clientY, cx: cam.x, cy: cam.y };
        cam.tx = cam.x;
        cam.ty = cam.y;
        cam.tzoom = cam.zoom;
        emitZoom(cam.zoom);
        settledFocusId = null;
        updateHover(null);
        canvas!.setPointerCapture(e.pointerId);
        markDirty();
      } else if (e.button === 0) {
        const node = pickNode(e.offsetX, e.offsetY);
        press = { id: e.pointerId, x: e.clientX, y: e.clientY, sx: e.offsetX, sy: e.offsetY, node };
        if (node) canvas!.setPointerCapture(e.pointerId);
      }
    };

    const onPointerMove = (e: PointerEvent) => {
      if (pan) {
        if (e.pointerId !== pan.id) return;
        fitted = false;
        cam.tx = pan.cx + e.clientX - pan.mx;
        cam.ty = pan.cy + e.clientY - pan.my;
        // The graph follows the pointer directly while dragging.
        cam.x = cam.tx;
        cam.y = cam.ty;
        emitCamera();
        markDirty();
        return;
      }
      if (press?.id === e.pointerId && Math.hypot(e.clientX - press.x, e.clientY - press.y) >= 5) {
        const down = press;
        press = null;
        lastClick = { id: -1, ts: 0 };
        if (down.node) {
          const anchor = screenToWorld(down.sx, down.sy);
          nodeDrag = {
            id: e.pointerId, node: down.node,
            offsetX: physics.px[down.node.index] - anchor.x,
            offsetY: physics.py[down.node.index] - anchor.y,
          };
          cam.tx = cam.x;
          cam.ty = cam.y;
          cam.tzoom = cam.zoom;
          emitZoom(cam.zoom);
          fitted = false;
          emitCamera();
          layoutSaved = false;
          physics.pinById(down.node.data.id, e.timeStamp);
          updateHover(down.node);
        }
      }
      if (nodeDrag) {
        if (nodeDrag.id !== e.pointerId) return;
        const p = screenToWorld(e.offsetX, e.offsetY);
        physics.movePinned(p.x + nodeDrag.offsetX, p.y + nodeDrag.offsetY, e.timeStamp);
        markDirty();
        return;
      }
      updateHover(pickNode(e.offsetX, e.offsetY));
    };

    const onPointerUp = (e: PointerEvent) => {
      if (nodeDrag?.id === e.pointerId) {
        if (e.type === 'pointerup' && e.button !== 0) return;
        physics.releasePinned(e.timeStamp, e.type === 'pointerup');
        nodeDrag = null;
        const inside = e.type === 'pointerup' && e.offsetX >= 0 && e.offsetX < W && e.offsetY >= 0 && e.offsetY < H;
        updateHover(inside ? pickNode(e.offsetX, e.offsetY) : null);
        markDirty();
        return;
      }
      if (pan?.id === e.pointerId) {
        if (e.type === 'pointerup' && e.button !== 1) return;
        pan = null;
        const inside = e.type === 'pointerup' && e.offsetX >= 0 && e.offsetX < W && e.offsetY >= 0 && e.offsetY < H;
        updateHover(inside ? pickNode(e.offsetX, e.offsetY) : null);
        markDirty();
        return;
      }
      if (press?.id !== e.pointerId) return;
      const down = press;
      press = null;
      if (e.type !== 'pointerup' || e.button !== 0 || Math.hypot(e.clientX - down.x, e.clientY - down.y) >= 5) return;
      const hit = pickNode(e.offsetX, e.offsetY);
      if ((hit?.data.id ?? null) !== (down.node?.data.id ?? null)) return;
      selectedId = hit?.data.id ?? null;
      onSelectRef.current?.(selectedId);
      if (!hit) {
        lastClick = { id: -1, ts: 0 };
      } else {
        const now = performance.now();
        if (lastClick.id === hit.data.id && now - lastClick.ts < 340) {
          lastClick = { id: -1, ts: 0 };
          onOpenRef.current(hit.data);
        } else {
          lastClick = { id: hit.data.id, ts: now };
        }
      }
      markDirty();
    };

    const onPointerLeave = () => {
      if (!pan && !nodeDrag) {
        press = null;
        updateHover(null);
      }
    };

    const onAuxClick = (e: MouseEvent) => {
      if (e.button === 1) e.preventDefault();
    };

    const onWheel = (e: WheelEvent) => {
      e.preventDefault();
      if (pan || nodeDrag || e.deltaY === 0) return;
      const factor = 1 / wheelScale(e.deltaY, e.deltaMode, H);
      const nextZoom = Math.max(minZoom, Math.min(maxZoom, cam.tzoom * factor));
      if (nextZoom === cam.tzoom) return;

      // Use the currently rendered transform, so fast wheel events can change
      // anchors without jumping. Interpolating zoom and translation together
      // keeps this world point under the cursor on every animation frame.
      const rect = canvas!.getBoundingClientRect();
      const sx = (e.clientX - rect.left) * W / rect.width;
      const sy = (e.clientY - rect.top) * H / rect.height;
      const anchor = screenToWorld(sx, sy);
      fitted = false;
      cam.tx = sx - W / 2 - anchor.x * nextZoom;
      cam.ty = sy - H / 2 - anchor.y * nextZoom;
      cam.tzoom = nextZoom;
      emitZoom(nextZoom);
      emitCamera();
      markDirty();
    };

    canvas.addEventListener('pointerdown', onPointerDown);
    canvas.addEventListener('auxclick', onAuxClick);
    canvas.addEventListener('pointermove', onPointerMove);
    canvas.addEventListener('pointerup', onPointerUp);
    canvas.addEventListener('pointercancel', onPointerUp);
    canvas.addEventListener('lostpointercapture', onPointerUp);
    canvas.addEventListener('pointerleave', onPointerLeave);
    canvas.addEventListener('wheel', onWheel, { passive: false });

    cameraCtrlRef.current = {
      zoomBy: (delta: number) => {
        fitted = false;
        const next = Math.max(minZoom, Math.min(maxZoom, cam.tzoom + delta));
        cam.tx *= next / cam.tzoom;
        cam.ty *= next / cam.tzoom;
        cam.tzoom = next;
        emitZoom(cam.tzoom);
        emitCamera();
        markDirty();
      },
      reset: fitGraph,
      refresh: () => {
        if (rawHoveredId !== null && !visible(rawHoveredId)) updateHover(null);
        if (settledFocusId !== null && !visible(settledFocusId)) settledFocusId = null;
        markDirty();
      },
      focusNodeById: (id: number) => {
        const idx = simNodes.findIndex((s) => s.data.id === id);
        if (idx < 0 || !visible(id)) return;
        selectedId = id;
        settledFocusId = id;
        fitted = false;
        const targetZoom = Math.max(cam.tzoom, isLarge ? 1.1 : 1.35);
        cam.tzoom = Math.min(maxZoom, targetZoom);
        cam.tx = -physics.px[idx] * cam.tzoom;
        cam.ty = -physics.py[idx] * cam.tzoom;
        emitZoom(cam.tzoom);
        emitCamera();
        markDirty();
      },
      syncSelected: (id: number | null) => {
        if (selectedId !== id) {
          selectedId = id;
          settledFocusId = id;
          markDirty();
        }
      },
    };

    // ---- 渲染循环（可完全停机）----

    /**
     * ⭐ 这是"没切到图谱就别在后台渲染"的核心。
     *
     * 旧实现是无条件 `requestAnimationFrame(render)` 递归，即使物理早已稳定、
     * 鼠标也没在动，仍然 60fps 地重算样式、清屏、重画 2707 个点和 5220 条边。
     * 用户切到别的页面后这个循环照样跑（组件卸载才会停）。
     *
     * 现在改成**按需驱动**：任何一个动画源（物理/相机缓动/悬停淡入/搜索脉冲/
     * 拖拽）都还活跃时才继续要下一帧；全静止就画完这一帧然后停下 RAF。
     * 下一次 `markDirty()` 会重新启动。
     */
    const edgeGate = simNodes.length > 1200 ? 0.7 : simNodes.length > 400 ? 0.66 : simNodes.length > 120 ? 0.62 : 0;

    function loop(now: number) {
      rafId = 0;
      const dt = lastFrame ? Math.min(64, Math.max(0, now - lastFrame)) : 1000 / 60;
      lastFrame = now;

      // 1. 物理
      const physicsMoved = physics.step(now);
      if (physicsMoved) dirty = true;

      // 2. 悬停稳定化：扫过节点时 90ms 才确立焦点，避免闪烁
      const candidateFocus = pan ? null : nodeDrag?.node.data.id ?? rawHoveredId ?? selectedId;
      const targetFocus = candidateFocus !== null && visible(candidateFocus) ? candidateFocus : null;
      const focusDelay = targetFocus === rawHoveredId && rawHoveredId !== null ? 90 : 0;
      if (settledFocusId !== targetFocus && now - rawHoverSince >= focusDelay) {
        settledFocusId = targetFocus;
        dirty = true;
      }

      // 3. 淡入淡出插值
      const targetDim = settledFocusId !== null ? 1 : 0;
      const fadeBusy = Math.abs(targetDim - dimProgress) > 0.004;
      if (fadeBusy) {
        dimProgress += (targetDim - dimProgress) * (reduced.matches ? 1 : easingStep(dt, 115));
        dirty = true;
      } else if (dimProgress !== targetDim) {
        dimProgress = targetDim;
        dirty = true;
      }

      // 4. 相机缓动
      const camBusy =
        Math.abs(cam.tx - cam.x) > 0.02 ||
        Math.abs(cam.ty - cam.y) > 0.02 ||
        Math.abs(cam.tzoom - cam.zoom) > 0.0004;
      if (camBusy) {
        const step = reduced.matches ? 1 : easingStep(dt, 88);
        cam.x += (cam.tx - cam.x) * step;
        cam.y += (cam.ty - cam.y) * step;
        cam.zoom += (cam.tzoom - cam.zoom) * step;
        dirty = true;
      } else if (cam.x !== cam.tx || cam.y !== cam.ty || cam.zoom !== cam.tzoom) {
        cam.x = cam.tx;
        cam.y = cam.ty;
        cam.zoom = cam.tzoom;
        dirty = true;
      }

      // ⭐ 去抖等待期也必须要下一帧：
      //    悬停确立要等 90ms、收起要等 110ms，如果这时停下 RAF，
      //    这个定时器就永远等不到，焦点会卡在中间状态。
      const hoverPending = settledFocusId !== targetFocus;

      // Animate on hover only. A selected node remains highlighted without a live loop.
      const pulseActive = !reduced.matches && rawHoveredId !== null && settledFocusId === rawHoveredId && dimProgress > 0.35;

      if (dirty || pulseActive) {
        dirty = false;
        draw(now);
      }
      persistLayout();

      if (!document.hidden && (physics.hasMotion || camBusy || fadeBusy || pulseActive || hoverPending)) {
        rafId = requestAnimationFrame(loop);
      } else lastFrame = 0;
    }

    /**
     * ⭐ 绘制合批。
     *
     * 旧实现：每条边一次 save/beginPath/moveTo/lineTo/stroke，每 2707 个点
     * 一次 save/restore/fill —— 实测 5220 次 stroke + 2707 次 fill。
     * 样式虽然不同，但绝大多数边落在少数几个 alpha 档位上。
     * 现在按 (线型 × alpha 分档) 分组，每组一次 stroke；节点按 (颜色 × alpha 分档)
     * 分组，每组一次 fill。绘制调用从 ~8000 次降到 ~40 次。
     */
    const indexOf = new Map(simNodes.map((node) => [node.data.id, node.index]));
    const searchText = simNodes.map(({ data }) => graphSearchText(data));
    let lastQuery = '';
    let cachedMatches: Set<number> | null = null;
    const labelLimit = 180;
    // ⚠️ 2026-12-09：主题过渡期间隐藏标签（见下面 fadeCanvasOnThemeTransition 处的说明）。
    // 声明必须在 draw 之前 —— draw 里会读它，let 有暂时性死区。
    let labelsHidden = false;

    function draw(now: number) {
      const px = physics.px;
      const py = physics.py;

      ctx!.clearRect(0, 0, W, H);
      ctx!.save();
      ctx!.translate(W / 2 + cam.x, H / 2 + cam.y);
      ctx!.scale(cam.zoom, cam.zoom);

      const isLight = document.documentElement.dataset.theme === 'light';
      const q = searchRef.current;

      const palette = isLight ? LIGHT_CLUSTER : DARK_CLUSTER;
      const sunkFill = isLight ? SUNK_LIGHT : SUNK_DARK;
      if (q !== lastQuery) {
        lastQuery = q;
        cachedMatches = q ? new Set<number>() : null;
        if (cachedMatches) {
          for (let i = 0; i < simNodes.length; i++) {
            if (searchText[i].some((part) => part.includes(q))) cachedMatches.add(simNodes[i].data.id);
          }
        }
      }
      const matchedIds = cachedMatches;

      const focusId = settledFocusId !== null && visible(settledFocusId) ? settledFocusId : null;
      const animatePulse = !reduced.matches && rawHoveredId !== null && rawHoveredId === focusId;
      let neighborIds: Set<number> | null = null;
      if (focusId !== null) {
        neighborIds = new Set<number>();
        neighborIds.add(focusId);
        for (const e of edges) {
          if (e.src === focusId) neighborIds.add(e.dst);
          if (e.dst === focusId) neighborIds.add(e.src);
        }
      }

      const dim = dimProgress;

      // ---------- 1. 边 ----------
      // 分组桶：key = `dash|alphaBucket`，value = 线段坐标数组
      const solid = new Map<number, number[]>();
      const dashed = new Map<number, number[]>();
      const activeEdges: Array<[number, number, number]> = [];

      const baseAlpha = isLight ? 0.17 : 0.11;
      for (const e of edges) {
        const ai = indexOf.get(e.src);
        const bi = indexOf.get(e.dst);
        if (ai === undefined || bi === undefined || !visible(e.src) || !visible(e.dst)) continue;
        const isActive = focusId !== null && (e.src === focusId || e.dst === focusId);
        const isSearchDim = matchedIds !== null && !matchedIds.has(e.src) && !matchedIds.has(e.dst);

        if (isActive && dim > 0.35) {
          activeEdges.push([ai, bi, e.src % 7]);
          continue;
        }
        if (!isActive && e.kind === 'semantic' && e.weight < edgeGate) continue;

        const weightBoost = isActive ? 1 : Math.max(0.35, Math.min(1, (e.weight - edgeGate) * 3 + 0.35));
        /**
         * ⚠️ 非活跃边的淡出必须**有下限**（旧实现是 `baseEdgeAlpha - dim*0.055`，
         *    最低也有 0.055 左右）。我这里一度写成纯减法再用 `alpha <= 0.012` 丢弃，
         *    结果悬停时 5220 条边被砍到 719 条 —— 边是"变淡"不是"消失"，
         *    这属于把视觉行为改坏了。现在改成乘法淡出：永远保留 45% 的可见度。
         */
        const alpha = isActive
          ? (isLight ? 0.24 : 0.12) + dim * (isLight ? 0.52 : 0.44)
          : isSearchDim
            ? (isLight ? 0.05 : 0.03)
            : baseAlpha * weightBoost * (1 - dim * 0.55);
        if (alpha <= 0.012) continue;

        // alpha 量化到 0.02 一档：肉眼无差，但能把 stroke 调用合掉
        const bucket = Math.round(alpha * 50);
        const target = e.kind === 'semantic' ? dashed : solid;
        let arr = target.get(bucket);
        if (!arr) {
          arr = [];
          target.set(bucket, arr);
        }
        arr.push(px[ai], py[ai], px[bi], py[bi]);
      }

      const strokeBuckets = (groups: Map<number, number[]>, dash: boolean) => {
        for (const [bucket, pts] of groups) {
          const alpha = bucket / 50;
          ctx!.beginPath();
          for (let i = 0; i < pts.length; i += 4) {
            ctx!.moveTo(pts[i], pts[i + 1]);
            ctx!.lineTo(pts[i + 2], pts[i + 3]);
          }
          if (dash) ctx!.setLineDash([3, 5]);
          else ctx!.setLineDash([]);
          ctx!.strokeStyle = isLight
            ? `rgba(15, 23, 42, ${alpha.toFixed(3)})`
            : `rgba(255, 255, 255, ${alpha.toFixed(3)})`;
          ctx!.lineWidth = 0.85 / cam.zoom;
          ctx!.stroke();
        }
        ctx!.setLineDash([]);
      };

      strokeBuckets(solid, false);
      strokeBuckets(dashed, true);

      // 悬停节点的边：单独画（要更亮更粗 + 跑动脉冲点）
      if (activeEdges.length > 0) {
        const alpha = (isLight ? 0.24 : 0.12) + dim * (isLight ? 0.52 : 0.44);
        ctx!.beginPath();
        for (const [ai, bi] of activeEdges) {
          ctx!.moveTo(px[ai], py[ai]);
          ctx!.lineTo(px[bi], py[bi]);
        }
        ctx!.strokeStyle = isLight
          ? `rgba(37, 99, 235, ${alpha.toFixed(3)})`
          : `rgba(159, 202, 255, ${alpha.toFixed(3)})`;
        ctx!.lineWidth = 1.35 / cam.zoom;
        ctx!.stroke();

        // 脉冲点
        const timeSec = now * 0.001;
        ctx!.fillStyle = isLight
          ? `rgba(37, 99, 235, ${(0.88 * dim).toFixed(2)})`
          : `rgba(255, 255, 255, ${(0.75 * dim).toFixed(2)})`;
        for (const [ai, bi, seed] of animatePulse ? activeEdges : []) {
          const pulseT = (timeSec * 0.55 + seed * 0.17) % 1;
          const pxx = px[ai] + (px[bi] - px[ai]) * pulseT;
          const pyy = py[ai] + (py[bi] - py[ai]) * pulseT;
          ctx!.beginPath();
          ctx!.arc(pxx, pyy, 1.8 / cam.zoom, 0, Math.PI * 2);
          ctx!.fill();
        }
      }

      // ---------- 2. 节点 ----------
      // 合批：键用 fillStyle + alpha 档位（不放字符串里，避免从 'rgba(...)' 里切出来）
      const nodeBuckets = new Map<string, { r: number[]; xy: number[]; fill: string; alpha: number }>();
      const special: SimNode[] = [];

      for (let i = 0; i < simNodes.length; i++) {
        const s = simNodes[i];
        if (!visible(s.data.id)) continue;
        const sx = W / 2 + cam.x + px[i] * cam.zoom;
        const sy = H / 2 + cam.y + py[i] * cam.zoom;
        if (sx < -60 || sx > W + 60 || sy < -60 || sy > H + 60) continue;
        const fill = s.sunk ? sunkFill : palette[s.data.cluster % palette.length].core;
        const isHovered = focusId === s.data.id;
        const isNeighbor = neighborIds !== null && neighborIds.has(s.data.id);
        const isMatch = matchedIds !== null && matchedIds.has(s.data.id);
        const searchDim = matchedIds !== null && !isMatch;

        // 仅有光晕或高亮的节点单独画；搜索未命中的点仍可合批。
        if (isHovered || isMatch || (s.isHub && !searchDim && !s.sunk)) {
          special.push(s);
          continue;
        }

        const r = s.sunk ? s.baseRadius * 0.72 : s.baseRadius;
        const alpha = searchDim ? 0.2 : isNeighbor ? 1 : (s.sunk ? 0.55 : 1) * (1 - dim * 0.5);
        if (alpha <= 0.02) continue;
        // alpha 量化到 0.05 一档（肉眼无差，但能把 fill 调用合掉）
        const alphaQ = Math.max(0.05, Math.min(1, Math.round(alpha * 20) / 20));
        const key = `${fill}|${Math.round(alphaQ * 20)}`;
        let entry = nodeBuckets.get(key);
        if (!entry) {
          entry = { r: [], xy: [], fill, alpha: alphaQ };
          nodeBuckets.set(key, entry);
        }
        entry.r.push(r);
        entry.xy.push(px[i], py[i]);
      }

      for (const entry of nodeBuckets.values()) {
        ctx!.globalAlpha = entry.alpha;
        ctx!.beginPath();
        const { r, xy } = entry;
        // moveTo 到圆周起点再 arc，避免每段之间连出弦线
        for (let i = 0, k = 0; i < r.length; i++, k += 2) {
          ctx!.moveTo(xy[k] + r[i], xy[k + 1]);
          ctx!.arc(xy[k], xy[k + 1], r[i], 0, Math.PI * 2);
        }
        ctx!.fillStyle = entry.fill;
        ctx!.fill();
      }
      ctx!.globalAlpha = 1;

      // 剩下的特殊节点逐个画
      for (const s of special) {
        const i = s.index;
        const isHovered = focusId === s.data.id;
        const isNeighbor = neighborIds !== null && neighborIds.has(s.data.id);
        const isMatch = matchedIds !== null && matchedIds.has(s.data.id);
        const searchDim = matchedIds !== null && !isMatch;

        let r = s.baseRadius + (isHovered ? 1.8 * dim : isMatch ? 1.4 : 0);
        if (s.sunk) r *= 0.72;
        const nodeAlpha = searchDim ? 0.2 : isHovered || isNeighbor || isMatch ? 1 : (s.sunk ? 0.55 : 1) * (1 - dim * 0.5);

        if ((s.isHub || isHovered || isMatch) && !searchDim && !s.sunk) {
          const haloR = r * (isHovered ? 3.4 : 2.3);
          const grad = ctx!.createRadialGradient(px[i], py[i], r * 0.3, px[i], py[i], haloR);
          grad.addColorStop(
            0,
            isHovered
              ? isLight
                ? 'rgba(37, 99, 235, 0.30)'
                : 'rgba(159, 202, 255, 0.36)'
              : (isLight ? LIGHT_CLUSTER : DARK_CLUSTER)[s.data.cluster % 4].halo,
          );
          grad.addColorStop(1, 'rgba(0, 0, 0, 0)');
          ctx!.globalAlpha = nodeAlpha;
          ctx!.beginPath();
          ctx!.arc(px[i], py[i], haloR, 0, Math.PI * 2);
          ctx!.fillStyle = grad;
          ctx!.fill();
        }

        ctx!.globalAlpha = nodeAlpha;
        ctx!.beginPath();
        ctx!.arc(px[i], py[i], r, 0, Math.PI * 2);
        ctx!.fillStyle = isHovered
          ? isLight
            ? '#0F172A'
            : '#FFFFFF'
          : isMatch
            ? isLight
              ? '#2563EB'
              : '#9FCAFF'
            : s.sunk ? sunkFill : palette[s.data.cluster % palette.length].core;
        ctx!.fill();
      }
      ctx!.globalAlpha = 1;

      ctx!.restore();

      // ---------- 3. 标签（屏幕空间 + 碰撞避让）----------
      // ⚠️ 2026-12-09：主题过渡的淡出期间不画标签 —— 标签是固定色值，
      // 跟着 canvas 一起半透明时文字会和背景融在一起（老大反馈的问题）。
      const placedBoxes: Array<{ x1: number; y1: number; x2: number; y2: number }> = [];
      const collides = (x1: number, y1: number, x2: number, y2: number) =>
        placedBoxes.some((b) => !(x2 < b.x1 || x1 > b.x2 || y2 < b.y1 || y1 > b.y2));

      const labelCandidates: Array<{ i: number; s: SimNode; text: string; priority: number }> = [];
      // ⚠️ 2026-12-09：主题过渡淡出期间直接跳过候选收集（不画标签，也省掉这趟 O(n) 遍历）
      if (!labelsHidden) {
        for (let i = 0; i < simNodes.length; i++) {
        const s = simNodes[i];
        if (!visible(s.data.id)) continue;
        const isHovered = focusId === s.data.id;
        const isMatch = matchedIds !== null && matchedIds.has(s.data.id);
        if (isHovered) {
          labelCandidates.push({ i, s, text: truncateLabel(s.data.title, 28), priority: 0 });
        } else if (isMatch) {
          labelCandidates.push({ i, s, text: truncateLabel(s.data.title, 18), priority: 1 });
        } else if (s.isHub && q === '') {
          const shortCat = s.data.category.split(/[\\/]/).pop() || s.data.category;
          labelCandidates.push({ i, s, text: truncateLabel(s.data.displayId?s.data.title:shortCat, 12), priority: 2 });
        } else if (cam.zoom >= 1.38 && q === '') {
          labelCandidates.push({ i, s, text: truncateLabel(s.data.title, 14), priority: 3 });
        }
        }
      }
      labelCandidates.sort((a, b) => a.priority - b.priority);

      for (const item of labelCandidates) {
        if (labelsHidden) break;
        if (placedBoxes.length >= labelLimit) break;
        const sx = W / 2 + cam.x + px[item.i] * cam.zoom;
        const sy = H / 2 + cam.y + py[item.i] * cam.zoom;
        if (sx < -60 || sx > W + 60 || sy < -40 || sy > H + 40) continue;

        const isHovered = item.priority === 0;
        const fontSize = isHovered ? 12.5 : item.priority === 2 ? 11.5 : 10.5;
        ctx!.font = `${isHovered || item.priority === 2 ? 500 : 400} ${fontSize}px -apple-system, "PingFang SC", sans-serif`;
        const metrics = ctx!.measureText(item.text);
        const padX = isHovered ? 9 : 4;
        const boxW = metrics.width + padX * 2;
        const boxH = fontSize + (isHovered ? 10 : 4);
        const ly = sy + item.s.baseRadius * cam.zoom + (isHovered ? 16 : 12);
        const x1 = sx - boxW / 2;
        const y1 = ly - boxH / 2;
        const x2 = sx + boxW / 2;
        const y2 = ly + boxH / 2;

        if (!isHovered && collides(x1 - 4, y1 - 3, x2 + 4, y2 + 3)) continue;
        placedBoxes.push({ x1, y1, x2, y2 });

        if (isHovered) {
          ctx!.fillStyle = isLight ? 'rgba(255, 255, 255, 0.96)' : 'rgba(14, 14, 17, 0.88)';
          ctx!.strokeStyle = isLight ? 'rgba(15, 23, 42, 0.16)' : 'rgba(255, 255, 255, 0.18)';
          ctx!.lineWidth = 1;
          ctx!.beginPath();
          ctx!.roundRect(x1, y1, boxW, boxH, 8);
          ctx!.fill();
          ctx!.stroke();
          ctx!.fillStyle = isLight ? '#0F172A' : '#FFFFFF';
          ctx!.textAlign = 'center';
          ctx!.textBaseline = 'middle';
          ctx!.fillText(item.text, sx, ly);
        } else {
          ctx!.globalAlpha = item.priority === 2 ? (isLight ? 0.88 : 0.78) - dim * 0.25 : (isLight ? 0.76 : 0.62) - dim * 0.25;
          ctx!.fillStyle = isLight ? '#1E293B' : '#E6E9F2';
          ctx!.textAlign = 'center';
          ctx!.textBaseline = 'middle';
          ctx!.fillText(item.text, sx, ly);
          ctx!.globalAlpha = 1;
        }
      }
    }

    // 首帧
    loopRef = loop;
    resize();

    // 主题切换要重画（颜色是绘制时读的）
    const themeObserver = new MutationObserver(() => markDirty());
    themeObserver.observe(document.documentElement, { attributes: true, attributeFilter: ['data-theme'] });

    /**
     * ⚠️ 2026-12-09：主题切换时走「淡出 → 换色重画 → 淡入」。
     *
     * canvas 的配色是按 data-theme 布尔选两套固定 rgba（20 多处 isLight 三元判断），
     * 没法像 CSS 那样插值。原先 MutationObserver 一触发就立刻重画 ⇒ 界面在渐变、
     * 图谱瞬间换色，两边不同步。
     *
     * 现在收到「即将切换」时先淡出，在看不见的那一刻重画（已是新配色），再淡入。
     *
     * ⚠️ 标签要单独处理（老大反馈「切换时字条颜色在中间跟背景融到一起」）：
     * 标签文字是画在同一个 canvas 里的固定色值（#0F172A / #FFFFFF），会跟着 canvas
     * 一起淡出淡入 —— 中间帧文字和背景都接近半透明，视觉上就融在一起了。
     * 做法：淡出期间**不画标签**（labelsHidden），淡入完成后再恢复。
     * 实测过这个方案：中间帧看不到标签，不会融；最终帧标签正常显示。
     */
    const offThemeTransition = fadeCanvasOnThemeTransition(
      canvas,
      () => {
        markDirty();
      },
      {
        onFadeStart: () => {
          labelsHidden = true;
          markDirty();
        },
        onFadeEnd: () => {
          labelsHidden = false;
          markDirty();
        },
      },
    );

    /**
     * ⚠️ 页面不可见时彻底停手：后台标签页没必要烧 CPU。
     *    可见时重新启动一次。
     */
    const onVisibility = () => {
      if (document.hidden) {
        if (rafId) {
          cancelAnimationFrame(rafId);
          rafId = 0;
        }
      } else {
        markDirty();
      }
    };
    document.addEventListener('visibilitychange', onVisibility);

    window.addEventListener('resize', resize);

    return () => {
      if (rafId) cancelAnimationFrame(rafId);
      rafId = 0;
      canvas.removeEventListener('pointerdown', onPointerDown);
      canvas.removeEventListener('auxclick', onAuxClick);
      cameraCtrlRef.current = null;
      canvas.removeEventListener('pointermove', onPointerMove);
      canvas.removeEventListener('pointerup', onPointerUp);
      canvas.removeEventListener('pointercancel', onPointerUp);
      canvas.removeEventListener('lostpointercapture', onPointerUp);
      canvas.removeEventListener('pointerleave', onPointerLeave);
      canvas.removeEventListener('wheel', onWheel);
      window.removeEventListener('resize', resize);
      document.removeEventListener('visibilitychange', onVisibility);
      themeObserver.disconnect();
      offThemeTransition();
    };
  }, [nodes, edges]);

  // 搜索词变化要重画（匹配高亮是绘制时算的）
  useEffect(() => {
    cameraCtrlRef.current?.refresh();
  }, [searchQuery, visibleIds]);

  // 外部选中节点 ID 同步（2D/3D 切换保持选中状态）
  useEffect(() => {
    if (controlledSelectedId !== undefined) {
      cameraCtrlRef.current?.syncSelected(controlledSelectedId);
    }
  }, [controlledSelectedId]);

  return (
    <div style={{ position: 'fixed', inset: 0, pointerEvents: 'auto' }}>
      <canvas
        ref={canvasRef}
        className="uc-graph-canvas"
        data-testid="vector-graph-2d-canvas"
        data-node-count={nodes.length}
        data-visible-node-count={visibleIds?.size ?? nodes.length}
        aria-label="向量图谱：中键拖动画布，滚轮缩放，左键点击选中、拖动节点，双击打开记忆"
        style={{
          width: '100%',
          height: '100%',
          display: 'block',
          cursor: 'grab',
          touchAction: 'none',
        }}
      />

      {/* Bottom-Left Compact Search & Zoom Controls */}
      {!hideControls && (
      <div
        className="glass-island enter-bottom-center"
        style={{
          position: 'fixed',
          bottom: 20,
          // ⚠️ 同 VectorGraphView：enter-bottom 的 keyframe 终值不含 translateX，
          //    `both` 保持终值会把内联 translateX(-50%) 覆盖成 0 ⇒ 岛左边缘停在 50%、整体偏右。
          left: '50%',
          padding: '6px 10px',
          borderRadius: 999,
          display: 'flex',
          alignItems: 'center',
          gap: 8,
          zIndex: 'var(--z-page-overlay)',
        }}
      >
        <span style={{ fontSize: 11, color: "var(--text-muted)", whiteSpace: "nowrap" }} title="左键拖节点 · 中键拖画布 · 滚轮缩放">中键拖画布</span>
        <Search size={13} color="var(--text-muted)" />
        <input
          value={searchQuery}
          onChange={(e) => setSearchQuery(e.target.value)}
          placeholder="定位节点或类目…"
          style={{
            width: 150,
            background: 'transparent',
            border: 'none',
            color: 'var(--text-primary)',
            fontSize: 12,
          }}
        />
        {/* 图例：说明两种点的区别（遗忘区要和正常条目区分开） */}
        <div style={{ width: 1, height: 14, background: 'var(--hairline)' }} />
        <div style={{ display: 'flex', alignItems: 'center', gap: 5, fontSize: 11, color: 'var(--text-secondary)' }}>
          <span
            style={{
              width: 7,
              height: 7,
              borderRadius: 999,
              background: 'var(--text-primary)',
              opacity: 0.75,
              display: 'inline-block',
            }}
          />
          <span>在册</span>
        </div>
        <div style={{ display: 'flex', alignItems: 'center', gap: 5, fontSize: 11, color: 'var(--text-secondary)' }}>
          <span
            style={{
              width: 6,
              height: 6,
              borderRadius: 999,
              background: 'rgba(120, 106, 96, 0.85)',
              display: 'inline-block',
            }}
          />
          <span>遗忘区</span>
        </div>
        <div style={{ width: 1, height: 14, background: 'var(--hairline)' }} />
        {searchQuery && (
          <button className="icon-btn" style={{ width: 20, height: 20 }} onClick={() => setSearchQuery('')}>
            <X size={11} />
          </button>
        )}
        <div style={{ width: 1, height: 14, background: 'var(--hairline)' }} />
        <button
          className="icon-btn"
          style={{ width: 24, height: 24 }}
          title="缩小"
          onClick={() => cameraCtrlRef.current?.zoomBy(-0.18)}
        >
          <Minus size={12} />
        </button>
        <span className="mono" style={{ fontSize: 11, color: 'var(--text-secondary)', minWidth: 34, textAlign: 'center' }}>
          {zoomPct}%
        </span>
        <button
          className="icon-btn"
          style={{ width: 24, height: 24 }}
          title="放大"
          onClick={() => cameraCtrlRef.current?.zoomBy(0.18)}
        >
          <Plus size={12} />
        </button>
        <button
          className="icon-btn"
          style={{ width: 24, height: 24 }}
          title="重置视角"
          onClick={() => cameraCtrlRef.current?.reset()}
        >
          <RotateCcw size={12} />
        </button>
      </div>
      )}
    </div>
  );
});
