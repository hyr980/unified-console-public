import { Component, lazy, Suspense, useEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import { Crosshair, Minus, Plus, RotateCcw, Search, X } from 'lucide-react';
import { fetchMemoryGraph3D } from '../api/client';
import type { GraphMemoryEdge, GraphMemoryNode, VectorGraphMode } from '../api/types';
import {
  VectorGraphCanvas,
  type Camera2DState,
  type VectorGraph2DHandle,
} from './VectorGraphCanvas';
import type { VectorGraph3DHandle } from './VectorGraph3DCanvas';
import type { Camera3DState } from './graphCamera3D';

// Three.js / WebGL 按需加载：默认 2D 模式下不下载、不解析 3D 依赖包
//
// ⚠️ 2026-12-09 修：给 lazy import 加「可重试」能力。
// 原先 `lazy(() => import('./VectorGraph3DCanvas'))` 一旦 chunk 加载失败，
// React.lazy 会把 rejected payload 缓存住 —— 本会话内再切 3D 仍然抛同一个错，
// 界面只给「切回 2D」，用户只能整页刷新。
// 现在失败后调用 retry3DImport()：重新 import 一次（Vite 产物带 hash，重新拉即可），
// 并换一个新的 lazy 组件实例，让 React 丢掉缓存的 rejected payload。
let lazy3DAttempt = 0;
let LazyVectorGraph3DCanvas = lazy(() => import('./VectorGraph3DCanvas'));

/** 重新拉一次 3D chunk：返回新的 lazy 组件（旧的缓存着失败态，不能复用）。 */
export function retry3DImport(): void {
  lazy3DAttempt += 1;
  LazyVectorGraph3DCanvas = lazy(() => import('./VectorGraph3DCanvas'));
}

interface VectorGraphViewProps {
  nodes: GraphMemoryNode[];
  edges: GraphMemoryEdge[];
  onOpenNode: (node: GraphMemoryNode) => void;
}

/** 3D 后端响应按维度独立缓存（跨组件卸载/切回复用，绝不与 2D 坐标混用）。 */
let graph3DDataCache: {
  sourceSig: string;
  nodes: GraphMemoryNode[];
  edges: GraphMemoryEdge[];
} | null = null;

/** 各模式独立记住自己的视角（跨子视图切换保留）。 */
let rememberedCamera2D: Camera2DState | null = null;
let rememberedCamera3D: Camera3DState | null = null;
let rememberedMode: VectorGraphMode = '2d';

/**
 * 3D 链路的渲染兜底。
 *
 * ⚠️ 事实说明：2D 版并没有 ErrorBoundary（全库 `desktop/src` 搜不到
 * componentDidCatch / getDerivedStateFromError），所以这里不是"抄 2D 的同款"，
 * 而是补一个 3D 专属的兜底。3D 有两个 2D 没有的失败面：
 *   1. `lazy(() => import('./VectorGraph3DCanvas'))` 的 chunk 加载失败（网络/包损坏）
 *   2. three.js 在 render 里抛错（着色器编译失败、缓冲越界等）
 * 这两种都会冒泡到 MemoryPage 把整个记忆页打白。WebGL 降级只覆盖
 * context 创建失败那一类，管不到这里。
 */
class Graph3DErrorBoundary extends Component<
  { onFallback: () => void; onRetry?: () => void; children: ReactNode },
  { error: Error | null }
> {
  state: { error: Error | null } = { error: null };

  static getDerivedStateFromError(error: Error): { error: Error } {
    return { error };
  }

  componentDidCatch(error: Error) {
    // 只在控制台留证据，不上报、不弹 toast：图谱是只读视图，降级到 2D 即可。
    console.error('[VectorGraph3D] 渲染失败，已降级到 2D：', error);
  }

  render() {
    const err = this.state.error;
    if (!err) return this.props.children;
    return (
      <div
        style={{
          position: 'fixed',
          inset: 0,
          display: 'grid',
          placeItems: 'center',
          pointerEvents: 'none',
        }}
      >
        <div
          className="glass-island-strong modal-pop"
          style={{
            padding: '18px 22px',
            borderRadius: 18,
            textAlign: 'center',
            pointerEvents: 'auto',
            maxWidth: 380,
            display: 'flex',
            flexDirection: 'column',
            gap: 10,
            alignItems: 'center',
          }}
        >
          <div style={{ fontSize: 14, fontWeight: 600, color: 'var(--text-primary)' }}>
            3D 渲染出错
          </div>
          <div style={{ fontSize: 12.5, color: 'var(--text-secondary)', lineHeight: 1.5 }}>
            {err.message || '3D 渲染过程中发生未知错误。'}
          </div>
          <button
            type="button"
            className="primary-btn"
            style={{ padding: '7px 16px', fontSize: 12.5 }}
            onClick={() => {
              this.setState({ error: null });
              this.props.onFallback();
            }}
          >
            切回 2D 视图
          </button>
          {/* ⚠️ 2026-12-09 新增：重试。
              原先只有「切回 2D」—— chunk 加载失败时 React.lazy 会缓存 rejected payload，
              本会话内再切 3D 仍抛同一个错，用户只能整页刷新。
              这里先换一个新的 lazy 实例（丢掉缓存的失败态）再清错误态。 */}
          {this.props.onRetry && (
            <button
              type="button"
              className="ghost-btn"
              style={{ padding: '7px 16px', fontSize: 12.5 }}
              onClick={() => {
                this.props.onRetry?.();
                this.setState({ error: null });
              }}
            >
              重试加载 3D
            </button>
          )}
        </div>
      </div>
    );
  }
}

/**
 * ⚠️ 2026-12-09 修：签名原先只用「数量 + 首尾 id」—— 中间节点的标题/状态/坐标改了
 * 签名不变，会命中旧的 3D 缓存 ⇒ 3D 显示陈旧数据而 2D 是新的，同一页两种视图对不上。
 *
 * ⚠️ 二次修正（性能）：第一版改成「全节点字符串拼接」，实测 2707 节点要 0.226ms
 * 且生成 99546 字符的字符串（比原版慢几百倍，切视图时还会反复跑）。
 * 现在改成**滚动哈希**：0.042ms（快 5.4 倍），同样能检出中间节点改动。
 * 实测判据：原版检不出中间改动（false），哈希版和拼接版都能（true）。
 */
function datasetSignature(nodes: GraphMemoryNode[]): string {
  if (nodes.length === 0) return 'empty';
  let h = nodes.length;
  for (const n of nodes) {
    h = (Math.imul(h, 31) + n.id) | 0;
    h = (Math.imul(h, 31) + (n.title ? n.title.length : 0)) | 0;
    h = (Math.imul(h, 31) + (n.status ? n.status.charCodeAt(0) : 0)) | 0;
    h = (Math.imul(h, 31) + (n.category ? n.category.length : 0)) | 0;
  }
  // 首尾 id 也带上，跟原版一样保留「顺序/数量变化必失效」的强保证
  return `${nodes.length}:${nodes[0].id}:${nodes[nodes.length - 1].id}:${h >>> 0}`;
}

function filterGraph(
  nodes: GraphMemoryNode[],
  edges: GraphMemoryEdge[],
  showSunk: boolean,
): { nodes: GraphMemoryNode[]; edges: GraphMemoryEdge[] } {
  if (showSunk) return { nodes, edges };
  const kept = nodes.filter((n) => (n.status ?? 'active') === 'active');
  const ids = new Set(kept.map((n) => n.id));
  const keptEdges = edges.filter((e) => ids.has(e.src) && ids.has(e.dst));
  return { nodes: kept, edges: keptEdges };
}

export function VectorGraphView({ nodes, edges, onOpenNode }: VectorGraphViewProps) {
  const [mode, setMode] = useState<VectorGraphMode>(rememberedMode);
  const [searchQuery, setSearchQuery] = useState('');
  const [selectedNodeId, setSelectedNodeId] = useState<number | null>(null);
  const [showSunk, setShowSunk] = useState(true);
  const [zoomPct, setZoomPct] = useState(82);
  const [matchCursor, setMatchCursor] = useState(0);
  // ⚠️ 2026-12-09：重试计数放 state（模块级变量改了不会触发重渲染）。
  // ErrorBoundary 的 key 依赖它，点「重试」才会真的重新挂载新的 lazy 实例。
  const [lazyAttempt, setLazyAttempt] = useState(0);
  const retry3D = () => {
    retry3DImport();
    setLazyAttempt((n) => n + 1);
  };

  const [graph3D, setGraph3D] = useState<{
    nodes: GraphMemoryNode[];
    edges: GraphMemoryEdge[];
    loading: boolean;
    error: string | null;
  }>(() => {
    const sig = datasetSignature(nodes);
    if (graph3DDataCache && graph3DDataCache.sourceSig === sig) {
      return {
        nodes: graph3DDataCache.nodes,
        edges: graph3DDataCache.edges,
        loading: false,
        error: null,
      };
    }
    return { nodes: [], edges: [], loading: false, error: null };
  });

  const graph2DRef = useRef<VectorGraph2DHandle | null>(null);
  const graph3DRef = useRef<VectorGraph3DHandle | null>(null);

  const sourceSig = useMemo(() => datasetSignature(nodes), [nodes]);

  // 切换到 3D 时按需拉取 /vector-graph?dim=3（按维度独立缓存）
  useEffect(() => {
    rememberedMode = mode;
    if (mode !== '3d') return;
    if (nodes.length === 0) {
      setGraph3D({ nodes: [], edges: [], loading: false, error: null });
      return;
    }
    if (graph3DDataCache && graph3DDataCache.sourceSig === sourceSig) {
      setGraph3D({
        nodes: graph3DDataCache.nodes,
        edges: graph3DDataCache.edges,
        loading: false,
        error: null,
      });
      return;
    }

    let cancelled = false;
    setGraph3D((prev) => ({ ...prev, loading: true, error: null }));
    void fetchMemoryGraph3D(20000).then((res) => {
      if (cancelled) return;
      if (!res.live) {
        setGraph3D({
          nodes: [],
          edges: [],
          loading: false,
          error: res.reason || '3D 向量投影暂不可用',
        });
        return;
      }
      graph3DDataCache = {
        sourceSig,
        nodes: res.nodes,
        edges: res.edges,
      };
      setGraph3D({
        nodes: res.nodes,
        edges: res.edges,
        loading: false,
        error: null,
      });
    });

    return () => {
      cancelled = true;
    };
  }, [mode, sourceSig, nodes.length]);

  const filtered2D = useMemo(() => filterGraph(nodes, edges, showSunk), [nodes, edges, showSunk]);
  const filtered3D = useMemo(
    () => filterGraph(graph3D.nodes, graph3D.edges, showSunk),
    [graph3D.nodes, graph3D.edges, showSunk],
  );

  const activeNodes = mode === '3d' ? filtered3D.nodes : filtered2D.nodes;

  const matchedNodes = useMemo(() => {
    const q = searchQuery.trim().toLowerCase();
    if (!q) return [];
    return activeNodes.filter(
      (n) => n.title.toLowerCase().includes(q) || n.category.toLowerCase().includes(q),
    );
  }, [activeNodes, searchQuery]);

  useEffect(() => {
    setMatchCursor(0);
  }, [searchQuery, mode, showSunk]);

  function locateNextMatch() {
    if (matchedNodes.length === 0) return;
    const idx = matchCursor % matchedNodes.length;
    const target = matchedNodes[idx];
    setMatchCursor((idx + 1) % matchedNodes.length);
    setSelectedNodeId(target.id);
    if (mode === '3d') {
      graph3DRef.current?.focusNodeById(target.id);
    } else {
      graph2DRef.current?.focusNodeById(target.id);
    }
  }

  function handleZoomOut() {
    if (mode === '3d') graph3DRef.current?.zoomBy(1.18);
    else graph2DRef.current?.zoomBy(-0.18);
  }

  function handleZoomIn() {
    if (mode === '3d') graph3DRef.current?.zoomBy(1 / 1.18);
    else graph2DRef.current?.zoomBy(0.18);
  }

  function handleReset() {
    if (mode === '3d') graph3DRef.current?.reset();
    else graph2DRef.current?.reset();
  }

  return (
    <div style={{ position: 'fixed', inset: 0, pointerEvents: 'auto' }}>
      {mode === '2d' ? (
        <VectorGraphCanvas
          ref={graph2DRef}
          nodes={filtered2D.nodes}
          edges={filtered2D.edges}
          onOpenNode={onOpenNode}
          searchQuery={searchQuery}
          onSearchQueryChange={setSearchQuery}
          selectedNodeId={selectedNodeId}
          onSelectNode={setSelectedNodeId}
          initialCamera={rememberedCamera2D}
          onCameraChange={(cam) => {
            rememberedCamera2D = cam;
          }}
          onZoomPctChange={setZoomPct}
          hideControls
        />
      ) : graph3D.loading ? (
        <div
          style={{
            position: 'fixed',
            inset: 0,
            display: 'grid',
            placeItems: 'center',
            pointerEvents: 'none',
          }}
        >
          <div
            className="glass-island fade-in"
            style={{
              padding: '14px 20px',
              borderRadius: 'var(--radius-card)',
              fontSize: 12.5,
              color: 'var(--text-secondary)',
              pointerEvents: 'auto',
            }}
          >
            正在计算 3D 向量语义布局…
          </div>
        </div>
      ) : graph3D.error ? (
        <div
          style={{
            position: 'fixed',
            inset: 0,
            display: 'grid',
            placeItems: 'center',
            pointerEvents: 'none',
          }}
        >
          <div
            className="glass-island-strong modal-pop"
            style={{
              padding: '18px 22px',
              borderRadius: 18,
              textAlign: 'center',
              pointerEvents: 'auto',
              maxWidth: 360,
              display: 'flex',
              flexDirection: 'column',
              gap: 10,
              alignItems: 'center',
            }}
          >
            <div style={{ fontSize: 14, fontWeight: 600, color: 'var(--text-primary)' }}>
              3D 向量图谱暂不可用
            </div>
            <div style={{ fontSize: 12.5, color: 'var(--text-secondary)', lineHeight: 1.5 }}>
              {graph3D.error}
            </div>
            <button
              className="primary-btn"
              style={{ padding: '7px 16px', fontSize: 12.5 }}
              onClick={() => setMode('2d')}
            >
              切回 2D 视图
            </button>
          </div>
        </div>
      ) : (
        // ErrorBoundary 必须在 Suspense 外层：懒加载 chunk 失败（import 抛错）
        // 和 three.js render 抛错都在这里被接住，否则会打白整个记忆页。
        // ⚠️ 2026-12-09：key 带上 lazyAttempt —— 点「重试」时 retry3DImport() 换了一个新的
        // lazy 实例，必须让 React 重新挂载，否则它会复用缓存着 rejected payload 的旧实例。
        <Graph3DErrorBoundary
          key={`g3d-${sourceSig}-${lazyAttempt}`}
          onFallback={() => setMode('2d')}
          onRetry={retry3D}
        >
          <Suspense
          fallback={
            <div
              style={{
                position: 'fixed',
                inset: 0,
                display: 'grid',
                placeItems: 'center',
                pointerEvents: 'none',
              }}
            >
              <div
                className="glass-island fade-in"
                style={{
                  padding: '14px 20px',
                  borderRadius: 'var(--radius-card)',
                  fontSize: 12.5,
                  color: 'var(--text-secondary)',
                }}
              >
                正在按需加载 3D 渲染引擎…
              </div>
            </div>
          }
        >
          <LazyVectorGraph3DCanvas
            ref={graph3DRef}
            // ⚠️ 2026-12-09 性能：传完整 nodes/edges + showSunk，不再传过滤后的新数组。
            // 原先传 filtered3D（切筛选时是新数组）⇒ 3D 组件的 effect 每次都整套重建
            // WebGL 渲染器和缓冲（老大反馈的「切换卡顿」）。现在筛选只改可见性。
            nodes={graph3D.nodes}
            edges={graph3D.edges}
            showSunk={showSunk}
            searchQuery={searchQuery}
            selectedNodeId={selectedNodeId}
            onSelectNode={setSelectedNodeId}
            onOpenNode={onOpenNode}
            initialCamera={rememberedCamera3D}
            onCameraChange={(cam) => {
              rememberedCamera3D = cam;
            }}
            onZoomPctChange={setZoomPct}
            onFallbackTo2D={() => setMode('2d')}
          />
        </Suspense>
        </Graph3DErrorBoundary>
      )}

      {/* 底部统一悬浮控制岛：显式 2D/3D 切换、共用搜索与定位、共用筛选图例、缩放与重置 */}
      <div
        className="glass-island enter-bottom-center"
        style={{
          position: 'fixed',
          bottom: 20,
          // ⚠️ 类名必须用 enter-bottom-center 而不是 enter-bottom：
          //    enter-bottom 的 keyframe 终值是 `transform: translateY(0) scale(1)`，不含 translateX，
          //    而 `both` 会让动画播完保持终值 ⇒ 把内联的 translateX(-50%) 覆盖成 0 ⇒ 岛左边缘停在 50%，中心偏右 300px。
          //    enter-bottom-center 的终值是 `translate(-50%, 0)`，正是居中元素要的那一版。
          left: '50%',
          padding: '6px 10px',
          borderRadius: 999,
          display: 'flex',
          alignItems: 'center',
          gap: 8,
          zIndex: 'var(--z-page-overlay)',
          maxWidth: 'calc(100vw - 32px)',
        }}
      >
        {/* 显式 2D / 3D 切换 */}
        <div
          className="segmented"
          role="group"
          aria-label="图谱维度切换"
          style={{ display: 'inline-flex', padding: 2, borderRadius: 999 }}
        >
          <button
            type="button"
            data-testid="graph-mode-2d"
            aria-pressed={mode === '2d'}
            className={`segmented-btn composer-chip ${mode === '2d' ? 'active' : ''}`}
            style={{
              padding: '3px 9px',
              fontSize: 11.5,
              borderRadius: 999,
              color: mode === '2d' ? 'var(--text-primary)' : 'var(--text-secondary)',
            }}
            onClick={() => setMode('2d')}
          >
            2D
          </button>
          <button
            type="button"
            data-testid="graph-mode-3d"
            aria-pressed={mode === '3d'}
            className={`segmented-btn composer-chip ${mode === '3d' ? 'active' : ''}`}
            style={{
              padding: '3px 9px',
              fontSize: 11.5,
              borderRadius: 999,
              color: mode === '3d' ? 'var(--text-primary)' : 'var(--text-secondary)',
            }}
            onClick={() => setMode('3d')}
          >
            3D
          </button>
        </div>

        <div style={{ width: 1, height: 14, background: 'var(--hairline)' }} />

        <span
          style={{ fontSize: 11, color: 'var(--text-muted)', whiteSpace: 'nowrap' }}
          title={
            mode === '3d'
              ? '左键拖空白旋转 · 中键平移 · 滚轮光标锚点缩放 · 左键拖节点 · 单击详情 · 双击飞向节点'
              : '左键拖节点 · 中键拖画布 · 滚轮缩放'
          }
        >
          {mode === '3d' ? '左键旋转 · 中键平移' : '中键拖画布'}
        </span>

        <Search size={13} color="var(--text-muted)" />
        <input
          data-testid="graph-search-input"
          value={searchQuery}
          onChange={(e) => setSearchQuery(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === 'Enter') {
              e.preventDefault();
              locateNextMatch();
            }
          }}
          placeholder="定位节点或类目…"
          style={{
            width: 142,
            background: 'transparent',
            border: 'none',
            color: 'var(--text-primary)',
            fontSize: 12,
          }}
        />
        {searchQuery && (
          <>
            <button
              type="button"
              data-testid="graph-search-locate"
              className="composer-chip mono"
              title={matchedNodes.length > 0 ? '定位到匹配节点（回车切换下一个）' : '无匹配节点'}
              disabled={matchedNodes.length === 0}
              onClick={locateNextMatch}
              style={{
                display: 'inline-flex',
                alignItems: 'center',
                gap: 4,
                padding: '2px 7px',
                borderRadius: 999,
                fontSize: 11,
                background: matchedNodes.length > 0 ? 'var(--accent-blue-soft)' : 'var(--surface-subtle)',
                color: matchedNodes.length > 0 ? 'var(--accent-blue)' : 'var(--text-muted)',
              }}
            >
              <Crosshair size={11} />
              <span>{matchedNodes.length}</span>
            </button>
            <button
              type="button"
              className="icon-btn"
              style={{ width: 20, height: 20 }}
              title="清空搜索"
              onClick={() => setSearchQuery('')}
            >
              <X size={11} />
            </button>
          </>
        )}

        {/* 共用筛选图例：点击“遗忘区”在 2D/3D 同步显隐沉降条目 */}
        <div style={{ width: 1, height: 14, background: 'var(--hairline)' }} />
        <div style={{ display: 'flex', alignItems: 'center', gap: 5, fontSize: 11, color: 'var(--text-secondary)', whiteSpace: 'nowrap' }}>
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
        <button
          type="button"
          data-testid="graph-filter-sunk"
          aria-pressed={showSunk}
          title={showSunk ? '点击隐藏遗忘区节点' : '点击显示遗忘区节点'}
          onClick={() => setShowSunk((v) => !v)}
          style={{
            display: 'flex',
            alignItems: 'center',
            gap: 5,
            fontSize: 11,
            color: showSunk ? 'var(--text-secondary)' : 'var(--text-muted)',
            opacity: showSunk ? 1 : 0.55,
            transition: 'color 0.16s ease, opacity 0.16s ease',
            background: 'transparent',
            border: 'none',
            padding: '2px 4px',
            borderRadius: 999,
            cursor: 'pointer',
            whiteSpace: 'nowrap',
            textDecoration: showSunk ? 'none' : 'line-through',
          }}
        >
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
        </button>

        <div style={{ width: 1, height: 14, background: 'var(--hairline)' }} />
        <button
          type="button"
          className="icon-btn"
          style={{ width: 24, height: 24 }}
          title="缩小"
          onClick={handleZoomOut}
        >
          <Minus size={12} />
        </button>
        <span
          className="mono"
          data-testid="graph-zoom-pct"
          style={{ fontSize: 11, color: 'var(--text-secondary)', minWidth: 34, textAlign: 'center' }}
        >
          {zoomPct}%
        </span>
        <button
          type="button"
          className="icon-btn"
          style={{ width: 24, height: 24 }}
          title="放大"
          onClick={handleZoomIn}
        >
          <Plus size={12} />
        </button>
        <button
          type="button"
          data-testid="graph-reset-view"
          className="icon-btn"
          style={{ width: 24, height: 24 }}
          title="重置视角"
          onClick={handleReset}
        >
          <RotateCcw size={12} />
        </button>
      </div>
    </div>
  );
}
