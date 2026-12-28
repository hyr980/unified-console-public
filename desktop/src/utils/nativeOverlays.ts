export interface NativeOverlayRect {
  x: number;
  y: number;
  width: number;
  height: number;
  radius?: number;
}

/**
 * Selectors for floating DOM layers that may overlap native child WebViews.
 * Full-screen blocking modals (QuickStart / GitHubLogin / Update) are handled
 * separately by hiding or parking the native WebView off-screen.
 */
export const NATIVE_OVERLAY_SELECTOR = [
  '.popover-up',
  '.uc-menu-pop',
  '.uc-toast',
  '.browser-native-popover',
  '[data-native-overlay="true"]',
].join(', ');

/**
 * Measure all visible floating DOM layers that intersect `viewportRect`.
 * Also keeps cutouts active during exit animations (`data-closing="true"`)
 * until elements unmount from the DOM.
 */
export function collectNativeOverlays(
  viewportRect: DOMRect | { left: number; top: number; right: number; bottom: number },
  extraEls?: Array<HTMLElement | null | undefined>,
): NativeOverlayRect[] {
  if (typeof document === 'undefined') return [];

  const seen = new Set<Element>();
  const nodes: Element[] = [];
  for (const el of document.querySelectorAll(NATIVE_OVERLAY_SELECTOR)) {
    if (!seen.has(el)) {
      seen.add(el);
      nodes.push(el);
    }
  }
  if (extraEls) {
    for (const el of extraEls) {
      if (el && !seen.has(el)) {
        seen.add(el);
        nodes.push(el);
      }
    }
  }

  const out: NativeOverlayRect[] = [];
  for (const el of nodes) {
    const rect = el.getBoundingClientRect();
    if (rect.width <= 0 || rect.height <= 0) continue;
    if (
      rect.right <= viewportRect.left ||
      rect.bottom <= viewportRect.top ||
      rect.left >= viewportRect.right ||
      rect.top >= viewportRect.bottom
    ) {
      continue;
    }
    const style = window.getComputedStyle(el);
    if (style.display === 'none' || style.visibility === 'hidden') continue;

    const rawRadius = Number.parseFloat(style.borderTopLeftRadius);
    const radius = Number.isFinite(rawRadius) && rawRadius >= 0 ? rawRadius : undefined;
    out.push({
      x: rect.left,
      y: rect.top,
      width: rect.width,
      height: rect.height,
      ...(radius !== undefined ? { radius } : {}),
    });
  }
  return out;
}

/**
 * Stable string fingerprint for avoiding redundant IPC calls when neither
 * the viewport nor any intersecting overlay changed meaningfully.
 */
export function overlaySignature(
  bounds: { x: number; y: number; width: number; height: number },
  overlays: NativeOverlayRect[],
): string {
  const b = `${Math.round(bounds.x * 2)},${Math.round(bounds.y * 2)},${Math.round(bounds.width * 2)},${Math.round(bounds.height * 2)}`;
  if (overlays.length === 0) return b;
  const o = overlays
    .map(
      (r) =>
        `${Math.round(r.x * 2)},${Math.round(r.y * 2)},${Math.round(r.width * 2)},${Math.round(r.height * 2)},${Math.round((r.radius ?? 18) * 2)}`,
    )
    .join(';');
  return `${b}|${o}`;
}

/**
 * Observe DOM mutations that can add, remove, or restyle floating overlays
 * (dropdowns, popovers, context menus, toasts).
 */
export function hasOverlayMutation(records: MutationRecord[]): boolean {
  for (const m of records) {
    if (m.type === 'attributes') {
      const target = m.target;
      if (target instanceof Element && (target.matches(NATIVE_OVERLAY_SELECTOR) || target.querySelector(NATIVE_OVERLAY_SELECTOR))) {
        return true;
      }
      continue;
    }
    if (m.addedNodes.length > 0 || m.removedNodes.length > 0) {
      return true;
    }
  }
  return false;
}
