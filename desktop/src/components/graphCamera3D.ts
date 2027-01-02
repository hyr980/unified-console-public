/**
 * 3D 向量图谱相机几何与交互数学（纯 TS，无 DOM/WebGL 依赖，便于单测与端到端复用）。
 *
 * 约定与 Three.js PerspectiveCamera 右手坐标系（worldUp = +Y）完全一致：
 * - 左键拖空白：绕 target 球面轨道旋转
 * - 中键任意位置拖：沿相机右/上平面 1:1 屏幕空间平移
 * - 滚轮缩放：以光标射线与锚点平面的交点为不动点等比缩放，保证该点在屏幕上零漂移
 */

export interface Vec3 {
  x: number;
  y: number;
  z: number;
}

export interface Camera3DState {
  position: Vec3;
  target: Vec3;
  fovDeg: number;
  fitted: boolean;
}

export interface CameraBasis3D {
  forward: Vec3;
  right: Vec3;
  up: Vec3;
  distance: number;
}

const MIN_POLAR = 0.06;
const MAX_POLAR = Math.PI - 0.06;

export function cloneCamera3DState(s: Camera3DState): Camera3DState {
  return {
    position: { ...s.position },
    target: { ...s.target },
    fovDeg: s.fovDeg,
    fitted: s.fitted,
  };
}

function normalize3(v: Vec3): Vec3 {
  const len = Math.hypot(v.x, v.y, v.z);
  if (len < 1e-12) return { x: 0, y: 0, z: -1 };
  return { x: v.x / len, y: v.y / len, z: v.z / len };
}

function cross3(a: Vec3, b: Vec3): Vec3 {
  return {
    x: a.y * b.z - a.z * b.y,
    y: a.z * b.x - a.x * b.z,
    z: a.x * b.y - a.y * b.x,
  };
}

function dot3(a: Vec3, b: Vec3): number {
  return a.x * b.x + a.y * b.y + a.z * b.z;
}

export function getCameraBasis3D(state: Camera3DState): CameraBasis3D {
  const fx = state.target.x - state.position.x;
  const fy = state.target.y - state.position.y;
  const fz = state.target.z - state.position.z;
  const distance = Math.max(1e-6, Math.hypot(fx, fy, fz));
  const forward = { x: fx / distance, y: fy / distance, z: fz / distance };

  const worldUp: Vec3 = Math.abs(forward.y) > 0.999 ? { x: 0, y: 0, z: 1 } : { x: 0, y: 1, z: 0 };
  const right = normalize3(cross3(forward, worldUp));
  const up = normalize3(cross3(right, forward));
  return { forward, right, up, distance };
}

/** 计算适配全部节点的默认 3D 视角（空图或单点也保持有限安全距离）。 */
export function fitCamera3D(
  xs: Float32Array | Float64Array | number[],
  ys: Float32Array | Float64Array | number[],
  zs: Float32Array | Float64Array | number[],
  aspect: number,
  fovDeg = 46,
): Camera3DState {
  const n = xs.length;
  if (n === 0) {
    return {
      position: { x: 0, y: 0, z: 900 },
      target: { x: 0, y: 0, z: 0 },
      fovDeg,
      fitted: true,
    };
  }
  let minX = xs[0], maxX = xs[0];
  let minY = ys[0], maxY = ys[0];
  let minZ = zs[0], maxZ = zs[0];
  for (let i = 1; i < n; i++) {
    const x = xs[i], y = ys[i], z = zs[i];
    if (x < minX) minX = x;
    if (x > maxX) maxX = x;
    if (y < minY) minY = y;
    if (y > maxY) maxY = y;
    if (z < minZ) minZ = z;
    if (z > maxZ) maxZ = z;
  }
  const cx = (minX + maxX) * 0.5;
  const cy = (minY + maxY) * 0.5;
  const cz = (minZ + maxZ) * 0.5;

  let maxR = 0;
  for (let i = 0; i < n; i++) {
    const r = Math.hypot(xs[i] - cx, ys[i] - cy, zs[i] - cz);
    if (r > maxR) maxR = r;
  }
  const radius = Math.max(120, maxR);
  const vFov = (fovDeg * Math.PI) / 180;
  const safeAspect = Math.max(0.25, aspect || 1);
  const hFov = 2 * Math.atan(Math.tan(vFov * 0.5) * safeAspect);
  const minHalfFov = Math.min(vFov, hFov) * 0.5;
  const dist = (radius / Math.max(0.15, Math.sin(minHalfFov))) * 1.08;

  // 轻微斜俯角，开场即有明确三维纵深感
  const azimuth = 0.42;
  const polar = Math.PI * 0.43;
  const sinP = Math.sin(polar);
  return {
    target: { x: cx, y: cy, z: cz },
    position: {
      x: cx + dist * sinP * Math.sin(azimuth),
      y: cy + dist * Math.cos(polar),
      z: cz + dist * sinP * Math.cos(azimuth),
    },
    fovDeg,
    fitted: true,
  };
}

/** 左键拖空白：绕 target 做球面轨道旋转。 */
export function orbitCamera3D(
  state: Camera3DState,
  deltaX: number,
  deltaY: number,
  width: number,
  height: number,
): Camera3DState {
  const ox = state.position.x - state.target.x;
  const oy = state.position.y - state.target.y;
  const oz = state.position.z - state.target.z;
  const radius = Math.max(1e-3, Math.hypot(ox, oy, oz));
  // One angular scale for both axes so diagonal drags keep their direction on wide screens.
  const radiansPerPixel = Math.PI / Math.max(360, Math.min(width, height));
  const theta = Math.atan2(ox, oz) - deltaX * radiansPerPixel;
  const rawPhi = Math.acos(Math.max(-1, Math.min(1, oy / radius))) - deltaY * radiansPerPixel;
  const phi = Math.max(MIN_POLAR, Math.min(MAX_POLAR, rawPhi));

  const sinPhi = Math.sin(phi);
  return {
    ...state,
    fitted: false,
    position: {
      x: state.target.x + radius * sinPhi * Math.sin(theta),
      y: state.target.y + radius * Math.cos(phi),
      z: state.target.z + radius * sinPhi * Math.cos(theta),
    },
  };
}

/** 中键平移：沿当前相机屏幕平面 1:1 移动相机与目标点。 */
export function panCamera3D(
  state: Camera3DState,
  deltaX: number,
  deltaY: number,
  _width: number,
  height: number,
): Camera3DState {
  const basis = getCameraBasis3D(state);
  const vFov = (state.fovDeg * Math.PI) / 180;
  const worldPerPixel = (2 * basis.distance * Math.tan(vFov * 0.5)) / Math.max(1, height);
  const moveX = -deltaX * worldPerPixel;
  const moveY = deltaY * worldPerPixel;

  const dx = basis.right.x * moveX + basis.up.x * moveY;
  const dy = basis.right.y * moveX + basis.up.y * moveY;
  const dz = basis.right.z * moveX + basis.up.z * moveY;

  return {
    ...state,
    fitted: false,
    position: {
      x: state.position.x + dx,
      y: state.position.y + dy,
      z: state.position.z + dz,
    },
    target: {
      x: state.target.x + dx,
      y: state.target.y + dy,
      z: state.target.z + dz,
    },
  };
}

/** 从屏幕 CSS 像素坐标生成世界空间单位射线。 */
export function rayFromScreen3D(
  state: Camera3DState,
  sx: number,
  sy: number,
  width: number,
  height: number,
): { origin: Vec3; dir: Vec3 } {
  const basis = getCameraBasis3D(state);
  const ndcX = (sx / Math.max(1, width)) * 2 - 1;
  const ndcY = 1 - (sy / Math.max(1, height)) * 2;
  const aspect = Math.max(1e-3, width / Math.max(1, height));
  const tanHalf = Math.tan(((state.fovDeg * Math.PI) / 180) * 0.5);

  const rx = ndcX * aspect * tanHalf;
  const ry = ndcY * tanHalf;
  const dir = normalize3({
    x: basis.forward.x + basis.right.x * rx + basis.up.x * ry,
    y: basis.forward.y + basis.right.y * rx + basis.up.y * ry,
    z: basis.forward.z + basis.right.z * rx + basis.up.z * ry,
  });
  return { origin: { ...state.position }, dir };
}

/** 射线与平面求交。 */
export function intersectPlane3D(
  origin: Vec3,
  dir: Vec3,
  planePoint: Vec3,
  planeNormal: Vec3,
): Vec3 | null {
  const denom = dot3(dir, planeNormal);
  if (Math.abs(denom) < 1e-8) return null;
  const t =
    dot3(
      {
        x: planePoint.x - origin.x,
        y: planePoint.y - origin.y,
        z: planePoint.z - origin.z,
      },
      planeNormal,
    ) / denom;
  if (!Number.isFinite(t) || t <= 0) return null;
  return {
    x: origin.x + dir.x * t,
    y: origin.y + dir.y * t,
    z: origin.z + dir.z * t,
  };
}

/**
 * 滚轮以光标所在位置为缩放锚点：
 * - 取光标射线与“过参考深度点且垂直于相机视向的平面”的交点 A；
 * - 将 camera.position 与 target 同时向 A 按同一比例 scale 缩放；
 * - 数学上相机朝向不变、A 相对相机的方向向量严格同向缩放 ⇒ A 在屏幕上的投影像素零漂移。
 */
export function zoomCamera3DAtCursor(
  state: Camera3DState,
  sx: number,
  sy: number,
  width: number,
  height: number,
  scaleFactor: number,
  anchorDepthPoint: Vec3 | null = null,
  minDist = 45,
  maxDist = 6500,
): Camera3DState {
  const basis = getCameraBasis3D(state);
  const nextDist = Math.max(minDist, Math.min(maxDist, basis.distance * scaleFactor));
  const actualScale = nextDist / basis.distance;
  if (Math.abs(actualScale - 1) < 1e-7) return state;

  const ray = rayFromScreen3D(state, sx, sy, width, height);
  const planePt = anchorDepthPoint ?? state.target;
  const anchor = intersectPlane3D(ray.origin, ray.dir, planePt, basis.forward) ?? state.target;

  return {
    ...state,
    fitted: false,
    position: {
      x: anchor.x + (state.position.x - anchor.x) * actualScale,
      y: anchor.y + (state.position.y - anchor.y) * actualScale,
      z: anchor.z + (state.position.z - anchor.z) * actualScale,
    },
    target: {
      x: anchor.x + (state.target.x - anchor.x) * actualScale,
      y: anchor.y + (state.target.y - anchor.y) * actualScale,
      z: anchor.z + (state.target.z - anchor.z) * actualScale,
    },
  };
}

/** 将世界坐标投影到屏幕 CSS 像素坐标（用于单测验证缩放锚点与拾取一致性）。 */
export function projectPoint3D(
  state: Camera3DState,
  p: Vec3,
  width: number,
  height: number,
): { sx: number; sy: number; depth: number; visible: boolean } {
  const basis = getCameraBasis3D(state);
  const rel = {
    x: p.x - state.position.x,
    y: p.y - state.position.y,
    z: p.z - state.position.z,
  };
  const depth = dot3(rel, basis.forward);
  if (depth <= 1e-4) {
    return { sx: -9999, sy: -9999, depth, visible: false };
  }
  const cx = dot3(rel, basis.right);
  const cy = dot3(rel, basis.up);
  const aspect = Math.max(1e-3, width / Math.max(1, height));
  const tanHalf = Math.tan(((state.fovDeg * Math.PI) / 180) * 0.5);
  const ndcX = cx / (depth * tanHalf * aspect);
  const ndcY = cy / (depth * tanHalf);
  return {
    sx: (ndcX * 0.5 + 0.5) * width,
    sy: (0.5 - ndcY * 0.5) * height,
    depth,
    visible: ndcX >= -1.2 && ndcX <= 1.2 && ndcY >= -1.2 && ndcY <= 1.2,
  };
}

/** Interpolate in orbit space, so even a 180-degree reset never crosses the pivot. */
export function interpolateCamera3D(a: Camera3DState, b: Camera3DState, t: number): Camera3DState {
  if (t <= 0) return a;
  if (t >= 1) return b;
  const mix = (x: number, y: number) => x + (y - x) * t;
  const orbit = (s: Camera3DState) => {
    const dx = s.position.x - s.target.x;
    const dy = s.position.y - s.target.y;
    const dz = s.position.z - s.target.z;
    return { yaw: Math.atan2(dx, dz), polar: Math.atan2(Math.hypot(dx, dz), dy), radius: Math.hypot(dx, dy, dz) };
  };
  const start = orbit(a), end = orbit(b);
  const delta = end.yaw - start.yaw;
  const yaw = start.yaw + Math.atan2(Math.sin(delta), Math.cos(delta)) * t;
  const polar = mix(start.polar, end.polar);
  const radius = mix(start.radius, end.radius);
  const target = { x: mix(a.target.x,b.target.x), y: mix(a.target.y,b.target.y), z: mix(a.target.z,b.target.z) };
  return {
    fitted: false, fovDeg: mix(a.fovDeg, b.fovDeg), target,
    position: {
      x: target.x + radius * Math.sin(polar) * Math.sin(yaw),
      y: target.y + radius * Math.cos(polar),
      z: target.z + radius * Math.sin(polar) * Math.cos(yaw),
    },
  };
}
