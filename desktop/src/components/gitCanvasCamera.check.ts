/**
 * gitCanvasCamera 的可证伪断言（2026-12-10）。
 *
 * 跑法：node --experimental-strip-types desktop/src/components/gitCanvasCamera.check.ts
 *
 * ⚠️ 每条都要能打红：改坏实现必须红。特别是「定位不改缩放」「锚点不动」这两条，
 *    肉眼完全看不出来。
 */
import {
  ZOOM_COMMON_MAX,
  ZOOM_COMMON_MIN,
  ZOOM_MAX,
  ZOOM_MIN,
  buttonScale,
  centerOn,
  clampZoom,
  fitRect,
  isRectVisible,
  screenToWorld,
  worldToScreen,
  zoomAt,
  type View,
} from './gitCanvasCamera.ts';

let failed = 0;
let passed = 0;
function check(name: string, cond: boolean, detail = ''): void {
  if (cond) {
    passed += 1;
    console.log(`  ok   ${name}`);
  } else {
    failed += 1;
    console.log(`  FAIL ${name}${detail ? ` —— ${detail}` : ''}`);
  }
}
const near = (a: number, b: number, eps = 1e-6) => Math.abs(a - b) <= eps;
const VP = { width: 1200, height: 800 };

// ── 场景 1：坐标互逆 ──────────────────────────────────────────────────────
console.log('场景1：世界↔视口坐标互逆');
{
  const v: View = { zoom: 0.62, x: 16, y: 96 };
  const s = worldToScreen(v, 1234.5, 678.9);
  const w = screenToWorld(v, s.x, s.y);
  check('来回不变', near(w.x, 1234.5) && near(w.y, 678.9), `${w.x}, ${w.y}`);
  check('原点映射到 x/y', near(worldToScreen(v, 0, 0).x, 16) && near(worldToScreen(v, 0, 0).y, 96));
}

// ── 场景 2：缩放夹取 ──────────────────────────────────────────────────────
console.log('场景2：缩放夹取');
check('缩放下限是 10%', ZOOM_MIN === 0.1 && clampZoom(0.001) === 0.1, String(clampZoom(0.001)));
check('上限', clampZoom(99) === ZOOM_MAX, String(clampZoom(99)));
check('区间内不动，允许缩到原下限以下', clampZoom(1) === 1 && clampZoom(0.2) === 0.2);
check('NaN 回落下限', clampZoom(Number.NaN) === ZOOM_MIN);
check('Infinity 回落下限', clampZoom(Number.POSITIVE_INFINITY) === ZOOM_MIN);
check('0 / 负数回落下限', clampZoom(0) === ZOOM_MIN && clampZoom(-3) === ZOOM_MIN);

// ── 场景 3：以鼠标位置缩放，锚点不动 ──────────────────────────────────────
console.log('场景3：锚点缩放');
{
  const v: View = { zoom: 0.62, x: 16, y: 96 };
  const cx = 400;
  const cy = 300;
  const before = screenToWorld(v, cx, cy);
  const next = zoomAt(v, 1.08, cx, cy);
  const after = screenToWorld(next, cx, cy);
  check('锚点下的世界坐标不变', near(before.x, after.x, 1e-9) && near(before.y, after.y, 1e-9),
    `${before.x}→${after.x} / ${before.y}→${after.y}`);
  check('缩放确实变了', near(next.zoom, 0.62 * 1.08));
  check('缩小时锚点也不动', (() => {
    const n2 = zoomAt(v, 0.92, cx, cy);
    const a2 = screenToWorld(n2, cx, cy);
    return near(a2.x, before.x, 1e-9) && near(a2.y, before.y, 1e-9);
  })());
  // 反例：放大到顶之后锚点仍要钉住
  const top = zoomAt({ zoom: ZOOM_MAX, x: 10, y: 20 }, 2, cx, cy);
  check('顶到上限后锚点仍不动', (() => {
    const b = screenToWorld({ zoom: ZOOM_MAX, x: 10, y: 20 }, cx, cy);
    const a = screenToWorld(top, cx, cy);
    return top.zoom === ZOOM_MAX && near(a.x, b.x, 1e-9) && near(a.y, b.y, 1e-9);
  })());
}

// ── 场景 4：定位只移镜头，不改缩放 ────────────────────────────────────────
console.log('场景4：定位不改缩放');
{
  const p = { x: 3000, y: 200 };
  const v = centerOn(p, 0.77, VP);
  check('缩放原样', v.zoom === 0.77, String(v.zoom));
  const s = worldToScreen(v, p.x, p.y);
  check('目标点在视口正中', near(s.x, VP.width / 2, 1e-9) && near(s.y, VP.height / 2, 1e-9), `${s.x}, ${s.y}`);
  // 反判据：若实现顺手把 zoom 改了（比如乘了 fit），这条就红
  const v2 = centerOn(p, 1.9, VP);
  check('不同缩放下目标点仍在正中', near(worldToScreen(v2, p.x, p.y).x, VP.width / 2, 1e-9));
  check('越界缩放会被夹住', centerOn(p, 99, VP).zoom === ZOOM_MAX);
}

// ── 场景 5：聚焦 = 居中 + 刚好看全 ────────────────────────────────────────
console.log('场景5：聚焦');
{
  const rect = { x: 200, y: 100, width: 800, height: 400 };
  const v = fitRect(rect, VP);
  check('看得全', isRectVisible(v, rect, VP), JSON.stringify(v));
  const c = worldToScreen(v, rect.x + rect.width / 2, rect.y + rect.height / 2);
  check('块中心在视口正中', near(c.x, VP.width / 2, 1e-6) && near(c.y, VP.height / 2, 1e-6), `${c.x}, ${c.y}`);
  // 「刚好」：宽或高有一边顶到留白（既没浪费也没溢出）
  const left = worldToScreen(v, rect.x, rect.y).x;
  const right = worldToScreen(v, rect.x + rect.width, rect.y).x;
  const top = worldToScreen(v, rect.x, rect.y).y;
  const bottom = worldToScreen(v, rect.x, rect.y + rect.height).y;
  const tightX = near(left, 48, 1e-6) && near(right, VP.width - 48, 1e-6);
  const tightY = near(top, 48, 1e-6) && near(bottom, VP.height - 48, 1e-6);
  check('刚好：有一边贴着留白', tightX || tightY, `L=${left} R=${right} T=${top} B=${bottom}`);
  check('另一边不溢出', left >= 47.9 && top >= 47.9 && right <= VP.width - 47.9 && bottom <= VP.height - 47.9);
}
{
  // 竖长块：按高度受限
  const tall = { x: 0, y: 0, width: 100, height: 2000 };
  const v = fitRect(tall, VP);
  check('竖长块看得全', isRectVisible(v, tall, VP));
  check('竖长块按高度受限', near(worldToScreen(v, 0, 0).y, 48, 1e-6), String(worldToScreen(v, 0, 0).y));
}
{
  // 超宽块：缩放被 ZOOM_MIN 夹住，**看不全** —— 必须如实承认
  const huge = { x: 0, y: 0, width: 13260, height: 228 };
  const v = fitRect(huge, VP);
  check('超宽块缩放被夹到下限', v.zoom === ZOOM_MIN, String(v.zoom));
  check('超宽块如实判为看不全', isRectVisible(v, huge, VP) === false);
  check('仍然居中', near(worldToScreen(v, 6630, 114).x, VP.width / 2, 1e-6));
}
{
  // 极小块：缩放被 ZOOM_MAX 夹住
  const tiny = { x: 0, y: 0, width: 10, height: 10 };
  const v = fitRect(tiny, VP);
  check('极小块缩放被夹到上限', v.zoom === ZOOM_MAX, String(v.zoom));
}

// ── 场景 6：isRectVisible 的反判据 ────────────────────────────────────────
console.log('场景6：看不全判据');
{
  const rect = { x: 0, y: 0, width: 1000, height: 100 };
  check('正中放得下', isRectVisible({ zoom: 1, x: 100, y: 350 }, rect, VP));
  check('偏右溢出', isRectVisible({ zoom: 1, x: 500, y: 350 }, rect, VP) === false);
  check('偏左溢出', isRectVisible({ zoom: 1, x: -500, y: 350 }, rect, VP) === false);
  check('偏下溢出', isRectVisible({ zoom: 1, x: 100, y: 900 }, rect, VP) === false);
  check('缩到 10% 仍放得下', isRectVisible({ zoom: ZOOM_MIN, x: 0, y: 0 }, rect, VP));
  check('放大到上限就溢出（1000 宽 × 2.2 = 2200 > 1200）', isRectVisible({ zoom: 2.2, x: 0, y: 0 }, rect, VP) === false);
}

// ── 场景 7：仓库名按钮的屏幕大小 ──────────────────────────────────────────
console.log('场景7：仓库名按钮缩放');
{
  // 常用区间内：按钮屏幕大小恒定
  const base = 14; // 世界里的字号
  const screenSize = (z: number) => base * buttonScale(z) * z;
  check('区间内屏幕大小恒定', near(screenSize(1), 14) && near(screenSize(1.2), 14, 1e-9) && near(screenSize(0.7), 14, 1e-9),
    `${screenSize(1)} ${screenSize(1.2)} ${screenSize(0.7)}`);
  check('区间下限处仍恒定', near(screenSize(ZOOM_COMMON_MIN), 14, 1e-9), String(screenSize(ZOOM_COMMON_MIN)));
  check('区间上限处仍恒定', near(screenSize(ZOOM_COMMON_MAX), 14, 1e-9), String(screenSize(ZOOM_COMMON_MAX)));
  // 区间外：跟着画布走
  check('低于区间随画布变小', screenSize(ZOOM_MIN) < screenSize(ZOOM_COMMON_MIN), String(screenSize(ZOOM_MIN)));
  check('高于区间随画布变大', screenSize(ZOOM_MAX) > screenSize(ZOOM_COMMON_MAX), String(screenSize(ZOOM_MAX)));
  // 边界连续：不能跳一下
  const eps = 1e-6;
  check('下限边界连续', near(buttonScale(ZOOM_COMMON_MIN - eps), buttonScale(ZOOM_COMMON_MIN), 1e-3));
  check('上限边界连续', near(buttonScale(ZOOM_COMMON_MAX + eps), buttonScale(ZOOM_COMMON_MAX), 1e-3));
}

{
  const viewport = { left: 40, top: 72, width: 600, height: 440 };
  const point = { x: 900, y: 123 };
  const located = centerOn(point, 0.62, viewport);
  const screen = worldToScreen(located, point.x, point.y);
  check('locate centers in the usable viewport and keeps zoom', screen.x === 340 && screen.y === 292 && located.zoom === 0.62);
  const repo = { x: 0, y: 0, width: 200, height: 100 };
  check('focus fits inside the usable viewport', isRectVisible(fitRect(repo, viewport), repo, viewport));
  check('top obstruction is outside the usable viewport', !isRectVisible({ zoom: 1, x: 40, y: 0 }, repo, viewport));
}

console.log(`\n${passed} passed / ${failed} failed`);
if (failed > 0) throw new Error(`${failed} 条断言失败`);
