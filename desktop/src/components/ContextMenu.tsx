import { useEffect, useRef, useState } from 'react';
import { ClipboardPaste, Copy, Scissors, TextSelect } from 'lucide-react';
import { copyText } from '../utils/clipboard';
import { usePresence } from '../hooks/usePresence';

interface ContextMenuState {
  x: number;
  y: number;
  mode: 'editable' | 'selection';
  targetEl: HTMLInputElement | HTMLTextAreaElement | null;
  selectedText: string;
}

function setNativeInputValue(el: HTMLInputElement | HTMLTextAreaElement, value: string, caret: number) {
  const proto = el instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
  const setter = Object.getOwnPropertyDescriptor(proto, 'value')?.set;
  setter?.call(el, value);
  el.dispatchEvent(new Event('input', { bubbles: true }));
  el.focus();
  // ⚠️ 2026-12-09：number/email 等类型不支持 setSelectionRange，调用会抛
  // InvalidStateError。这里吞掉——值已经写进去了，只是光标位置设不了。
  try {
    el.setSelectionRange(caret, caret);
  } catch {
    /* 不支持选区的输入类型：忽略 */
  }
}

/** 该输入框是否支持「选区」概念（text/search/textarea 支持，number/email 等不支持） */
function supportsSelection(el: HTMLInputElement | HTMLTextAreaElement): boolean {
  if (el instanceof HTMLTextAreaElement) return true;
  const type = (el.type || 'text').toLowerCase();
  return ['text', 'search', 'url', 'tel', 'password'].includes(type);
}

/** 安全读取选区：number 等类型读 selectionStart 会抛 InvalidStateError */
function readSelection(el: HTMLInputElement | HTMLTextAreaElement): { start: number; end: number } {
  if (!supportsSelection(el)) return { start: el.value.length, end: el.value.length };
  try {
    return { start: el.selectionStart ?? 0, end: el.selectionEnd ?? 0 };
  } catch {
    return { start: el.value.length, end: el.value.length };
  }
}

export function CustomContextMenu({ onNotify }: { onNotify: (msg: string) => void }) {
  const [menu, setMenu] = useState<ContextMenuState | null>(null);
  const menuRef = useRef<HTMLDivElement | null>(null);

  // ⚠️ 2026-12-09 修：菜单打开后把焦点移进第一个可用项，
  // 并支持 Esc 关闭与方向键循环导航。
  useEffect(() => {
    if (!menu) return;
    const el = menuRef.current;
    const getItems = () =>
      Array.from(el?.querySelectorAll<HTMLButtonElement>('button[role="menuitem"]:not(:disabled)') ?? []);
    const first = getItems()[0];
    first?.focus();
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        e.preventDefault();
        setMenu(null);
        return;
      }
      if (e.key === 'ArrowDown' || e.key === 'ArrowUp' || e.key === 'Home' || e.key === 'End') {
        const items = getItems();
        if (items.length === 0) return;
        e.preventDefault();
        const curIdx = items.indexOf(document.activeElement as HTMLButtonElement);
        let nextIdx = 0;
        if (e.key === 'ArrowDown') nextIdx = curIdx < 0 ? 0 : (curIdx + 1) % items.length;
        else if (e.key === 'ArrowUp') nextIdx = curIdx <= 0 ? items.length - 1 : curIdx - 1;
        else if (e.key === 'End') nextIdx = items.length - 1;
        items[nextIdx]?.focus();
      }
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [menu]);

  useEffect(() => {
    const onContextMenu = (e: MouseEvent) => {
      e.preventDefault();
      const target = e.target as HTMLElement | null;

      if (target && (target.tagName === 'INPUT' || target.tagName === 'TEXTAREA')) {
        const inputEl = target as HTMLInputElement | HTMLTextAreaElement;
        // ⚠️ 2026-12-09 修：原先直接读 inputEl.selectionStart —— 在 type=number 的输入框上
        // （设置页的「MCP 保活分钟数」就是）会抛 InvalidStateError，而且这里没被 try 包住，
        // 异常直接冒到 contextmenu 事件外 ⇒ 右键菜单整个出不来。
        const { start, end } = readSelection(inputEl);
        const selectedText = inputEl.value.slice(start, end);
        setMenu({
          x: Math.min(e.clientX, window.innerWidth - 156),
          y: Math.min(e.clientY, window.innerHeight - 168),
          mode: 'editable',
          targetEl: inputEl,
          selectedText,
        });
        return;
      }

      const sel = window.getSelection()?.toString() ?? '';
      if (sel.trim().length > 0) {
        setMenu({
          x: Math.min(e.clientX, window.innerWidth - 136),
          y: Math.min(e.clientY, window.innerHeight - 64),
          mode: 'selection',
          targetEl: null,
          selectedText: sel,
        });
        return;
      }

      setMenu(null);
    };

    const close = () => setMenu(null);
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') setMenu(null);
    };

    window.addEventListener('contextmenu', onContextMenu);
    window.addEventListener('pointerdown', close);
    window.addEventListener('keydown', onKey);
    return () => {
      window.removeEventListener('contextmenu', onContextMenu);
      window.removeEventListener('pointerdown', close);
      window.removeEventListener('keydown', onKey);
    };
  }, []);

  const menuPresence = usePresence(menu, 140);
  if (!menuPresence.present || !menuPresence.value) return null;
  const activeMenu = menuPresence.value;

  async function handleCopy() {
    if (!menu) return;
    if (menu.selectedText) {
      // ⚠️ 2026-12-09 修：原先没判剪贴板可用性也没 catch，navigator.clipboard 不存在时
      // `?.` 返回 undefined 仍然弹「已复制」—— 骗人。
      // 现在走统一入口 copyText：现代 API 失败会降级到 execCommand，两级都失败才报错。
      try {
        await copyText(menu.selectedText);
        onNotify('已复制');
      } catch (err) {
        onNotify(`复制失败：${err instanceof Error ? err.message : '剪贴板不可用'}`);
      }
    }
    setMenu(null);
  }

  async function handleCut() {
    if (!menu?.targetEl || !menu.selectedText) return;
    const el = menu.targetEl;
    const { start, end } = readSelection(el);
    try {
      await copyText(menu.selectedText);
    } catch (err) {
      onNotify(`剪切失败：${err instanceof Error ? err.message : '剪贴板不可用'}`);
      setMenu(null);
      return;
    }
    const nextVal = el.value.slice(0, start) + el.value.slice(end);
    setNativeInputValue(el, nextVal, start);
    onNotify('已剪切');
    setMenu(null);
  }

  async function handlePaste() {
    if (!menu?.targetEl) return;
    const el = menu.targetEl;
    try {
      const clip = await navigator.clipboard.readText();
      const { start, end } = readSelection(el);
      const nextVal = el.value.slice(0, start) + clip + el.value.slice(end);
      setNativeInputValue(el, nextVal, start + clip.length);
    } catch {
      onNotify('剪贴板读取受限');
    }
    setMenu(null);
  }

  function handleSelectAll() {
    if (!menu?.targetEl) return;
    menu.targetEl.focus();
    menu.targetEl.select();
    setMenu(null);
  }

  const itemStyle = (disabled = false): React.CSSProperties => ({
    display: 'flex',
    alignItems: 'center',
    justifyContent: 'space-between',
    width: '100%',
    padding: '7px 10px',
    borderRadius: 'var(--radius-sm)',
    fontSize: 12.5,
    color: disabled ? 'var(--text-muted)' : 'var(--text-primary)',
    opacity: disabled ? 0.5 : 1,
    cursor: disabled ? 'default' : 'pointer',
  });

  return (
    <div
      className="glass-island-strong uc-menu-pop"
      data-closing={menuPresence.closing || undefined}
      // ⚠️ 2026-12-09 修：补菜单语义 + 打开时焦点进菜单。
      // 原先整个菜单没有 role，读屏不知道这是菜单；打开后焦点也留在原处，
      // 键盘用户得先 Tab 走一遍才能操作。
      role="menu"
      aria-label="右键菜单"
      ref={menuRef}
      onPointerDown={(e) => e.stopPropagation()}
      style={{
        position: 'fixed',
        top: activeMenu.y,
        left: activeMenu.x,
        width: activeMenu.mode === 'editable' ? 142 : 118,
        padding: 5,
        borderRadius: 'var(--radius-control)',
        zIndex: 'var(--z-menu)',
        display: 'flex',
        flexDirection: 'column',
        gap: 2,
      }}
    >
      {activeMenu.mode === 'editable' ? (
        <>
          <button
            type="button"
            role="menuitem"
            className="uc-menu-item"
            style={itemStyle(!activeMenu.selectedText)}
            disabled={!activeMenu.selectedText}
            onClick={handleCut}
          >
            <span style={{ display: 'inline-flex', alignItems: 'center', gap: 8 }}>
              <Scissors size={13} />
              剪切
            </span>
            <span className="mono" style={{ fontSize: 10, color: 'var(--text-muted)' }}>Ctrl+X</span>
          </button>

          <button
            type="button"
            role="menuitem"
            className="uc-menu-item"
            style={itemStyle(!activeMenu.selectedText)}
            disabled={!activeMenu.selectedText}
            onClick={handleCopy}
          >
            <span style={{ display: 'inline-flex', alignItems: 'center', gap: 8 }}>
              <Copy size={13} />
              复制
            </span>
            <span className="mono" style={{ fontSize: 10, color: 'var(--text-muted)' }}>Ctrl+C</span>
          </button>

          <button
            type="button"
            role="menuitem"
            className="uc-menu-item"
            style={itemStyle(false)}
            onClick={handlePaste}
          >
            <span style={{ display: 'inline-flex', alignItems: 'center', gap: 8 }}>
              <ClipboardPaste size={13} />
              粘贴
            </span>
            <span className="mono" style={{ fontSize: 10, color: 'var(--text-muted)' }}>Ctrl+V</span>
          </button>

          <div className="hairline" style={{ margin: '2px 0' }} />

          <button
            type="button"
            role="menuitem"
            className="uc-menu-item"
            style={itemStyle(false)}
            onClick={handleSelectAll}
          >
            <span style={{ display: 'inline-flex', alignItems: 'center', gap: 8 }}>
              <TextSelect size={13} />
              全选
            </span>
            <span className="mono" style={{ fontSize: 10, color: 'var(--text-muted)' }}>Ctrl+A</span>
          </button>
        </>
      ) : (
        <button
          type="button"
          role="menuitem"
          className="uc-menu-item"
          style={itemStyle(false)}
          onClick={handleCopy}
        >
          <span style={{ display: 'inline-flex', alignItems: 'center', gap: 8 }}>
            <Copy size={13} />
            复制
          </span>
        </button>
      )}
    </div>
  );
}
