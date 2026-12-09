/**
 * 复制到剪贴板的统一入口。
 *
 * ⚠️ 2026-12-09：跨机器一致性考虑。
 * `navigator.clipboard.writeText` 在几种情况下会失败：
 *   - 文档未聚焦（NotAllowedError）—— 无头环境、或用户点了别处
 *   - 非安全上下文（http:// 部署、某些内嵌 WebView）
 *   - 权限被拒（企业策略、浏览器设置）
 * 今天我把这些失败改成如实报错（不再谎报「已复制」），但只报错意味着
 * 用户在那些环境下彻底复制不了 —— 别人电脑可能就撞上。
 *
 * 所以这里做两级降级：
 *   1. 先试 navigator.clipboard.writeText（现代 API）
 *   2. 失败则用老式的 document.execCommand('copy') + 临时 textarea
 *      （覆盖面广，但要求有选中区和焦点）
 * 两级都失败才抛错，让调用方如实告知用户。
 */
export async function copyText(text: string): Promise<void> {
  // 第一级：现代 API
  if (navigator.clipboard?.writeText) {
    try {
      await navigator.clipboard.writeText(text);
      return;
    } catch {
      // 落到第二级
    }
  }

  // 第二级：execCommand 降级
  if (fallbackCopy(text)) return;

  throw new Error('当前环境不支持剪贴板');
}

/** 老式复制：用临时 textarea + execCommand('copy')。成功返回 true。 */
function fallbackCopy(text: string): boolean {
  try {
    const ta = document.createElement('textarea');
    ta.value = text;
    // 放在视口外但仍可选中；不能 display:none（那样选不中）
    ta.style.position = 'fixed';
    ta.style.top = '-9999px';
    ta.style.left = '-9999px';
    ta.setAttribute('readonly', '');
    ta.setAttribute('aria-hidden', 'true');
    document.body.appendChild(ta);
    const prevFocus = document.activeElement as HTMLElement | null;
    ta.focus();
    ta.select();
    const ok = document.execCommand?.('copy') ?? false;
    document.body.removeChild(ta);
    // 焦点还回去，别把用户正在输入的地方弄丢
    if (prevFocus && typeof prevFocus.focus === 'function') prevFocus.focus();
    return ok;
  } catch {
    return false;
  }
}
