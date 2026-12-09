import { useEffect, useImperativeHandle, useRef, useState, forwardRef } from 'react';
import * as THREE from 'three';
import type { GraphMemoryEdge, GraphMemoryNode } from '../api/types';
import { GraphPhysics3D } from './graphPhysics3D';
import {
  cloneCamera3DState,
  fitCamera3D,
  getCameraBasis3D,
  intersectPlane3D,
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
  nodes: GraphMemoryNode[];
  edges: GraphMemoryEdge[];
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

function layout3DSignature(nodes: GraphMemoryNode[]): string {
  if (nodes.length === 0) return 'empty3d';
  return JSON.stringify(nodes.map(({ id, x, y, z }) => [id, x, y, z ?? 0.5]));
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

interface HoverTooltip {
  id: number;
  title: string;
  category: string;
  sunk: boolean;
  sx: number;
  sy: number;
}

interface FlyAnimation {
  startMs: number;
  durationMs: number;
  fromPos: Vec3;
  toPos: Vec3;
  fromTarget: Vec3;
  toTarget: Vec3;
}

function easeOutCubic(t: number): number {
  const u = 1 - Math.max(0, Math.min(1, t));
  return 1 - u * u * u;
}

function truncateLabel(text: string, maxChars: number): string {
  if (text.length <= maxChars) return text;
  return `${text.slice(0, maxChars - 1)}…`;
}

export const VectorGraph3DCanvas = forwardRef<VectorGraph3DHandle, VectorGraph3DCanvasProps>(
  function VectorGraph3DCanvas(
    {
      nodes,
      edges,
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
      const SPREAD_POW = 0.72;
      const spreadAt = (v: number) => {
        const r = Math.min(1, Math.abs(v) * 2);
        const stretched = Math.pow(r, SPREAD_POW) * 0.5;
        return Math.sign(v || 1) * stretched;
      };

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
      const searchText: Array<[string, string]> = new Array(n);

      for (let i = 0; i < n; i++) {
        const node = nodes[i];
        idToIndex.set(node.id, i);
        searchText[i] = [node.title.toLowerCase(), node.category.toLowerCase()];
        const isHub = hubIds.has(node.id);
        const sunk = (node.status ?? 'active') !== 'active';
        isHubArr[i] = isHub ? 1 : 0;
        isSunkArr[i] = sunk ? 1 : 0;

        if (useCache) {
          xs[i] = layout3DCache!.xs[i];
          ys[i] = layout3DCache!.ys[i];
          zs[i] = layout3DCache!.zs[i];
          baseSizes[i] = layout3DCache!.radii[i];
        } else {
          xs[i] = spreadAt(node.x - 0.5) * 2 * spread;
          ys[i] = spreadAt(node.y - 0.5) * 2 * spread;
          zs[i] = spreadAt((node.z ?? 0.5) - 0.5) * 2 * spread;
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

      // 近邻连线（默认隐藏，仅在悬浮或选中时填充并点亮）
      const maxEdgeVerts = 256;
      const edgePositions = new Float32Array(maxEdgeVerts * 3);
      const edgeGeo = new THREE.BufferGeometry();
      const edgePosAttr = new THREE.BufferAttribute(edgePositions, 3);
      edgePosAttr.setUsage(THREE.DynamicDrawUsage);
      edgeGeo.setAttribute('position', edgePosAttr);
      edgeGeo.setDrawRange(0, 0);
      const edgeMat = new THREE.LineBasicMaterial({
        color: 0x9fcaff,
        transparent: true,
        opacity: 0.72,
        depthWrite: false,
      });
      const edgeLines = new THREE.LineSegments(edgeGeo, edgeMat);
      edgeLines.frustumCulled = false;
      edgeLines.visible = false;
      scene.add(edgeLines);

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

      let hoveredIdx: number | null = null;
      let lastQuery = '';
      let matchedSet: Set<number> | null = null;
      let visualDirty = true;
      let dirty = true;
      let rafId = 0;
      let renderedFrames = 0;
      let singleClickTimer: number | null = null;
      let lastClick = { id: -1, ts: 0 };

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

      function syncCameraToThree() {
        camera.fov = camState.fovDeg;
        camera.aspect = Math.max(1e-3, W / H);
        camera.position.set(camState.position.x, camState.position.y, camState.position.z);
        camera.lookAt(camState.target.x, camState.target.y, camState.target.z);
        camera.updateProjectionMatrix();
        camera.updateMatrixWorld();
        const dist = getCameraBasis3D(camState).distance;
        const pct = Math.max(10, Math.min(2000, Math.round((baseDist / Math.max(1, dist)) * 100)));
        onZoomPctChangeRef.current?.(pct);
        onCameraChangeRef.current?.(cloneCamera3DState(camState));
      }

      function computeSearchMatches() {
        const q = searchRef.current;
        if (q === lastQuery) return;
        lastQuery = q;
        matchedSet = q ? new Set<number>() : null;
        if (matchedSet) {
          for (let i = 0; i < n; i++) {
            if (searchText[i][0].includes(q) || searchText[i][1].includes(q)) {
              matchedSet.add(i);
            }
          }
        }
        visualDirty = true;
      }

      function rebuildVisualAttributes() {
        visualDirty = false;
        computeSearchMatches();

        const isLight = document.documentElement.dataset.theme === 'light';
        // 透明清屏：让 UcSplashAndDots 的点阵背景（含鼠标四色流光）透出来。
        // 节点本身用 depthWrite:false 的叠加混合，透明底上不会有黑边。
        renderer.setClearColor(isLight ? 0xf2f4f8 : 0x0a0a0b, 0);
        edgeMat.color.setHex(isLight ? 0x2563eb : 0x9fcaff);
        edgeMat.opacity = isLight ? 0.68 : 0.72;

        const palette = isLight ? LIGHT_CLUSTER_RGB : DARK_CLUSTER_RGB;
        const sunkRgb = isLight ? SUNK_LIGHT_RGB : SUNK_DARK_RGB;
        const focusRgb = isLight ? FOCUS_LIGHT_RGB : FOCUS_DARK_RGB;
        const matchRgb = isLight ? MATCH_LIGHT_RGB : MATCH_DARK_RGB;

        const selectedIdx = selectedIdRef.current !== null ? (idToIndex.get(selectedIdRef.current) ?? null) : null;
        const focusIdx =
          interactMode === 'nodeDrag' && nodeDrag
            ? nodeDrag.idx
            : hoveredIdx !== null
              ? hoveredIdx
              : selectedIdx;

        let neighborSet: Set<number> | null = null;
        if (focusIdx !== null) {
          neighborSet = new Set<number>();
          neighborSet.add(focusIdx);
          for (const nb of adjacency.get(focusIdx) ?? []) {
            neighborSet.add(nb);
          }
        }

        const hasFocus = focusIdx !== null;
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
          sizes[i] = sz;

          let alpha: number;
          if (isFocus || isMatch) {
            alpha = 1.0;
          } else if (searchDim) {
            alpha = 0.16;
          } else if (hasFocus) {
            alpha = isNeighbor ? 0.96 : sunk ? 0.22 : 0.3;
          } else {
            alpha = sunk ? 0.56 : 0.9;
          }
          alphas[i] = alpha;

          glows[i] = isFocus ? 1.0 : isMatch ? 0.85 : hub && !searchDim && !sunk ? 0.55 : 0.0;
        }

        colorAttr.needsUpdate = true;
        sizeAttr.needsUpdate = true;
        alphaAttr.needsUpdate = true;
        glowAttr.needsUpdate = true;

        updateFocusEdges(focusIdx);
      }

      function updateFocusEdges(focusIdx: number | null) {
        if (focusIdx === null) {
          edgeLines.visible = false;
          edgeGeo.setDrawRange(0, 0);
          return;
        }
        const nbs = adjacency.get(focusIdx);
        if (!nbs || nbs.length === 0) {
          edgeLines.visible = false;
          edgeGeo.setDrawRange(0, 0);
          return;
        }

        const pos = physics.positions;
        const fo = focusIdx * 3;
        const fx = pos[fo];
        const fy = pos[fo + 1];
        const fz = pos[fo + 2];

        const maxSegs = Math.min(nbs.length, Math.floor(maxEdgeVerts / 2));
        let k = 0;
        for (let s = 0; s < maxSegs; s++) {
          const bo = nbs[s] * 3;
          edgePositions[k++] = fx;
          edgePositions[k++] = fy;
          edgePositions[k++] = fz;
          edgePositions[k++] = pos[bo];
          edgePositions[k++] = pos[bo + 1];
          edgePositions[k++] = pos[bo + 2];
        }
        edgePosAttr.needsUpdate = true;
        edgeGeo.setDrawRange(0, maxSegs * 2);
        edgeLines.visible = true;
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

      function updateHoverTooltip(idx: number | null) {
        if (idx === null || interactMode === 'orbit' || interactMode === 'pan') {
          setTooltip((prev) => (prev ? null : prev));
          return;
        }
        const pos = physics.getPosition(idx);
        const proj = projectPoint3D(camState, pos, W, H);
        if (!proj.visible) {
          setTooltip((prev) => (prev ? null : prev));
          return;
        }
        const node = nodes[idx];
        setTooltip({
          id: node.id,
          title: truncateLabel(node.title, 32),
          category: node.category,
          sunk: isSunkArr[idx] === 1,
          sx: Math.max(90, Math.min(W - 90, proj.sx)),
          sy: Math.max(54, Math.min(H - 64, proj.sy)),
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
        flyAnim = {
          startMs: performance.now(),
          durationMs: 420,
          fromPos: { ...camState.position },
          toPos,
          fromTarget: { ...camState.target },
          toTarget: { ...home },
        };
        camState = { ...camState, fitted: false };
        markDirty();
      }

      function markDirty() {
        dirty = true;
        if (!document.hidden && !rafId) {
          rafId = requestAnimationFrame(renderLoop);
        }
      }

      function renderLoop(now: number) {
        rafId = 0;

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
          const k = easeOutCubic(t);
          camState = {
            ...camState,
            fitted: false,
            position: {
              x: flyAnim.fromPos.x + (flyAnim.toPos.x - flyAnim.fromPos.x) * k,
              y: flyAnim.fromPos.y + (flyAnim.toPos.y - flyAnim.fromPos.y) * k,
              z: flyAnim.fromPos.z + (flyAnim.toPos.z - flyAnim.fromPos.z) * k,
            },
            target: {
              x: flyAnim.fromTarget.x + (flyAnim.toTarget.x - flyAnim.fromTarget.x) * k,
              y: flyAnim.fromTarget.y + (flyAnim.toTarget.y - flyAnim.fromTarget.y) * k,
              z: flyAnim.fromTarget.z + (flyAnim.toTarget.z - flyAnim.fromTarget.z) * k,
            },
          };
          syncCameraToThree();
          dirty = true;
          if (t >= 1) {
            flyAnim = null;
          } else {
            flyBusy = true;
          }
        }

        if (visualDirty) {
          rebuildVisualAttributes();
          dirty = true;
        } else if (positionsMoved) {
          const selectedIdx = selectedIdRef.current !== null ? (idToIndex.get(selectedIdRef.current) ?? null) : null;
          const focusIdx =
            interactMode === 'nodeDrag' && nodeDrag
              ? nodeDrag.idx
              : hoveredIdx !== null
                ? hoveredIdx
                : selectedIdx;
          updateFocusEdges(focusIdx);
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
        if (!document.hidden && (physics.hasMotion || flyBusy || dirty)) {
          rafId = requestAnimationFrame(renderLoop);
        }
      }

      function resize() {
        W = Math.max(1, container!.clientWidth);
        H = Math.max(1, container!.clientHeight);
        dpr = Math.min(window.devicePixelRatio || 1, 2);
        renderer.setPixelRatio(dpr);
        renderer.setSize(W, H, false);
        pointMat.uniforms.uPixelRatio.value = dpr;
        baseDist = getCameraBasis3D(defaultFit()).distance;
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
        if (interactMode !== 'idle') return;
        flyAnim = null;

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
          const hit = pickNode3D(e.offsetX, e.offsetY);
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
          if (e.pointerId !== dragPointerId || !dragStartCam) return;
          camState = orbitCamera3D(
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
              dragStartCam = cloneCamera3DState(camState);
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

        if (interactMode === 'idle') {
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
          interactMode = 'idle';
          dragStartCam = null;
          dragPointerId = -1;
          const inside = e.type === 'pointerup' && e.offsetX >= 0 && e.offsetX < W && e.offsetY >= 0 && e.offsetY < H;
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
          // 双击：取消待弹出的详情定时器，飞到节点并以它为旋转中心
          cancelSingleClickTimer();
          lastClick = { id: -1, ts: 0 };
          flyToNodeIndex(hit);
        } else {
          // 单击：立即锁定节点，经 240ms 防双击误触窗口后打开现有详情
          lastClick = { id: node.id, ts: now };
          cancelSingleClickTimer();
          singleClickTimer = window.setTimeout(() => {
            singleClickTimer = null;
            onOpenRef.current(node);
          }, 240);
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
        if (interactMode !== 'idle' || e.deltaY === 0) return;
        flyAnim = null;
        const rect = canvas!.getBoundingClientRect();
        const sx = ((e.clientX - rect.left) * W) / Math.max(1, rect.width);
        const sy = ((e.clientY - rect.top) * H) / Math.max(1, rect.height);
        const scale = e.deltaY < 0 ? 1 / 1.14 : 1.14;
        const hitIdx = pickNode3D(sx, sy);
        const anchorDepth = hitIdx !== null ? physics.getPosition(hitIdx) : null;
        camState = zoomCamera3DAtCursor(camState, sx, sy, W, H, scale, anchorDepth);
        syncCameraToThree();
        markDirty();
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
          flyAnim = null;
          camState = zoomCamera3DAtCursor(camState, W * 0.5, H * 0.5, W, H, factor, null);
          syncCameraToThree();
          markDirty();
        },
        reset: () => {
          flyAnim = null;
          camState = defaultFit();
          syncCameraToThree();
          markDirty();
        },
        focusNodeById: (id: number) => {
          const idx = idToIndex.get(id);
          if (idx === undefined) return;
          onSelectRef.current(id);
          visualDirty = true;
          flyToNodeIndex(idx);
        },
        refreshVisuals: () => {
          visualDirty = true;
          markDirty();
        },
      };

      const themeObserver = new MutationObserver(() => {
        visualDirty = true;
        markDirty();
      });
      themeObserver.observe(document.documentElement, { attributes: true, attributeFilter: ['data-theme'] });

      const resizeObserver = new ResizeObserver(() => resize());
      resizeObserver.observe(container);
      window.addEventListener('resize', resize);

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
        pointGeo.dispose();
        pointMat.dispose();
        edgeGeo.dispose();
        edgeMat.dispose();
        renderer.dispose();
      };
    }, [nodes, edges]);

    // 搜索词或外部选中节点 ID 变化时按需重绘
    useEffect(() => {
      ctrlRef.current?.refreshVisuals();
    }, [searchQuery, selectedNodeId]);

    if (nodes.length === 0) {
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
            className="glass-island"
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
            className="glass-island-strong"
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
          data-testid="vector-graph-3d-canvas"
          data-selected-id={selectedNodeId ?? ''}
          aria-label="3D 向量图谱：左键拖空白旋转，中键任意位置平移，滚轮以光标为锚点缩放，左键单击锁定并打开详情，双击飞到节点，拖动节点沿屏幕平面移动"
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
              zIndex: 28,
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
