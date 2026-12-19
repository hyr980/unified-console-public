import { useEffect, useRef } from 'react';
import type {
  GardenCharacterSnapshot,
  GardenPresenceEntry,
  GardenSceneMap,
  GardenTransform,
} from '../../api/garden';
import type { OfficeMember } from '../../api/types';

export interface SpeechBubbleVisual {
  speakerId: string;
  text: string;
  atMs: number;
}

interface GardenCanvas2DProps {
  closing?: boolean;
  interactive?: boolean;
  map: GardenSceneMap | null;
  player: GardenTransform;
  characters: GardenCharacterSnapshot[];
  presence: GardenPresenceEntry[];
  seatOccupants: Record<string, string>;
  /** 本机直连成员（已由父层按唤醒方式过滤）：角色头像/昵称只在此范围内按 characterId 精准匹配 */
  members: OfficeMember[];
  /** 当前 UC GitHub 账号头像 URL；空/加载失败时玩家标记回退蓝底「我」 */
  playerAvatarUrl?: string | null;
  selectedMemberId: string | null;
  hearingRouting: boolean;
  spatialAuthority: 'sandbox' | 'vr' | null;
  resolvedTheme: 'dark' | 'light';
  bubbles: SpeechBubbleVisual[];
  resetViewSignal: number;
  onSelectMember: (id: string | null) => void;
  onMovePlayer: (x: number, z: number, yaw?: number) => void;
  onDragCharacter: (characterId: string, x: number, z: number) => void;
  onClickSeat: (seatId: string) => void;
  onClickBoard: () => void;
  onZoomChange: (zoomPct: number) => void;
}

interface HoverTarget {
  kind: 'seat' | 'board' | 'char';
  id: string;
  label: string;
  sx: number;
  sy: number;
}

const BLOCKING_ZONE_KINDS = new Set(['pool', 'greenhouse', 'screen', 'statue', 'rect_table']);

function pointInPolygon(x: number, z: number, poly: Array<[number, number]>): boolean {
  let inside = false;
  for (let i = 0, j = poly.length - 1; i < poly.length; j = i++) {
    const [xi, zi] = poly[i];
    const [xj, zj] = poly[j];
    const intersect = zi > z !== zj > z && x < ((xj - xi) * (z - zi)) / (zj - zi + 1e-12) + xi;
    if (intersect) inside = !inside;
  }
  return inside;
}

function pointInTriangleXZ(
  x: number,
  z: number,
  a: [number, number],
  b: [number, number],
  c: [number, number],
): boolean {
  const d1 = (x - b[0]) * (a[1] - b[1]) - (a[0] - b[0]) * (z - b[1]);
  const d2 = (x - c[0]) * (b[1] - c[1]) - (b[0] - c[0]) * (z - c[1]);
  const d3 = (x - a[0]) * (c[1] - a[1]) - (c[0] - a[0]) * (z - a[1]);
  const neg = d1 < 0 || d2 < 0 || d3 < 0;
  const pos = d1 > 0 || d2 > 0 || d3 > 0;
  return !(neg && pos);
}

/** Unity NavMesh 真实可走面判定：点是否落在任一可走三角形内（正本，带真实的洞）。 */
function inNavMesh(map: GardenSceneMap, x: number, z: number): boolean {
  const nm = map.navMesh;
  if (!nm || !nm.vertices || !nm.triangles) return false;
  for (const t of nm.triangles) {
    const a = nm.vertices[t[0]];
    const b = nm.vertices[t[1]];
    const c = nm.vertices[t[2]];
    if (!a || !b || !c) continue;
    if (pointInTriangleXZ(x, z, a, b, c)) return true;
  }
  return false;
}

function isWalkablePoint(map: GardenSceneMap, x: number, z: number): boolean {
  if (
    x < map.bounds.minX ||
    x > map.bounds.maxX ||
    z < map.bounds.minZ ||
    z > map.bounds.maxZ
  ) {
    return false;
  }
  // 2026-12-19：Unity NavMesh 是真实可走面的正本（带洞），优先用；
  // 没有 navMesh 的真实地图再退回旧的外包轮廓 + zones 判定。
  if (map.navMesh && map.navMesh.triangles && map.navMesh.triangles.length > 0) {
    return inNavMesh(map, x, z);
  }
  if (map.walkablePolygon && map.walkablePolygon.length >= 3) {
    if (!pointInPolygon(x, z, map.walkablePolygon)) return false;
  } else if (map.walkable.length > 0) {
    const inRect = map.walkable.some(
      (r) => x >= r.minX && x <= r.maxX && z >= r.minZ && z <= r.maxZ,
    );
    if (!inRect) return false;
  }

  // 有精细旋转建筑多边形时，按真实多边形判障碍（避免 45° 鲸鱼池 AABB 吞掉池边通道）
  if (map.zones && map.zones.length > 0) {
    for (const zObj of map.zones) {
      if (BLOCKING_ZONE_KINDS.has(zObj.kind)) {
        if (zObj.polygon && zObj.polygon.length >= 3) {
          if (pointInPolygon(x, z, zObj.polygon)) return false;
        } else {
          const r = zObj.rect;
          if (x >= r.minX && x <= r.maxX && z >= r.minZ && z <= r.maxZ) return false;
        }
      } else if (zObj.kind === 'table') {
        const cx = (zObj.rect.minX + zObj.rect.maxX) * 0.5;
        const cz = (zObj.rect.minZ + zObj.rect.maxZ) * 0.5;
        const rad = Math.max(zObj.rect.maxX - zObj.rect.minX, zObj.rect.maxZ - zObj.rect.minZ) * 0.48;
        if (Math.hypot(x - cx, z - cz) <= rad) return false;
      }
    }
    return true;
  }

  return !map.obstacles.some(
    (r) => x >= r.minX && x <= r.maxX && z >= r.minZ && z <= r.maxZ,
  );
}

function polyCenter(pts: Array<[number, number]>): [number, number] {
  let sx = 0;
  let sz = 0;
  for (const [x, z] of pts) {
    sx += x;
    sz += z;
  }
  return [sx / Math.max(1, pts.length), sz / Math.max(1, pts.length)];
}

export function GardenCanvas2D({
  closing = false,
  interactive = true,
  map,
  player,
  characters,
  presence,
  seatOccupants,
  members,
  playerAvatarUrl = null,
  selectedMemberId,
  hearingRouting,
  spatialAuthority,
  resolvedTheme,
  bubbles,
  resetViewSignal,
  onSelectMember,
  onMovePlayer,
  onDragCharacter,
  onClickSeat,
  onClickBoard,
  onZoomChange,
}: GardenCanvas2DProps) {
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const cameraRef = useRef({ zoom: 1, panX: 0, panZ: 0 });
  const playerTargetRef = useRef<{ x: number; z: number; atMs: number } | null>(null);
  const localPlayerRef = useRef<GardenTransform>(player);
  const avatarImagesRef = useRef<Map<string, HTMLImageElement>>(new Map());
  const hoverRef = useRef<HoverTarget | null>(null);
  const dragRef = useRef<{
    kind: 'pan' | 'char' | null;
    charId?: string;
    startX: number;
    startY: number;
    origPanX: number;
    origPanZ: number;
    moved: boolean;
    wx: number;
    wz: number;
  }>({ kind: null, startX: 0, startY: 0, origPanX: 0, origPanZ: 0, moved: false, wx: 0, wz: 0 });
  const keysRef = useRef<Set<string>>(new Set());
  const lastWasdSyncRef = useRef(0);

  useEffect(() => {
    if (!playerTargetRef.current && keysRef.current.size === 0) {
      localPlayerRef.current = player;
    }
  }, [player]);

  useEffect(() => {
    cameraRef.current = { zoom: 1, panX: 0, panZ: 0 };
    onZoomChange(100);
  }, [resetViewSignal, onZoomChange]);

  useEffect(() => {
    // 严格按成员 id（= agentId）管理头像：members 已由父层过滤为「本机直连成员」，
    // 远程成员（可能同名/同模型名）不会进入这里，避免错配到小猫猫头像。
    const liveIds = new Set(members.map((m) => m.id));
    for (const id of Array.from(avatarImagesRef.current.keys())) {
      if (!liveIds.has(id)) avatarImagesRef.current.delete(id);
    }
    for (const m of members) {
      if (!m.avatarUrl) {
        avatarImagesRef.current.delete(m.id);
        continue;
      }
      const existing = avatarImagesRef.current.get(m.id);
      if (existing && existing.src === m.avatarUrl) continue;
      const img = new Image();
      img.decoding = 'async';
      img.src = m.avatarUrl;
      avatarImagesRef.current.set(m.id, img);
    }
  }, [members]);

  // 玩家 GitHub 头像：独立 Image 对象 + 成功/失败标记；加载失败或未登录时回退蓝底「我」。
  // 画布只做 drawImage，不读回像素，所以跨域头像不需要 CORS 也能绘制。
  const playerAvatarImgRef = useRef<{ url: string; img: HTMLImageElement; ok: boolean } | null>(null);
  useEffect(() => {
    const url = playerAvatarUrl;
    if (!url) {
      playerAvatarImgRef.current = null;
      return;
    }
    if (playerAvatarImgRef.current?.url === url) return;
    const img = new Image();
    img.decoding = 'async';
    img.referrerPolicy = 'no-referrer';
    const entry = { url, img, ok: false };
    img.onload = () => {
      entry.ok = img.naturalWidth > 0;
    };
    img.onerror = () => {
      entry.ok = false;
    };
    img.src = url;
    playerAvatarImgRef.current = entry;
  }, [playerAvatarUrl]);

  const propsRef = useRef({
    interactive,
    map,
    characters,
    presence,
    seatOccupants,
    members,
    playerAvatarUrl,
    selectedMemberId,
    hearingRouting,
    spatialAuthority,
    resolvedTheme,
    bubbles,
    onSelectMember,
    onMovePlayer,
    onDragCharacter,
    onClickSeat,
    onClickBoard,
    onZoomChange,
  });
  propsRef.current = {
    interactive,
    map,
    characters,
    presence,
    seatOccupants,
    members,
    playerAvatarUrl,
    selectedMemberId,
    hearingRouting,
    spatialAuthority,
    resolvedTheme,
    bubbles,
    onSelectMember,
    onMovePlayer,
    onDragCharacter,
    onClickSeat,
    onClickBoard,
    onZoomChange,
  };

  function getProjection(canvas: HTMLCanvasElement, m: GardenSceneMap) {
    const dpr = window.devicePixelRatio || 1;
    const w = canvas.width / dpr;
    const h = canvas.height / dpr;
    const spanX = Math.max(10, m.bounds.maxX - m.bounds.minX);
    const spanZ = Math.max(10, m.bounds.maxZ - m.bounds.minZ);
    const availW = Math.max(280, w - 360);
    const availH = Math.max(260, h - 135);
    const baseScale = Math.min(availW / spanX, availH / spanZ) * 0.94;
    const scale = baseScale * cameraRef.current.zoom;
    const cx = w * 0.5;
    const cy = h * 0.5 + 14;
    const midX = (m.bounds.minX + m.bounds.maxX) * 0.5;
    const midZ = (m.bounds.minZ + m.bounds.maxZ) * 0.5;
    const isRealUnity = Boolean(m.islandPolygon && m.islandPolygon.length >= 3);
    const toScreen = (wx: number, wz: number): [number, number] => {
      if (isRealUnity) {
        return [
          cx - (wx - midX - cameraRef.current.panX) * scale,
          cy + (wz - midZ - cameraRef.current.panZ) * scale,
        ];
      }
      return [
        cx + (wx - midX - cameraRef.current.panX) * scale,
        cy - (wz - midZ - cameraRef.current.panZ) * scale,
      ];
    };
    const toWorld = (sx: number, sy: number): [number, number] => {
      if (isRealUnity) {
        return [
          midX + cameraRef.current.panX - (sx - cx) / scale,
          midZ + cameraRef.current.panZ + (sy - cy) / scale,
        ];
      }
      return [
        midX + cameraRef.current.panX + (sx - cx) / scale,
        midZ + cameraRef.current.panZ - (sy - cy) / scale,
      ];
    };
    return { w, h, dpr, scale, isRealUnity, toScreen, toWorld };
  }

  // Keyboard WASD + E
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (!propsRef.current.interactive) return;
      const tag = (e.target as HTMLElement | null)?.tagName;
      if (tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT') return;
      const k = e.key.toLowerCase();
      if (['w', 'a', 's', 'd', 'arrowup', 'arrowdown', 'arrowleft', 'arrowright'].includes(k)) {
        keysRef.current.add(k);
        playerTargetRef.current = null;
      } else if (k === 'e') {
        const cur = propsRef.current;
        if (!cur.map) return;
        for (const [seatId, who] of Object.entries(cur.seatOccupants)) {
          if (who === 'player') {
            cur.onClickSeat(seatId);
            return;
          }
        }
        const p = localPlayerRef.current.position;
        let bestId: string | null = null;
        let bestDist = 3.2;
        for (const s of cur.map.seats) {
          const d = Math.hypot(s.position.x - p.x, s.position.z - p.z);
          if (d < bestDist) {
            bestDist = d;
            bestId = s.seatId;
          }
        }
        if (bestId) cur.onClickSeat(bestId);
      }
    };
    const onKeyUp = (e: KeyboardEvent) => {
      const k = e.key.toLowerCase();
      if (keysRef.current.delete(k) && keysRef.current.size === 0) {
        const p = localPlayerRef.current;
        if (propsRef.current.spatialAuthority !== 'vr') {
          propsRef.current.onMovePlayer(p.position.x, p.position.z, p.yaw);
        }
      }
    };
    window.addEventListener('keydown', onKeyDown);
    window.addEventListener('keyup', onKeyUp);
    return () => {
      window.removeEventListener('keydown', onKeyDown);
      window.removeEventListener('keyup', onKeyUp);
    };
  }, []);

  // Main render loop
  useEffect(() => {
    let raf = 0;
    let lastTs = performance.now();

    const resize = () => {
      const canvas = canvasRef.current;
      if (!canvas) return;
      const dpr = window.devicePixelRatio || 1;
      const rect = canvas.getBoundingClientRect();
      canvas.width = Math.max(1, Math.round(rect.width * dpr));
      canvas.height = Math.max(1, Math.round(rect.height * dpr));
    };
    resize();
    window.addEventListener('resize', resize);

    const draw = (ts: number) => {
      const dt = Math.min(0.05, (ts - lastTs) / 1000);
      lastTs = ts;
      const canvas = canvasRef.current;
      const cur = propsRef.current;

      if (canvas && cur.map) {
        const m = cur.map;
        const proj = getProjection(canvas, m);
        const ctx = canvas.getContext('2d');
        if (ctx) {
          // 1. Update local player motion
          if (cur.spatialAuthority !== 'vr') {
            let vx = 0;
            let vz = 0;
            const keys = keysRef.current;
            if (keys.size > 0) {
              const s = proj.isRealUnity ? 1 : -1;
              if (keys.has('w') || keys.has('arrowup')) vz -= s;
              if (keys.has('s') || keys.has('arrowdown')) vz += s;
              if (keys.has('a') || keys.has('arrowleft')) vx += s;
              if (keys.has('d') || keys.has('arrowright')) vx -= s;
              const len = Math.hypot(vx, vz);
              if (len > 0) {
                const speed = 7.8;
                const nx = localPlayerRef.current.position.x + (vx / len) * speed * dt;
                const nz = localPlayerRef.current.position.z + (vz / len) * speed * dt;
                if (isWalkablePoint(m, nx, nz)) {
                  const yaw = (Math.atan2(vx, vz) * 180) / Math.PI;
                  localPlayerRef.current = { position: { x: nx, y: 0, z: nz }, yaw };
                  if (ts - lastWasdSyncRef.current > 220) {
                    lastWasdSyncRef.current = ts;
                    cur.onMovePlayer(nx, nz, yaw);
                  }
                }
              }
            } else if (playerTargetRef.current) {
              const tgt = playerTargetRef.current;
              const p = localPlayerRef.current.position;
              const dx = tgt.x - p.x;
              const dz = tgt.z - p.z;
              const dist = Math.hypot(dx, dz);
              if (dist < 0.14) {
                localPlayerRef.current = {
                  position: { x: tgt.x, y: 0, z: tgt.z },
                  yaw: localPlayerRef.current.yaw,
                };
                playerTargetRef.current = null;
              } else {
                const step = Math.min(dist, 10.5 * dt);
                const yaw = (Math.atan2(dx, dz) * 180) / Math.PI;
                localPlayerRef.current = {
                  position: { x: p.x + (dx / dist) * step, y: 0, z: p.z + (dz / dist) * step },
                  yaw,
                };
              }
            }
          }

          const dark = cur.resolvedTheme !== 'light';
          ctx.setTransform(proj.dpr, 0, 0, proj.dpr, 0, 0);
          ctx.clearRect(0, 0, proj.w, proj.h);

          const tracePoly = (pts: Array<[number, number]>) => {
            ctx.beginPath();
            pts.forEach(([wx, wz], idx) => {
              const [sx, sy] = proj.toScreen(wx, wz);
              if (idx === 0) ctx.moveTo(sx, sy);
              else ctx.lineTo(sx, sy);
            });
            ctx.closePath();
          };

          const drawPoly = (
            pts: Array<[number, number]>,
            fill: string,
            stroke?: string,
            lw = 1.2,
          ) => {
            tracePoly(pts);
            ctx.fillStyle = fill;
            ctx.fill();
            if (stroke) {
              ctx.strokeStyle = stroke;
              ctx.lineWidth = lw;
              ctx.stroke();
            }
          };

          // 2. Island base + Roman balustrade rim (soft depth shadow)
          if (m.islandPolygon && m.islandPolygon.length >= 3) {
            ctx.save();
            ctx.shadowColor = dark ? 'rgba(0, 0, 0, 0.55)' : 'rgba(15, 23, 42, 0.14)';
            ctx.shadowBlur = 32;
            ctx.shadowOffsetY = 12;
            tracePoly(m.islandPolygon);
            const [g0x, g0y] = proj.toScreen(24, -22);
            const [g1x, g1y] = proj.toScreen(-24, 22);
            const islandGrad = ctx.createLinearGradient(g0x, g0y, g1x, g1y);
            if (dark) {
              islandGrad.addColorStop(0, '#16241d');
              islandGrad.addColorStop(0.5, '#121d18');
              islandGrad.addColorStop(1, '#101815');
            } else {
              islandGrad.addColorStop(0, '#dcebdc');
              islandGrad.addColorStop(0.5, '#d2e4d3');
              islandGrad.addColorStop(1, '#c8decb');
            }
            ctx.fillStyle = islandGrad;
            ctx.fill();
            ctx.restore();

            // Outer stone balustrade double-stroke + pillar dots
            tracePoly(m.islandPolygon);
            ctx.strokeStyle = dark ? 'rgba(226, 232, 240, 0.24)' : 'rgba(100, 116, 139, 0.42)';
            ctx.lineWidth = 3.2;
            ctx.lineJoin = 'round';
            ctx.stroke();

            tracePoly(m.islandPolygon);
            ctx.strokeStyle = dark ? 'rgba(255, 255, 255, 0.08)' : 'rgba(255, 255, 255, 0.72)';
            ctx.lineWidth = 1.1;
            ctx.stroke();

            // Stone corner balusters
            ctx.fillStyle = dark ? 'rgba(226, 232, 240, 0.36)' : 'rgba(255, 255, 255, 0.85)';
            for (const [wx, wz] of m.islandPolygon) {
              const [sx, sy] = proj.toScreen(wx, wz);
              ctx.beginPath();
              ctx.arc(sx, sy, 2.3, 0, Math.PI * 2);
              ctx.fill();
            }
          }

          // 3. Walkable inner lawn (soft verdant glow, no harsh neon border)
          // 2026-12-19：有 Unity NavMesh（正本，带真实的洞）时按三角网画，
          // 没有才回退旧的 walkablePolygon 外包轮廓。
          if (m.navMesh && m.navMesh.triangles && m.navMesh.triangles.length > 0 && m.navMesh.vertices) {
            const nm = m.navMesh;
            ctx.fillStyle = dark ? 'rgba(38, 86, 61, 0.5)' : 'rgba(134, 212, 150, 0.4)';
            ctx.beginPath();
            for (const t of nm.triangles) {
              const a = nm.vertices[t[0]];
              const b = nm.vertices[t[1]];
              const c = nm.vertices[t[2]];
              if (!a || !b || !c) continue;
              const [ax, ay] = proj.toScreen(a[0], a[1]);
              const [bx, by] = proj.toScreen(b[0], b[1]);
              const [cx, cy] = proj.toScreen(c[0], c[1]);
              ctx.moveTo(ax, ay);
              ctx.lineTo(bx, by);
              ctx.lineTo(cx, cy);
              ctx.closePath();
            }
            ctx.fill('evenodd');
          } else if (m.walkablePolygon && m.walkablePolygon.length >= 3) {
            tracePoly(m.walkablePolygon);
            const [lx0, ly0] = proj.toScreen(18, -18);
            const [lx1, ly1] = proj.toScreen(-18, 20);
            const lawnGrad = ctx.createLinearGradient(lx0, ly0, lx1, ly1);
            if (dark) {
              lawnGrad.addColorStop(0, 'rgba(38, 86, 61, 0.44)');
              lawnGrad.addColorStop(0.55, 'rgba(30, 72, 51, 0.38)');
              lawnGrad.addColorStop(1, 'rgba(26, 60, 44, 0.44)');
            } else {
              lawnGrad.addColorStop(0, 'rgba(134, 212, 150, 0.38)');
              lawnGrad.addColorStop(1, 'rgba(110, 196, 132, 0.32)');
            }
            ctx.fillStyle = lawnGrad;
            ctx.fill();
            ctx.strokeStyle = dark ? 'rgba(134, 239, 172, 0.16)' : 'rgba(22, 163, 74, 0.24)';
            ctx.lineWidth = 1;
            ctx.stroke();
          } else {
            for (const r of m.walkable) {
              const [x0, y0] = proj.toScreen(r.minX, r.minZ);
              const [x1, y1] = proj.toScreen(r.maxX, r.maxZ);
              ctx.beginPath();
              ctx.roundRect(Math.min(x0, x1), Math.min(y0, y1), Math.abs(x1 - x0), Math.abs(y1 - y0), 18);
              ctx.fillStyle = dark ? 'rgba(24, 38, 30, 0.72)' : 'rgba(222, 238, 224, 0.85)';
              ctx.fill();
              ctx.strokeStyle = dark ? 'rgba(255,255,255,0.12)' : 'rgba(15,23,42,0.15)';
              ctx.lineWidth = 1.2;
              ctx.stroke();
            }
          }

          // 4. Stepping-stone paths (warm pale limestone)
          if (m.paths && m.paths.length > 0) {
            for (const [px, pz, pr] of m.paths) {
              const [sx, sy] = proj.toScreen(px, pz);
              const rad = Math.max(2.6, pr * proj.scale * 0.46);
              ctx.beginPath();
              ctx.ellipse(sx, sy, rad, rad * 0.82, (px + pz) * 0.3, 0, Math.PI * 2);
              ctx.fillStyle = dark ? 'rgba(226, 224, 214, 0.14)' : 'rgba(255, 252, 244, 0.72)';
              ctx.fill();
              ctx.strokeStyle = dark ? 'rgba(255, 255, 255, 0.06)' : 'rgba(120, 113, 108, 0.22)';
              ctx.lineWidth = 0.8;
              ctx.stroke();
            }
          }

          // 5. Architectural zones (real rotated polygons, layered ground -> structures)
          const zones = m.zones ?? [];
          const findZone = (id: string) => zones.find((z) => z.id === id);

          // 5a. Ground terraces & plazas first
          for (const z of zones) {
            if (z.kind === 'terrace' && z.polygon?.length) {
              drawPoly(
                z.polygon,
                dark ? 'rgba(214, 198, 174, 0.16)' : 'rgba(245, 238, 224, 0.86)',
                dark ? 'rgba(226, 212, 190, 0.32)' : 'rgba(168, 152, 128, 0.5)',
                1.3,
              );
            } else if (z.kind === 'plaza' && z.polygon?.length) {
              drawPoly(
                z.polygon,
                dark ? 'rgba(203, 213, 225, 0.15)' : 'rgba(241, 245, 249, 0.88)',
                dark ? 'rgba(226, 232, 240, 0.28)' : 'rgba(148, 163, 184, 0.5)',
                1.2,
              );
            } else if (z.kind === 'pergola' && z.polygon?.length) {
              drawPoly(
                z.polygon,
                dark ? 'rgba(245, 158, 11, 0.11)' : 'rgba(254, 243, 199, 0.65)',
                dark ? 'rgba(251, 191, 36, 0.42)' : 'rgba(217, 119, 6, 0.45)',
                1.4,
              );
              // Wooden pergola roof slats along the rotated quad
              const [p0, p1, p2, p3] = z.polygon;
              ctx.strokeStyle = dark ? 'rgba(251, 191, 36, 0.16)' : 'rgba(180, 83, 9, 0.22)';
              ctx.lineWidth = 1;
              for (let i = 1; i < 6; i++) {
                const t = i / 6;
                const ax = p0[0] + (p1[0] - p0[0]) * t;
                const az = p0[1] + (p1[1] - p0[1]) * t;
                const bx = p3[0] + (p2[0] - p3[0]) * t;
                const bz = p3[1] + (p2[1] - p3[1]) * t;
                const [sa, sb] = [proj.toScreen(ax, az), proj.toScreen(bx, bz)];
                ctx.beginPath();
                ctx.moveTo(sa[0], sa[1]);
                ctx.lineTo(sb[0], sb[1]);
                ctx.stroke();
              }
            }
          }

          // 5b. Whale Pool (rotated stone rim + shimmering gradient water + whale silhouette!)
          const poolRim = findZone('whale-pool');
          const poolWater = findZone('whale-water');
          if (poolRim?.polygon?.length) {
            drawPoly(
              poolRim.polygon,
              dark ? 'rgba(203, 213, 225, 0.22)' : 'rgba(235, 232, 224, 0.94)',
              dark ? 'rgba(226, 232, 240, 0.36)' : 'rgba(148, 163, 184, 0.55)',
              1.4,
            );
          }
          if (poolWater?.polygon?.length) {
            const [wcX, wcZ] = polyCenter(poolWater.polygon);
            const [scx, scy] = proj.toScreen(wcX, wcZ);
            const waterGrad = ctx.createRadialGradient(scx, scy, 4, scx, scy, 5.5 * proj.scale);
            if (dark) {
              waterGrad.addColorStop(0, 'rgba(56, 189, 248, 0.52)');
              waterGrad.addColorStop(1, 'rgba(14, 116, 144, 0.44)');
            } else {
              waterGrad.addColorStop(0, 'rgba(125, 211, 252, 0.86)');
              waterGrad.addColorStop(1, 'rgba(56, 189, 248, 0.72)');
            }
            tracePoly(poolWater.polygon);
            ctx.fillStyle = waterGrad;
            ctx.fill();

            // Gentle animated water ripples clipped inside pool
            ctx.save();
            tracePoly(poolWater.polygon);
            ctx.clip();
            for (let k = 0; k < 2; k++) {
              const ph = ((ts * 0.00038) + k * 0.5) % 1;
              ctx.beginPath();
              ctx.arc(scx, scy, (0.8 + ph * 4.2) * proj.scale, 0, Math.PI * 2);
              ctx.strokeStyle = `rgba(224, 242, 254, ${(1 - ph) * 0.38})`;
              ctx.lineWidth = 1.1;
              ctx.stroke();
            }
            // Stylized white whale statue silhouette in the center
            ctx.save();
            ctx.translate(scx, scy);
            ctx.rotate(-Math.PI * 0.25);
            const ws = Math.max(5, proj.scale * 0.82);
            ctx.fillStyle = dark ? 'rgba(241, 245, 249, 0.78)' : 'rgba(255, 255, 255, 0.94)';
            ctx.beginPath();
            ctx.ellipse(0, -ws * 0.15, ws * 0.88, ws * 1.45, 0, 0, Math.PI * 2);
            ctx.fill();
            // Whale tail fluke
            ctx.beginPath();
            ctx.moveTo(0, ws * 1.1);
            ctx.lineTo(-ws * 0.95, ws * 1.95);
            ctx.lineTo(0, ws * 1.55);
            ctx.lineTo(ws * 0.95, ws * 1.95);
            ctx.closePath();
            ctx.fill();
            ctx.restore();
            ctx.restore();
          }

          // 5c. Center Pavilion (stone platform + subtle timber roof rib lines + 8 marble columns)
          const pav = findZone('center-pavilion');
          if (pav?.polygon?.length) {
            drawPoly(
              pav.polygon,
              dark ? 'rgba(180, 125, 82, 0.22)' : 'rgba(196, 146, 102, 0.28)',
              dark ? 'rgba(226, 184, 140, 0.45)' : 'rgba(146, 94, 52, 0.5)',
              1.6,
            );
            const [p0, p1, p2, p3] = pav.polygon;
            ctx.strokeStyle = dark ? 'rgba(226, 184, 140, 0.14)' : 'rgba(146, 94, 52, 0.18)';
            ctx.lineWidth = 1;
            for (let i = 1; i < 8; i++) {
              const t = i / 8;
              const [sa, sb] = [
                proj.toScreen(p0[0] + (p1[0] - p0[0]) * t, p0[1] + (p1[1] - p0[1]) * t),
                proj.toScreen(p3[0] + (p2[0] - p3[0]) * t, p3[1] + (p2[1] - p3[1]) * t),
              ];
              ctx.beginPath();
              ctx.moveTo(sa[0], sa[1]);
              ctx.lineTo(sb[0], sb[1]);
              ctx.stroke();
            }
            // 8 pavilion columns along perimeter
            const colCoords: Array<[number, number]> = [
              [-3.7, -3.7], [0, -3.7], [3.7, -3.7],
              [-3.7, 0], [3.7, 0],
              [-3.7, 3.7], [0, 3.7], [3.7, 3.7],
            ];
            for (const [cx, cz] of colCoords) {
              const [sx, sy] = proj.toScreen(cx, cz);
              ctx.beginPath();
              ctx.arc(sx, sy, Math.max(2.6, proj.scale * 0.28), 0, Math.PI * 2);
              ctx.fillStyle = dark ? 'rgba(241, 245, 249, 0.58)' : 'rgba(255, 255, 255, 0.92)';
              ctx.fill();
              ctx.strokeStyle = dark ? 'rgba(15, 23, 42, 0.6)' : 'rgba(100, 116, 139, 0.45)';
              ctx.lineWidth = 0.9;
              ctx.stroke();
            }
          }

          // 5d. Greenhouse, cinema screen, tables, statues, opening door
          for (const z of zones) {
            if (z.kind === 'greenhouse' && z.polygon?.length) {
              drawPoly(
                z.polygon,
                dark ? 'rgba(180, 112, 64, 0.34)' : 'rgba(196, 136, 84, 0.52)',
                dark ? 'rgba(245, 194, 146, 0.5)' : 'rgba(120, 62, 24, 0.6)',
                1.5,
              );
              // Roof ridge line
              const [p0, p1, p2, p3] = z.polygon;
              const m1 = proj.toScreen((p0[0] + p1[0]) * 0.5, (p0[1] + p1[1]) * 0.5);
              const m2 = proj.toScreen((p2[0] + p3[0]) * 0.5, (p2[1] + p3[1]) * 0.5);
              ctx.beginPath();
              ctx.moveTo(m1[0], m1[1]);
              ctx.lineTo(m2[0], m2[1]);
              ctx.strokeStyle = dark ? 'rgba(254, 215, 170, 0.55)' : 'rgba(255, 255, 255, 0.72)';
              ctx.lineWidth = 1.4;
              ctx.stroke();
            } else if (z.kind === 'screen' && z.polygon?.length) {
              drawPoly(
                z.polygon,
                dark ? 'rgba(96, 165, 250, 0.34)' : 'rgba(59, 130, 246, 0.34)',
                dark ? 'rgba(147, 197, 253, 0.8)' : 'rgba(37, 99, 235, 0.75)',
                1.6,
              );
            } else if (z.kind === 'rect_table' && z.polygon?.length) {
              drawPoly(
                z.polygon,
                dark ? 'rgba(180, 128, 78, 0.42)' : 'rgba(180, 128, 78, 0.55)',
                dark ? 'rgba(226, 180, 132, 0.5)' : 'rgba(120, 74, 34, 0.55)',
                1.1,
              );
            } else if (z.kind === 'statue' && z.polygon?.length) {
              const [cx, cz] = polyCenter(z.polygon);
              const [sx, sy] = proj.toScreen(cx, cz);
              drawPoly(
                z.polygon,
                dark ? 'rgba(226, 232, 240, 0.16)' : 'rgba(241, 245, 249, 0.85)',
                dark ? 'rgba(241, 245, 249, 0.38)' : 'rgba(100, 116, 139, 0.5)',
                1.2,
              );
              ctx.beginPath();
              ctx.arc(sx, sy, Math.max(3.5, proj.scale * 0.55), 0, Math.PI * 2);
              ctx.fillStyle = dark ? 'rgba(248, 250, 252, 0.78)' : 'rgba(255, 255, 255, 0.96)';
              ctx.fill();
            } else if (z.kind === 'door' && z.polygon?.length) {
              drawPoly(
                z.polygon,
                'rgba(74, 222, 128, 0.28)',
                'rgba(134, 239, 172, 0.85)',
                1.6,
              );
            } else if (z.kind === 'table') {
              const [x0, y0] = proj.toScreen(z.rect.minX, z.rect.minZ);
              const [x1, y1] = proj.toScreen(z.rect.maxX, z.rect.maxZ);
              const cx = (x0 + x1) * 0.5;
              const cy = (y0 + y1) * 0.5;
              const rad = Math.max(7.5, Math.abs(x1 - x0) * 0.5);
              ctx.beginPath();
              ctx.arc(cx, cy, rad, 0, Math.PI * 2);
              ctx.fillStyle =
                z.id === 'card-table'
                  ? dark
                    ? 'rgba(245, 158, 11, 0.34)'
                    : 'rgba(251, 191, 36, 0.55)'
                  : dark
                    ? 'rgba(226, 208, 184, 0.24)'
                    : 'rgba(214, 198, 174, 0.82)';
              ctx.fill();
              ctx.strokeStyle =
                z.id === 'card-table'
                  ? 'rgba(251, 191, 36, 0.88)'
                  : dark
                    ? 'rgba(255, 255, 255, 0.38)'
                    : 'rgba(120, 113, 108, 0.55)';
              ctx.lineWidth = 1.4;
              ctx.stroke();
            }
          }

          // 5e. Rotated wooden benches
          if (m.benches && m.benches.length > 0) {
            for (const poly of m.benches) {
              drawPoly(
                poly,
                dark ? 'rgba(194, 140, 88, 0.42)' : 'rgba(168, 114, 62, 0.58)',
                dark ? 'rgba(234, 192, 146, 0.45)' : 'rgba(120, 74, 34, 0.55)',
                1,
              );
            }
          }

          // 6. Rocks, bushes, and layered tree canopies
          if (m.rocks && m.rocks.length > 0) {
            for (const [rx, rz, rr] of m.rocks) {
              const [sx, sy] = proj.toScreen(rx, rz);
              const rad = Math.max(2.6, rr * proj.scale * 0.42);
              ctx.beginPath();
              ctx.ellipse(sx, sy, rad, rad * 0.78, rx * 0.7, 0, Math.PI * 2);
              ctx.fillStyle = dark ? 'rgba(148, 163, 184, 0.24)' : 'rgba(148, 163, 184, 0.55)';
              ctx.fill();
            }
          }
          if (m.bushes && m.bushes.length > 0) {
            for (const [bx, bz, br] of m.bushes) {
              const [sx, sy] = proj.toScreen(bx, bz);
              const rad = Math.max(3, br * proj.scale * 0.42);
              ctx.beginPath();
              ctx.arc(sx, sy, rad, 0, Math.PI * 2);
              ctx.fillStyle = dark ? 'rgba(22, 101, 52, 0.48)' : 'rgba(34, 139, 76, 0.34)';
              ctx.fill();
            }
          }
          if (m.trees && m.trees.length > 0) {
            for (const [tx, tz, tr] of m.trees) {
              const [sx, sy] = proj.toScreen(tx, tz);
              const rad = Math.max(4.5, tr * proj.scale * 0.52);
              // Soft tree shadow
              ctx.beginPath();
              ctx.arc(sx + 2.5, sy + 3.5, rad, 0, Math.PI * 2);
              ctx.fillStyle = dark ? 'rgba(0, 0, 0, 0.24)' : 'rgba(15, 23, 42, 0.08)';
              ctx.fill();
              // Canopy
              ctx.beginPath();
              ctx.arc(sx, sy, rad, 0, Math.PI * 2);
              ctx.fillStyle = dark ? 'rgba(34, 139, 78, 0.34)' : 'rgba(34, 158, 86, 0.36)';
              ctx.fill();
              ctx.strokeStyle = dark ? 'rgba(74, 222, 128, 0.26)' : 'rgba(21, 128, 61, 0.34)';
              ctx.lineWidth = 1;
              ctx.stroke();
            }
          }

          // 7. Warm garden path lamps (magical night-garden glow in dark mode)
          if (m.lights && m.lights.length > 0) {
            const flicker = 0.85 + Math.sin(ts * 0.0022) * 0.15;
            for (const [lx, lz] of m.lights) {
              const [sx, sy] = proj.toScreen(lx, lz);
              if (dark) {
                const glow = ctx.createRadialGradient(sx, sy, 0.5, sx, sy, 10);
                glow.addColorStop(0, `rgba(253, 224, 71, ${0.42 * flicker})`);
                glow.addColorStop(1, 'rgba(253, 224, 71, 0)');
                ctx.fillStyle = glow;
                ctx.beginPath();
                ctx.arc(sx, sy, 10, 0, Math.PI * 2);
                ctx.fill();
              }
              ctx.beginPath();
              ctx.arc(sx, sy, 1.8, 0, Math.PI * 2);
              ctx.fillStyle = dark ? '#fde68a' : '#d97706';
              ctx.fill();
            }
          }

          // 8. Shared SVG Board (glowing emerald bar, hover-reactive)
          const boardHovered = hoverRef.current?.kind === 'board';
          const boardZone = findZone('mural-board-wall');
          if (boardZone?.polygon && boardZone.polygon.length >= 2) {
            const [a, b] = [
              proj.toScreen(boardZone.polygon[0][0], boardZone.polygon[0][1]),
              proj.toScreen(boardZone.polygon[1][0], boardZone.polygon[1][1]),
            ];
            ctx.save();
            ctx.lineCap = 'round';
            ctx.strokeStyle = boardHovered ? '#86efac' : '#4ade80';
            ctx.lineWidth = boardHovered ? 7.5 : 5.5;
            ctx.shadowColor = 'rgba(74, 222, 128, 0.65)';
            ctx.shadowBlur = boardHovered ? 16 : 9;
            ctx.beginPath();
            ctx.moveTo(a[0], a[1]);
            ctx.lineTo(b[0], b[1]);
            ctx.stroke();
            ctx.restore();
          } else if (m.board) {
            const [x0, y0] = proj.toScreen(m.board.minX, m.board.minZ);
            const [x1, y1] = proj.toScreen(m.board.maxX, m.board.maxZ);
            ctx.beginPath();
            ctx.roundRect(Math.min(x0, x1), Math.min(y0, y1), Math.abs(x1 - x0), Math.abs(y1 - y0), 5);
            ctx.fillStyle = boardHovered ? 'rgba(74, 222, 128, 0.56)' : 'rgba(74, 222, 128, 0.38)';
            ctx.fill();
            ctx.strokeStyle = '#86efac';
            ctx.lineWidth = 1.5;
            ctx.stroke();
          }

          // 9. Seats (normal chairs subtle, card-table seats golden & numbered 1/2/3)
          for (const s of m.seats) {
            const [sx, sy] = proj.toScreen(s.position.x, s.position.z);
            const occ = cur.seatOccupants[s.seatId];
            const isCard = s.kind === 'card_table';
            const isHov = hoverRef.current?.kind === 'seat' && hoverRef.current.id === s.seatId;
            const r = isCard ? (isHov ? 9.5 : 8) : isHov ? 6.8 : 4.6;
            ctx.beginPath();
            ctx.arc(sx, sy, r, 0, Math.PI * 2);
            ctx.fillStyle = occ
              ? isCard
                ? 'rgba(251, 191, 36, 0.72)'
                : 'rgba(74, 222, 128, 0.62)'
              : isCard
                ? isHov
                  ? 'rgba(251, 191, 36, 0.45)'
                  : 'rgba(251, 191, 36, 0.24)'
                : isHov
                  ? 'rgba(255, 255, 255, 0.32)'
                  : dark
                    ? 'rgba(255, 255, 255, 0.14)'
                    : 'rgba(15, 23, 42, 0.14)';
            ctx.fill();
            ctx.strokeStyle = isCard
              ? '#fbbf24'
              : isHov
                ? '#ffffff'
                : dark
                  ? 'rgba(255, 255, 255, 0.34)'
                  : 'rgba(15, 23, 42, 0.32)';
            ctx.lineWidth = isCard || isHov ? 1.5 : 1;
            ctx.stroke();

            if (isCard) {
              const num = s.seatId.slice(-1);
              ctx.font = '700 9.5px system-ui, sans-serif';
              ctx.fillStyle = occ ? '#111827' : dark ? '#fef3c7' : '#78350f';
              ctx.textAlign = 'center';
              ctx.textBaseline = 'middle';
              ctx.fillText(num, sx, sy + 0.5);
            }
          }

          // 9b. 地标交互站位（spots）：青色小菱形，可 moveToSpot / lookAt 的目标点
          for (const sp of m.spots ?? []) {
            const [sx, sy] = proj.toScreen(sp.position.x, sp.position.z);
            const r = 3.2;
            ctx.beginPath();
            ctx.moveTo(sx, sy - r);
            ctx.lineTo(sx + r, sy);
            ctx.lineTo(sx, sy + r);
            ctx.lineTo(sx - r, sy);
            ctx.closePath();
            ctx.fillStyle = 'rgba(56, 189, 248, 0.55)';
            ctx.fill();
            ctx.strokeStyle = 'rgba(125, 211, 252, 0.85)';
            ctx.lineWidth = 0.8;
            ctx.stroke();
          }

          // 10. Clean pill-backed landmark captions
          ctx.font = '500 10.5px system-ui, sans-serif';
          ctx.textAlign = 'center';
          ctx.textBaseline = 'middle';
          for (const lm of m.landmarks) {
            const [sx, sy] = proj.toScreen(lm.position.x, lm.position.z);
            const tw = ctx.measureText(lm.name).width;
            ctx.fillStyle = dark ? 'rgba(10, 14, 12, 0.56)' : 'rgba(255, 255, 255, 0.72)';
            ctx.beginPath();
            ctx.roundRect(sx - tw * 0.5 - 6, sy - 8.5, tw + 12, 17, 8.5);
            ctx.fill();
            ctx.fillStyle = dark ? 'rgba(241, 245, 249, 0.74)' : 'rgba(15, 23, 42, 0.74)';
            ctx.fillText(lm.name, sx, sy + 0.5);
          }

          // 11. Hearing rings (5m / 15m)
          const lp = localPlayerRef.current;
          const [px, py] = proj.toScreen(lp.position.x, lp.position.z);
          if (cur.hearingRouting) {
            ctx.save();
            ctx.setLineDash([4, 4]);
            ctx.beginPath();
            ctx.arc(px, py, 5 * proj.scale, 0, Math.PI * 2);
            ctx.strokeStyle = 'rgba(74, 222, 128, 0.44)';
            ctx.lineWidth = 1.3;
            ctx.stroke();

            ctx.beginPath();
            ctx.arc(px, py, 15 * proj.scale, 0, Math.PI * 2);
            ctx.strokeStyle = 'rgba(251, 191, 36, 0.25)';
            ctx.lineWidth = 1;
            ctx.stroke();
            ctx.restore();
          }

          // Player walk guide & target ripple
          if (playerTargetRef.current) {
            const [tx, ty] = proj.toScreen(playerTargetRef.current.x, playerTargetRef.current.z);
            ctx.save();
            ctx.setLineDash([3, 4]);
            ctx.strokeStyle = 'rgba(96, 165, 250, 0.45)';
            ctx.lineWidth = 1.2;
            ctx.beginPath();
            ctx.moveTo(px, py);
            ctx.lineTo(tx, ty);
            ctx.stroke();
            ctx.restore();

            const pulse = 5 + Math.sin(ts * 0.012) * 2.5;
            ctx.beginPath();
            ctx.arc(tx, ty, pulse, 0, Math.PI * 2);
            ctx.strokeStyle = 'rgba(96, 165, 250, 0.85)';
            ctx.lineWidth = 1.6;
            ctx.stroke();
          }

          // 12. AI Characters
          const presMap = new Map(cur.presence.map((p) => [p.characterId, p.state]));
          const memberMap = new Map(cur.members.map((mm) => [mm.id, mm]));
          for (const ch of cur.characters) {
            const state = presMap.get(ch.characterId) ?? (ch.present ? 'present' : 'absent');
            if (state === 'absent') continue;
            const isDragging = dragRef.current.kind === 'char' && dragRef.current.charId === ch.characterId;
            const wx = isDragging ? dragRef.current.wx : ch.transform.position.x;
            const wz = isDragging ? dragRef.current.wz : ch.transform.position.z;
            const [sx, sy] = proj.toScreen(wx, wz);
            const isSel = cur.selectedMemberId === ch.characterId;
            const isHov = hoverRef.current?.kind === 'char' && hoverRef.current.id === ch.characterId;
            const mem = memberMap.get(ch.characterId);
            // 头像圆里的兜底首字严格来自同一成员卡（本机直连成员集合），绝不拿远程同名成员顶替
            const label = mem?.short || mem?.name?.slice(0, 1) || ch.characterId.slice(0, 1).toUpperCase();
            const displayName = mem?.name || ch.characterId;
            const rad = isSel || isHov ? 15.5 : 13.5;

            if (state === 'calling') {
              const p = (ts * 0.0014) % 1;
              ctx.beginPath();
              ctx.arc(sx, sy, rad + p * 16, 0, Math.PI * 2);
              ctx.strokeStyle = `rgba(251, 191, 36, ${(1 - p) * 0.78})`;
              ctx.lineWidth = 1.7;
              ctx.stroke();
            }

            if (isSel) {
              ctx.beginPath();
              ctx.arc(sx, sy, rad + 5, 0, Math.PI * 2);
              ctx.strokeStyle = 'rgba(255, 255, 255, 0.62)';
              ctx.lineWidth = 1.6;
              ctx.stroke();
            }

            const img = avatarImagesRef.current.get(ch.characterId);
            ctx.save();
            ctx.shadowColor = 'rgba(0,0,0,0.35)';
            ctx.shadowBlur = 10;
            ctx.beginPath();
            ctx.arc(sx, sy, rad, 0, Math.PI * 2);
            ctx.closePath();
            ctx.fillStyle = dark ? '#161b22' : '#ffffff';
            ctx.fill();
            ctx.restore();

            ctx.save();
            ctx.beginPath();
            ctx.arc(sx, sy, rad, 0, Math.PI * 2);
            ctx.closePath();
            if (img && img.complete && img.naturalWidth > 0) {
              ctx.clip();
              ctx.drawImage(img, sx - rad, sy - rad, rad * 2, rad * 2);
            } else {
              ctx.font = '600 12px system-ui, sans-serif';
              ctx.fillStyle = dark ? '#f3f4f6' : '#0f172a';
              ctx.textAlign = 'center';
              ctx.textBaseline = 'middle';
              ctx.fillText(label, sx, sy + 0.5);
            }
            ctx.restore();

            ctx.beginPath();
            ctx.arc(sx, sy, rad, 0, Math.PI * 2);
            ctx.strokeStyle = state === 'calling' ? '#fbbf24' : '#4ade80';
            ctx.lineWidth = 2.2;
            ctx.stroke();

            ctx.font = '500 10.5px system-ui, sans-serif';
            ctx.textAlign = 'center';
            ctx.textBaseline = 'alphabetic';
            ctx.fillStyle = dark ? 'rgba(255,255,255,0.88)' : 'rgba(15,23,42,0.88)';
            ctx.fillText(displayName, sx, sy + rad + 13);
          }

          // 13. Player marker with soft breathing halo
          const halo = 17 + Math.sin(ts * 0.004) * 2;
          ctx.beginPath();
          ctx.arc(px, py, halo, 0, Math.PI * 2);
          ctx.fillStyle = 'rgba(96, 165, 250, 0.16)';
          ctx.fill();

          // 玩家头像优先用当前 GitHub 账号头像；未登录 / 尚未加载好 / 加载失败 → 回退蓝底「我」
          const pEntry = playerAvatarImgRef.current;
          const pUrl = cur.playerAvatarUrl ?? null;
          const pImg = pEntry && pUrl && pEntry.url === pUrl ? pEntry.img : null;
          const pImgReady = Boolean(pImg && pImg.complete && pImg.naturalWidth > 0);
          const playerRad = 14;

          ctx.save();
          ctx.shadowColor = pImgReady ? 'rgba(59, 130, 246, 0.5)' : 'rgba(59, 130, 246, 0.45)';
          ctx.shadowBlur = 12;
          ctx.beginPath();
          ctx.arc(px, py, playerRad, 0, Math.PI * 2);
          ctx.fillStyle = pImgReady ? (dark ? '#161b22' : '#ffffff') : dark ? '#1d4ed8' : '#2563eb';
          ctx.fill();
          ctx.restore();

          if (pImgReady && pImg) {
            ctx.save();
            ctx.beginPath();
            ctx.arc(px, py, playerRad, 0, Math.PI * 2);
            ctx.closePath();
            ctx.clip();
            ctx.drawImage(pImg, px - playerRad, py - playerRad, playerRad * 2, playerRad * 2);
            ctx.restore();
          } else {
            ctx.font = '700 11.5px system-ui, sans-serif';
            ctx.fillStyle = '#ffffff';
            ctx.textAlign = 'center';
            ctx.textBaseline = 'middle';
            ctx.fillText('我', px, py + 0.5);
          }

          ctx.beginPath();
          ctx.arc(px, py, playerRad, 0, Math.PI * 2);
          ctx.strokeStyle = '#bfdbfe';
          ctx.lineWidth = 2;
          ctx.stroke();

          // 14. Floating speech bubbles
          const now = Date.now();
          for (const b of cur.bubbles) {
            const age = now - b.atMs;
            if (age > 5500) continue;
            const alpha = age > 4200 ? Math.max(0, 1 - (age - 4200) / 1300) : 1;
            let bx = px;
            let by = py - 26;
            if (b.speakerId !== 'player') {
              const target = cur.characters.find((c) => c.characterId === b.speakerId);
              if (!target) continue;
              const [cx, cy] = proj.toScreen(target.transform.position.x, target.transform.position.z);
              bx = cx;
              by = cy - 26;
            }
            const text = b.text.length > 26 ? `${b.text.slice(0, 26)}…` : b.text;
            ctx.save();
            ctx.globalAlpha = alpha;
            ctx.font = '500 11.5px system-ui, sans-serif';
            const tw = ctx.measureText(text).width;
            const bw = tw + 18;
            const bh = 25;
            ctx.beginPath();
            ctx.roundRect(bx - bw * 0.5, by - bh, bw, bh, 12);
            ctx.fillStyle = dark ? 'rgba(18, 22, 28, 0.92)' : 'rgba(255, 255, 255, 0.95)';
            ctx.fill();
            ctx.strokeStyle = dark ? 'rgba(255, 255, 255, 0.16)' : 'rgba(15, 23, 42, 0.14)';
            ctx.lineWidth = 1;
            ctx.stroke();
            ctx.fillStyle = dark ? '#f8fafc' : '#0f172a';
            ctx.textAlign = 'center';
            ctx.textBaseline = 'middle';
            ctx.fillText(text, bx, by - bh * 0.5 + 0.5);
            ctx.restore();
          }

          // 15. Hover tooltip pill (seats / board / characters)
          const hov = hoverRef.current;
          if (hov && !dragRef.current.kind) {
            ctx.save();
            ctx.font = '500 11px system-ui, sans-serif';
            const tw = ctx.measureText(hov.label).width;
            const bw = tw + 16;
            const bh = 22;
            const bx = hov.sx - bw * 0.5;
            const by = hov.sy - 30;
            ctx.beginPath();
            ctx.roundRect(bx, by, bw, bh, 11);
            ctx.fillStyle = dark ? 'rgba(12, 15, 20, 0.9)' : 'rgba(255, 255, 255, 0.94)';
            ctx.fill();
            ctx.strokeStyle = dark ? 'rgba(255,255,255,0.16)' : 'rgba(15,23,42,0.15)';
            ctx.lineWidth = 1;
            ctx.stroke();
            ctx.fillStyle = dark ? '#f8fafc' : '#0f172a';
            ctx.textAlign = 'center';
            ctx.textBaseline = 'middle';
            ctx.fillText(hov.label, hov.sx, by + bh * 0.5 + 0.5);
            ctx.restore();
          }
        }
      }
      raf = window.requestAnimationFrame(draw);
    };

    raf = window.requestAnimationFrame(draw);
    return () => {
      window.cancelAnimationFrame(raf);
      window.removeEventListener('resize', resize);
    };
  }, []);

  function pickHover(canvas: HTMLCanvasElement, m: GardenSceneMap, sx: number, sy: number): HoverTarget | null {
    const proj = getProjection(canvas, m);
    const presMap = new Map(presence.map((p) => [p.characterId, p.state]));
    const memberMap = new Map(members.map((mm) => [mm.id, mm]));
    for (const ch of characters) {
      const state = presMap.get(ch.characterId) ?? (ch.present ? 'present' : 'absent');
      if (state === 'absent') continue;
      const [cx, cy] = proj.toScreen(ch.transform.position.x, ch.transform.position.z);
      if (Math.hypot(sx - cx, sy - cy) <= 17) {
        return {
          kind: 'char',
          id: ch.characterId,
          label: memberMap.get(ch.characterId)?.name || ch.characterId,
          sx: cx,
          sy: cy,
        };
      }
    }
    if (m.board) {
      const [x0, y0] = proj.toScreen(m.board.minX, m.board.minZ);
      const [x1, y1] = proj.toScreen(m.board.maxX, m.board.maxZ);
      const rx = Math.min(x0, x1) - 8;
      const ry = Math.min(y0, y1) - 8;
      const rw = Math.abs(x1 - x0) + 16;
      const rh = Math.abs(y1 - y0) + 16;
      if (sx >= rx && sx <= rx + rw && sy >= ry && sy <= ry + rh) {
        return { kind: 'board', id: 'board', label: '共享画板', sx: rx + rw * 0.5, sy: ry };
      }
    }
    for (const s of m.seats) {
      const [cx, cy] = proj.toScreen(s.position.x, s.position.z);
      if (Math.hypot(sx - cx, sy - cy) <= (s.kind === 'card_table' ? 12 : 9)) {
        const occ = seatOccupants[s.seatId];
        const base = s.name || s.seatId;
        const suffix = occ === 'player' ? ' · 点击起身' : occ ? ' · 已占用' : '';
        return { kind: 'seat', id: s.seatId, label: `${base}${suffix}`, sx: cx, sy: cy };
      }
    }
    return null;
  }

  function handleMouseDown(e: React.MouseEvent<HTMLCanvasElement>) {
    if (!interactive) return;
    const canvas = canvasRef.current;
    if (!canvas || !map) return;
    const rect = canvas.getBoundingClientRect();
    const sx = e.clientX - rect.left;
    const sy = e.clientY - rect.top;
    const proj = getProjection(canvas, map);

    if (e.button === 1 || e.button === 2) {
      dragRef.current = {
        kind: 'pan',
        startX: sx,
        startY: sy,
        origPanX: cameraRef.current.panX,
        origPanZ: cameraRef.current.panZ,
        moved: false,
        wx: 0,
        wz: 0,
      };
      return;
    }

    if (e.button !== 0) return;

    const presMap = new Map(presence.map((p) => [p.characterId, p.state]));
    for (const ch of characters) {
      const state = presMap.get(ch.characterId) ?? (ch.present ? 'present' : 'absent');
      if (state === 'absent') continue;
      const [cx, cy] = proj.toScreen(ch.transform.position.x, ch.transform.position.z);
      if (Math.hypot(sx - cx, sy - cy) <= 17) {
        dragRef.current = {
          kind: spatialAuthority === 'vr' ? null : 'char',
          charId: ch.characterId,
          startX: sx,
          startY: sy,
          origPanX: 0,
          origPanZ: 0,
          moved: false,
          wx: ch.transform.position.x,
          wz: ch.transform.position.z,
        };
        return;
      }
    }
  }

  function handleMouseMove(e: React.MouseEvent<HTMLCanvasElement>) {
    const canvas = canvasRef.current;
    if (!canvas || !map) return;
    const rect = canvas.getBoundingClientRect();
    const sx = e.clientX - rect.left;
    const sy = e.clientY - rect.top;
    const d = dragRef.current;

    if (!d.kind) {
      const hov = pickHover(canvas, map, sx, sy);
      hoverRef.current = hov;
      canvas.style.cursor = hov ? 'pointer' : 'default';
      return;
    }

    const proj = getProjection(canvas, map);
    if (Math.hypot(sx - d.startX, sy - d.startY) > 4) d.moved = true;

    if (d.kind === 'pan') {
      canvas.style.cursor = 'grabbing';
      const dx = (sx - d.startX) / proj.scale;
      const dy = (sy - d.startY) / proj.scale;
      if (proj.isRealUnity) {
        cameraRef.current.panX = d.origPanX + dx;
        cameraRef.current.panZ = d.origPanZ - dy;
      } else {
        cameraRef.current.panX = d.origPanX - dx;
        cameraRef.current.panZ = d.origPanZ + dy;
      }
    } else if (d.kind === 'char') {
      canvas.style.cursor = 'grabbing';
      const [wx, wz] = proj.toWorld(sx, sy);
      if (isWalkablePoint(map, wx, wz)) {
        d.wx = wx;
        d.wz = wz;
      }
    }
  }

  function handleMouseUp(e: React.MouseEvent<HTMLCanvasElement>) {
    if (!interactive) return;
    const canvas = canvasRef.current;
    const d = dragRef.current;
    const wasMoved = d.moved;
    const kind = d.kind;
    const charId = d.charId;
    const wx = d.wx;
    const wz = d.wz;
    dragRef.current = { kind: null, startX: 0, startY: 0, origPanX: 0, origPanZ: 0, moved: false, wx: 0, wz: 0 };
    if (canvas) canvas.style.cursor = 'default';

    if (kind === 'char' && charId) {
      if (wasMoved) {
        onDragCharacter(charId, Number(wx.toFixed(2)), Number(wz.toFixed(2)));
      } else {
        onSelectMember(selectedMemberId === charId ? null : charId);
      }
      return;
    }
    if (wasMoved || e.button !== 0 || !canvas || !map) return;

    const rect = canvas.getBoundingClientRect();
    const sx = e.clientX - rect.left;
    const sy = e.clientY - rect.top;
    const hov = pickHover(canvas, map, sx, sy);

    if (hov?.kind === 'char') {
      onSelectMember(selectedMemberId === hov.id ? null : hov.id);
      return;
    }
    if (hov?.kind === 'board') {
      onClickBoard();
      return;
    }
    if (hov?.kind === 'seat') {
      onClickSeat(hov.id);
      return;
    }

    if (spatialAuthority !== 'vr') {
      const proj = getProjection(canvas, map);
      const [twx, twz] = proj.toWorld(sx, sy);
      if (isWalkablePoint(map, twx, twz)) {
        playerTargetRef.current = { x: twx, z: twz, atMs: Date.now() };
        onMovePlayer(Number(twx.toFixed(2)), Number(twz.toFixed(2)));
      }
    }
  }

  function handleWheel(e: React.WheelEvent<HTMLCanvasElement>) {
    if (!map || !canvasRef.current) return;
    e.preventDefault();
    const factor = e.deltaY < 0 ? 1.12 : 1 / 1.12;
    const nextZoom = Math.min(3.5, Math.max(0.55, cameraRef.current.zoom * factor));
    cameraRef.current.zoom = nextZoom;
    onZoomChange(Math.round(nextZoom * 100));
  }

  return (
    <div
      className="vg-canvas-stage enter-pop"
      data-closing={closing || undefined}
      style={closing || !interactive ? { pointerEvents: 'none' } : undefined}
    >
      <canvas
        ref={canvasRef}
        className="vg-canvas"
        onMouseDown={handleMouseDown}
        onMouseMove={handleMouseMove}
        onMouseUp={handleMouseUp}
        onMouseLeave={() => {
          hoverRef.current = null;
        }}
        onWheel={handleWheel}
        onContextMenu={(e) => e.preventDefault()}
      />
    </div>
  );
}
