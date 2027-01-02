import { graphCoordinate } from './graphProjection';
import { easingStep, wheelScale } from './graphMotion';
import { graphSearchText, isColdGraphNode, type ScopedGraphNode } from './graphVisibility';
import { useEffect, useImperativeHandle, useMemo, useRef, useState, forwardRef } from 'react';
import * as THREE from 'three';
import type { GraphMemoryEdge, GraphMemoryNode } from '../api/types';
import { GraphPhysics3D } from './graphPhysics3D';
import { fadeCanvasOnThemeTransition } from '../styles/themeMix';
import {
  cloneCamera3DState,
  fitCamera3D,
  getCameraBasis3D,
  intersectPlane3D,
  interpolateCamera3D,
  orbitCamera3D,
  panCamera3D,
  projectPoint3D,
  rayFromScreen3D,
  zoomCamera3DAtCursor,
  type Camera3DState,
  type Vec3,
} from './graphCamera3D';

export interface VectorGraph3DHandle {
  zoomBy: (factor: number) => void;
  reset: () => void;
  focusNodeById: (id: number) => void;
}

export interface VectorGraph3DCanvasProps {
  visibleIds?: ReadonlySet<number>;
  nodes: GraphMemoryNode[];
  edges: GraphMemoryEdge[];
  /**
   * ⚠️ 2026-12-09 性能：是否显示遗忘区节点。
   *
   * 原先「遗忘区」筛选是在父组件 VectorGraphView 里用 filterGraph 过滤后传新数组下来，
   * 而本组件的初始化 effect 依赖 [nodes, edges] ⇒ 每切一次筛选就整套重建
   * WebGL 渲染器/缓冲（老大反馈的「切换卡顿」）。
   *
   * 现在父组件传**完整** nodes/edges + 这个布尔，筛选只改可见性（GPU 属性），
   * 渲染器不重建。
   */
  searchQuery: string;
  selectedNodeId: number | null;
  onSelectNode: (id: number | null) => void;
  onOpenNode: (node: GraphMemoryNode) => void;
  initialCamera?: Camera3DState | null;
  onCameraChange?: (camera: Camera3DState) => void;
  onZoomPctChange?: (pct: number) => void;
  onFallbackTo2D: () => void;
}

// UC 深浅双主题调色板（与 2D 保持一致，直接用线性 0..1 RGB 供 WebGL 属性使用）
const DARK_CLUSTER_RGB: Array<[number, number, number]> = [
  [236 / 255, 240 / 255, 248 / 255],
  [186 / 255, 212 / 255, 246 / 255],
  [204 / 255, 208 / 255, 222 / 255],
  [176 / 255, 198 / 255, 224 / 255],
];

const LIGHT_CLUSTER_RGB: Array<[number, number, number]> = [
  [15 / 255, 23 / 255, 42 / 255],
  [37 / 255, 99 / 255, 235 / 255],
  [51 / 255, 65 / 255, 85 / 255],
  [15 / 255, 118 / 255, 110 / 255],
];

const SUNK_DARK_RGB: [number, number, number] = [120 / 255, 106 / 255, 96 / 255];
const SUNK_LIGHT_RGB: [number, number, number] = [120 / 255, 113 / 255, 108 / 255];

const FOCUS_DARK_RGB: [number, number, number] = [1.0, 1.0, 1.0];
const FOCUS_LIGHT_RGB: [number, number, number] = [15 / 255, 23 / 255, 42 / 255];
const MATCH_DARK_RGB: [number, number, number] = [159 / 255, 202 / 255, 1.0];
const MATCH_LIGHT_RGB: [number, number, number] = [37 / 255, 99 / 255, 235 / 255];

/** 3D 专用布局缓存（与 2D layoutCache 严格按维度隔离）。 */
let layout3DCache: {
  sig: string;
  xs: Float32Array;
  ys: Float32Array;
  zs: Float32Array;
  radii: Float32Array;
} | null = null;

function layout3DSignature(nodes: Graph3DRenderNode[]): string {
  return JSON.stringify(nodes.map(({ id, x, y, z, cluster, heat }) => [id, x, y, z, cluster, heat]));
}

const VERTEX_SHADER = `
  attribute vec3 aColor;
  attribute float aSize;
  attribute float aAlpha;
  attribute float aGlow;

  uniform float uPixelRatio;
  uniform float uSizeScale;
  uniform float uMinSize;
  uniform float uMaxSize;

  varying vec3 vColor;
  varying float vAlpha;
  varying float vGlow;

  void main() {
    vColor = aColor;
    vAlpha = aAlpha;
    vGlow = aGlow;
    vec4 mvPosition = modelViewMatrix * vec4(position, 1.0);
    float depth = max(12.0, -mvPosition.z);
    float ptSize = aSize * uPixelRatio * (uSizeScale / depth);
    gl_PointSize = clamp(ptSize, uMinSize * uPixelRatio, uMaxSize * uPixelRatio);
    gl_Position = projectionMatrix * mvPosition;
  }
`;

const FRAGMENT_SHADER = `
  varying vec3 vColor;
  varying float vAlpha;
  varying float vGlow;

  void main() {
    vec2 c = gl_PointCoord - vec2(0.5);
    float r = length(c);
    if (r > 0.5) discard;

    float coreRadius = mix(0.42, 0.28, vGlow);
    float core = 1.0 - smoothstep(coreRadius - 0.08, coreRadius + 0.04, r);
    float halo = (1.0 - smoothstep(coreRadius, 0.5, r)) * 0.42 * vGlow;
    float alpha = clamp(core + halo, 0.0, 1.0) * vAlpha;
    if (alpha < 0.01) discard;

    // 预乘 alpha 输出：画布现在是透明底（透出 UcSplashAndDots 点阵背景），
    // WebGL 默认按 premultipliedAlpha 解释；不预乘的话 halo 那圈半透明边缘会发黑。
    gl_FragColor = vec4(vColor * alpha, alpha);
  }
`;

/** 边：逐顶点颜色 + 逐顶点 alpha（2D 版按 alpha 分档 stroke，3D 用一个属性表达同一档位）。 */
const EDGE_VERTEX_SHADER = `
  attribute vec3 aColor;
  attribute float aAlpha;

  varying vec3 vColor;
  varying float vAlpha;

  void main() {
    vColor = aColor;
    vAlpha = aAlpha;
    gl_Position = projectionMatrix * modelViewMatrix * vec4(position, 1.0);
  }
`;

const EDGE_FRAGMENT_SHADER = `
  varying vec3 vColor;
  varying float vAlpha;

  void main() {
    if (vAlpha < 0.012) discard;
    // 与点云同一套预乘 alpha 约定，透明底上不会出现灰边。
    gl_FragColor = vec4(vColor * vAlpha, vAlpha);
  }
`;

/** 脉冲点：屏幕空间恒定尺寸（对应 2D 的 1.8/cam.zoom 半径，不随相机远近缩放）。 */
const PULSE_VERTEX_SHADER = `
  uniform float uPixelRatio;
  uniform float uSize;

  void main() {
    vec4 mvPosition = modelViewMatrix * vec4(position, 1.0);
    gl_PointSize = uSize * uPixelRatio;
    gl_Position = projectionMatrix * mvPosition;
  }
`;

const PULSE_FRAGMENT_SHADER = `
  uniform vec3 uColor;
  uniform float uAlpha;

  void main() {
    vec2 c = gl_PointCoord - vec2(0.5);
    float r = length(c);
    if (r > 0.5) discard;
    float a = (1.0 - smoothstep(0.28, 0.5, r)) * uAlpha;
    if (a < 0.01) discard;
    gl_FragColor = vec4(uColor * a, a);
  }
`;

interface HoverTooltip {
  id: number;
  title: string;
  category: string;
  ownerLabel: string;
  sunk: boolean;
  sx: number;
  sy: number;
}

interface FlyAnimation {
  startMs: number;
  durationMs: number;
  from: Camera3DState;
  to: Camera3DState;
  zoom: boolean;
}

function easeOutCubic(t: number): number {
  const u = 1 - Math.max(0, Math.min(1, t));
  return 1 - u * u * u;
}

function truncateLabel(text: string, maxChars: number): string {
  if (text.length <= maxChars) return text;
  return `${text.slice(0, maxChars - 1)}…`;
}

type Graph3DRenderNode = Pick<GraphMemoryNode, 'displayId'|'tier'|'id' | 'title' | 'category' | 'heat' | 'x' | 'y' | 'cluster'> & {
  z: number;
  status: string;
};

// 只序列化绘图用到的值。数组换引用但内容相同仍复用渲染器；同长度改名也会刷新。
export function graph3DNodeKey(nodes: GraphMemoryNode[]): string {
  return JSON.stringify(nodes.map(({ displayId,tier,id, title, category, heat, x, y, z, cluster, status }): Graph3DRenderNode =>
    ({ displayId,tier,id, title, category, heat, x, y, z: z ?? 0.5, cluster, status: status ?? 'active' })));
}

export function graph3DEdgeKey(edges: GraphMemoryEdge[]): string {
  return JSON.stringify(edges.map(({ src, dst, kind, weight }) => ({ src, dst, kind, weight })));
}

export const VectorGraph3DCanvas = forwardRef<VectorGraph3DHandle, VectorGraph3DCanvasProps>(
  function VectorGraph3DCanvas(
    {
      nodes: inputNodes,
      edges: inputEdges,
      visibleIds,
      searchQuery,
      selectedNodeId,
      onSelectNode,
      onOpenNode,
      initialCamera,
      onCameraChange,
      onZoomPctChange,
      onFallbackTo2D,
    },
    ref,
  ) {
    const containerRef = useRef<HTMLDivElement | null>(null);
    const canvasRef = useRef<HTMLCanvasElement | null>(null);
    const [webglError, setWebglError] = useState<string | null>(null);
    const [tooltip, setTooltip] = useState<HoverTooltip | null>(null);
    // ⚠️ 2026-12-09：showSunk 用 ref 读 —— 切换筛选时不重建渲染器，只在绘制时生效
    const visibilityRef = useRef(visibleIds);
    visibilityRef.current = visibleIds;
    const nodesKey = useMemo(() => graph3DNodeKey(inputNodes), [inputNodes]);
    const edgesKey = useMemo(() => graph3DEdgeKey(inputEdges), [inputEdges]);
    const nodes = useMemo(() => JSON.parse(nodesKey) as Graph3DRenderNode[], [nodesKey]);
    const edges = useMemo(() => JSON.parse(edgesKey) as GraphMemoryEdge[], [edgesKey]);
    // 详情正文和附件不属于绘图快照；打开时按节点 ID 取最新完整数据。
    const inputNodesRef = useRef(inputNodes);
    useEffect(() => {
      inputNodesRef.current = inputNodes;
    }, [inputNodes]);

    const searchRef = useRef(searchQuery.trim().toLowerCase());
    searchRef.current = searchQuery.trim().toLowerCase();

    const selectedIdRef = useRef<number | null>(selectedNodeId);
    selectedIdRef.current = selectedNodeId;

    const onSelectRef = useRef(onSelectNode);
    onSelectRef.current = onSelectNode;

    const onOpenRef = useRef(onOpenNode);
    onOpenRef.current = onOpenNode;

    const onCameraChangeRef = useRef(onCameraChange);
    onCameraChangeRef.current = onCameraChange;

    const onZoomPctChangeRef = useRef(onZoomPctChange);
    onZoomPctChangeRef.current = onZoomPctChange;

    const initialCameraRef = useRef(initialCamera);
    initialCameraRef.current = initialCamera;

    const ctrlRef = useRef<{
      zoomBy: (factor: number) => void;
      reset: () => void;
      focusNodeById: (id: number) => void;
      refreshVisuals: () => void;
    } | null>(null);

    useImperativeHandle(
      ref,
      () => ({
        zoomBy: (factor: number) => ctrlRef.current?.zoomBy(factor),
        reset: () => ctrlRef.current?.reset(),
        focusNodeById: (id: number) => ctrlRef.current?.focusNodeById(id),
      }),
      [],
    );

    useEffect(() => {
      if (nodes.length === 0) {
        setTooltip(null);
        setWebglError(null);
        return;
      }

      const container = containerRef.current;
      const canvas = canvasRef.current;
      if (!container || !canvas) return;

      // 1. 探测并初始化 WebGL（失败时优雅降级并提供回到 2D 入口）
      let renderer: THREE.WebGLRenderer;
      try {
        // ⚠️ alpha 必须两处都开：探测 context 和 renderer 都要 true。
        //    之前是 false（不透明），3D 画布会整个盖掉 UcSplashAndDots 的点阵背景
        //    和 ambient-backlight，切 2D↔3D 时背景会跳没。2D 版是 clearRect 透明叠底。
        const probeGl =
          canvas.getContext('webgl2', { antialias: true, alpha: true, powerPreference: 'high-performance' }) ||
          canvas.getContext('webgl', { antialias: true, alpha: true, powerPreference: 'high-performance' });
        if (!probeGl) {
          setWebglError('当前图形环境不支持 WebGL，无法启用 3D 视图。');
          return;
        }
        renderer = new THREE.WebGLRenderer({
          canvas,
          context: probeGl as WebGLRenderingContext,
          antialias: true,
          alpha: true,
          powerPreference: 'high-performance',
        });
      } catch (err) {
        setWebglError(`WebGL 初始化失败：${err instanceof Error ? err.message : String(err)}`);
        return;
      }
      setWebglError(null);

      // 2. 构建确定性 3D 坐标（无随机抖动，缓存与 2D 维度隔离）
      const n = nodes.length;
      const isLarge = n > 40;
      const spread = isLarge ? 560 : 280;
      const hubIds = new Set<number>();
      const seenCluster = new Set<number>();
      for (const node of nodes) {
        if (!seenCluster.has(node.cluster)) {
          seenCluster.add(node.cluster);
          hubIds.add(node.id);
        }
      }

      const sig = layout3DSignature(nodes);
      const useCache = layout3DCache !== null && layout3DCache.sig === sig && layout3DCache.xs.length === n;

      const xs = new Float32Array(n);
      const ys = new Float32Array(n);
      const zs = new Float32Array(n);
      const baseSizes = new Float32Array(n);
      const isHubArr = new Uint8Array(n);
      const isSunkArr = new Uint8Array(n);
      const idToIndex = new Map<number, number>();

      for (let i = 0; i < n; i++) {
        const node = nodes[i];
        idToIndex.set(node.id, i);
        const isHub = hubIds.has(node.id);
        const sunk = isColdGraphNode(node);
        isHubArr[i] = isHub ? 1 : 0;
        isSunkArr[i] = sunk ? 1 : 0;

        if (useCache) {
          xs[i] = layout3DCache!.xs[i];
          ys[i] = layout3DCache!.ys[i];
          zs[i] = layout3DCache!.zs[i];
          baseSizes[i] = layout3DCache!.radii[i];
        } else {
          xs[i] = graphCoordinate(node.x, spread);
          ys[i] = graphCoordinate(node.y, spread);
          zs[i] = graphCoordinate(node.z ?? 0.5, spread);
          baseSizes[i] = isLarge
            ? isHub
              ? 13.5
              : 7.5 + (node.heat / 100) * 3.5
            : isHub
              ? 16.0
              : 10.5 + (node.heat / 100) * 4.0;
        }
      }

      if (!useCache && n > 200) {
        const CELL = 85;
        const cellCount = new Map<string, number>();
        for (let i = 0; i < n; i++) {
          const k = `${Math.floor(xs[i] / CELL)},${Math.floor(ys[i] / CELL)},${Math.floor(zs[i] / CELL)}`;
          cellCount.set(k, (cellCount.get(k) || 0) + 1);
        }
        const counts = [...cellCount.values()].sort((a, b) => a - b);
        const median = counts[Math.floor(counts.length / 2)] || 1;
        for (let i = 0; i < n; i++) {
          const k = `${Math.floor(xs[i] / CELL)},${Math.floor(ys[i] / CELL)},${Math.floor(zs[i] / CELL)}`;
          const c = cellCount.get(k) || 1;
          const scale = Math.max(0.62, Math.min(1.22, Math.sqrt(median / c)));
          baseSizes[i] *= scale;
        }
      }

      if (!useCache) {
        layout3DCache = {
          sig,
          xs: Float32Array.from(xs),
          ys: Float32Array.from(ys),
          zs: Float32Array.from(zs),
          radii: Float32Array.from(baseSizes),
        };
      }

      // 预建邻接表：悬浮或选中时 O(deg) 瞬间构造近邻连线
      const adjacency = new Map<number, number[]>();
      for (const e of edges) {
        const ai = idToIndex.get(e.src);
        const bi = idToIndex.get(e.dst);
        if (ai === undefined || bi === undefined || ai === bi) continue;
        let la = adjacency.get(ai);
        if (!la) {
          la = [];
          adjacency.set(ai, la);
        }
        la.push(bi);
        let lb = adjacency.get(bi);
        if (!lb) {
          lb = [];
          adjacency.set(bi, lb);
        }
        lb.push(ai);
      }

      // 3. 3D 局部拖拽与阻尼回弹引擎（静止零计算）
      const physics = new GraphPhysics3D({
        ids: nodes.map((nd) => nd.id),
        x: xs,
        y: ys,
        z: zs,
        edges,
      });

      // 4. Three.js 场景、相机、批量点云与近邻连线
      const scene = new THREE.Scene();
      const fovDeg = 46;
      const camera = new THREE.PerspectiveCamera(fovDeg, 1, 2, 18000);

      const pointGeo = new THREE.BufferGeometry();
      const posAttr = new THREE.BufferAttribute(physics.positions, 3);
      posAttr.setUsage(THREE.DynamicDrawUsage);
      const colors = new Float32Array(n * 3);
      const sizes = new Float32Array(n);
      const alphas = new Float32Array(n);
      const glows = new Float32Array(n);
      /** 不透明度的两列分解：最终 alpha = alphaBase * (1 - dimProgress * alphaFade)。 */
      const alphaBase = new Float32Array(n);
      const alphaFade = new Float32Array(n);

      const colorAttr = new THREE.BufferAttribute(colors, 3);
      const sizeAttr = new THREE.BufferAttribute(sizes, 1);
      const alphaAttr = new THREE.BufferAttribute(alphas, 1);
      const glowAttr = new THREE.BufferAttribute(glows, 1);

      pointGeo.setAttribute('position', posAttr);
      pointGeo.setAttribute('aColor', colorAttr);
      pointGeo.setAttribute('aSize', sizeAttr);
      pointGeo.setAttribute('aAlpha', alphaAttr);
      pointGeo.setAttribute('aGlow', glowAttr);

      const pointMat = new THREE.ShaderMaterial({
        vertexShader: VERTEX_SHADER,
        fragmentShader: FRAGMENT_SHADER,
        uniforms: {
          uPixelRatio: { value: Math.min(window.devicePixelRatio || 1, 2) },
          uSizeScale: { value: 980.0 },
          uMinSize: { value: 3.2 },
          uMaxSize: { value: 34.0 },
        },
        transparent: true,
        depthWrite: false,
        depthTest: true,
      });

      const pointsObj = new THREE.Points(pointGeo, pointMat);
      pointsObj.frustumCulled = false;
      scene.add(pointsObj);

      /**
       * 全量边集（与 2D 同判据）。
       *
       * 旧实现只画「焦点节点的近邻边」，上限 256 顶点（128 段），平时整层隐藏 ⇒
       * 3D 平时是纯点云，信息密度和 2D 断崖式不同。2D 的判据是：
       *   · `semantic` 边按权重门槛 `edgeGate` 过滤（门槛随节点数分档）
       *   · 其余三类（same_incident / same_cluster / abstract_of）全部保留
       *   · ⚠️ 但**活跃边（连着焦点的边）绕过门槛**：2D 里 `isActive` 先 continue，
       *     权重再低的 semantic 边只要挨着焦点也会画出来。
       * 所以这里不能在建缓冲时直接把低权重边丢掉，得留下并打标记，
       * 由 `updateEdgeVisuals` 决定"非活跃时 alpha=0"。
       */
      const edgeGate = n > 1200 ? 0.7 : n > 400 ? 0.66 : n > 120 ? 0.62 : 0;
      /**
       * ⚠️ 2026-12-09 抽稀：3D 透视下全量边会糊成一片（2707 节点时边 128→5298 段），
       * 2D 是平面正交不会互相遮挡，所以 2D 的门槛在 3D 里不够。
       *
       * 做法：按节点数给「非活跃可见边」设上限 `edgeBudget`，超出上限的边
       * 打上 gated 标记 —— 只有连着焦点时（活跃边）才显示，平时 alpha=0。
       * 复用已有的 `keptEdgeGated` 通道，不新增渲染路径，也不改 2D 判据。
       *
       * 排序用 (weight 降序, src, dst) 而不是「按数组顺序取前 N」：
       * 实测按 id 顺序取会严重偏科（#4521），先保证高权重边留下来。
       * 活跃边不受预算限制 —— 焦点一选中，它连的边全部可见。
       */
      const edgeBudget = n > 1200 ? 2600 : n > 400 ? 1800 : n > 120 ? 1200 : 6000;
      const edgeOrder: number[] = [];
      for (let i = 0; i < edges.length; i++) {
        const ai = idToIndex.get(edges[i].src);
        const bi = idToIndex.get(edges[i].dst);
        if (ai === undefined || bi === undefined || ai === bi) continue;
        edgeOrder.push(i);
      }
      edgeOrder.sort((p, q) => {
        const wp = edges[p].weight;
        const wq = edges[q].weight;
        if (wp !== wq) return wq - wp;
        if (edges[p].src !== edges[q].src) return edges[p].src - edges[q].src;
        return edges[p].dst - edges[q].dst;
      });
      /** 边在最终缓冲里的序号；-1 = 超出预算被抽掉（连焦点时才补画）。 */
      const edgeSlot = new Int32Array(edges.length).fill(-1);
      /** 被抽掉的边（超出预算）按权重顺序排着，焦点变化时现算现补。 */
      const overflowEdges: number[] = [];
      for (let rank = 0; rank < edgeOrder.length; rank++) {
        if (rank < edgeBudget) edgeSlot[edgeOrder[rank]] = rank;
        else overflowEdges.push(edgeOrder[rank]);
      }

      /**
       * 溢出边动态区：被预算抽掉的边里，连着焦点的那些现算现补到这里，
       * 保证「选中一个节点，它连的边一条不少」。容量封顶 256 条
       * （hub 节点连几百条边时全画出来反而糊成一片，跟抽稀的目的相悖）。
       */
      const OVERFLOW_CAP = 256;
      const totalEdgeSlots = edgeBudget + OVERFLOW_CAP;

      const keptEdgeSrc = new Int32Array(totalEdgeSlots);
      const keptEdgeDst = new Int32Array(totalEdgeSlots);
      const keptEdgeSeed = new Int32Array(totalEdgeSlots);
      const keptEdgeBoost = new Float32Array(totalEdgeSlots);
      /** 1 = 权重低于门槛的 semantic 边：只有成为活跃边时才允许显示。 */
      const keptEdgeGated = new Uint8Array(totalEdgeSlots);
      /** 静态部分实际用到的槽位数（预算内边数，≤ edgeBudget）。 */
      let keptEdgeCount = 0;
      for (let i = 0; i < edges.length; i++) {
        const slot = edgeSlot[i];
        if (slot < 0) continue;
        const e = edges[i];
        const ai = idToIndex.get(e.src);
        const bi = idToIndex.get(e.dst);
        if (ai === undefined || bi === undefined || ai === bi) continue;
        keptEdgeSrc[slot] = ai;
        keptEdgeDst[slot] = bi;
        keptEdgeSeed[slot] = e.src % 7;
        // 2D: Math.max(0.35, Math.min(1, (weight - edgeGate) * 3 + 0.35))
        keptEdgeBoost[slot] = Math.max(0.35, Math.min(1, (e.weight - edgeGate) * 3 + 0.35));
        keptEdgeGated[slot] = e.kind === 'semantic' && e.weight < edgeGate ? 1 : 0;
        keptEdgeCount = Math.max(keptEdgeCount, slot + 1);
      }
      /** 本次实际绘制的边数 = 静态部分 + 动态区里当前填了几条。 */
      let drawnEdgeCount = keptEdgeCount;

      const edgeVerts = totalEdgeSlots * 2;
      const edgePositions = new Float32Array(edgeVerts * 3);
      const edgeColors = new Float32Array(edgeVerts * 3);
      const edgeAlphas = new Float32Array(edgeVerts);
      /** 边 alpha 的两列分解：最终值 = edgeAlphaBase + edgeAlphaSlope * dimProgress。 */
      const edgeAlphaBase = new Float32Array(edgeVerts);
      const edgeAlphaSlope = new Float32Array(edgeVerts);
      const edgeGeo = new THREE.BufferGeometry();
      const edgePosAttr = new THREE.BufferAttribute(edgePositions, 3);
      edgePosAttr.setUsage(THREE.DynamicDrawUsage);
      const edgeColorAttr = new THREE.BufferAttribute(edgeColors, 3);
      edgeColorAttr.setUsage(THREE.DynamicDrawUsage);
      const edgeAlphaAttr = new THREE.BufferAttribute(edgeAlphas, 1);
      edgeAlphaAttr.setUsage(THREE.DynamicDrawUsage);
      edgeGeo.setAttribute('position', edgePosAttr);
      edgeGeo.setAttribute('aColor', edgeColorAttr);
      edgeGeo.setAttribute('aAlpha', edgeAlphaAttr);
      const edgeMat = new THREE.ShaderMaterial({
        vertexShader: EDGE_VERTEX_SHADER,
        fragmentShader: EDGE_FRAGMENT_SHADER,
        transparent: true,
        depthWrite: false,
        depthTest: true,
      });
      const edgeLines = new THREE.LineSegments(edgeGeo, edgeMat);
      edgeLines.frustumCulled = false;
      edgeLines.visible = keptEdgeCount > 0;
      // 显式渲染顺序：三者都 transparent，three.js 会按深度重排，
      // 不指定的话脉冲点可能被边盖住。
      edgeLines.renderOrder = 1;
      scene.add(edgeLines);

      /** 焦点近邻边索引（脉冲点沿这些边跑），每次焦点变化重算。 */
      let activeEdgeList: number[] = [];

      /**
       * 脉冲点（对齐 2D 的"沿边跑动"）。
       *
       * 2D 参数（VectorGraphCanvas.tsx:803-813）：周期 t = (秒*0.55 + seed*0.17) % 1，
       * 半径 1.8/cam.zoom（屏幕空间恒定），暗色白/浅色蓝，alpha = 0.75|0.88 × dim。
       * 这里用一条 Points 缓冲表达同样效果：容量封顶，避免 hub 节点上几百条边
       * 各跑一个点时把每帧的顶点写入放大。
       */
      const PULSE_CAP = 192;
      const pulsePositions = new Float32Array(PULSE_CAP * 3);
      const pulseGeo = new THREE.BufferGeometry();
      const pulsePosAttr = new THREE.BufferAttribute(pulsePositions, 3);
      pulsePosAttr.setUsage(THREE.DynamicDrawUsage);
      pulseGeo.setAttribute('position', pulsePosAttr);
      pulseGeo.setDrawRange(0, 0);
      const pulseMat = new THREE.ShaderMaterial({
        vertexShader: PULSE_VERTEX_SHADER,
        fragmentShader: PULSE_FRAGMENT_SHADER,
        uniforms: {
          uPixelRatio: { value: Math.min(window.devicePixelRatio || 1, 2) },
          uSize: { value: 3.6 },
          uColor: { value: new THREE.Color(1, 1, 1) },
          uAlpha: { value: 0 },
        },
        transparent: true,
        depthWrite: false,
        // 与点云/边材质保持一致。注意：三者都是 depthWrite:false，深度缓冲始终
        // 没有被写入，所以 depthTest 实际不产生遮挡效果，最终由绘制顺序决定叠放。
        // 因此脉冲点必须在边之后 add（见下方 scene.add 顺序），否则会被边盖住。
        depthTest: true,
      });
      const pulsePoints = new THREE.Points(pulseGeo, pulseMat);
      pulsePoints.frustumCulled = false;
      pulsePoints.visible = false;
      // 排在点云(0)和边(1)之后，脉冲点永远压在最上层，和 2D 的绘制次序一致。
      pulsePoints.renderOrder = 2;
      scene.add(pulsePoints);

      // 5. 相机状态与尺寸管理
      let W = Math.max(1, container.clientWidth);
      let H = Math.max(1, container.clientHeight);
      let dpr = Math.min(window.devicePixelRatio || 1, 2);

      const defaultFit = () => fitCamera3D(xs, ys, zs, W / H, fovDeg);
      let baseDist = getCameraBasis3D(defaultFit()).distance;
      let camState: Camera3DState = initialCameraRef.current
        ? cloneCamera3DState(initialCameraRef.current)
        : defaultFit();
      let flyAnim: FlyAnimation | null = null;
      const reduced = window.matchMedia('(prefers-reduced-motion: reduce)');
      let lastFrame = 0;
      let lastMove = 0;
      let velocityX = 0, velocityY = 0;
      let coast = false;

      function stopMotion() {
        flyAnim = null;
        coast = false;
        velocityX = velocityY = 0;
      }

      function moveCamera(to: Camera3DState, durationMs: number, zoom = false) {
        stopMotion();
        if (reduced.matches) {
          camState = to;
          syncCameraToThree();
        } else {
          flyAnim = { startMs: performance.now(), durationMs, from: camState, to, zoom };
        }
        markDirty();
      }

      function smoothZoom(sx: number, sy: number, scale: number, anchor: Vec3 | null) {
        // Accumulate bursts, but keep the new cursor anchor on the rendered view.
        if (flyAnim?.zoom) scale *= getCameraBasis3D(flyAnim.to).distance / getCameraBasis3D(camState).distance;
        moveCamera(zoomCamera3DAtCursor(camState, sx, sy, W, H, scale, anchor), 165, true);
      }

      let hoveredIdx: number | null = null;
      let lastQuery = '';
      let matchedSet: Set<number> | null = null;
      let visualDirty = true;
      let dirty = true;
      let rafId = 0;
      let renderedFrames = 0;
      let singleClickTimer: number | null = null;
      let lastClick = { id: -1, ts: 0 };
      /** 焦点淡入进度 0..1（2D 同名状态），脉冲点靠它决定出现时机。 */
      let dimProgress = 0;

      // 互斥交互状态机
      let interactMode: 'idle' | 'orbit' | 'pan' | 'nodeDrag' = 'idle';
      let press: { id: number; x: number; y: number; sx: number; sy: number; idx: number | null } | null = null;
      let dragStartCam: Camera3DState | null = null;
      let dragStartClient = { x: 0, y: 0 };
      let dragPointerId = -1;
      let nodeDrag: {
        id: number;
        idx: number;
        planePoint: Vec3;
        planeNormal: Vec3;
        offset: Vec3;
      } | null = null;

      let previousPct = -1;
      function syncCameraToThree() {
        camera.fov = camState.fovDeg;
        camera.aspect = Math.max(1e-3, W / H);
        camera.position.set(camState.position.x, camState.position.y, camState.position.z);
        camera.lookAt(camState.target.x, camState.target.y, camState.target.z);
        camera.updateProjectionMatrix();
        camera.updateMatrixWorld();
        const dist = getCameraBasis3D(camState).distance;
        const pct = Math.max(10, Math.min(2000, Math.round((baseDist / Math.max(1, dist)) * 100)));
        if (previousPct !== pct) {
          previousPct = pct;
          onZoomPctChangeRef.current?.(pct);
        }
        onCameraChangeRef.current?.(cloneCamera3DState(camState));
      }

      function computeSearchMatches() {
        const q = searchRef.current;
        if (q === lastQuery) return;
        lastQuery = q;
        matchedSet = q ? new Set<number>() : null;
        if (matchedSet) {
          for (let i = 0; i < n; i++) {
            if (graphSearchText(inputNodesRef.current[i]).some(part => part.includes(q))) {
              matchedSet.add(i);
            }
          }
        }
        visualDirty = true;
      }

      function isLightTheme(): boolean {
        return document.documentElement.dataset.theme === 'light';
      }

      /**
       * 当前焦点节点索引。拖拽中 > 悬浮 > 选中，三级优先级。
       * 边、脉冲点、节点高亮共用这一处判据，避免三处各算一套导致不一致。
       */
      const visible = (i:number) => visibilityRef.current?.has(nodes[i].id) ?? true;
      function currentFocusIdx(): number | null {
        if (interactMode === 'nodeDrag' && nodeDrag && visible(nodeDrag.idx)) return nodeDrag.idx;
        if (hoveredIdx !== null && visible(hoveredIdx)) return hoveredIdx;
        const i = selectedIdRef.current !== null ? idToIndex.get(selectedIdRef.current) : undefined;
        return i !== undefined && visible(i) ? i : null;
      }

      function rebuildVisualAttributes() {
        visualDirty = false;
        computeSearchMatches();

        const isLight = isLightTheme();
        // 透明清屏：让 UcSplashAndDots 的点阵背景（含鼠标四色流光）透出来。
        // 节点本身用 depthWrite:false 的叠加混合，透明底上不会有黑边。
        renderer.setClearColor(isLight ? 0xf2f4f8 : 0x0a0a0b, 0);

        const palette = isLight ? LIGHT_CLUSTER_RGB : DARK_CLUSTER_RGB;
        const sunkRgb = isLight ? SUNK_LIGHT_RGB : SUNK_DARK_RGB;
        const focusRgb = isLight ? FOCUS_LIGHT_RGB : FOCUS_DARK_RGB;
        const matchRgb = isLight ? MATCH_LIGHT_RGB : MATCH_DARK_RGB;

        const selectedIdx = selectedIdRef.current !== null ? (idToIndex.get(selectedIdRef.current) ?? null) : null;
        const focusIdx = currentFocusIdx();

        let neighborSet: Set<number> | null = null;
        if (focusIdx !== null) {
          neighborSet = new Set<number>();
          neighborSet.add(focusIdx);
          for (const nb of adjacency.get(focusIdx) ?? []) {
            neighborSet.add(nb);
          }
        }

        const hasSearch = matchedSet !== null;

        for (let i = 0; i < n; i++) {
          const isFocus = i === focusIdx || (selectedIdx !== null && i === selectedIdx);
          const isNeighbor = neighborSet !== null && neighborSet.has(i);
          const isMatch = matchedSet !== null && matchedSet.has(i);
          const searchDim = hasSearch && !isMatch;
          const sunk = isSunkArr[i] === 1;
          const hub = isHubArr[i] === 1;

          let rgb: [number, number, number];
          if (isFocus) {
            rgb = focusRgb;
          } else if (isMatch) {
            rgb = matchRgb;
          } else if (sunk) {
            rgb = sunkRgb;
          } else {
            rgb = palette[nodes[i].cluster % palette.length];
          }

          const o = i * 3;
          colors[o] = rgb[0];
          colors[o + 1] = rgb[1];
          colors[o + 2] = rgb[2];

          let sz = baseSizes[i] * (sunk ? 0.75 : 1.0);
          if (isFocus) sz *= 1.55;
          else if (isMatch) sz *= 1.32;
          else if (isNeighbor) sz *= 1.15;
          // ⚠️ 2026-12-09：关掉「显示遗忘区」时把遗忘区节点尺寸压到 0（着色器会 discard），
          // 而不是重建渲染器 —— 这样切换筛选只更新一次 GPU 属性，不卡。
          if (!visible(i)) sz = 0;
          sizes[i] = sz;

          /**
           * 不透明度对齐 2D（VectorGraphCanvas.tsx:840 / 878）。
           * 旧 3D 档位：无焦点 0.9、有焦点时非近邻压到 0.3 ⇒ 比 2D 狠得多。
           * 2D 的公式是 `base * (1 - dim*0.5)`，`dim` 是 0..1 的焦点淡入进度，
           * 所以无焦点 = base，焦点确立 = base*0.5，只掉一半。
           *
           * 这里存"基准值 + 衰减系数"两列，淡入动画每帧只重算一次乘法，
           * 不用重建颜色/尺寸等静态属性。
           */
          let base: number;
          let fade: number;
          if (isMatch && !isFocus) {
            base = 1.0;
            fade = 0;
          } else if (searchDim) {
            // 2D: 0.2（搜索未命中，不参与焦点淡出）
            base = 0.2;
            fade = 0;
          } else if (isFocus || isNeighbor) {
            base = 1.0;
            fade = 0;
          } else {
            base = sunk ? 0.55 : 1.0;
            // 2D: base * (1 - dim * 0.5) ⇒ 焦点确立时衰减 50%
            fade = 0.5;
          }
          alphaBase[i] = visible(i) ? base : 0;
          alphaFade[i] = fade;

          glows[i] = isFocus ? 1.0 : isMatch ? 0.85 : hub && !searchDim && !sunk ? 0.55 : 0.0;
        }

        colorAttr.needsUpdate = true;
        sizeAttr.needsUpdate = true;
        glowAttr.needsUpdate = true;
        applyNodeAlpha(dimProgress);

        updateEdgeVisuals(dimProgress, isLight);
      }

      /**
       * 按当前 dimProgress 重算节点 alpha（只写 aAlpha，不碰颜色/尺寸/位置）。
       * 与 2D 的每帧 `globalAlpha = base * (1 - dim*0.5)` 等价。
       */
      function applyNodeAlpha(dim: number) {
        for (let i = 0; i < n; i++) {
          alphas[i] = alphaBase[i] * (1 - dim * alphaFade[i]);
        }
        alphaAttr.needsUpdate = true;
      }

      /**
       * 重算全量边的位置 + 逐顶点 alpha（2D 的档位公式照搬）。
       *
       * 2D（VectorGraphCanvas.tsx:727-752）：
       *   baseAlpha = light ? 0.17 : 0.11
       *   活跃边   = (light ? 0.24 : 0.12) + dim * (light ? 0.52 : 0.44)
       *   搜索暗化 = light ? 0.05 : 0.03
       *   普通边   = baseAlpha * weightBoost * (1 - dim * 0.55)
       * 2D 里活跃边是"从普通边里抽出来单独描一遍"，3D 没有分层的必要，
       * 直接在这个属性里取活跃档的 alpha 即可。
       */
      function updateEdgeVisuals(dim: number, isLight: boolean) {
        if (keptEdgeCount === 0) {
          edgeLines.visible = false;
          activeEdgeList.length = 0;
          drawnEdgeCount = 0;
          edgeGeo.setDrawRange(0, 0);
          return;
        }

        const pos = physics.positions;
        const baseAlpha = isLight ? 0.17 : 0.11;
        const searchAlpha = isLight ? 0.05 : 0.03;
        const activeAlphaBase = isLight ? 0.24 : 0.12;
        const activeAlphaSlope = isLight ? 0.52 : 0.44;
        const rgbActive = isLight ? [37 / 255, 99 / 255, 235 / 255] : [159 / 255, 202 / 255, 1.0];
        const rgbBase = isLight ? [15 / 255, 23 / 255, 42 / 255] : [1.0, 1.0, 1.0];
        const focusIdx = currentFocusIdx();

        activeEdgeList.length = 0;

        /**
         * 先填溢出动态区：被预算抽掉但连着焦点的边（按权重顺序取，封顶 OVERFLOW_CAP）。
         * 焦点为空时动态区清空，绘制范围退回静态部分 —— 平时不多画一条。
         */
        let overflowFilled = 0;
        if (focusIdx !== null) {
          for (let o = 0; o < overflowEdges.length && overflowFilled < OVERFLOW_CAP; o++) {
            const e = edges[overflowEdges[o]];
            const ai = idToIndex.get(e.src);
            const bi = idToIndex.get(e.dst);
            if (ai === undefined || bi === undefined) continue;
            if (ai !== focusIdx && bi !== focusIdx) continue;
            const slot = keptEdgeCount + overflowFilled;
            keptEdgeSrc[slot] = ai;
            keptEdgeDst[slot] = bi;
            keptEdgeSeed[slot] = e.src % 7;
            // 动态区的边只会在「连着焦点」时存在，所以恒为活跃档
            keptEdgeBoost[slot] = 1;
            keptEdgeGated[slot] = 0;
            overflowFilled += 1;
          }
        }
        drawnEdgeCount = keptEdgeCount + overflowFilled;

        let k = 0;

        for (let e = 0; e < drawnEdgeCount; e++) {
          const ai = keptEdgeSrc[e];
          const bi = keptEdgeDst[e];
          const ao = ai * 3;
          const bo = bi * 3;

          edgePositions[k] = pos[ao];
          edgePositions[k + 1] = pos[ao + 1];
          edgePositions[k + 2] = pos[ao + 2];
          edgePositions[k + 3] = pos[bo];
          edgePositions[k + 4] = pos[bo + 1];
          edgePositions[k + 5] = pos[bo + 2];

          const isActive = focusIdx !== null && (ai === focusIdx || bi === focusIdx);
          const edgeVisible = visible(ai) && visible(bi);
          if (isActive && edgeVisible) activeEdgeList.push(e);

          const isSearchDim =
            matchedSet !== null && !matchedSet.has(ai) && !matchedSet.has(bi);

          /**
           * 同样拆成 base + slope 两列，淡入期间逐帧插值（最终值 = base + slope*dim）：
           *   活跃边 = (light?0.24:0.12) + dim*(light?0.52:0.44)
           *   普通边 = baseAlpha * boost * (1 - dim*0.55)
           */
          let base: number;
          let slope: number;
          if (isActive) {
            // 活跃边绕过权重门槛：连焦点的边再弱也点亮并跑脉冲
            base = activeAlphaBase;
            slope = activeAlphaSlope;
          } else if (isSearchDim) {
            base = searchAlpha;
            slope = 0;
          } else if (keptEdgeGated[e] === 1) {
            // 低于门槛且不活跃 ⇒ 不显示（2D 等价行为）
            base = 0;
            slope = 0;
          } else {
            base = baseAlpha * keptEdgeBoost[e];
            slope = -base * 0.55;
          }

          const rgb = isActive ? rgbActive : rgbBase;
          const co = k;
          edgeColors[co] = rgb[0];
          edgeColors[co + 1] = rgb[1];
          edgeColors[co + 2] = rgb[2];
          edgeColors[co + 3] = rgb[0];
          edgeColors[co + 4] = rgb[1];
          edgeColors[co + 5] = rgb[2];

          edgeAlphaBase[k / 3] = edgeVisible ? base : 0;
          edgeAlphaBase[k / 3 + 1] = edgeVisible ? base : 0;
          edgeAlphaSlope[k / 3] = edgeVisible ? slope : 0;
          edgeAlphaSlope[k / 3 + 1] = edgeVisible ? slope : 0;
          k += 6;
        }

        edgePosAttr.needsUpdate = true;
        edgeColorAttr.needsUpdate = true;
        applyEdgeAlpha(dim);
        // ⚠️ 只画到 drawnEdgeCount：静态部分 + 动态区当前填了几条。
        //    写死 edgeVerts 会把动态区里没填的旧槽位（上一任焦点的边）也画出来。
        edgeGeo.setDrawRange(0, drawnEdgeCount * 2);
      }

      /** 只刷新边的端点位置（拖拽/回弹期间每帧调用，不碰颜色与 alpha 档位）。 */
      function updateEdgePositions() {
        if (drawnEdgeCount === 0) return;
        const pos = physics.positions;
        let k = 0;
        for (let e = 0; e < drawnEdgeCount; e++) {
          const ao = keptEdgeSrc[e] * 3;
          const bo = keptEdgeDst[e] * 3;
          edgePositions[k] = pos[ao];
          edgePositions[k + 1] = pos[ao + 1];
          edgePositions[k + 2] = pos[ao + 2];
          edgePositions[k + 3] = pos[bo];
          edgePositions[k + 4] = pos[bo + 1];
          edgePositions[k + 5] = pos[bo + 2];
          k += 6;
        }
        edgePosAttr.needsUpdate = true;
      }

      /** 按当前淡入进度重算边 alpha（只写 aAlpha，位置/颜色不动）。 */
      function applyEdgeAlpha(dim: number) {
        for (let v = 0; v < drawnEdgeCount * 2; v++) {
          const a = edgeAlphaBase[v] + edgeAlphaSlope[v] * dim;
          edgeAlphas[v] = a < 0 ? 0 : a;
        }
        edgeAlphaAttr.needsUpdate = true;
      }

      /**
       * 脉冲点推进：沿焦点近邻边跑动。
       *
       * 只在「焦点 + 已确立」时跑（2D: animatePulse = rawHoveredId === focusId），
       * 数量封顶 PULSE_CAP；没有焦点时直接隐藏，不进入每帧循环。
       */
      function updatePulses(nowMs: number, isLight: boolean, dimProgress: number) {
        if (activeEdgeList.length === 0 || dimProgress <= 0.35) {
          pulsePoints.visible = false;
          pulseGeo.setDrawRange(0, 0);
          return;
        }
        const count = Math.min(activeEdgeList.length, PULSE_CAP);
        const pos = physics.positions;
        const timeSec = nowMs * 0.001;
        for (let p = 0; p < count; p++) {
          const e = activeEdgeList[p];
          const ai = keptEdgeSrc[e];
          const bi = keptEdgeDst[e];
          // 2D: pulseT = (秒 * 0.55 + seed * 0.17) % 1
          const pulseT = (timeSec * 0.55 + keptEdgeSeed[e] * 0.17) % 1;
          const ao = ai * 3;
          const bo = bi * 3;
          const o = p * 3;
          pulsePositions[o] = pos[ao] + (pos[bo] - pos[ao]) * pulseT;
          pulsePositions[o + 1] = pos[ao + 1] + (pos[bo + 1] - pos[ao + 1]) * pulseT;
          pulsePositions[o + 2] = pos[ao + 2] + (pos[bo + 2] - pos[ao + 2]) * pulseT;
        }
        pulsePosAttr.needsUpdate = true;
        pulseGeo.setDrawRange(0, count);
        const color = pulseMat.uniforms.uColor.value as THREE.Color;
        color.setRGB(
          isLight ? 37 / 255 : 1,
          isLight ? 99 / 255 : 1,
          isLight ? 235 / 255 : 1,
        );
        // 2D: alpha = (light ? 0.88 : 0.75) * dim
        pulseMat.uniforms.uAlpha.value = (isLight ? 0.88 : 0.75) * dimProgress;
        pulsePoints.visible = true;
      }

      // 屏幕空间精确拾取：按渲染像素半径命中，深度更近者优先
      function pickNode3D(sx: number, sy: number): number | null {
        const pos = physics.positions;
        const basis = getCameraBasis3D(camState);
        const aspect = Math.max(1e-3, W / H);
        const tanHalf = Math.tan(((camState.fovDeg * Math.PI) / 180) * 0.5);
        const sizeScale = pointMat.uniforms.uSizeScale.value as number;

        let bestIdx: number | null = null;
        let bestDepth = Infinity;
        let bestDistSq = Infinity;

        for (let i = 0; i < n; i++) {
          if (!visible(i)) continue;
          const o = i * 3;
          const rx = pos[o] - camState.position.x;
          const ry = pos[o + 1] - camState.position.y;
          const rz = pos[o + 2] - camState.position.z;

          const depth = rx * basis.forward.x + ry * basis.forward.y + rz * basis.forward.z;
          if (depth <= 2.0) continue;

          const cx = rx * basis.right.x + ry * basis.right.y + rz * basis.right.z;
          const cy = rx * basis.up.x + ry * basis.up.y + rz * basis.up.z;

          const ndcX = cx / (depth * tanHalf * aspect);
          if (ndcX < -1.08 || ndcX > 1.08) continue;
          const ndcY = cy / (depth * tanHalf);
          if (ndcY < -1.08 || ndcY > 1.08) continue;

          const px = (ndcX * 0.5 + 0.5) * W;
          const dx = px - sx;
          if (dx > 24 || dx < -24) continue;
          const py = (0.5 - ndcY * 0.5) * H;
          const dy = py - sy;
          if (dy > 24 || dy < -24) continue;

          const renderedPx = Math.max(3.2, Math.min(34, (baseSizes[i] * sizeScale) / Math.max(12, depth)));
          const hitR = Math.max(8.5, renderedPx * 0.55 + 5.5);
          const d2 = dx * dx + dy * dy;
          if (d2 <= hitR * hitR) {
            if (depth < bestDepth - 12 || (Math.abs(depth - bestDepth) <= 12 && d2 < bestDistSq)) {
              bestIdx = i;
              bestDepth = depth;
              bestDistSq = d2;
            }
          }
        }
        return bestIdx;
      }

      // ⚠️ 2026-12-09 修：tooltip 不再每帧 setState。
      // 原先每帧 setTooltip(新对象) ⇒ 脉冲动画让 dirty 持续为真，60fps 触发 React 重渲染；
      // 相机一动 tooltip 就在相邻节点间跳。
      // 现在用 ref 记住上次的内容，只有 id 变了或位置移动超过阈值才更新 state。
      let lastTooltipKey = '';
      let lastTooltipPos = { sx: 0, sy: 0 };

      function updateHoverTooltip(idx: number | null) {
        if (idx === null || !visible(idx) || interactMode === 'orbit' || interactMode === 'pan') {
          if (lastTooltipKey !== '') {
            lastTooltipKey = '';
            setTooltip(null);
          }
          return;
        }
        const pos = physics.getPosition(idx);
        const proj = projectPoint3D(camState, pos, W, H);
        if (!proj.visible) {
          if (lastTooltipKey !== '') {
            lastTooltipKey = '';
            setTooltip(null);
          }
          return;
        }
        const node = nodes[idx];
        const source: ScopedGraphNode = inputNodesRef.current[idx];
        const sunk = isSunkArr[idx] === 1;
        const key = `${node.id}:${sunk ? 1 : 0}`;
        const sx = Math.max(90, Math.min(W - 90, proj.sx));
        const sy = Math.max(54, Math.min(H - 64, proj.sy));
        // 同一节点且位置没怎么动 ⇒ 什么都不做，不触发重渲染
        const moved = Math.abs(sx - lastTooltipPos.sx) + Math.abs(sy - lastTooltipPos.sy);
        if (key === lastTooltipKey && moved < 2) return;
        lastTooltipKey = key;
        lastTooltipPos = { sx, sy };
        setTooltip({
          id: node.id,
          title: truncateLabel(node.title, 32),
          category: node.category,
          ownerLabel: [source.member, source.workspace].filter(Boolean).join(" · "),
          sunk,
          sx,
          sy,
        });
      }

      function flyToNodeIndex(idx: number) {
        const home = physics.getHome(idx);
        const basis = getCameraBasis3D(camState);
        const desiredDist = Math.max(180, Math.min(basis.distance * 0.65, Math.max(320, baseDist * 0.28)));
        const toPos: Vec3 = {
          x: home.x - basis.forward.x * desiredDist,
          y: home.y - basis.forward.y * desiredDist,
          z: home.z - basis.forward.z * desiredDist,
        };
        moveCamera({ ...camState, position: toPos, target: home, fitted: false }, 420);
      }

      function markDirty() {
        dirty = true;
        if (!document.hidden && !rafId) {
          rafId = requestAnimationFrame(renderLoop);
        }
      }

      function renderLoop(now: number) {
        rafId = 0;
        const dt = lastFrame ? Math.min(64, Math.max(0, now - lastFrame)) : 1000 / 60;
        lastFrame = now;
        if (coast) {
          const k = easingStep(dt, 76);
          camState = orbitCamera3D(camState, velocityX * 76 * k, velocityY * 76 * k, W, H);
          velocityX *= 1 - k;
          velocityY *= 1 - k;
          coast = Math.hypot(velocityX, velocityY) > 0.003;
          syncCameraToThree();
          dirty = true;
        }

        // 1. 局部物理（仅在节点拖拽/回弹期间活跃，闲置时零耗时）
        let positionsMoved = false;
        if (physics.hasMotion) {
          positionsMoved = physics.step(now);
          if (positionsMoved) {
            posAttr.needsUpdate = true;
            dirty = true;
          }
        }

        // 2. 相机飞行动画（双击定位或搜索定位时活跃）
        let flyBusy = false;
        if (flyAnim) {
          const elapsed = now - flyAnim.startMs;
          const t = Math.min(1, Math.max(0, elapsed / flyAnim.durationMs));
          const k = flyAnim.zoom ? easeOutCubic(t) : t * t * (3 - 2 * t);
          camState = interpolateCamera3D(flyAnim.from, flyAnim.to, k);
          syncCameraToThree();
          dirty = true;
          if (t >= 1) {
            flyAnim = null;
          } else {
            flyBusy = true;
          }
        }

        /**
         * 焦点淡入与 2D 使用相同的时间常数。
         * 先算 dimProgress，再重建/重算属性，否则重建用的永远是一帧之前的进度。
         */
        const focusIdxNow = currentFocusIdx();
        const targetDim = focusIdxNow !== null ? 1 : 0;
        const fadeBusy = Math.abs(targetDim - dimProgress) > 0.004;
        /** 这一步刚好把 dimProgress 吸附到终值：需要额外一帧把终值写进属性。 */
        let settledDim = false;
        if (fadeBusy) {
          dimProgress += (targetDim - dimProgress) * (reduced.matches ? 1 : easingStep(dt, 115));
          dirty = true;
        } else if (dimProgress !== targetDim) {
          dimProgress = targetDim;
          settledDim = true;
          dirty = true;
        }

        if (visualDirty) {
          // 焦点拓扑变了（hover/选中/拖拽切换）：位置+颜色+两列 alpha 系数一次重建
          rebuildVisualAttributes();
          dirty = true;
        } else if (positionsMoved) {
          // 局部物理让节点动了：边端点跟着走，只刷新位置（颜色/档位不变）
          updateEdgePositions();
          if (fadeBusy) {
            applyNodeAlpha(dimProgress);
            applyEdgeAlpha(dimProgress);
          }
          dirty = true;
        } else if (fadeBusy || settledDim) {
          // 纯淡入插值（或收敛的最后一帧）：只写 alpha，不碰位置与颜色
          applyNodeAlpha(dimProgress);
          applyEdgeAlpha(dimProgress);
          dirty = true;
        }

        /**
         * 脉冲点只在**悬浮**焦点上跑（与 2D 的 animatePulse 判据一致：
         * rawHoveredId === focusId，仅选中不跑），并且沿 activeEdgeList 的边。
         */
        const pulseActive =
          !reduced.matches && hoveredIdx !== null && focusIdxNow === hoveredIdx && dimProgress > 0.35;
        if (pulseActive) {
          updatePulses(now, isLightTheme(), dimProgress);
          dirty = true;
        } else if (pulsePoints.visible) {
          // 必须标脏：否则这一帧不重绘，上一帧的脉冲点会残留在画面上。
          pulsePoints.visible = false;
          dirty = true;
        }

        if (dirty) {
          dirty = false;
          renderer.render(scene, camera);
          renderedFrames += 1;
          canvas!.dataset.renderFrames = String(renderedFrames);
          canvas!.dataset.nodeCount = String(n);
          if (hoveredIdx !== null) {
            updateHoverTooltip(hoveredIdx);
          }
        }

        // 按需调度：没有任何动画或局部物理运动时彻底停帧
        if (!document.hidden && (physics.hasMotion || flyBusy || coast || dirty || pulseActive || fadeBusy)) {
          rafId = requestAnimationFrame(renderLoop);
        } else lastFrame = 0;
      }

      function resize() {
        W = Math.max(1, container!.clientWidth);
        H = Math.max(1, container!.clientHeight);
        dpr = Math.min(window.devicePixelRatio || 1, 2);
        renderer.setPixelRatio(dpr);
        renderer.setSize(W, H, false);
        pointMat.uniforms.uPixelRatio.value = dpr;
        baseDist = getCameraBasis3D(defaultFit()).distance;
        if (flyAnim?.to.fitted) flyAnim.to = defaultFit();
        if (camState.fitted) {
          camState = defaultFit();
        }
        syncCameraToThree();
        markDirty();
      }

      // ---- 指针与滚轮交互（严格互斥状态机）----
      function updateCursor() {
        canvas!.style.cursor =
          interactMode === 'orbit' || interactMode === 'pan' || interactMode === 'nodeDrag'
            ? 'grabbing'
            : hoveredIdx !== null
              ? 'pointer'
              : 'grab';
      }

      function cancelSingleClickTimer() {
        if (singleClickTimer !== null) {
          window.clearTimeout(singleClickTimer);
          singleClickTimer = null;
        }
      }

      const onPointerDown = (e: PointerEvent) => {
        if (interactMode !== 'idle' || press || (e.button !== 0 && e.button !== 1)) return;
        stopMotion();
        lastMove = e.timeStamp;

        // 中键在任意位置（含节点上方）直接平移相机
        if (e.button === 1) {
          e.preventDefault();
          cancelSingleClickTimer();
          press = null;
          lastClick = { id: -1, ts: 0 };
          interactMode = 'pan';
          dragPointerId = e.pointerId;
          dragStartClient = { x: e.clientX, y: e.clientY };
          dragStartCam = cloneCamera3DState(camState);
          hoveredIdx = null;
          updateHoverTooltip(null);
          visualDirty = true;
          canvas!.setPointerCapture(e.pointerId);
          updateCursor();
          markDirty();
          return;
        }

        // 左键：记录按下位置与命中节点，超过阈值才进入旋转或节点拖拽
        if (e.button === 0) {
          const hit = e.shiftKey ? null : pickNode3D(e.offsetX, e.offsetY);
          press = {
            id: e.pointerId,
            x: e.clientX,
            y: e.clientY,
            sx: e.offsetX,
            sy: e.offsetY,
            idx: hit,
          };
          canvas!.setPointerCapture(e.pointerId);
        }
      };

      function rotateTo(e: PointerEvent) {
        const dx = e.clientX - dragStartClient.x;
        const dy = e.clientY - dragStartClient.y;
        if (!dx && !dy) return;
        // Incremental motion discards overtravel at the poles immediately.
        camState = orbitCamera3D(camState, dx, dy, W, H);
        dragStartClient = { x: e.clientX, y: e.clientY };
        const dt = Math.max(4, e.timeStamp - lastMove);
        lastMove = e.timeStamp;
        const k = easingStep(dt, 28);
        // A deliberate reversal must cancel momentum in the previous direction.
        if (velocityX * dx < 0) velocityX = 0;
        if (velocityY * dy < 0) velocityY = 0;
        velocityX += (dx / dt - velocityX) * k;
        velocityY += (dy / dt - velocityY) * k;
        syncCameraToThree();
        markDirty();
      }

      const onPointerMove = (e: PointerEvent) => {
        if (interactMode === 'pan') {
          if (e.pointerId !== dragPointerId || !dragStartCam) return;
          camState = panCamera3D(
            dragStartCam,
            e.clientX - dragStartClient.x,
            e.clientY - dragStartClient.y,
            W,
            H,
          );
          syncCameraToThree();
          markDirty();
          return;
        }

        if (interactMode === 'orbit') {
          if (e.pointerId === dragPointerId) rotateTo(e);
          return;
        }

        if (press && press.id === e.pointerId) {
          const movedPx = Math.hypot(e.clientX - press.x, e.clientY - press.y);
          if (movedPx >= 5) {
            const down = press;
            press = null;
            cancelSingleClickTimer();
            lastClick = { id: -1, ts: 0 };

            if (down.idx !== null) {
              // 左键在节点上超阈值 ⇒ 沿当前屏幕平面拖拽节点（与相机和点选互斥）
              const basis = getCameraBasis3D(camState);
              const nodePos = physics.getPosition(down.idx);
              const startRay = rayFromScreen3D(camState, down.sx, down.sy, W, H);
              const anchor = intersectPlane3D(startRay.origin, startRay.dir, nodePos, basis.forward) ?? nodePos;
              interactMode = 'nodeDrag';
              dragPointerId = e.pointerId;
              nodeDrag = {
                id: e.pointerId,
                idx: down.idx,
                planePoint: nodePos,
                planeNormal: basis.forward,
                offset: {
                  x: nodePos.x - anchor.x,
                  y: nodePos.y - anchor.y,
                  z: nodePos.z - anchor.z,
                },
              };
              hoveredIdx = down.idx;
              physics.pinById(nodes[down.idx].id, e.timeStamp);
              visualDirty = true;
              updateCursor();
            } else {
              // 左键在空白处超阈值 ⇒ 轨道旋转
              interactMode = 'orbit';
              dragPointerId = e.pointerId;
              dragStartClient = { x: down.x, y: down.y };
              rotateTo(e);
              hoveredIdx = null;
              updateHoverTooltip(null);
              visualDirty = true;
              updateCursor();
            }
          }
        }

        if (interactMode === 'nodeDrag' && nodeDrag) {
          if (e.pointerId !== nodeDrag.id) return;
          const ray = rayFromScreen3D(camState, e.offsetX, e.offsetY, W, H);
          const hit = intersectPlane3D(ray.origin, ray.dir, nodeDrag.planePoint, nodeDrag.planeNormal);
          if (hit) {
            physics.movePinned(
              hit.x + nodeDrag.offset.x,
              hit.y + nodeDrag.offset.y,
              hit.z + nodeDrag.offset.z,
              e.timeStamp,
            );
            posAttr.needsUpdate = true;
            updateHoverTooltip(nodeDrag.idx);
            markDirty();
          }
          return;
        }

        if (interactMode === 'idle' && !coast && !press) {
          const hit = pickNode3D(e.offsetX, e.offsetY);
          if (hit !== hoveredIdx) {
            hoveredIdx = hit;
            visualDirty = true;
            updateCursor();
            updateHoverTooltip(hit);
            markDirty();
          }
        }
      };

      const onPointerUp = (e: PointerEvent) => {
        if (interactMode === 'nodeDrag' && nodeDrag?.id === e.pointerId) {
          if (e.type === 'pointerup' && e.button !== 0) return;
          physics.releasePinned(e.timeStamp, e.type === 'pointerup');
          interactMode = 'idle';
          nodeDrag = null;
          dragPointerId = -1;
          const inside = e.type === 'pointerup' && e.offsetX >= 0 && e.offsetX < W && e.offsetY >= 0 && e.offsetY < H;
          hoveredIdx = inside ? pickNode3D(e.offsetX, e.offsetY) : null;
          visualDirty = true;
          updateCursor();
          updateHoverTooltip(hoveredIdx);
          markDirty();
          return;
        }

        if ((interactMode === 'pan' || interactMode === 'orbit') && dragPointerId === e.pointerId) {
          if (e.type === 'pointerup') {
            if (interactMode === 'pan' && e.button !== 1) return;
            if (interactMode === 'orbit' && e.button !== 0) return;
          }
          if (interactMode === 'orbit' && e.type === 'pointerup') {
            rotateTo(e);
            const speed = Math.hypot(velocityX, velocityY);
            if (!reduced.matches && e.timeStamp - lastMove < 52 && speed > 0.15) {
              const gain = Math.min(0.36, 0.34 / speed);
              velocityX *= gain;
              velocityY *= gain;
              coast = true;
            }
          }
          interactMode = 'idle';
          dragStartCam = null;
          dragPointerId = -1;
          const inside = !coast && e.type === 'pointerup' && e.offsetX >= 0 && e.offsetX < W && e.offsetY >= 0 && e.offsetY < H;
          hoveredIdx = inside ? pickNode3D(e.offsetX, e.offsetY) : null;
          visualDirty = true;
          updateCursor();
          updateHoverTooltip(hoveredIdx);
          markDirty();
          return;
        }

        if (!press || press.id !== e.pointerId) return;
        const down = press;
        press = null;
        if (e.type !== 'pointerup' || e.button !== 0 || Math.hypot(e.clientX - down.x, e.clientY - down.y) >= 5) {
          return;
        }

        const hit = pickNode3D(e.offsetX, e.offsetY);
        if (hit !== down.idx) return;

        if (hit === null) {
          cancelSingleClickTimer();
          lastClick = { id: -1, ts: 0 };
          onSelectRef.current(null);
          visualDirty = true;
          markDirty();
          return;
        }

        const node = nodes[hit];
        const now = performance.now();
        onSelectRef.current(node.id);
        visualDirty = true;
        markDirty();

        if (lastClick.id === node.id && now - lastClick.ts < 320) {
          // 双击：飞到节点并以它为旋转中心，同时打开详情（与 2D 行为一致）
          cancelSingleClickTimer();
          lastClick = { id: -1, ts: 0 };
          flyToNodeIndex(hit);
          const latest = inputNodesRef.current[hit];
          const detail = latest?.id === node.id ? latest : inputNodesRef.current.find((item) => item.id === node.id);
          if (detail) onOpenRef.current(detail);
        } else {
          // ⚠️ 2026-12-09 修：单击只选中，不再 240ms 后自动打开详情。
          // 原先单击 240ms 就弹详情，而 2D 是双击才打开 —— 两模式行为不一致，
          // 而且 3D 里用户没法「只选中不打开」（想看近邻连线也会被弹窗打断）。
          lastClick = { id: node.id, ts: now };
          cancelSingleClickTimer();
        }
      };

      const onPointerLeave = () => {
        if (interactMode === 'idle') {
          press = null;
          if (hoveredIdx !== null) {
            hoveredIdx = null;
            visualDirty = true;
            updateCursor();
            updateHoverTooltip(null);
            markDirty();
          }
        }
      };

      const onAuxClick = (e: MouseEvent) => {
        if (e.button === 1) e.preventDefault();
      };

      const onWheel = (e: WheelEvent) => {
        e.preventDefault();
        if (interactMode !== 'idle' || press || e.deltaY === 0) return;
        const rect = canvas!.getBoundingClientRect();
        const sx = ((e.clientX - rect.left) * W) / Math.max(1, rect.width);
        const sy = ((e.clientY - rect.top) * H) / Math.max(1, rect.height);
        const scale = wheelScale(e.deltaY, e.deltaMode, H);
        const hitIdx = pickNode3D(sx, sy);
        const anchorDepth = hitIdx !== null ? physics.getPosition(hitIdx) : null;
        smoothZoom(sx, sy, scale, anchorDepth);
      };

      const onContextLost = (e: Event) => {
        e.preventDefault();
        if (rafId) {
          cancelAnimationFrame(rafId);
          rafId = 0;
        }
        setWebglError('WebGL 渲染上下文已丢失，请切回 2D 视图或重试。');
      };

      canvas.addEventListener('pointerdown', onPointerDown);
      canvas.addEventListener('auxclick', onAuxClick);
      canvas.addEventListener('pointermove', onPointerMove);
      canvas.addEventListener('pointerup', onPointerUp);
      canvas.addEventListener('pointercancel', onPointerUp);
      canvas.addEventListener('lostpointercapture', onPointerUp);
      canvas.addEventListener('pointerleave', onPointerLeave);
      canvas.addEventListener('wheel', onWheel, { passive: false });
      canvas.addEventListener('webglcontextlost', onContextLost);

      ctrlRef.current = {
        zoomBy: (factor: number) => {
          if (interactMode === 'idle') smoothZoom(W / 2, H / 2, factor, null);
        },
        reset: () => {
          if (interactMode === 'idle') moveCamera(defaultFit(), 390);
        },
        focusNodeById: (id: number) => {
          const idx = idToIndex.get(id);
          if (idx === undefined || !visible(idx)) return;
          onSelectRef.current(id);
          visualDirty = true;
          flyToNodeIndex(idx);
        },
        refreshVisuals: () => {
          if (hoveredIdx !== null && !visible(hoveredIdx)){hoveredIdx = null; updateHoverTooltip(null);}
          lastQuery = "\0";
          visualDirty = true;
          markDirty();
        },
      };

      const themeObserver = new MutationObserver(() => {
        visualDirty = true;
        markDirty();
      });
      themeObserver.observe(document.documentElement, { attributes: true, attributeFilter: ['data-theme'] });
      // ⚠️ 2026-12-09：主题切换走「淡出 → 换色重画 → 淡入」（跟 2D 同一套，原因见 themeMix.ts）
      const offThemeTransition = fadeCanvasOnThemeTransition(canvas, () => {
        visualDirty = true;
        markDirty();
      });

      const resizeObserver = new ResizeObserver(() => resize());
      resizeObserver.observe(container);
      window.addEventListener('resize', resize);

      const onVisibility = () => {
        if (document.hidden) {
          stopMotion();
          lastFrame = 0;
          if (rafId) {
            cancelAnimationFrame(rafId);
            rafId = 0;
          }
        } else {
          markDirty();
        }
      };
      document.addEventListener('visibilitychange', onVisibility);

      // 首帧初始化与同步绘制
      resize();
      rebuildVisualAttributes();
      renderer.render(scene, camera);
      renderedFrames = 1;
      canvas.dataset.renderFrames = '1';
      canvas.dataset.nodeCount = String(n);
      dirty = false;

      return () => {
        cancelSingleClickTimer();
        if (rafId) cancelAnimationFrame(rafId);
        rafId = 0;
        ctrlRef.current = null;
        canvas.removeEventListener('pointerdown', onPointerDown);
        canvas.removeEventListener('auxclick', onAuxClick);
        canvas.removeEventListener('pointermove', onPointerMove);
        canvas.removeEventListener('pointerup', onPointerUp);
        canvas.removeEventListener('pointercancel', onPointerUp);
        canvas.removeEventListener('lostpointercapture', onPointerUp);
        canvas.removeEventListener('pointerleave', onPointerLeave);
        canvas.removeEventListener('wheel', onWheel);
        canvas.removeEventListener('webglcontextlost', onContextLost);
        window.removeEventListener('resize', resize);
        document.removeEventListener('visibilitychange', onVisibility);
        resizeObserver.disconnect();
        themeObserver.disconnect();
        offThemeTransition();
        pointGeo.dispose();
        pointMat.dispose();
        edgeGeo.dispose();
        edgeMat.dispose();
        pulseGeo.dispose();
        pulseMat.dispose();
        renderer.dispose();
      };
      // 筛选和搜索在下一段只更新视觉属性。快照只有在绘图数据实际变化时才更换。
    }, [nodes, edges]);

    // 搜索词、外部选中节点 ID、或「显示遗忘区」变化时按需重绘（不重建渲染器）
    useEffect(() => {
      ctrlRef.current?.refreshVisuals();
    }, [searchQuery, selectedNodeId, visibleIds, inputNodes]);

    if (inputNodes.length === 0) {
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
            className="glass-island fade-in"
            style={{
              padding: '16px 22px',
              borderRadius: 18,
              textAlign: 'center',
              pointerEvents: 'auto',
              maxWidth: 340,
            }}
          >
            <div style={{ fontSize: 13.5, fontWeight: 600, color: 'var(--text-primary)' }}>
              暂无可展示的 3D 向量节点
            </div>
            <div style={{ marginTop: 6, fontSize: 12, color: 'var(--text-secondary)' }}>
              当前筛选条件为空，或记忆库尚未建立静态层向量。
            </div>
          </div>
        </div>
      );
    }

    if (webglError) {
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
              3D WebGL 视图不可用
            </div>
            <div style={{ fontSize: 12.5, color: 'var(--text-secondary)', lineHeight: 1.5 }}>
              {webglError}
            </div>
            <button
              className="primary-btn"
              style={{ padding: '7px 16px', fontSize: 12.5 }}
              onClick={onFallbackTo2D}
            >
              切回 2D 视图
            </button>
          </div>
        </div>
      );
    }

    return (
      <div ref={containerRef} style={{ position: 'fixed', inset: 0, pointerEvents: 'auto' }}>
        <canvas
          ref={canvasRef}
          className="uc-graph-canvas"
          data-testid="vector-graph-3d-canvas"
            data-visible-node-count={visibleIds?.size ?? inputNodes.length}
          data-selected-id={selectedNodeId ?? ''}
          aria-label="3D 向量图谱：左键拖空白旋转，Shift 加左键可在节点上旋转，中键任意位置平移，滚轮以光标为锚点缩放，左键单击选中，双击飞到节点并打开详情，拖动节点沿屏幕平面移动"
          style={{
            width: '100%',
            height: '100%',
            display: 'block',
            cursor: 'grab',
            touchAction: 'none',
          }}
        />
        {tooltip && (
          <div
            data-testid="vector-graph-3d-tooltip"
            style={{
              position: 'fixed',
              left: tooltip.sx,
              top: tooltip.sy - 18,
              transform: 'translate(-50%, -100%)',
              pointerEvents: 'none',
              zIndex: 'var(--z-page-overlay)',
              padding: '5px 10px',
              borderRadius: 10,
              background: 'var(--bg-elevated-strong)',
              border: '1px solid var(--border-strong)',
              boxShadow: 'var(--shadow-island)',
              backdropFilter: 'var(--blur-glass)',
              color: 'var(--text-primary)',
              fontSize: 12,
              fontWeight: 500,
              whiteSpace: 'nowrap',
            }}
          >
            <span>{tooltip.title}</span>
            {tooltip.ownerLabel && <span style={{marginLeft:6,fontSize:11,color:"var(--text-secondary)"}}>{tooltip.ownerLabel}</span>}
            {tooltip.category && (
              <span style={{ marginLeft: 6, fontSize: 11, color: 'var(--text-secondary)', fontWeight: 400 }}>
                {tooltip.category.split(/[\\/]/).pop()}
              </span>
            )}
          </div>
        )}
      </div>
    );
  },
);

export default VectorGraph3DCanvas;
