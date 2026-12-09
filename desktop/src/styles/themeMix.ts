import { loadAnimationsEnabled } from './animations';

/**
 * 主题过渡的跨模块协调。
 *
 * 背景：CSS 那套（global.css 的 .theme-switching）能让 DOM 元素的颜色平滑过渡，
 * 但 canvas / WebGL 里的颜色是绘制时读的两组固定 rgba、按 `data-theme` 布尔硬切。
 * 切主题时界面在渐变、图谱却瞬间换色，两边不同步。
 *
 * 做法（实测过）：canvas 走 CSS opacity 过渡 ——
 * 收到「即将切换」时先淡出到 0，在不可见的那一刻换色重画，再淡入回来。
 * 这样不用逐处插值 20 多个 isLight 三元判断，也不会出现「界面渐变、图谱硬切」。
 *
 * 时长跟 global.css 的 .theme-switching 对齐（0.42s），淡出占前一半、淡入占后一半。
 */

/** 主题过渡总时长（毫秒），跟 global.css 的 .theme-switching 0.42s 对齐 */
export const THEME_TRANSITION_MS = 420;

/** 主题即将切换时调用（由 theme.ts 在挂类名前触发） */
export function notifyThemeTransition(
  _from: 'dark' | 'light',
  _to: 'dark' | 'light',
): void {
  if (typeof document === 'undefined') return;
  // 通知所有订阅者：主题要变了，各自决定怎么过渡
  for (const fn of listeners) {
    try {
      fn();
    } catch {
      // 某个订阅者出错不能影响其他订阅者和主题切换本身
    }
  }
}

type Listener = () => void;
const listeners = new Set<Listener>();

/** 订阅「主题即将切换」。返回取消订阅函数。 */
export function onThemeTransition(fn: Listener): () => void {
  listeners.add(fn);
  return () => {
    listeners.delete(fn);
  };
}

/**
 * 给 canvas / WebGL 用的通用过渡：淡出 → 换色重画 → 淡入。
 *
 * @param el 要过渡的 canvas 元素
 * @param redraw 换色重画的回调（在不可见时调用，元素已淡出到接近 0）
 * @returns 取消订阅函数（组件卸载时调）
 *
 * ⚠️ 为什么不用逐处插值颜色：2D 图谱有 20 多处 `isLight ? A : B` 三元判断，
 * 3D 的材质颜色也散在各处，逐个插值改动面大且容易漏。整体淡出淡入只动一个 opacity，
 * 视觉效果一样平滑，风险小得多。
 */
/**
 * 给 canvas / WebGL 用的通用过渡：淡出 → 换色重画 → 淡入。
 *
 * @param el 要过渡的 canvas 元素
 * @param redraw 换色重画的回调（在不可见时调用，元素已淡出到接近 0）
 * @param hooks onFadeStart 淡出开始时（可用来隐藏不该跟着淡的东西）；
 *              onFadeEnd 淡入完成时（恢复它们）
 * @returns 取消订阅函数（组件卸载时调）
 *
 * ⚠️ 为什么不用逐处插值颜色：2D 图谱有 20 多处 `isLight ? A : B` 三元判断，
 * 3D 的材质颜色也散在各处，逐个插值改动面大且容易漏。整体淡出淡入只动一个 opacity，
 * 视觉效果一样平滑，风险小得多。
 *
 * ⚠️ 2026-12-09：动效开关是**软件内部行为，不读系统偏好**（老大明确要求）。
 * CSS 那边用 .animations-off 类名关过渡，canvas 的淡出淡入是 JS 写 opacity，
 * CSS 管不到，所以这里也判一次同一个开关 —— 两边保持一致。
 */
export function fadeCanvasOnThemeTransition(
  el: HTMLElement,
  redraw: () => void,
  hooks?: { onFadeStart?: () => void; onFadeEnd?: () => void },
): () => void {
  const half = THEME_TRANSITION_MS / 2;
  return onThemeTransition(() => {
    // 软件内「界面动效」关掉时：直接重画，不淡出淡入
    if (!loadAnimationsEnabled()) {
      redraw();
      hooks?.onFadeEnd?.();
      return;
    }
    // 淡出开始：让调用方有机会先隐藏不该跟着淡的东西（比如文字标签）
    hooks?.onFadeStart?.();
    el.style.transition = `opacity ${half}ms ease`;
    el.style.opacity = '0';
    window.setTimeout(() => {
      // 此刻 data-theme 已翻，调用方重画成新配色；然后淡入回来
      redraw();
      el.style.opacity = '1';
      window.setTimeout(() => {
        // 过渡结束清掉内联 transition，避免残留影响后续其他动画
        el.style.transition = '';
        // 淡入完成：恢复标签等元素
        hooks?.onFadeEnd?.();
      }, half);
    }, half);
  });
}
