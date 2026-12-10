/**
 * 带投影锚点的局部布图。初始布局在有限帧内停稳，拖动时才唤醒邻近或
 * 相连节点；松手后，参与联动的节点各自回到抓取前的位置。
 * 使用扁平坐标数组和位置网格，避免每帧对全图逐对计算斥力。
 */

export interface PhysicsNodeRef {
  /** 与 nodes 数组同序的扁平坐标（输出写回这里，供渲染层直接读）。 */
  x: number;
  y: number;
  homeX: number;
  homeY: number;
}

export interface PhysicsEdge {
  src: number;
  dst: number;
  weight: number;
  kind: string;
}

export interface GraphPhysicsInit {
  /** 节点 id，与 x/y 数组同序。 */
  ids: number[];
  /** 初始/锚点 x 坐标（后端投影经间距拉伸后）。 */
  x: Float64Array;
  y: Float64Array;
  edges: PhysicsEdge[];
  /** 斥力截断距离：超出不计（纯性能优化，不影响近场结果）。 */
  cutoff?: number;
  /** 斥力最小距离钳制 —— 没有它 1/dSq 会爆成 NaN。 */
  minDist?: number;
  /** 允许偏离锚点的最大距离（安全网）。 */
  maxDrift?: number;
  maxSpeed?: number;
  /** 温度衰减总帧数：跑满这么多帧后 alpha 归零、物理停机。 */
  ticks?: number;
  /**
   * 后端是否给出权威布局（UMAP 投影）。
   *
   * ⚠️ 为 true 时弹簧必须**弱**（除以 densityScale²），只起"别让相连点飘走"的
   *    弱约束。用固定 targetDist 的强弹簧会把每对相连的点拉到同一距离，
   *    等于抹掉投影算出来的相对远近 —— 这正是画面变成均匀球体的原因之一。
   */
  layoutLocked?: boolean;
}

const DEFAULTS = {
  cutoff: 250,
  minDist: 12,
  maxDrift: 96,
  maxSpeed: 8,
  ticks: 16,
};

// Exact damped-spring step: position and velocity are in world units and
// seconds. Advancing by real time keeps the same response at 60 or 144 Hz.
//
// ⚠️ 2026-12-09 导出：Git 画布拖节点松手弹回要用同一套（老大：「跟向量图谱那样子」）。
export interface SpringMotion {
  x: number;
  y: number;
  vx: number;
  vy: number;
}

export function advanceSpring(
  motion: SpringMotion, x: number, y: number, dt: number, frequency: number, damping: number,
): void {
  const decay = frequency * damping;
  const oscillation = frequency * Math.sqrt(1 - damping * damping);
  const envelope = Math.exp(-decay * dt);
  const cos = Math.cos(oscillation * dt);
  const sin = Math.sin(oscillation * dt) / oscillation;
  const dx = motion.x - x, dy = motion.y - y;
  const position = cos + decay * sin;
  const velocity = cos - decay * sin;
  const force = -frequency * frequency * sin;
  motion.x = x + envelope * (dx * position + motion.vx * sin);
  motion.y = y + envelope * (dy * position + motion.vy * sin);
  motion.vx = envelope * (motion.vx * velocity + dx * force);
  motion.vy = envelope * (motion.vy * velocity + dy * force);
}

export class GraphPhysics {
  /** 节点 id 顺序（供渲染层把扁平数组映射回节点）。 */
  readonly ids: number[];
  /** 当前坐标（渲染层直接读这两个数组）。 */
  readonly px: Float64Array;
  readonly py: Float64Array;
  /** 锚点坐标。 */
  readonly hx: Float64Array;
  readonly hy: Float64Array;

  alpha = 1;
  frame = 0;
  settled = false;

  private readonly vx: Float64Array;
  private readonly vy: Float64Array;
  private readonly n: number;
  private readonly edges: PhysicsEdge[];
  private readonly idToIndex: Map<number, number>;

  private readonly cutoffSq: number;
  private readonly minDistSq: number;
  private readonly maxDriftSq: number;
  private readonly maxSpeed: number;
  private readonly ticks: number;
  private readonly repulseK: number;
  private readonly gravityK: number;
  private readonly homeK: number;
  private readonly basePull: number;
  private readonly spreadFactor: number;

  /** 拖拽中被"拿住"的节点下标：不受力，位置完全由指针决定。 */
  private pinnedIdx = -1;
  private returningIdx = -1;
  private pinHome: { x: number; y: number } | null = null;
  private pointerMotion: SpringMotion & { time: number } = { x: 0, y: 0, vx: 0, vy: 0, time: 0 };
  private followerTime = 0;
  private spatialDirty = false;
  private readonly spatialOffsets = new Map<number, { x: number; y: number }>();
  private readonly followers = new Map<number, {
    x: number; y: number; gain: number; motion: SpringMotion;
  }>();
  private readonly rebounds = new Map<number, {
    x: number; y: number; motion: SpringMotion; frequency: number; damping: number; last: number;
  }>();

  get hasMotion(): boolean {
    return !this.settled || this.spatialDirty || this.followers.size > 0 || this.rebounds.size > 0;
  }

  // ---- 空间网格复用缓冲区（每帧重建，但不重新分配）----
  private cellOf: Int32Array;
  private cellStart: Int32Array;
  private cellCursor: Int32Array;
  private cellItems: Int32Array;
  private gridCols = 0;
  private gridRows = 0;
  private gridSize = 0;

  constructor(init: GraphPhysicsInit) {
    const n = init.ids.length;
    this.n = n;
    this.ids = init.ids;
    this.edges = init.edges;

    this.px = Float64Array.from(init.x);
    this.py = Float64Array.from(init.y);
    this.hx = Float64Array.from(init.x);
    this.hy = Float64Array.from(init.y);
    this.vx = new Float64Array(n);
    this.vy = new Float64Array(n);

    this.idToIndex = new Map();
    for (let i = 0; i < n; i++) this.idToIndex.set(init.ids[i], i);

    const cutoff = init.cutoff ?? DEFAULTS.cutoff;
    const minDist = init.minDist ?? DEFAULTS.minDist;
    this.cutoffSq = cutoff * cutoff;
    this.minDistSq = minDist * minDist;
    this.maxDriftSq = (init.maxDrift ?? DEFAULTS.maxDrift) ** 2;
    this.maxSpeed = init.maxSpeed ?? DEFAULTS.maxSpeed;
    this.ticks = Math.max(1, init.ticks ?? DEFAULTS.ticks);

    // 密度因子沿用旧公式：sqrt(n / 40)，语义是"节点数是基准的几倍"
    const densityScale = Math.max(1, Math.sqrt(n / 40));
    // 斥力：轻微随规模衰减，中心才有力气把点推开
    this.repulseK = 2100 / Math.sqrt(densityScale);
    // 重力：很弱，避免整体往中心收
    this.gravityK = 0.00042 / densityScale;
    /**
     * 回位弹簧。
     *
     * ⚠️ 旧值 0.00165 太弱：斥力把它顶穿之后没有任何东西能把点拉回来，
     *    于是绝大多数点常年贴在漂移边界上（实测 58%）。现在按 densityScale
     *    提到 0.02 量级，让"回到投影位置"是真正的主动力，漂移钳制只当兜底。
     *    配合 alpha 衰减，强回位不会造成持续抽搐 —— 温度一到 0 全停。
     */
    this.homeK = Math.min(0.06, 0.02 * Math.sqrt(densityScale) / Math.sqrt(8.23));

    const isLarge = n > 40;
    this.spreadFactor = isLarge ? 1.9 : 1.0;
    // 锁定布局下弹簧只做弱约束（除以 densityScale²），否则会抹平投影的相对远近
    this.basePull = (isLarge ? 0.0052 : 0.008) / (init.layoutLocked ? densityScale * densityScale : 1);

    this.cellOf = new Int32Array(n);
    this.cellStart = new Int32Array(16);
    this.cellCursor = new Int32Array(16);
    this.cellItems = new Int32Array(n);
    this.gridSize = cutoff;
  }

  /** 拖拽开始：锁定当前位置与直连节点，空间邻居随鼠标更新。 */
  pinById(id: number, now = performance.now()): void {
    const i = this.idToIndex.get(id) ?? -1;
    if (i < 0) return;
    const previous = this.rebounds.get(i);
    this.returningIdx = -1;
    this.pinnedIdx = i;
    this.pinHome = previous ? { x: previous.x, y: previous.y } : { x: this.px[i], y: this.py[i] };
    this.rebounds.delete(i);
    this.followers.clear();
    this.spatialOffsets.clear();
    this.spatialDirty = false;
    this.pointerMotion = { x: this.px[i], y: this.py[i], vx: 0, vy: 0, time: now };
    this.followerTime = now;

    // Only semantic links are chosen at grab time. Nearby nodes are chosen
    // around the current drag point, independently of those links.
    const gains = new Map<number, number>();
    for (const edge of this.edges) {
      const other = edge.src === id ? edge.dst : edge.dst === id ? edge.src : undefined;
      if (other === undefined || other === id) continue;
      const j = this.idToIndex.get(other);
      if (j === undefined) continue;
      gains.set(j, Math.max(gains.get(j) ?? 0, 0.18 + 0.18 * edge.weight));
    }
    for (const [j, gain] of Array.from(gains).sort((a, b) => b[1] - a[1]).slice(0, 32)) {
      this.captureFollower(j, gain);
    }
  }

  private captureFollower(i: number, gain: number): void {
    if (this.followers.has(i)) return;
    const returning = this.rebounds.get(i);
    const x = this.px[i], y = this.py[i];
    this.followers.set(i, {
      x: returning?.x ?? x, y: returning?.y ?? y, gain,
      motion: returning?.motion ?? { x, y, vx: 0, vy: 0 },
    });
    this.rebounds.delete(i);
  }

  private refreshSpatialFollowers(now: number, x: number, y: number): void {
    this.spatialDirty = false;
    this.spatialOffsets.clear();
    const radius = 180;
    const nearest: { i: number; dx: number; dy: number; d2: number }[] = [];
    // Scan once on a moved frame; sort only in-radius candidates and animate
    // at most 32 spatial neighbors, independently of the linked nodes.
    for (let i = 0; i < this.n; i++) {
      if (i === this.pinnedIdx) continue;
      // Use the node's resting position to prevent it from repeatedly losing
      // and regaining contact merely because this same force moved it.
      const anchor = this.followers.get(i) ?? this.rebounds.get(i);
      const dx = (anchor?.x ?? this.px[i]) - x;
      const dy = (anchor?.y ?? this.py[i]) - y;
      const d2 = dx * dx + dy * dy;
      if (d2 < radius * radius) nearest.push({ i, dx, dy, d2 });
    }
    nearest.sort((a, b) => a.d2 - b.d2);
    for (let n = 0; n < Math.min(32, nearest.length); n++) {
      const { i, dx, dy, d2 } = nearest[n];
      const d = Math.sqrt(d2);
      const push = 54 * (1 - d / radius) ** 2;
      // The direction is undefined on an exact overlap. Use a stable side so
      // a stationary pointer cannot make overlapping points alternate sides.
      this.spatialOffsets.set(i, d > 0.01
        ? { x: push * dx / d, y: push * dy / d }
        : { x: 0, y: i % 2 === 0 ? push : -push });
      this.captureFollower(i, 0);
    }
    for (const [i, follower] of this.followers) {
      if (follower.gain || this.spatialOffsets.has(i)) continue;
      this.queueRebound(i, follower, follower.motion, now, 20, 0.74);
      this.followers.delete(i);
    }
  }

  /** The grabbed node stays under the pointer; track recent movement for release. */
  movePinned(x: number, y: number, now = performance.now()): void {
    const i = this.pinnedIdx;
    if (i < 0) return;
    this.spatialDirty ||= this.px[i] !== x || this.py[i] !== y;
    this.px[i] = x;
    this.py[i] = y;
    const p = this.pointerMotion;
    const dt = (now - p.time) / 1000;
    if (dt < 0.004) return; // accumulate nearby input samples
    const gain = 1 - Math.exp(-dt / 0.022);
    const dx = x - p.x, dy = y - p.y;
    // A dropped event or a pointer jump must not fling the layout away.
    const scale = Math.min(1 / dt, 1400 / Math.max(1, Math.hypot(dx, dy)));
    p.vx += (dx * scale - p.vx) * gain;
    p.vy += (dy * scale - p.vy) * gain;
    p.x = x;
    p.y = y;
    p.time = now;
  }

  /** Release preserves the original anchor without throwing a paused/cancelled grab. */
  releasePinned(now = performance.now(), carryMomentum = true): void {
    const i = this.pinnedIdx;
    const home = this.pinHome;
    if (i < 0 || !home) return;
    const p = this.pointerMotion;
    const carry = carryMomentum ? 0.85 * Math.exp(-Math.max(0, now - p.time) / 32) : 0;
    this.pinnedIdx = -1;
    this.pinHome = null;
    this.queueRebound(i, home, {
      x: this.px[i], y: this.py[i], vx: p.vx * carry, vy: p.vy * carry,
    }, now, 25, 0.69);
    this.returningIdx = this.rebounds.has(i) ? i : -1;
    for (const [j, neighbor] of this.followers) {
      this.queueRebound(j, neighbor, neighbor.motion, now, 18 + 4 * neighbor.gain, 0.74);
    }
    this.followers.clear();
    this.spatialOffsets.clear();
    this.spatialDirty = false;
  }

  private queueRebound(
    i: number, home: { x: number; y: number }, motion: SpringMotion,
    now: number, frequency: number, damping: number,
  ): void {
    if (motion.x === home.x && motion.y === home.y && motion.vx === 0 && motion.vy === 0) return;
    this.rebounds.set(i, { x: home.x, y: home.y, motion, last: now, frequency, damping });
  }

  private stepFollowers(now: number): boolean {
    if (!this.pinHome || this.pinnedIdx < 0 || now <= this.followerTime) return false;
    const dt = (now - this.followerTime) / 1000;
    this.followerTime = now;
    const x = this.px[this.pinnedIdx], y = this.py[this.pinnedIdx];
    if (this.spatialDirty) this.refreshSpatialFollowers(now, x, y);
    const dx = x - this.pinHome.x;
    const dy = y - this.pinHome.y;
    const magnitude = Math.hypot(dx, dy);
    let moved = false;
    for (const [i, neighbor] of this.followers) {
      const scale = Math.min(neighbor.gain, 52 / Math.max(1, magnitude));
      const { motion } = neighbor;
      const local = this.spatialOffsets.get(i);
      advanceSpring(motion, neighbor.x + dx * scale + (local?.x ?? 0),
        neighbor.y + dy * scale + (local?.y ?? 0), dt, 26, 0.96);
      moved ||= this.px[i] !== motion.x || this.py[i] !== motion.y;
      this.px[i] = motion.x;
      this.py[i] = motion.y;
    }
    return moved;
  }

  private pushAlongReturn(i: number, x0: number, y0: number, now: number): void {
    const x1 = this.px[i], y1 = this.py[i];
    const dx = x1 - x0, dy = y1 - y0;
    const spanSq = dx * dx + dy * dy;
    if (spanSq < 0.25) return;
    const span = Math.sqrt(spanSq);
    const radius = 145;
    const xMin = Math.min(x0, x1) - radius, xMax = Math.max(x0, x1) + radius;
    const yMin = Math.min(y0, y1) - radius, yMax = Math.max(y0, y1) + radius;
    const contacts: { j: number; ux: number; uy: number; d2: number }[] = [];
    // Sweep between rendered positions rather than testing only the endpoint.
    // A fast spring can pass a whole group between two animation frames.
    for (let j = 0; j < this.n; j++) {
      if (j === i) continue;
      const x = this.px[j], y = this.py[j];
      if (x < xMin || x > xMax || y < yMin || y > yMax) continue;
      const t = Math.max(0, Math.min(1, ((x - x0) * dx + (y - y0) * dy) / spanSq));
      const ux = x - (x0 + t * dx), uy = y - (y0 + t * dy);
      const d2 = ux * ux + uy * uy;
      if (d2 < radius * radius) contacts.push({ j, ux, uy, d2 });
    }
    contacts.sort((a, b) => a.d2 - b.d2);
    for (const { j, ux, uy, d2 } of contacts.slice(0, 32)) {
      const distance = Math.sqrt(d2);
      const speed = Math.min(450, span * 11) * (1 - distance / radius) ** 2;
      const awayX = distance > 0.01 ? ux / distance : -dy / span;
      const awayY = distance > 0.01 ? uy / distance : dx / span;
      const existing = this.rebounds.get(j);
      const x = this.px[j], y = this.py[j];
      const motion = existing?.motion ?? { x, y, vx: 0, vy: 0 };
      motion.vx += awayX * speed;
      motion.vy += awayY * speed;
      const scale = Math.min(1, 680 / Math.max(1, Math.hypot(motion.vx, motion.vy)));
      motion.vx *= scale;
      motion.vy *= scale;
      if (!existing) this.queueRebound(j, { x, y }, motion, now, 20, 0.74);
    }
  }

  private stepRebounds(now: number): boolean {
    if (!this.rebounds.size) return false;
    const source = this.returningIdx;
    const x0 = source < 0 ? 0 : this.px[source];
    const y0 = source < 0 ? 0 : this.py[source];
    let moved = false;
    for (const [i, spring] of this.rebounds) {
      if (now <= spring.last) continue;
      const { motion, x, y } = spring;
      advanceSpring(motion, x, y, (now - spring.last) / 1000, spring.frequency, spring.damping);
      spring.last = now;
      const stopped = Math.hypot(motion.x - x, motion.y - y) < 0.12 && Math.hypot(motion.vx, motion.vy) < 2;
      this.px[i] = stopped ? x : motion.x;
      this.py[i] = stopped ? y : motion.y;
      this.vx[i] = 0;
      this.vy[i] = 0;
      if (stopped) this.rebounds.delete(i);
      moved = true;
    }
    if (source >= 0) {
      this.pushAlongReturn(source, x0, y0, now);
      if (!this.rebounds.has(source)) this.returningIdx = -1;
    }
    return moved;
  }

  /** 重新加热，让画面重新"活"一小段（拖拽、重置视角时用）。 */
  reheat(to = 0.65): void {
    this.alpha = Math.max(this.alpha, to);
    this.frame = Math.min(this.frame, Math.floor(this.ticks * (1 - to)));
    this.settled = false;
  }

  /**
   * 跑一帧。
   * @returns 本帧是否真的动了（false 表示已停机，调用方可完全跳过重绘/物理）。
   */
  step(now = performance.now()): boolean {
    if (this.settled || this.alpha <= 0) {
      this.settled = true;
      const following = this.stepFollowers(now);
      return this.stepRebounds(now) || following;
    }

    const a = this.alpha;
    const repulsion = this.repulseK * a * a;

    this.applyRepulsion(repulsion);
    this.applySprings(a);
    this.integrate(a);
    this.stepFollowers(now);
    this.stepRebounds(now);

    this.frame++;
    const next = 1 - this.frame / this.ticks;
    this.alpha = next > 0 ? next : 0;
    if (this.alpha === 0) {
      this.vx.fill(0);
      this.vy.fill(0);
      this.settled = true;
    }
    return true;
  }

  /**
   * 两两斥力 —— 唯一的热点，用均匀网格剔除。
   *
   * 网格边长 = 截断距离 cutoff，所以任意一对距离 < cutoff 的点必然落在
   * 同格或相邻格，只需扫 3x3 邻域（并且只扫"右半边"避免重复计数）。
   * 索引结构用整数键 + Int32Array 前缀和桶，不用 Map（字符串键会让它更慢）。
   */
  private applyRepulsion(repulsion: number): void {
    const px = this.px, py = this.py, pvx = this.vx, pvy = this.vy;
    const cutoffSq = this.cutoffSq;
    const minDistSq = this.minDistSq;
    const pinnedIdx = this.pinnedIdx;

    this.rebuildGrid();

    const cols = this.gridCols;
    const rows = this.gridRows;
    const cellStart = this.cellStart;
    const cellItems = this.cellItems;
    const cellCount = cols * rows;

    for (let ci = 0; ci < cellCount; ci++) {
      const startA = cellStart[ci];
      const endA = cellStart[ci + 1];
      if (startA === endA) continue;
      const gx = ci % cols;
      const gy = (ci / cols) | 0;

      for (let ox = 0; ox <= 1; ox++) {
        for (let oy = -1; oy <= 1; oy++) {
          // 自身格只走 oy<0 的兄弟格，配合 i<j 保证每对只算一次
          if (ox === 0 && oy < 0) continue;
          const nx = gx + ox;
          const ny = gy + oy;
          if (nx >= cols || ny < 0 || ny >= rows) continue;
          const cj = ny * cols + nx;
          const startB = cellStart[cj];
          const endB = cellStart[cj + 1];
          if (startB === endB) continue;

          if (cj === ci) {
            for (let ai = startA; ai < endA; ai++) {
              const i = cellItems[ai];
              const x0 = px[i], y0 = py[i];
              let vx0 = pvx[i], vy0 = pvy[i];
              const iFree = i !== pinnedIdx;
              for (let bi = ai + 1; bi < endA; bi++) {
                const j = cellItems[bi];
                const dx = px[j] - x0;
                const dy = py[j] - y0;
                const rawSq = dx * dx + dy * dy;
                if (rawSq > cutoffSq) continue;
                const dSq = rawSq < minDistSq ? minDistSq : rawSq;
                const d = Math.sqrt(dSq);
                const rep = repulsion / dSq;
                const fx = (dx / d) * rep;
                const fy = (dy / d) * rep;
                if (iFree) { vx0 -= fx; vy0 -= fy; }
                if (j !== pinnedIdx) { pvx[j] += fx; pvy[j] += fy; }
              }
              if (iFree) { pvx[i] = vx0; pvy[i] = vy0; }
            }
          } else {
            for (let ai = startA; ai < endA; ai++) {
              const i = cellItems[ai];
              const x0 = px[i], y0 = py[i];
              let vx0 = pvx[i], vy0 = pvy[i];
              const iFree = i !== pinnedIdx;
              for (let bi = startB; bi < endB; bi++) {
                const j = cellItems[bi];
                const dx = px[j] - x0;
                const dy = py[j] - y0;
                const rawSq = dx * dx + dy * dy;
                if (rawSq > cutoffSq) continue;
                const dSq = rawSq < minDistSq ? minDistSq : rawSq;
                const d = Math.sqrt(dSq);
                const rep = repulsion / dSq;
                const fx = (dx / d) * rep;
                const fy = (dy / d) * rep;
                if (iFree) { vx0 -= fx; vy0 -= fy; }
                if (j !== pinnedIdx) { pvx[j] += fx; pvy[j] += fy; }
              }
              if (iFree) { pvx[i] = vx0; pvy[i] = vy0; }
            }
          }
        }
      }
    }
  }

  /** 重建均匀网格（前缀和分桶，O(n)）。 */
  private rebuildGrid(): void {
    const n = this.n;
    const px = this.px, py = this.py;
    const size = this.gridSize;

    let lo = Infinity, hi = -Infinity, lo2 = Infinity, hi2 = -Infinity;
    for (let i = 0; i < n; i++) {
      const x = px[i], y = py[i];
      if (x < lo) lo = x;
      if (x > hi) hi = x;
      if (y < lo2) lo2 = y;
      if (y > hi2) hi2 = y;
    }
    if (!Number.isFinite(lo)) { lo = 0; hi = 0; lo2 = 0; hi2 = 0; }

    const cols = Math.max(1, Math.ceil((hi - lo) / size) + 1);
    const rows = Math.max(1, Math.ceil((hi2 - lo2) / size) + 1);
    this.gridCols = cols;
    this.gridRows = rows;

    const total = cols * rows;
    if (this.cellStart.length < total + 1) {
      this.cellStart = new Int32Array(total + 1);
      this.cellCursor = new Int32Array(total + 1);
    } else {
      this.cellStart.fill(0, 0, total + 1);
    }
    if (this.cellItems.length < n) this.cellItems = new Int32Array(n);

    const cellStart = this.cellStart;
    const cellOf = this.cellOf;

    for (let i = 0; i < n; i++) {
      let gx = Math.floor((px[i] - lo) / size);
      let gy = Math.floor((py[i] - lo2) / size);
      if (gx < 0) gx = 0; else if (gx >= cols) gx = cols - 1;
      if (gy < 0) gy = 0; else if (gy >= rows) gy = rows - 1;
      const c = gy * cols + gx;
      cellOf[i] = c;
      cellStart[c + 1]++;
    }
    for (let c = 0; c < total; c++) cellStart[c + 1] += cellStart[c];

    const cursor = this.cellCursor;
    cursor.set(cellStart.subarray(0, total + 1));
    const items = this.cellItems;
    for (let i = 0; i < n; i++) {
      items[cursor[cellOf[i]]++] = i;
    }
  }

  /** 边弹簧。 */
  private applySprings(a: number): void {
    const px = this.px, py = this.py, pvx = this.vx, pvy = this.vy;
    const pinnedIdx = this.pinnedIdx;
    const basePull = this.basePull * a;
    const spreadFactor = this.spreadFactor;
    const idToIndex = this.idToIndex;

    for (let e = 0; e < this.edges.length; e++) {
      const edge = this.edges[e];
      const i = idToIndex.get(edge.src);
      const j = idToIndex.get(edge.dst);
      if (i === undefined || j === undefined) continue;
      const dx = px[j] - px[i];
      const dy = py[j] - py[i];
      const dist = Math.sqrt(dx * dx + dy * dy) || 1;
      const targetDist =
        (edge.kind === 'semantic' ? 245 : edge.kind === 'abstract_of' ? 190 : 86) * spreadFactor;
      const pull = (dist - targetDist) * basePull * edge.weight;
      const fx = (dx / dist) * pull;
      const fy = (dy / dist) * pull;
      if (i !== pinnedIdx) { pvx[i] += fx; pvy[i] += fy; }
      if (j !== pinnedIdx) { pvx[j] -= fx; pvy[j] -= fy; }
    }
  }

  /** 当前动能指标（调试与测试用，判断"到底还在不在动"）。 */
  kinetic(): { max: number; p99: number; avg: number } {
    const n = this.n;
    if (n === 0) return { max: 0, p99: 0, avg: 0 };
    const spds = new Float64Array(n);
    let sum = 0;
    for (let i = 0; i < n; i++) {
      const s = Math.sqrt(this.vx[i] * this.vx[i] + this.vy[i] * this.vy[i]);
      spds[i] = s;
      sum += s;
    }
    // 只需 p99 与 max，做一次数值排序即可（n 只有几千）
    const sorted = Array.from(spds).sort((a, b) => a - b);
    return { max: sorted[n - 1], p99: sorted[Math.floor(n * 0.99)], avg: sum / n };
  }

  /** 回位 / 重力 / 阻尼 / 积分 / 漂移安全网。 */
  private integrate(a: number): void {
    const n = this.n;
    const px = this.px, py = this.py, pvx = this.vx, pvy = this.vy;
    const hx = this.hx, hy = this.hy;
    const gk = this.gravityK * a;
    const hk = this.homeK * a;
    const damp = 0.82;
    const maxSpeed = this.maxSpeed;
    const maxDriftSq = this.maxDriftSq;
    const pinnedIdx = this.pinnedIdx;

    for (let i = 0; i < n; i++) {
      if (i === pinnedIdx || (this.followers.size > 0 && this.followers.has(i)) || (this.rebounds.size > 0 && this.rebounds.has(i))) continue;

      pvx[i] -= px[i] * gk * 0.35;
      pvy[i] -= py[i] * gk * 0.35;
      pvx[i] += (hx[i] - px[i]) * hk;
      pvy[i] += (hy[i] - py[i]) * hk;

      pvx[i] *= damp;
      pvy[i] *= damp;

      const sp = Math.sqrt(pvx[i] * pvx[i] + pvy[i] * pvy[i]);
      if (sp > maxSpeed) {
        const k = maxSpeed / sp;
        pvx[i] *= k;
        pvy[i] *= k;
      }

      px[i] += pvx[i];
      py[i] += pvy[i];

      // 漂移安全网：只在真飞出去时兜底，软收（保留部分速度，避免反复弹）
      const dx = px[i] - hx[i];
      const dy = py[i] - hy[i];
      const d2 = dx * dx + dy * dy;
      if (d2 > maxDriftSq) {
        const k = Math.sqrt(maxDriftSq / d2);
        px[i] = hx[i] + dx * k;
        py[i] = hy[i] + dy * k;
        pvx[i] *= 0.35;
        pvy[i] *= 0.35;
      }
    }
  }
}
