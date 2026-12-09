/**
 * 3D 向量图谱的局部交互物理：
 * - 绝不跑全图持续力导向：所有节点以服务端 3D 投影坐标为权威语义锚点，静止时零计算。
 * - 拖拽节点沿屏幕平面移动时，拖动路径（含快速扫过）与当前位置附近的节点局部让开，
 *   直连语义邻居轻微随动；离开范围后附近节点自动阻尼回位。
 * - 松手后携带适度指针动量，经解析阻尼弹簧回到原语义位置；回弹路径上扫过的节点同样局部让开。
 */

export interface PhysicsEdge3D {
  src: number;
  dst: number;
  weight: number;
  kind: string;
}

export interface GraphPhysics3DInit {
  ids: number[];
  x: Float32Array | Float64Array;
  y: Float32Array | Float64Array;
  z: Float32Array | Float64Array;
  edges: PhysicsEdge3D[];
  pushRadius?: number;
  returnRadius?: number;
}

interface SpringMotion3D {
  x: number;
  y: number;
  z: number;
  vx: number;
  vy: number;
  vz: number;
}

interface Anchor3D {
  x: number;
  y: number;
  z: number;
}

function advanceSpring3D(
  motion: SpringMotion3D,
  tx: number,
  ty: number,
  tz: number,
  dt: number,
  frequency: number,
  damping: number,
): void {
  if (dt <= 0) return;
  const decay = frequency * damping;
  const oscillation = frequency * Math.sqrt(Math.max(1e-6, 1 - damping * damping));
  const envelope = Math.exp(-decay * dt);
  const cos = Math.cos(oscillation * dt);
  const sin = Math.sin(oscillation * dt) / oscillation;
  const dx = motion.x - tx;
  const dy = motion.y - ty;
  const dz = motion.z - tz;
  const position = cos + decay * sin;
  const velocity = cos - decay * sin;
  const force = -frequency * frequency * sin;

  motion.x = tx + envelope * (dx * position + motion.vx * sin);
  motion.y = ty + envelope * (dy * position + motion.vy * sin);
  motion.z = tz + envelope * (dz * position + motion.vz * sin);
  motion.vx = envelope * (motion.vx * velocity + dx * force);
  motion.vy = envelope * (motion.vy * velocity + dy * force);
  motion.vz = envelope * (motion.vz * velocity + dz * force);
}

export class GraphPhysics3D {
  readonly ids: number[];
  /** 交错扁平坐标 [x0, y0, z0, x1, y1, z1, ...]，可直接交给 Three.js BufferAttribute。 */
  readonly positions: Float32Array;
  /** 语义锚点坐标（服务端 3D 投影结果，永不被物理篡改）。 */
  readonly hx: Float32Array;
  readonly hy: Float32Array;
  readonly hz: Float32Array;

  private readonly n: number;
  private readonly edges: PhysicsEdge3D[];
  private readonly idToIndex: Map<number, number>;
  private readonly pushRadius: number;
  private readonly returnRadius: number;

  private pinnedIdx = -1;
  private returningIdx = -1;
  private pinHome: Anchor3D | null = null;
  private pointerMotion: SpringMotion3D & { time: number } = {
    x: 0,
    y: 0,
    z: 0,
    vx: 0,
    vy: 0,
    vz: 0,
    time: 0,
  };
  private followerTime = 0;
  private spatialDirty = false;
  private sweepFrom: Anchor3D | null = null;

  private readonly spatialOffsets = new Map<number, Anchor3D>();
  private readonly followers = new Map<
    number,
    { x: number; y: number; z: number; gain: number; motion: SpringMotion3D }
  >();
  private readonly rebounds = new Map<
    number,
    { x: number; y: number; z: number; motion: SpringMotion3D; frequency: number; damping: number; last: number }
  >();

  constructor(init: GraphPhysics3DInit) {
    const n = init.ids.length;
    this.n = n;
    this.ids = init.ids;
    this.edges = init.edges;
    this.pushRadius = init.pushRadius ?? 130;
    this.returnRadius = init.returnRadius ?? 115;

    this.positions = new Float32Array(n * 3);
    this.hx = new Float32Array(n);
    this.hy = new Float32Array(n);
    this.hz = new Float32Array(n);
    this.idToIndex = new Map();

    for (let i = 0; i < n; i++) {
      const x = init.x[i];
      const y = init.y[i];
      const z = init.z[i];
      this.hx[i] = x;
      this.hy[i] = y;
      this.hz[i] = z;
      const o = i * 3;
      this.positions[o] = x;
      this.positions[o + 1] = y;
      this.positions[o + 2] = z;
      this.idToIndex.set(init.ids[i], i);
    }
  }

  get hasMotion(): boolean {
    return this.spatialDirty || this.followers.size > 0 || this.rebounds.size > 0;
  }

  get pinnedIndex(): number {
    return this.pinnedIdx;
  }

  getPosition(i: number): Anchor3D {
    const o = i * 3;
    return { x: this.positions[o], y: this.positions[o + 1], z: this.positions[o + 2] };
  }

  getHome(i: number): Anchor3D {
    return { x: this.hx[i], y: this.hy[i], z: this.hz[i] };
  }

  pinById(id: number, now = performance.now()): void {
    const i = this.idToIndex.get(id) ?? -1;
    if (i < 0) return;
    const o = i * 3;
    const cx = this.positions[o];
    const cy = this.positions[o + 1];
    const cz = this.positions[o + 2];

    this.returningIdx = -1;
    this.pinnedIdx = i;
    // 无论是否正在回弹，始终以权威语义位置作为回归锚点
    this.pinHome = { x: this.hx[i], y: this.hy[i], z: this.hz[i] };
    this.rebounds.delete(i);
    this.followers.clear();
    this.spatialOffsets.clear();
    this.spatialDirty = false;
    this.sweepFrom = { x: cx, y: cy, z: cz };
    this.pointerMotion = { x: cx, y: cy, z: cz, vx: 0, vy: 0, vz: 0, time: now };
    this.followerTime = now;

    // 仅捕获直连语义近邻（最多 32 个）
    const gains = new Map<number, number>();
    for (const edge of this.edges) {
      const other = edge.src === id ? edge.dst : edge.dst === id ? edge.src : undefined;
      if (other === undefined || other === id) continue;
      const j = this.idToIndex.get(other);
      if (j === undefined) continue;
      gains.set(j, Math.max(gains.get(j) ?? 0, 0.14 + 0.16 * edge.weight));
    }
    for (const [j, gain] of Array.from(gains)
      .sort((a, b) => b[1] - a[1])
      .slice(0, 32)) {
      this.captureFollower(j, gain);
    }
  }

  private captureFollower(i: number, gain: number): void {
    if (this.followers.has(i)) return;
    const returning = this.rebounds.get(i);
    const o = i * 3;
    const x = this.positions[o];
    const y = this.positions[o + 1];
    const z = this.positions[o + 2];
    this.followers.set(i, {
      x: this.hx[i],
      y: this.hy[i],
      z: this.hz[i],
      gain,
      motion: returning?.motion ?? { x, y, z, vx: 0, vy: 0, vz: 0 },
    });
    this.rebounds.delete(i);
  }

  movePinned(x: number, y: number, z: number, now = performance.now()): void {
    const i = this.pinnedIdx;
    if (i < 0) return;
    const o = i * 3;
    const prevX = this.positions[o];
    const prevY = this.positions[o + 1];
    const prevZ = this.positions[o + 2];
    if (prevX !== x || prevY !== y || prevZ !== z) {
      this.spatialDirty = true;
      if (!this.sweepFrom) {
        this.sweepFrom = { x: prevX, y: prevY, z: prevZ };
      }
      // 快速扫过时立即沿拖拽线段给沿途附近节点施加局部让开冲量
      const segDx = x - prevX;
      const segDy = y - prevY;
      const segDz = z - prevZ;
      if (segDx * segDx + segDy * segDy + segDz * segDz > 16) {
        this.pushAlongSegment(i, prevX, prevY, prevZ, x, y, z, now, this.pushRadius * 0.92, true);
      }
    }

    this.positions[o] = x;
    this.positions[o + 1] = y;
    this.positions[o + 2] = z;

    const p = this.pointerMotion;
    const dt = (now - p.time) / 1000;
    if (dt < 0.004) return;
    const gain = 1 - Math.exp(-dt / 0.022);
    const dx = x - p.x;
    const dy = y - p.y;
    const dz = z - p.z;
    const dist = Math.hypot(dx, dy, dz);
    const scale = Math.min(1 / dt, 1400 / Math.max(1, dist));
    p.vx += (dx * scale - p.vx) * gain;
    p.vy += (dy * scale - p.vy) * gain;
    p.vz += (dz * scale - p.vz) * gain;
    p.x = x;
    p.y = y;
    p.z = z;
    p.time = now;
  }

  releasePinned(now = performance.now(), carryMomentum = true): void {
    const i = this.pinnedIdx;
    const home = this.pinHome;
    if (i < 0 || !home) return;
    const p = this.pointerMotion;
    const carry = carryMomentum ? 0.78 * Math.exp(-Math.max(0, now - p.time) / 32) : 0;
    const o = i * 3;
    this.pinnedIdx = -1;
    this.pinHome = null;
    this.sweepFrom = null;

    this.queueRebound(
      i,
      home,
      {
        x: this.positions[o],
        y: this.positions[o + 1],
        z: this.positions[o + 2],
        vx: p.vx * carry,
        vy: p.vy * carry,
        vz: p.vz * carry,
      },
      now,
      24,
      0.7,
    );
    this.returningIdx = this.rebounds.has(i) ? i : -1;

    for (const [j, neighbor] of this.followers) {
      this.queueRebound(
        j,
        { x: neighbor.x, y: neighbor.y, z: neighbor.z },
        neighbor.motion,
        now,
        18 + 4 * neighbor.gain,
        0.74,
      );
    }
    this.followers.clear();
    this.spatialOffsets.clear();
    this.spatialDirty = false;
  }

  private queueRebound(
    i: number,
    home: Anchor3D,
    motion: SpringMotion3D,
    now: number,
    frequency: number,
    damping: number,
  ): void {
    if (
      motion.x === home.x &&
      motion.y === home.y &&
      motion.z === home.z &&
      motion.vx === 0 &&
      motion.vy === 0 &&
      motion.vz === 0
    ) {
      return;
    }
    this.rebounds.set(i, {
      x: home.x,
      y: home.y,
      z: home.z,
      motion,
      last: now,
      frequency,
      damping,
    });
  }

  private refreshSpatialFollowers(now: number, x: number, y: number, z: number): void {
    this.spatialDirty = false;
    this.spatialOffsets.clear();
    const radius = this.pushRadius;
    const r2 = radius * radius;
    const nearest: Array<{ i: number; dx: number; dy: number; dz: number; d2: number }> = [];

    for (let i = 0; i < this.n; i++) {
      if (i === this.pinnedIdx) continue;
      // 用语义锚点测距，避免被推开后反复脱离又进入而抖动
      const dx = this.hx[i] - x;
      if (dx > radius || dx < -radius) continue;
      const dy = this.hy[i] - y;
      if (dy > radius || dy < -radius) continue;
      const dz = this.hz[i] - z;
      if (dz > radius || dz < -radius) continue;
      const d2 = dx * dx + dy * dy + dz * dz;
      if (d2 < r2) nearest.push({ i, dx, dy, dz, d2 });
    }

    nearest.sort((a, b) => a.d2 - b.d2);
    for (let k = 0; k < Math.min(32, nearest.length); k++) {
      const { i, dx, dy, dz, d2 } = nearest[k];
      const d = Math.sqrt(d2);
      const push = 46 * (1 - d / radius) ** 2;
      if (d > 0.01) {
        this.spatialOffsets.set(i, {
          x: (push * dx) / d,
          y: (push * dy) / d,
          z: (push * dz) / d,
        });
      } else {
        // 完全重合时给确定性方向，避免 NaN 或抖动
        this.spatialOffsets.set(i, {
          x: 0,
          y: i % 2 === 0 ? push : -push,
          z: 0,
        });
      }
      this.captureFollower(i, 0);
    }

    // 离开影响半径的非直连跟随者转入阻尼回弹
    for (const [i, follower] of this.followers) {
      if (follower.gain || this.spatialOffsets.has(i)) continue;
      this.queueRebound(
        i,
        { x: follower.x, y: follower.y, z: follower.z },
        follower.motion,
        now,
        20,
        0.74,
      );
      this.followers.delete(i);
    }
  }

  private pushAlongSegment(
    sourceIdx: number,
    x0: number,
    y0: number,
    z0: number,
    x1: number,
    y1: number,
    z1: number,
    now: number,
    radius: number,
    skipFollowers: boolean,
  ): void {
    const dx = x1 - x0;
    const dy = y1 - y0;
    const dz = z1 - z0;
    const spanSq = dx * dx + dy * dy + dz * dz;
    if (spanSq < 0.25) return;
    const span = Math.sqrt(spanSq);
    const r2 = radius * radius;
    const xMin = Math.min(x0, x1) - radius;
    const xMax = Math.max(x0, x1) + radius;
    const yMin = Math.min(y0, y1) - radius;
    const yMax = Math.max(y0, y1) + radius;
    const zMin = Math.min(z0, z1) - radius;
    const zMax = Math.max(z0, z1) + radius;

    const contacts: Array<{ j: number; ux: number; uy: number; uz: number; d2: number }> = [];
    for (let j = 0; j < this.n; j++) {
      if (j === sourceIdx) continue;
      if (skipFollowers && this.followers.has(j)) continue;
      const o = j * 3;
      const px = this.positions[o];
      if (px < xMin || px > xMax) continue;
      const py = this.positions[o + 1];
      if (py < yMin || py > yMax) continue;
      const pz = this.positions[o + 2];
      if (pz < zMin || pz > zMax) continue;

      const t = Math.max(0, Math.min(1, ((px - x0) * dx + (py - y0) * dy + (pz - z0) * dz) / spanSq));
      const ux = px - (x0 + t * dx);
      const uy = py - (y0 + t * dy);
      const uz = pz - (z0 + t * dz);
      const d2 = ux * ux + uy * uy + uz * uz;
      if (d2 < r2) {
        contacts.push({ j, ux, uy, uz, d2 });
      }
    }

    contacts.sort((a, b) => a.d2 - b.d2);
    for (const { j, ux, uy, uz, d2 } of contacts.slice(0, 32)) {
      const distance = Math.sqrt(d2);
      const speed = Math.min(420, span * 10) * (1 - distance / radius) ** 2;
      let awayX: number;
      let awayY: number;
      let awayZ: number;
      if (distance > 0.01) {
        awayX = ux / distance;
        awayY = uy / distance;
        awayZ = uz / distance;
      } else {
        // 与线段重合时取确定性垂直方向
        const perpX = -dy;
        const perpY = dx;
        const perpZ = 0;
        const pLen = Math.hypot(perpX, perpY, perpZ);
        if (pLen > 0.01) {
          awayX = perpX / pLen;
          awayY = perpY / pLen;
          awayZ = 0;
        } else {
          awayX = 1;
          awayY = 0;
          awayZ = 0;
        }
      }

      const existing = this.rebounds.get(j);
      const o = j * 3;
      const motion = existing?.motion ?? {
        x: this.positions[o],
        y: this.positions[o + 1],
        z: this.positions[o + 2],
        vx: 0,
        vy: 0,
        vz: 0,
      };
      motion.vx += awayX * speed;
      motion.vy += awayY * speed;
      motion.vz += awayZ * speed;
      const vMag = Math.hypot(motion.vx, motion.vy, motion.vz);
      const cap = Math.min(1, 640 / Math.max(1, vMag));
      motion.vx *= cap;
      motion.vy *= cap;
      motion.vz *= cap;
      if (!existing) {
        this.queueRebound(j, { x: this.hx[j], y: this.hy[j], z: this.hz[j] }, motion, now, 20, 0.74);
      }
    }
  }

  private stepFollowers(now: number): boolean {
    if (!this.pinHome || this.pinnedIdx < 0 || now <= this.followerTime) return false;
    const dt = (now - this.followerTime) / 1000;
    this.followerTime = now;
    const o = this.pinnedIdx * 3;
    const x = this.positions[o];
    const y = this.positions[o + 1];
    const z = this.positions[o + 2];

    if (this.spatialDirty) {
      if (this.sweepFrom) {
        this.pushAlongSegment(
          this.pinnedIdx,
          this.sweepFrom.x,
          this.sweepFrom.y,
          this.sweepFrom.z,
          x,
          y,
          z,
          now,
          this.pushRadius * 0.92,
          true,
        );
        this.sweepFrom = { x, y, z };
      }
      this.refreshSpatialFollowers(now, x, y, z);
    }

    const dx = x - this.pinHome.x;
    const dy = y - this.pinHome.y;
    const dz = z - this.pinHome.z;
    const magnitude = Math.hypot(dx, dy, dz);
    let moved = false;

    for (const [i, neighbor] of this.followers) {
      const scale = Math.min(neighbor.gain, 48 / Math.max(1, magnitude));
      const { motion } = neighbor;
      const local = this.spatialOffsets.get(i);
      advanceSpring3D(
        motion,
        neighbor.x + dx * scale + (local?.x ?? 0),
        neighbor.y + dy * scale + (local?.y ?? 0),
        neighbor.z + dz * scale + (local?.z ?? 0),
        dt,
        26,
        0.95,
      );
      const oi = i * 3;
      if (
        this.positions[oi] !== motion.x ||
        this.positions[oi + 1] !== motion.y ||
        this.positions[oi + 2] !== motion.z
      ) {
        moved = true;
      }
      this.positions[oi] = motion.x;
      this.positions[oi + 1] = motion.y;
      this.positions[oi + 2] = motion.z;
    }
    return moved;
  }

  private stepRebounds(now: number): boolean {
    if (!this.rebounds.size) return false;
    const source = this.returningIdx;
    const x0 = source < 0 ? 0 : this.positions[source * 3];
    const y0 = source < 0 ? 0 : this.positions[source * 3 + 1];
    const z0 = source < 0 ? 0 : this.positions[source * 3 + 2];
    let moved = false;

    for (const [i, spring] of this.rebounds) {
      if (now <= spring.last) continue;
      const { motion, x, y, z } = spring;
      advanceSpring3D(motion, x, y, z, (now - spring.last) / 1000, spring.frequency, spring.damping);
      spring.last = now;

      const dist = Math.hypot(motion.x - x, motion.y - y, motion.z - z);
      const spd = Math.hypot(motion.vx, motion.vy, motion.vz);
      const stopped = dist < 0.08 && spd < 1.5;
      const oi = i * 3;
      this.positions[oi] = stopped ? x : motion.x;
      this.positions[oi + 1] = stopped ? y : motion.y;
      this.positions[oi + 2] = stopped ? z : motion.z;
      if (stopped) this.rebounds.delete(i);
      moved = true;
    }

    if (source >= 0) {
      const so = source * 3;
      this.pushAlongSegment(
        source,
        x0,
        y0,
        z0,
        this.positions[so],
        this.positions[so + 1],
        this.positions[so + 2],
        now,
        this.returnRadius,
        false,
      );
      if (!this.rebounds.has(source)) {
        this.returningIdx = -1;
      }
    }
    return moved;
  }

  /** 推进一帧；返回 true 表示本帧有位置变化，false 表示已完全静止可停帧。 */
  step(now = performance.now()): boolean {
    if (!this.hasMotion) return false;
    const following = this.stepFollowers(now);
    const rebounding = this.stepRebounds(now);
    return following || rebounding;
  }
}
