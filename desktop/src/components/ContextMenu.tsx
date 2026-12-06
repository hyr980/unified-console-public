import { useEffect, useState } from 'react';
import { ClipboardPaste, Copy, Scissors, TextSelect } from 'lucide-react';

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
  el.setSelectionRange(caret, caret);
}

export function CustomContextMenu({ onNotify }: { onNotify: (msg: string) => void }) {
  const [menu, setMenu] = useState<ContextMenuState | null>(null);

  useEffect(() => {
    const onContextMenu = (e: MouseEvent) => {
      e.preventDefault();
      const target = e.target as HTMLElement | null;

      if (target && (target.tagName === 'INPUT' || target.tagName === 'TEXTAREA')) {
        const inputEl = target as HTMLInputElement | HTMLTextAreaElement;
        const start = inputEl.selectionStart ?? 0;
        const end = inputEl.selectionEnd ?? 0;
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

  if (!menu) return null;

  async function handleCopy() {
    if (!menu) return;
    if (menu.selectedText) {
      await navigator.clipboard?.writeText(menu.selectedText);
      onNotify('已复制');
    }
    setMenu(null);
  }

  async function handleCut() {
    if (!menu?.targetEl || !menu.selectedText) return;
    const el = menu.targetEl;
    const start = el.selectionStart ?? 0;
    const end = el.selectionEnd ?? 0;
    await navigator.clipboard?.writeText(menu.selectedText);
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
      const start = el.selectionStart ?? el.value.length;
      const end = el.selectionEnd ?? el.value.length;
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
    borderRadius: 9,
    fontSize: 12.5,
    color: disabled ? 'var(--text-muted)' : 'var(--text-primary)',
    opacity: disabled ? 0.5 : 1,
    cursor: disabled ? 'default' : 'pointer',
  });

  return (
    <div
      className="glass-island-strong"
      onPointerDown={(e) => e.stopPropagation()}
      style={{
        position: 'fixed',
        top: menu.y,
        left: menu.x,
        width: menu.mode === 'editable' ? 142 : 118,
        padding: 5,
        borderRadius: 14,
        zIndex: 120,
        display: 'flex',
        flexDirection: 'column',
        gap: 2,
      }}
    >
      {menu.mode === 'editable' ? (
        <>
          <button
            style={itemStyle(!menu.selectedText)}
            disabled={!menu.selectedText}
            onClick={handleCut}
            onMouseEnter={(e) => !e.currentTarget.disabled && (e.currentTarget.style.background = 'var(--bg-hover)')}
            onMouseLeave={(e) => (e.currentTarget.style.background = 'transparent')}
          >
            <span style={{ display: 'inline-flex', alignItems: 'center', gap: 8 }}>
              <Scissors size={13} />
              剪切
            </span>
            <span className="mono" style={{ fontSize: 10, color: 'var(--text-muted)' }}>Ctrl+X</span>
          </button>

          <button
            style={itemStyle(!menu.selectedText)}
            disabled={!menu.selectedText}
            onClick={handleCopy}
            onMouseEnter={(e) => !e.currentTarget.disabled && (e.currentTarget.style.background = 'var(--bg-hover)')}
            onMouseLeave={(e) => (e.currentTarget.style.background = 'transparent')}
          >
            <span style={{ display: 'inline-flex', alignItems: 'center', gap: 8 }}>
              <Copy size={13} />
              复制
            </span>
            <span className="mono" style={{ fontSize: 10, color: 'var(--text-muted)' }}>Ctrl+C</span>
          </button>

          <button
            style={itemStyle(false)}
            onClick={handlePaste}
            onMouseEnter={(e) => (e.currentTarget.style.background = 'var(--bg-hover)')}
            onMouseLeave={(e) => (e.currentTarget.style.background = 'transparent')}
          >
            <span style={{ display: 'inline-flex', alignItems: 'center', gap: 8 }}>
              <ClipboardPaste size={13} />
              粘贴
            </span>
            <span className="mono" style={{ fontSize: 10, color: 'var(--text-muted)' }}>Ctrl+V</span>
          </button>

          <div className="hairline" style={{ margin: '2px 0' }} />

          <button
            style={itemStyle(false)}
            onClick={handleSelectAll}
            onMouseEnter={(e) => (e.currentTarget.style.background = 'var(--bg-hover)')}
            onMouseLeave={(e) => (e.currentTarget.style.background = 'transparent')}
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
          style={itemStyle(false)}
          onClick={handleCopy}
          onMouseEnter={(e) => (e.currentTarget.style.background = 'var(--bg-hover)')}
          onMouseLeave={(e) => (e.currentTarget.style.background = 'transparent')}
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
