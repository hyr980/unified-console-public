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
      return {
        data: n,
        x: (n.x - 0.5) * spreadX + (Math.random() - 0.5) * 16,
        y: (n.y - 0.5) * spreadY + (Math.random() - 0.5) * 16,
        vx: (n.x - 0.5) * 1.4,
        vy: (n.y - 0.5) * 1.4,
        baseRadius: isLarge ? (isHub ? 5.2 : 2.3 + (n.heat / 100) * 1.6) : isHub ? 6.0 : 3.6 + (n.heat / 100) * 2.4,
        isHub,
        phase: idx * 0.7,
      };
    });

    const nodeMap = new Map<number, SimNode>(simNodes.map((s) => [s.data.id, s]));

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
    const repulseK = isLarge ? 2100 : 4800;
    const gravityK = isLarge ? 0.00042 : 0.0012;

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
        const targetDist = isLarge
          ? e.kind === 'semantic'
            ? 245
            : e.kind === 'abstract_of'
              ? 190
              : 86
          : e.kind === 'semantic'
            ? 148
            : 108;
        const pull = (dist - targetDist) * (isLarge ? 0.0052 : 0.008) * e.weight;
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
        n.vx += -n.x * gravityK;
        n.vy += -n.y * gravityK;
        n.vx *= 0.85;
        n.vy *= 0.85;
        n.x += n.vx;
        n.y += n.vy;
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

      // 1. Draw subtle hairline edges (gentle dim interpolation, never flashes)
      for (const e of edges) {
        const a = nodeMap.get(e.src);
        const b = nodeMap.get(e.dst);
        if (!a || !b) continue;

        const isActive = focusId !== null && (e.src === focusId || e.dst === focusId);
        const searchDim = q !== '' && !matchedIds.has(e.src) && !matchedIds.has(e.dst);
        const baseEdgeAlpha = isLight ? 0.17 : 0.11;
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
