import { useEffect, useMemo, useRef, useState } from 'react';
import type { GitBranch, GitCommit } from '../api/types';

interface GitGraphCanvasProps {
  commits: GitCommit[];
  branches: GitBranch[];
  /** 工作区有未提交改动 → 画一个虚化节点 */
  dirty: boolean;
  onOpenCommit: (sha: string) => void;
}

/**
 * Git 提交图画布（2026-12-09）。
 *
 * ⚠️ **不是力导向**：交接第 4 条明确「不套物理模拟，节点不漂移」。
 * 这是 DAG 布局 —— 左旧右新、固定分支轨道、连线按真实父提交关系。
 * 所以不复用 `graphPhysics.ts`。
 *
 * 视觉沿用向量图谱那套：圆点 + 径向渐变柔光 + 细边（0.85px）。
 *
 * 交互：滚轮缩放、拖空白平移、悬停高亮、双击打开该次改动。
 * 静止时不重绘（只在数据或视图变化时画一次）。
 */

const ROW_H = 34;
const LANE_W = 34;
const PAD = 28;
const NODE_R = 5;

/** 轨道分配：每个分支占一条道，同一提交的后继尽量留在同一条道。 */
function assignLanes(commits: GitCommit[], branches: GitBranch[]): Map<string, number> {
  const laneOf = new Map<string, number>();
  // 先给每个分支头分配独立轨道（按名字排序，保证每次渲染结果一致）
  const sorted = [...branches].sort((a, b) => a.name.localeCompare(b.name));
  sorted.forEach((b, i) => {
    if (!laneOf.has(b.head)) laneOf.set(b.head, i);
  });
  // 按时间从新到旧遍历：子节点已有轨道则父节点跟着走同一条，否则新开
  let next = sorted.length;
  for (const c of commits) {
    if (!laneOf.has(c.sha)) laneOf.set(c.sha, next++);
    const myLane = laneOf.get(c.sha)!;
    c.parents.forEach((p, idx) => {
      if (!laneOf.has(p)) {
        // 第一个父提交跟着子提交走（主线），其余父提交开新道（合并进来的分支）
        laneOf.set(p, idx === 0 ? myLane : next++);
      }
    });
  }
  return laneOf;
}

export function GitGraphCanvas({ commits, branches, dirty, onOpenCommit }: GitGraphCanvasProps) {
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const wrapRef = useRef<HTMLDivElement | null>(null);
  const [hoverSha, setHoverSha] = useState<string | null>(null);
  const [view, setView] = useState({ zoom: 1, x: 0, y: 0 });
  const dragRef = useRef<{ startX: number; startY: number; vx: number; vy: number } | null>(null);

  // 布局：提交按时间从新到旧排成行，x 由轨道决定
  const layout = useMemo(() => {
    const lanes = assignLanes(commits, branches);
    const pos = new Map<string, { x: number; y: number; lane: number }>();
    const laneCount = Math.max(1, ...Array.from(lanes.values()).map((l) => l + 1));
    commits.forEach((c, row) => {
      const lane = lanes.get(c.sha) ?? 0;
      pos.set(c.sha, {
        // 左旧右新：新的在右边（x 大），所以 x 随行号递减
        x: PAD + (laneCount - 1 - lane) * LANE_W,
        y: PAD + row * ROW_H,
        lane,
      });
    });
    const width = PAD * 2 + Math.max(laneCount, 1) * LANE_W;
    const height = PAD * 2 + commits.length * ROW_H + (dirty ? ROW_H : 0);
    return { pos, width, height, laneCount };
  }, [commits, branches, dirty]);

  const isLight = useMemo(
    () => document.documentElement.dataset.theme === 'light',
    [],
  );

  useEffect(() => {
    const cv = canvasRef.current;
    const wrap = wrapRef.current;
    if (!cv || !wrap) return;
    const ctx = cv.getContext('2d');
    if (!ctx) return;

    const W = Math.max(1, wrap.clientWidth);
    const H = Math.max(1, wrap.clientHeight);
    const dpr = Math.min(window.devicePixelRatio || 1, 2);
    cv.width = Math.round(W * dpr);
    cv.height = Math.round(H * dpr);
    cv.style.width = `${W}px`;
    cv.style.height = `${H}px`;

    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    ctx.clearRect(0, 0, W, H);
    ctx.save();
    ctx.translate(view.x, view.y);
    ctx.scale(view.zoom, view.zoom);

    const edgeColor = isLight ? 'rgba(15, 23, 42, 0.22)' : 'rgba(255, 255, 255, 0.16)';
    const edgeActive = isLight ? 'rgba(37, 99, 235, 0.72)' : 'rgba(159, 202, 255, 0.72)';
    const dotColor = isLight ? '#0F172A' : '#FFFFFF';
    const dotActive = isLight ? '#2563EB' : '#9FCAFF';
    const halo = isLight ? 'rgba(37, 99, 235, 0.30)' : 'rgba(159, 202, 255, 0.36)';

    // 边：按真实父提交关系连
    ctx.lineWidth = 0.85 / view.zoom;
    for (const c of commits) {
      const p = layout.pos.get(c.sha);
      if (!p) continue;
      for (const parent of c.parents) {
        const q = layout.pos.get(parent);
        if (!q) continue;
        const active = hoverSha === c.sha || hoverSha === parent;
        ctx.beginPath();
        ctx.moveTo(p.x, p.y);
        // 拐一下更像 git 图：先横再竖
        ctx.bezierCurveTo(p.x, (p.y + q.y) / 2, q.x, (p.y + q.y) / 2, q.x, q.y);
        ctx.strokeStyle = active ? edgeActive : edgeColor;
        ctx.lineWidth = (active ? 1.35 : 0.85) / view.zoom;
        ctx.stroke();
      }
    }

    // 节点
    for (const c of commits) {
      const p = layout.pos.get(c.sha);
      if (!p) continue;
      const hovered = hoverSha === c.sha;
      const r = NODE_R + (hovered ? 1.8 : 0);

      if (hovered) {
        const haloR = r * 3.4;
        const grad = ctx.createRadialGradient(p.x, p.y, r * 0.3, p.x, p.y, haloR);
        grad.addColorStop(0, halo);
        grad.addColorStop(1, 'rgba(0, 0, 0, 0)');
        ctx.beginPath();
        ctx.arc(p.x, p.y, haloR, 0, Math.PI * 2);
        ctx.fillStyle = grad;
        ctx.fill();
      }

      ctx.beginPath();
      ctx.arc(p.x, p.y, r, 0, Math.PI * 2);
      ctx.fillStyle = hovered ? dotActive : dotColor;
      ctx.fill();
    }

    // 未提交改动：虚化节点（交接第 4 条）
    if (dirty && commits.length > 0) {
      const top = layout.pos.get(commits[0].sha);
      if (top) {
        const x = top.x;
        const y = PAD + commits.length * ROW_H;
        ctx.beginPath();
        ctx.arc(x, y, NODE_R, 0, Math.PI * 2);
        ctx.fillStyle = isLight ? 'rgba(15, 23, 42, 0.28)' : 'rgba(255, 255, 255, 0.28)';
        ctx.fill();
        ctx.setLineDash([2, 3]);
        ctx.strokeStyle = isLight ? 'rgba(15, 23, 42, 0.5)' : 'rgba(255, 255, 255, 0.5)';
        ctx.lineWidth = 0.85 / view.zoom;
        ctx.stroke();
        ctx.setLineDash([]);
      }
    }

    ctx.restore();

    // 提交标题文字（不随缩放变形，固定字号）
    ctx.font = '12px -apple-system, "Segoe UI", sans-serif';
    ctx.textBaseline = 'middle';
    for (const c of commits) {
      const p = layout.pos.get(c.sha);
      if (!p) continue;
      const sx = p.x * view.zoom + view.x + 14;
      const sy = p.y * view.zoom + view.y;
      if (sy < -20 || sy > H + 20) continue; // 视口外不画
      ctx.fillStyle = hoverSha === c.sha
        ? (isLight ? '#0F172A' : '#FFFFFF')
        : (isLight ? 'rgba(15, 23, 42, 0.62)' : 'rgba(255, 255, 255, 0.62)');
      const text = `${c.short}  ${c.subject}`;
      ctx.fillText(text.length > 78 ? `${text.slice(0, 77)}…` : text, sx, sy);
    }
  }, [commits, layout, hoverSha, view, isLight, dirty]);

  /** 屏幕坐标 → 命中的提交（只判节点附近）。 */
  function hitTest(clientX: number, clientY: number): string | null {
    const cv = canvasRef.current;
    if (!cv) return null;
    const rect = cv.getBoundingClientRect();
    const wx = (clientX - rect.left - view.x) / view.zoom;
    const wy = (clientY - rect.top - view.y) / view.zoom;
    for (const c of commits) {
      const p = layout.pos.get(c.sha);
      if (!p) continue;
      const dx = wx - p.x;
      const dy = wy - p.y;
      if (dx * dx + dy * dy <= (NODE_R + 5) * (NODE_R + 5)) return c.sha;
      // 标题那一行也算命中（用户多半点文字）
      if (wy > p.y - ROW_H / 2 && wy < p.y + ROW_H / 2 && wx > p.x) return c.sha;
    }
    return null;
  }

  return (
    <div
      ref={wrapRef}
      style={{ position: 'absolute', inset: 0, overflow: 'hidden', borderRadius: 'var(--radius-sm)' }}
    >
      <canvas
        ref={canvasRef}
        style={{ display: 'block', cursor: hoverSha ? 'pointer' : 'grab' }}
        onMouseMove={(e) => {
          if (dragRef.current) {
            setView((v) => ({
              ...v,
              x: dragRef.current!.vx + (e.clientX - dragRef.current!.startX),
              y: dragRef.current!.vy + (e.clientY - dragRef.current!.startY),
            }));
            return;
          }
          setHoverSha(hitTest(e.clientX, e.clientY));
        }}
        onMouseDown={(e) => {
          dragRef.current = { startX: e.clientX, startY: e.clientY, vx: view.x, vy: view.y };
        }}
        onMouseUp={() => {
          dragRef.current = null;
        }}
        onMouseLeave={() => {
          dragRef.current = null;
          setHoverSha(null);
        }}
        onDoubleClick={(e) => {
          const sha = hitTest(e.clientX, e.clientY);
          if (sha) onOpenCommit(sha);
        }}
        onWheel={(e) => {
          e.preventDefault();
          const factor = e.deltaY < 0 ? 1.12 : 0.89;
          setView((v) => ({ ...v, zoom: Math.min(3, Math.max(0.35, v.zoom * factor)) }));
        }}
      />
      {hoverSha && (() => {
        const c = commits.find((x) => x.sha === hoverSha);
        if (!c) return null;
        return (
          <div
            className="glass-island-strong"
            style={{
              position: 'absolute',
              left: 12,
              bottom: 12,
              padding: '8px 12px',
              borderRadius: 'var(--radius-control)',
              fontSize: 11.5,
              pointerEvents: 'none',
              maxWidth: '70%',
            }}
          >
            <div style={{ fontWeight: 600, marginBottom: 3 }}>{c.subject}</div>
            <div className="mono" style={{ color: 'var(--text-secondary)' }}>
              {c.short} · {c.author} · {c.date}
            </div>
            <div style={{ color: 'var(--text-muted)', marginTop: 2 }}>双击看这次改动</div>
          </div>
        );
      })()}
      {dirty && (
        <div className="mono" style={{ position: 'absolute', right: 12, bottom: 12, fontSize: 11, color: 'var(--text-muted)', pointerEvents: 'none' }}>
          ◌ 虚化节点 = 未提交
        </div>
      )}
    </div>
  );
}
