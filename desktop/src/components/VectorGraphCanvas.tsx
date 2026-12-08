import { useEffect, useRef, useState } from 'react';
import { Minus, Plus, RotateCcw, Search, X } from 'lucide-react';
import type { GraphMemoryEdge, GraphMemoryNode } from '../api/types';

interface VectorGraphCanvasProps {
  nodes: GraphMemoryNode[];
  edges: GraphMemoryEdge[];
  onOpenNode: (node: GraphMemoryNode) => void;
}

interface SimNode {
  data: GraphMemoryNode;
  x: number;
  y: number;
  /** 初始坐标（后端 PCA 给出的位置）。回位弹簧把它当锚点，限制物理漂移。 */
  homeX: number;
  homeY: number;
  vx: number;
  vy: number;
  baseRadius: number;
  isHub: boolean;
  phase: number;
}

// Restrained neutral monochrome + subtle cool-silver palette matching UC obsidian aesthetic
const CLUSTER_PALETTE = [
  { core: 'rgba(236, 240, 248, 0.88)', halo: 'rgba(236, 240, 248, 0.14)' },
  { core: 'rgba(186, 212, 246, 0.85)', halo: 'rgba(159, 202, 255, 0.15)' },
  { core: 'rgba(204, 208, 222, 0.82)', halo: 'rgba(204, 208, 222, 0.12)' },
  { core: 'rgba(176, 198, 224, 0.84)', halo: 'rgba(176, 198, 224, 0.14)' },
];

// High-contrast daylight slate & deep-cobalt palette for light theme
const LIGHT_CLUSTER_PALETTE = [
  { core: 'rgba(15, 23, 42, 0.86)', halo: 'rgba(15, 23, 42, 0.14)' },
  { core: 'rgba(37, 99, 235, 0.86)', halo: 'rgba(37, 99, 235, 0.18)' },
  { core: 'rgba(51, 65, 85, 0.84)', halo: 'rgba(51, 65, 85, 0.14)' },
  { core: 'rgba(15, 118, 110, 0.84)', halo: 'rgba(15, 118, 110, 0.16)' },
];

function truncateLabel(text: string, maxChars: number): string {
  if (text.length <= maxChars) return text;
  return `${text.slice(0, maxChars - 1)}…`;
}

export function VectorGraphCanvas({ nodes, edges, onOpenNode }: VectorGraphCanvasProps) {
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const [searchQuery, setSearchQuery] = useState('');
  const [zoomPct, setZoomPct] = useState(82);

  const searchRef = useRef(searchQuery);
  searchRef.current = searchQuery.trim().toLowerCase();

  const onOpenRef = useRef(onOpenNode);
  onOpenRef.current = onOpenNode;

  const cameraCtrlRef = useRef<{ zoomBy: (delta: number) => void; reset: () => void } | null>(null);

  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;
    const ctx = canvas.getContext('2d');
    if (!ctx) return;

    let W = window.innerWidth;
    let H = window.innerHeight;
    let dpr = Math.min(window.devicePixelRatio || 1, 2);

    function resize() {
      W = window.innerWidth;
      H = window.innerHeight;
      dpr = Math.min(window.devicePixelRatio || 1, 2);
      canvas!.width = Math.floor(W * dpr);
      canvas!.height = Math.floor(H * dpr);
      ctx!.setTransform(dpr, 0, 0, dpr, 0, 0);
    }
    resize();
    window.addEventListener('resize', resize);

    const isLarge = nodes.length > 40;
    const spreadX = isLarge ? 1240 : 480;
    const spreadY = isLarge ? 820 : 340;

    /**
     * 坐标是否由后端**权威布局**给出（PCA 投影）。
     *
     * ⚠️⚠️ 2026-12-08 加的，这条很关键：只要有一半以上节点带 `layoutLocked`，
     *    就认为整批坐标来自向量布局，**不跑力导向重排**。
     *    之前的后果是：后端把 512 维向量认真投到二维（x sd=0.186、铺满 0.05~0.95，
     *    分布是好的），渲染层再拿斥力+弹簧+重力揉一遍，最后收成一个均匀的球，
     *    语义结构全丢 —— 用户看到的是一张吓人的蜘蛛网。算得再准也白算。
     *
     *    锁定后：
     *      · 位置 = 后端给的 PCA 坐标，原样保留（只做画布缩放）
     *      · 拖拽仍然有效（手动挪点是用户意图，不该被禁）
     *      · 不再有"落位动画"，图一打开就是最终形态
     */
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

    const simNodes: SimNode[] = nodes.map((n, idx) => {
      const isHub = hubIds.has(n.id);
      // ⚠️ 初始坐标就是后端给的 PCA 位置，**不加随机抖动**：
      //    随机偏移会让语义上完全重合的点散开，而它们在向量空间里本来就该在一起。
      //    锁定的初始位置同时作为回位弹簧的锚点（见 stepPhysics 里的 homeK）。
      const hx = (n.x - 0.5) * spreadX;
      const hy = (n.y - 0.5) * spreadY;
      return {
        data: n,
        x: hx,
        y: hy,
        homeX: hx,
        homeY: hy,
        vx: 0,
        vy: 0,
        baseRadius: isLarge ? (isHub ? 5.2 : 2.3 + (n.heat / 100) * 1.6) : isHub ? 6.0 : 3.6 + (n.heat / 100) * 2.4,
        isHub,
        phase: idx * 0.7,
      };
    });

    const nodeMap = new Map<number, SimNode>(simNodes.map((s) => [s.data.id, s]));

    /**
     * ⭐ 按**局部密度**收缩节点半径。
     *
     * 为什么需要（2026-12-08）：真实向量做 PCA 后是正态分布，中心天然很密
     * （实测半径 0.2 内挤了 32.5% 的点，而那片面积只占 16%）。
     * 这是数据本身的形状，不是投影缺陷 —— 强行把中心拉开反而会骗人。
     * 能做的是**视觉上降噪**：密集处的点画小一点，让重叠不那么糊，
     * 眼睛才分得清"这里是一团"而不是"这里是一坨白"。
     *
     * 做法：用均匀网格数每格里的点数，按格内点数的平方根倒数缩放半径。
     */
    if (simNodes.length > 200) {
      const CELL = 60;
      const cellCount = new Map<string, number>();
      for (const s of simNodes) {
        const k = `${Math.floor(s.x / CELL)},${Math.floor(s.y / CELL)}`;
        cellCount.set(k, (cellCount.get(k) || 0) + 1);
      }
      // 以中位密度为基准：比中位密的缩小，比中位疏的放大（有上下限）
      const counts = [...cellCount.values()].sort((a, b) => a - b);
      const median = counts[Math.floor(counts.length / 2)] || 1;
      for (const s of simNodes) {
        const k = `${Math.floor(s.x / CELL)},${Math.floor(s.y / CELL)}`;
        const c = cellCount.get(k) || 1;
        const scale = Math.max(0.55, Math.min(1.25, Math.sqrt(median / c)));
        s.baseRadius *= scale;
      }
    }

    const defaultZoom = isLarge ? 0.78 : 1.05;
    const cam = {
      x: 0,
      y: 0,
      tx: 0,
      ty: 0,
      zoom: defaultZoom * 0.9,
      tzoom: defaultZoom,
    };
    setZoomPct(Math.round(defaultZoom * 100));

    cameraCtrlRef.current = {
      zoomBy: (delta: number) => {
        cam.tzoom = Math.max(0.35, Math.min(2.6, cam.tzoom + delta));
        setZoomPct(Math.round(cam.tzoom * 100));
      },
      reset: () => {
        cam.tx = 0;
        cam.ty = 0;
        cam.tzoom = defaultZoom;
        setZoomPct(Math.round(defaultZoom * 100));
      },
    };

    // Debounced hover + smooth dimProgress prevents all screen flickering when moving across nodes
    let rawHoveredId: number | null = null;
    let rawHoverSince = 0;
    let settledFocusId: number | null = null;
    let dimProgress = 0;

    let draggedNode: SimNode | null = null;
    let panning = false;
    let panStart = { mx: 0, my: 0, cx: 0, cy: 0 };
    let lastClick = { id: -1, ts: 0 };

    function screenToWorld(sx: number, sy: number) {
      return {
        x: (sx - W / 2 - cam.x) / cam.zoom,
        y: (sy - H / 2 - cam.y) / cam.zoom,
      };
    }

    function pickNode(sx: number, sy: number): SimNode | null {
      const p = screenToWorld(sx, sy);
      let best: SimNode | null = null;
      let bestD = Infinity;
      for (const s of simNodes) {
        const hitR = s.baseRadius + 7 / cam.zoom;
        const d = Math.hypot(p.x - s.x, p.y - s.y);
        if (d <= hitR && d < bestD) {
          best = s;
          bestD = d;
        }
      }
      return best;
    }

    const onPointerDown = (e: PointerEvent) => {
      if (e.button !== 0) return;
      const hit = pickNode(e.clientX, e.clientY);
      if (hit) {
        const now = performance.now();
        if (lastClick.id === hit.data.id && now - lastClick.ts < 340) {
          onOpenRef.current(hit.data);
          lastClick = { id: -1, ts: 0 };
          return;
        }
        lastClick = { id: hit.data.id, ts: now };
        draggedNode = hit;
        settledFocusId = hit.data.id;
        canvas.style.cursor = 'grabbing';
      } else {
        panning = true;
        panStart = { mx: e.clientX, my: e.clientY, cx: cam.tx, cy: cam.ty };
        canvas.style.cursor = 'grabbing';
      }
    };

    const onPointerMove = (e: PointerEvent) => {
      if (draggedNode) {
        const p = screenToWorld(e.clientX, e.clientY);
        draggedNode.x = p.x;
        draggedNode.y = p.y;
        draggedNode.vx = 0;
        draggedNode.vy = 0;
        rawHoveredId = draggedNode.data.id;
        settledFocusId = draggedNode.data.id;
        return;
      }
      if (panning) {
        cam.tx = panStart.cx + (e.clientX - panStart.mx);
        cam.ty = panStart.cy + (e.clientY - panStart.my);
        return;
      }
      const hit = pickNode(e.clientX, e.clientY);
      const nextId = hit ? hit.data.id : null;
      if (nextId !== rawHoveredId) {
        rawHoveredId = nextId;
        rawHoverSince = performance.now();
      }
      canvas.style.cursor = hit ? 'pointer' : 'grab';
    };

    const onPointerUp = () => {
      // ⚠️ 手动拖拽过的点，把新位置定为它的 home：
      //    否则一松手回位弹簧会把它拽回原处，用户会觉得"拖不动"。
      //    这是用户意图，优先级高于自动布局。
      if (draggedNode) {
        draggedNode.homeX = draggedNode.x;
        draggedNode.homeY = draggedNode.y;
      }
      draggedNode = null;
      panning = false;
      canvas.style.cursor = rawHoveredId !== null ? 'pointer' : 'grab';
    };

    const onWheel = (e: WheelEvent) => {
      e.preventDefault();
      const factor = e.deltaY < 0 ? 1.12 : 0.89;
      const nextZoom = Math.max(0.35, Math.min(2.6, cam.tzoom * factor));
      cam.tzoom = nextZoom;
      setZoomPct(Math.round(nextZoom * 100));
    };

    canvas.addEventListener('pointerdown', onPointerDown);
    window.addEventListener('pointermove', onPointerMove);
    window.addEventListener('pointerup', onPointerUp);
    canvas.addEventListener('wheel', onWheel, { passive: false });

    let rafId = 0;
    const cutoffSq = isLarge ? 250 * 250 : 1000 * 1000;

    /**
     * ⭐ 物理强度按「节点密度」自适应衰减，让布局只在初始坐标附近轻微松绑。
     *
     * 为什么不再用固定常数（2026-12-08 改）：
     *   后端把 512 维向量投到二维后，坐标本身是好的（x sd=0.186、铺满 0.05~0.95）。
     *   但原来的固定系数（repulseK=2100 / gravityK=0.00042 / pull=0.0052）在 2700 点下
     *   会把整张图揉成一个均匀的球 —— 画面变成一张吓人的蜘蛛网，语义结构全丢。
     *
     * 现在的思路（用户的原话：「物理模拟就根据节点密度去控制在一个小范围里面」）：
     *   · 节点越多 ⇒ 每个点分到的空间越小 ⇒ 各项力按 1/sqrt(n) 衰减
     *   · 再加一层「回位弹簧」把每个点拉回它自己的初始坐标，
     *     强度随密度上升而上升 ⇒ 位移被限制在初始位置附近的一个小半径内
     *   · 结果：大图基本保持 PCA 形状、只有轻微抖动；小图仍然有活性
     */
    const densityScale = Math.max(1, Math.sqrt(simNodes.length / 40));
    const repulseK = (isLarge ? 2100 : 4800) / densityScale;
    const gravityK = (isLarge ? 0.00042 : 0.0012) / densityScale;
    // 回位强度：节点越多越"咬住"初始位置。上限 0.06，保证不会硬到完全不动。
    const homeK = Math.min(0.06, 0.0012 * densityScale * densityScale);
    // 允许的最大偏移（世界坐标单位）。密度越高，允许的抖动越小。
    const maxDrift = Math.max(18, 260 / densityScale);

    function stepPhysics() {
      for (let i = 0; i < simNodes.length; i++) {
        const a = simNodes[i];
        for (let j = i + 1; j < simNodes.length; j++) {
          const b = simNodes[j];
          const dx = b.x - a.x;
          const dy = b.y - a.y;
          const distSq = dx * dx + dy * dy + 0.01;
          if (distSq > cutoffSq) continue;
          const dist = Math.sqrt(distSq);
          const repulse = repulseK / distSq;
          const fx = (dx / dist) * repulse;
          const fy = (dy / dist) * repulse;
          if (a !== draggedNode) {
            a.vx -= fx;
            a.vy -= fy;
          }
          if (b !== draggedNode) {
            b.vx += fx;
            b.vy += fy;
          }
        }
      }

      for (const e of edges) {
        const a = nodeMap.get(e.src);
        const b = nodeMap.get(e.dst);
        if (!a || !b) continue;
        const dx = b.x - a.x;
        const dy = b.y - a.y;
        const dist = Math.hypot(dx, dy) || 1;
        // ⚠️ 布局带 `layoutLocked` 时**不能用固定 targetDist**：
        //    弹簧会强行把每对相连的点拉到同一个距离上，等于抹掉 PCA 算出来的相对远近
        //    （这正是画面变成均匀球体的原因之一）。
        //    锁定布局下弹簧强度再按密度衰减，只起"别让相连点飘走"的弱约束作用。
        const targetDist = isLarge
          ? e.kind === 'semantic'
            ? 245
            : e.kind === 'abstract_of'
              ? 190
              : 86
          : e.kind === 'semantic'
            ? 148
            : 108;
        const basePull = layoutLocked
          ? (isLarge ? 0.0052 : 0.008) / (densityScale * densityScale)
          : isLarge
            ? 0.0052
            : 0.008;
        const pull = (dist - targetDist) * basePull * e.weight;
        const fx = (dx / dist) * pull;
        const fy = (dy / dist) * pull;
        if (a !== draggedNode) {
          a.vx += fx;
          a.vy += fy;
        }
        if (b !== draggedNode) {
          b.vx -= fx;
          b.vy -= fy;
        }
      }

      for (const n of simNodes) {
        if (n === draggedNode) continue;
        // 全局轻微向心（避免整图飘出视野）—— 密度越高越弱
        n.vx += -n.x * gravityK * 0.35;
        n.vy += -n.y * gravityK * 0.35;
        // ⭐ 回位弹簧：把它拉回自己的初始（PCA）坐标。
        //    这是"物理只在一个小范围里活动"的核心手段 ——
        //    别的力再怎么推，位移都会被这条弹簧收回来。
        n.vx += (n.homeX - n.x) * homeK;
        n.vy += (n.homeY - n.y) * homeK;
        n.vx *= 0.85;
        n.vy *= 0.85;
        n.x += n.vx;
        n.y += n.vy;
        // 硬上限：偏移超过 maxDrift 就夹住，并把速度清零（防抖）
        const dx = n.x - n.homeX;
        const dy = n.y - n.homeY;
        const d2 = dx * dx + dy * dy;
        if (d2 > maxDrift * maxDrift) {
          const d = Math.sqrt(d2);
          n.x = n.homeX + (dx / d) * maxDrift;
          n.y = n.homeY + (dy / d) * maxDrift;
          n.vx = 0;
          n.vy = 0;
        }
      }
    }

    function render(now: number) {
      stepPhysics();

      // Settle hover after 90ms so sweeping pointer across nodes never triggers jarring flashes
      if (draggedNode) {
        settledFocusId = draggedNode.data.id;
      } else if (rawHoveredId !== null) {
        if (now - rawHoverSince >= 90) {
          settledFocusId = rawHoveredId;
        }
      } else if (now - rawHoverSince >= 110) {
        settledFocusId = null;
      }

      const targetDim = settledFocusId !== null ? 1 : 0;
      dimProgress += (targetDim - dimProgress) * 0.1;

      cam.x += (cam.tx - cam.x) * 0.14;
      cam.y += (cam.ty - cam.y) * 0.14;
      cam.zoom += (cam.tzoom - cam.zoom) * 0.14;

      ctx!.clearRect(0, 0, W, H);
      ctx!.save();
      ctx!.translate(W / 2 + cam.x, H / 2 + cam.y);
      ctx!.scale(cam.zoom, cam.zoom);

      const q = searchRef.current;
      const matchedIds = new Set<number>();
      if (q) {
        for (const s of simNodes) {
          if (s.data.title.toLowerCase().includes(q) || s.data.category.toLowerCase().includes(q)) {
            matchedIds.add(s.data.id);
          }
        }
      }

      const focusId = settledFocusId;
      const neighborIds = new Set<number>();
      if (focusId !== null) {
        neighborIds.add(focusId);
        for (const e of edges) {
          if (e.src === focusId) neighborIds.add(e.dst);
          if (e.dst === focusId) neighborIds.add(e.src);
        }
      }

      const timeSec = now * 0.001;
      const isLight = document.documentElement.dataset.theme === 'light';
      const activePalette = isLight ? LIGHT_CLUSTER_PALETTE : CLUSTER_PALETTE;

      /**
       * ⭐ 边的显示门槛：大图只画"足够强"的边。
       *
       * ⚠️ 为什么必须做（2026-12-08）：全量 2705 点时边有 8100+ 条，
       *    而且这批向量的余弦普遍偏高（中位 0.72），全画出来就是一张
       *    密不透风的蜘蛛网 —— 视觉上完全看不出结构，反而是噪音。
       *
       * 分级策略：
       *   · 无关/不过门槛的边：不画（但悬停某个点时，它自己的边照常亮起来）
       *   · 门槛按节点数抬高：点越多，只留最强的那些
       *   · 低权重边用更低的 alpha，让强边自然凸显
       */
      const edgeGate =
        simNodes.length > 1200 ? 0.70 : simNodes.length > 400 ? 0.66 : simNodes.length > 120 ? 0.62 : 0;

      // 1. Draw subtle hairline edges (gentle dim interpolation, never flashes)
      for (const e of edges) {
        const a = nodeMap.get(e.src);
        const b = nodeMap.get(e.dst);
        if (!a || !b) continue;

        const isActive = focusId !== null && (e.src === focusId || e.dst === focusId);
        // 门槛：非悬停的弱边直接不画
        if (!isActive && edgeGate > 0 && e.weight < edgeGate) continue;
        const searchDim = q !== '' && !matchedIds.has(e.src) && !matchedIds.has(e.dst);
        // 权重越高越显眼（0.55→0.4x，1.0→1.0x）
        const weightBoost = isActive ? 1 : Math.max(0.35, Math.min(1, (e.weight - edgeGate) * 3 + 0.35));
        const baseEdgeAlpha = (isLight ? 0.17 : 0.11) * weightBoost;
        const alpha = isActive
          ? (isLight ? 0.24 : 0.12) + dimProgress * (isLight ? 0.52 : 0.44)
          : searchDim
            ? (isLight ? 0.05 : 0.03)
            : baseEdgeAlpha - dimProgress * (isLight ? 0.09 : 0.055);

        ctx!.save();
        ctx!.beginPath();
        if (e.kind === 'semantic') {
          ctx!.setLineDash([3, 5]);
        }
        ctx!.moveTo(a.x, a.y);
        ctx!.lineTo(b.x, b.y);
        ctx!.strokeStyle = isActive
          ? isLight
            ? `rgba(37, 99, 235, ${alpha.toFixed(3)})`
            : `rgba(159, 202, 255, ${alpha.toFixed(3)})`
          : isLight
            ? `rgba(15, 23, 42, ${alpha.toFixed(3)})`
            : `rgba(255, 255, 255, ${alpha.toFixed(3)})`;
        ctx!.lineWidth = (isActive ? 1.35 : 0.85) / cam.zoom;
        ctx!.stroke();
        ctx!.restore();

        if (isActive && dimProgress > 0.35) {
          const pulseT = (timeSec * 0.55 + (e.src % 7) * 0.17) % 1;
          const px = a.x + (b.x - a.x) * pulseT;
          const py = a.y + (b.y - a.y) * pulseT;
          ctx!.beginPath();
          ctx!.arc(px, py, 1.8 / cam.zoom, 0, Math.PI * 2);
          ctx!.fillStyle = isLight
            ? `rgba(37, 99, 235, ${(0.88 * dimProgress).toFixed(2)})`
            : `rgba(255, 255, 255, ${(0.75 * dimProgress).toFixed(2)})`;
          ctx!.fill();
        }
      }

      // 2. Draw crisp, refined star nodes (monochrome silver in dark / slate-cobalt in light)
      for (const s of simNodes) {
        const isHovered = focusId === s.data.id;
        const isNeighbor = neighborIds.has(s.data.id);
        const isMatch = matchedIds.has(s.data.id);
        const searchDim = q !== '' && !isMatch;

        // ⭐ 遗忘区：`active` 以外都是沉降过的条目，用一套明显更暗、
        //    更灰的颜色，并且画得更小更淡 —— 让人一眼看出"这些是旧账"。
        //    用户的原话是「遗忘区的跟正常的颜色要区分」。
        const sunk = (s.data.status ?? 'active') !== 'active';

        const palette = activePalette[s.data.cluster % activePalette.length];
        let r = s.baseRadius + (isHovered ? 1.8 * dimProgress : isMatch ? 1.4 : 0);
        if (sunk) r *= 0.72;
        const nodeAlpha = searchDim
          ? 0.2
          : isHovered || isNeighbor || isMatch
            ? 1
            : (sunk ? 0.55 : 1) * (1 - dimProgress * 0.5);

        if ((s.isHub || isHovered || isMatch) && !searchDim && !sunk) {
          const haloR = r * (isHovered ? 3.4 : 2.3);
          const grad = ctx!.createRadialGradient(s.x, s.y, r * 0.3, s.x, s.y, haloR);
          grad.addColorStop(
            0,
            isHovered
              ? isLight
                ? 'rgba(37, 99, 235, 0.30)'
                : 'rgba(159, 202, 255, 0.36)'
              : palette.halo,
          );
          grad.addColorStop(1, 'rgba(0, 0, 0, 0)');
          ctx!.save();
          ctx!.globalAlpha = nodeAlpha;
          ctx!.beginPath();
          ctx!.arc(s.x, s.y, haloR, 0, Math.PI * 2);
          ctx!.fillStyle = grad;
          ctx!.fill();
          ctx!.restore();
        }

        ctx!.save();
        ctx!.globalAlpha = nodeAlpha;
        ctx!.beginPath();
        ctx!.arc(s.x, s.y, r, 0, Math.PI * 2);
        ctx!.fillStyle = isHovered
          ? isLight
            ? '#0F172A'
            : '#FFFFFF'
          : isMatch
            ? isLight
              ? '#2563EB'
              : '#9FCAFF'
            : // 遗忘区：暖褐灰（暗色主题）/ 冷灰（浅色主题），
              // 刻意不用 cluster 调色板 —— 那一套是"活着"的条目的颜色
              sunk
              ? isLight
                ? 'rgba(120, 113, 108, 0.75)'
                : 'rgba(120, 106, 96, 0.72)'
              : palette.core;
        ctx!.fill();
        ctx!.restore();
      }

      ctx!.restore();

      // 3. Draw Labels in crisp screen space with collision avoidance (ZERO overlapping text!)
      const placedBoxes: Array<{ x1: number; y1: number; x2: number; y2: number }> = [];
      const collides = (x1: number, y1: number, x2: number, y2: number) =>
        placedBoxes.some((b) => !(x2 < b.x1 || x1 > b.x2 || y2 < b.y1 || y1 > b.y2));

      // Priority order: hovered node -> search matches -> cluster hubs -> zoomed-in detail nodes
      const labelCandidates: Array<{ s: SimNode; text: string; priority: number }> = [];
      for (const s of simNodes) {
        const isHovered = focusId === s.data.id;
        const isMatch = matchedIds.has(s.data.id);
        if (isHovered) {
          labelCandidates.push({ s, text: truncateLabel(s.data.title, 28), priority: 0 });
        } else if (isMatch) {
          labelCandidates.push({ s, text: truncateLabel(s.data.title, 18), priority: 1 });
        } else if (s.isHub && q === '') {
          const shortCat = s.data.category.split(/[\\/]/).pop() || s.data.category;
          labelCandidates.push({ s, text: truncateLabel(shortCat, 12), priority: 2 });
        } else if (cam.zoom >= 1.38 && q === '') {
          labelCandidates.push({ s, text: truncateLabel(s.data.title, 14), priority: 3 });
        }
      }
      labelCandidates.sort((a, b) => a.priority - b.priority);

      for (const item of labelCandidates) {
        const sx = W / 2 + cam.x + item.s.x * cam.zoom;
        const sy = H / 2 + cam.y + item.s.y * cam.zoom;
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
          ctx!.save();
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
          ctx!.restore();
        } else {
          ctx!.save();
          ctx!.globalAlpha = item.priority === 2 ? (isLight ? 0.88 : 0.78) - dimProgress * 0.25 : (isLight ? 0.76 : 0.62) - dimProgress * 0.25;
          ctx!.fillStyle = isLight ? '#1E293B' : '#E6E9F2';
          ctx!.textAlign = 'center';
          ctx!.textBaseline = 'middle';
          ctx!.fillText(item.text, sx, ly);
          ctx!.restore();
        }
      }

      rafId = requestAnimationFrame(render);
    }

    rafId = requestAnimationFrame(render);
    return () => {
      cancelAnimationFrame(rafId);
      window.removeEventListener('resize', resize);
      canvas.removeEventListener('pointerdown', onPointerDown);
      window.removeEventListener('pointermove', onPointerMove);
      window.removeEventListener('pointerup', onPointerUp);
      canvas.removeEventListener('wheel', onWheel);
    };
  }, [nodes, edges]);

  return (
    <div style={{ position: 'fixed', inset: 0, pointerEvents: 'auto' }}>
      <canvas
        ref={canvasRef}
        style={{
          width: '100%',
          height: '100%',
          display: 'block',
          cursor: 'grab',
        }}
      />

      {/* Bottom-Left Compact Search & Zoom Controls */}
      <div
        className="glass-island enter-bottom"
        style={{
          position: 'fixed',
          bottom: 20,
          left: '50%',
          transform: 'translateX(-50%)',
          padding: '6px 10px',
          borderRadius: 999,
          display: 'flex',
          alignItems: 'center',
          gap: 8,
          zIndex: 25,
        }}
      >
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
        {/* 图例：说明两种点的区别（用户要求遗忘区要和正常条目区分开） */}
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
    </div>
  );
}
