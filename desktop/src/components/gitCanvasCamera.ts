/**
 * Git 画布的镜头纯函数（2026-12-10）。
 *
 * 抽出来的原因：聚焦要「居中 + 缩放到刚好看全」、定位要「只移镜头不改缩放」、
 * 滚轮要「以鼠标指着的位置缩放」—— 这三件事写错了肉眼看不出来（差几十像素
 * 没人发现），必须有能打红的断言。
 *
 * 坐标约定（跟 GitCanvas 现有 transform 一致）：
 *   · 变换是 `translate(x, y) scale(zoom)`，transformOrigin 0 0
 *   · 世界坐标 → 视口坐标：sx = x + wx * zoom
 *   · 视口坐标 → 世界坐标：wx = (sx - x) / zoom
 *
 * 纯函数、零 import、不碰 DOM —— 能用 node --experimental-strip-types 直接跑。
 */

/** 缩放硬上下限（跟 GitCanvas 原来写死的一致） */
export const ZOOM_MIN = 0.35;
export const ZOOM_MAX = 2.2;

/**
 * 常用缩放区间。
 *
 * 定案第 1 节：「常用缩放区间内按钮保持屏幕大小，超出区间随画布缩放」。
 * 区间内仓库名按钮反向缩放（屏幕大小不变）；区间外就跟着画布一起变大变小。
 */
export const ZOOM_COMMON_MIN = 0.5;
export const ZOOM_COMMON_MAX = 1.5;

/** 「刚好看全」时四周留的空白（视口像素） */
export const FIT_PADDING = 48;

export interface View {
  zoom: number;
  x: number;
  y: number;
}

export interface Rect {
  x: number;
  y: number;
  width: number;
  height: number;
}

export interface Viewport {
  left?: number;
  top?: number;
  width: number;
  height: number;
}

/** 把缩放夹到硬上下限里。NaN / Infinity 一律回落到下限，不让镜头飞掉。 */
export function clampZoom(zoom: number): number {
  if (!Number.isFinite(zoom) || zoom <= 0) return ZOOM_MIN;
  return Math.min(ZOOM_MAX, Math.max(ZOOM_MIN, zoom));
}

/**
 * 仓库名按钮的缩放系数（乘在画布 zoom 上）。
 *
 * · 常用区间内 = 1 / zoom ⇒ 屏幕大小恒定
 * · 低于 ZOOM_COMMON_MIN ⇒ 夹在 1 / ZOOM_COMMON_MIN ⇒ 跟着画布一起缩
 * · 高于 ZOOM_COMMON_MAX ⇒ 夹在 1 / ZOOM_COMMON_MAX ⇒ 跟着画布一起放
 *
 * 两侧都夹，所以区间边界上是连续的，不会跳一下。
 */
export function buttonScale(zoom: number): number {
  const inv = 1 / Math.max(zoom, 1e-6);
  return Math.min(1 / ZOOM_COMMON_MIN, Math.max(1 / ZOOM_COMMON_MAX, inv));
}

export function worldToScreen(view: View, wx: number, wy: number): { x: number; y: number } {
  return { x: view.x + wx * view.zoom, y: view.y + wy * view.zoom };
}

export function screenToWorld(view: View, sx: number, sy: number): { x: number; y: number } {
  return { x: (sx - view.x) / view.zoom, y: (sy - view.y) / view.zoom };
}

/**
 * 以视口里 (cx, cy) 为锚点缩放 —— 鼠标指着哪个世界点，那个点就钉在原地不动。
 *
 * 推导：锚点下的世界坐标 wx = (cx - x) / zoom；缩放后要让它仍落在 cx，
 * 所以新 x = cx - wx * nextZoom = cx - (cx - x) * nextZoom / zoom。
 */
export function zoomAt(view: View, factor: number, cx: number, cy: number): View {
  const nextZoom = clampZoom(view.zoom * factor);
  const k = nextZoom / view.zoom;
  return { zoom: nextZoom, x: cx - (cx - view.x) * k, y: cy - (cy - view.y) * k };
}

/**
 * 把某个世界点挪到视口正中，**缩放不变**。
 *
 * 定案第 1 节：「定位只移动镜头，不改缩放、不切分支」—— 所以 zoom 原样传进来原样出去
 * （只做一次夹取，防止外部传进越界值）。
 */
export function centerOn(point: { x: number; y: number }, zoom: number, viewport: Viewport): View {
  const z = clampZoom(zoom);
  return { zoom: z, x: (viewport.left ?? 0) + viewport.width / 2 - point.x * z,
    y: (viewport.top ?? 0) + viewport.height / 2 - point.y * z };
}

/**
 * 聚焦：把 rect 居中，并缩放到「刚好看全」。
 *
 * ⚠️ padding 是**视口像素**，不是世界单位：先用视口减去两侧留白得到可用面积，
 *    再拿块的世界宽高去算缩放。（2026-12-10 断言抓到的坑：第一版把 padding 加在
 *    rect 宽高上，缩放 0.38 时 48 世界单位只剩 18 屏幕像素，根本贴不到边。）
 *
 * ⚠️ 缩放会被硬上下限夹住。块特别大时（比如 600 笔那种 13260px 宽）算出来的
 * 缩放比 ZOOM_MIN 还小，夹完之后**看不全** —— 这是硬下限的必然结果，
 * 调用方要用 isRectVisible 判断并如实告诉用户，不能假装聚焦成功了。
 */
export function fitRect(rect: Rect, viewport: Viewport, padding = FIT_PADDING): View {
  const availW = Math.max(1, viewport.width - padding * 2);
  const availH = Math.max(1, viewport.height - padding * 2);
  const zoom = clampZoom(Math.min(availW / Math.max(1, rect.width), availH / Math.max(1, rect.height)));
  return {
    zoom,
    x: (viewport.left ?? 0) + (viewport.width - rect.width * zoom) / 2 - rect.x * zoom,
    y: (viewport.top ?? 0) + (viewport.height - rect.height * zoom) / 2 - rect.y * zoom,
  };
}

/** 这个镜头下 rect 是否完整落在视口里（判「刚好看全」用）。 */
export function isRectVisible(view: View, rect: Rect, viewport: Viewport, tolerance = 0.5): boolean {
  const a = worldToScreen(view, rect.x, rect.y);
  const b = worldToScreen(view, rect.x + rect.width, rect.y + rect.height);
  const left = viewport.left ?? 0;
  const top = viewport.top ?? 0;
  return (
    a.x >= left - tolerance &&
    a.y >= top - tolerance &&
    b.x <= left + viewport.width + tolerance &&
    b.y <= top + viewport.height + tolerance
  );
}
