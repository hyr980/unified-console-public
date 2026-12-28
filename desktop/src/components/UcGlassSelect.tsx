import { useState, useEffect, useRef, useLayoutEffect, useId, type ReactNode } from 'react';
import { createPortal } from 'react-dom';
import { ChevronDown, Check } from 'lucide-react';
import { usePresence } from '../hooks/usePresence';
import type { OfficeMember } from '../api/types';
export const glassOptions = (items: string[]) => items.map((value) => ({ value, label: value }));
export function MemberSelect({
  members,
  value,
  onChange,
  ariaLabel,
  placeholder = '未指定',
  omit,
  disabled,
}: {
  members: OfficeMember[];
  value: string;
  onChange: (id: string) => void;
  ariaLabel: string;
  placeholder?: string;
  omit?: string | null;
  disabled?: boolean;
}) {
  const options: SelectOption<string>[] = [{ value: '', label: placeholder }];
  if (value && !members.some((m) => m.id === value))
    options.push({ value, label: value + ' · 已失效', disabled: true });
  for (const m of members) {
    const duplicate = members.some((other) => other.id !== m.id && other.name === m.name);
    options.push({
      value: m.id,
      label: duplicate ? m.name + ' · ' + m.id : m.name,
      disabled: m.id === omit,
      icon: (
        <span className="sidebar-member-avatar" aria-hidden style={{ width: 21, height: 21, flexShrink: 0 }}>
          {m.avatarUrl ? <img src={m.avatarUrl} alt="" /> : m.short}
        </span>
      ),
    });
  }
  return (
    <UcGlassSelect
      value={value}
      options={options}
      onChange={onChange}
      ariaLabel={ariaLabel}
      disabled={disabled}
      minWidth={136}
    />
  );
}
interface SelectOption<T extends string | number> {
  value: T;
  label: string;
  disabled?: boolean;
  icon?: ReactNode;
}

export function UcGlassSelect<T extends string | number>({
  value,
  options,
  ariaLabel,
  mono = false,
  disabled = false,
  minWidth = 104,
  onChange,
}: {
  value: T;
  options: Array<SelectOption<T>>;
  ariaLabel: string;
  mono?: boolean;
  disabled?: boolean;
  minWidth?: number;
  onChange: (next: T) => void;
}) {
  const [open, setOpen] = useState(false);
  const wrapRef = useRef<HTMLDivElement | null>(null);
  const popup = useRef<HTMLDivElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  const id = useId();
  const menuPresence = usePresence(open, 140);
  const selected = options.find((o) => o.value === value) ?? options[0];

  useLayoutEffect(() => {
    if (!open || disabled) {
      if (disabled) setOpen(false);
      return;
    }
    const menu = popup.current,
      button = trigger.current;
    if (!menu || !button) return;
    const update = () => {
      const r = button.getBoundingClientRect();
      const below = innerHeight - r.bottom - 12,
        above = r.top - 12;
      const up = below < Math.min(menu.scrollHeight + 2, 280) && above > below;
      const width = Math.min(innerWidth - 16, Math.max(r.width, 160));
      Object.assign(menu.style, {
        width: width + 'px',
        left: Math.max(8, Math.min(innerWidth - width - 8, r.left)) + 'px',
        maxHeight: Math.max(0, Math.min(280, up ? above : below)) + 'px',
        top: up ? 'auto' : r.bottom + 6 + 'px',
        bottom: up ? innerHeight - r.top + 6 + 'px' : 'auto',
        transformOrigin: up ? 'bottom' : 'top',
      });
    };
    update();
    const selectedRow = menu.querySelector<HTMLElement>('[aria-selected=true]');
    if (selectedRow)
      menu.scrollTop = Math.max(0, selectedRow.offsetTop - (menu.clientHeight - selectedRow.offsetHeight) / 2);

    const close = (e: Event) => {
      if (!menu.contains(e.target as Node)) setOpen(false);
    };
    const ro = new ResizeObserver(update);
    ro.observe(button);
    window.addEventListener('resize', update);
    document.addEventListener('scroll', close, true);
    return () => {
      ro.disconnect();
      window.removeEventListener('resize', update);
      document.removeEventListener('scroll', close, true);
    };
  }, [open, disabled, menuPresence.present]);
  const search = useRef({ time: 0, query: '' });
  function move(e: React.KeyboardEvent) {
    if (
      open &&
      e.key.length === 1 &&
      e.key.trim() &&
      !e.ctrlKey &&
      !e.altKey &&
      !e.metaKey &&
      !e.nativeEvent.isComposing
    ) {
      const now = Date.now();
      const q = (now - search.current.time < 650 ? search.current.query : '') + e.key.toLowerCase();
      search.current = { time: now, query: q };
      const found = Array.from(popup.current?.querySelectorAll<HTMLButtonElement>('button:enabled') ?? []).find(
        (el) => el.title.toLowerCase().startsWith(q),
      );
      if (found) {
        e.preventDefault();
        found.focus();
      }
      return;
    }
    if (e.key === 'Tab') {
      setOpen(false);
      return;
    }
    if (!['ArrowDown', 'ArrowUp', 'Home', 'End'].includes(e.key)) return;
    e.preventDefault();
    if (!open) {
      setOpen(true);
      return;
    }
    const list = Array.from(popup.current?.querySelectorAll<HTMLButtonElement>('button:enabled') ?? []);
    if (!list.length) return;
    let i = list.findIndex((x) => x === document.activeElement);
    if (i < 0) i = list.findIndex((x) => x.getAttribute('aria-selected') === 'true');
    list[
      e.key === 'Home'
        ? 0
        : e.key === 'End'
          ? list.length - 1
          : (i + (e.key === 'ArrowDown' ? 1 : -1) + list.length) % list.length
    ].focus();
  }
  useEffect(() => {
    if (!open) return;
    const onDown = (e: MouseEvent) => {
      if (
        wrapRef.current &&
        !wrapRef.current.contains(e.target as Node) &&
        !popup.current?.contains(e.target as Node)
      ) {
        setOpen(false);
      }
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        e.stopPropagation();
        trigger.current?.focus();
        setOpen(false);
      }
    };
    window.addEventListener('mousedown', onDown);
    window.addEventListener('keydown', onKey);
    return () => {
      window.removeEventListener('mousedown', onDown);
      window.removeEventListener('keydown', onKey);
    };
  }, [open]);

  return (
    <div ref={wrapRef} style={{ position: 'relative', minWidth, maxWidth: '100%' }}>
      <button
        type="button"
        aria-label={ariaLabel}
        aria-haspopup="listbox"
        aria-controls={open ? id : undefined}
        ref={trigger}
        disabled={disabled}
        onKeyDown={move}
        aria-expanded={open}
        className={mono ? 'mono' : undefined}
        onClick={() => setOpen((v) => !v)}
        style={{
          width: '100%',
          height: 32,
          padding: '0 10px',
          borderRadius: 'var(--radius-control)',
          background: 'var(--surface-input)',
          border: open ? '1px solid var(--border-strong)' : '1px solid var(--border-glass)',
          color: 'var(--text-primary)',
          fontSize: 12,
          display: 'flex',
          alignItems: 'center',
          justifyContent: 'space-between',
          gap: 8,
          cursor: 'pointer',
          transition: 'border-color 0.16s var(--ease-smooth)',
        }}
      >
        {selected?.icon}
        <span
          style={{
            flex: 1,
            textAlign: 'left',
            overflow: 'hidden',
            textOverflow: 'ellipsis',
            whiteSpace: 'nowrap',
          }}
        >
          {selected?.label ?? String(value)}
        </span>
        <ChevronDown
          size={13}
          style={{
            flexShrink: 0,
            color: 'var(--text-muted)',
            transform: open ? 'rotate(180deg)' : 'rotate(0deg)',
            transition: 'transform 0.16s var(--ease-smooth)',
          }}
        />
      </button>

      {menuPresence.present &&
        createPortal(
          <div
            className="glass-island-strong uc-menu-pop"
            data-closing={menuPresence.closing || undefined}
            role="listbox"
            ref={popup}
            id={id}
            onKeyDown={move}
            aria-label={ariaLabel}
            style={{
              position: 'fixed',
              overflowY: 'auto',
              overscrollBehavior: 'contain',
              pointerEvents: open ? 'auto' : 'none',
              padding: 4,
              borderRadius: 'var(--radius-control)',
              zIndex: 'var(--z-modal-nested)',
              display: 'flex',
              flexDirection: 'column',
              gap: 2,
              boxShadow: 'var(--modal-shadow)',
            }}
          >
            {options.map((opt) => {
              const active = opt.value === value;
              return (
                <button
                  key={String(opt.value)}
                  type="button"
                  role="option"
                  tabIndex={-1}
                  disabled={!open || disabled || opt.disabled}
                  onPointerEnter={(e) => {
                    if (!opt.disabled && !active) e.currentTarget.style.background = 'var(--bg-hover)';
                  }}
                  onPointerLeave={(e) => {
                    if (!active) e.currentTarget.style.background = 'transparent';
                  }}
                  title={opt.label}
                  aria-selected={active}
                  className={mono ? 'mono' : undefined}
                  onClick={() => {
                    trigger.current?.focus();
                    onChange(opt.value);
                    setOpen(false);
                  }}
                  style={{
                    flexShrink: 0,
                    opacity: opt.disabled ? 0.45 : 1,
                    width: '100%',
                    padding: '6px 8px',
                    border: 'none',
                    borderRadius: 'calc(var(--radius-control) - 3px)',
                    background: active ? 'var(--surface-selected, rgba(255,255,255,0.09))' : 'transparent',
                    color: active ? 'var(--text-primary)' : 'var(--text-secondary)',
                    fontWeight: active ? 600 : 400,
                    fontSize: 12,
                    display: 'flex',
                    alignItems: 'center',
                    justifyContent: 'space-between',
                    gap: 6,
                    cursor: opt.disabled ? 'not-allowed' : 'pointer',
                    textAlign: 'left',
                    transition: 'background 0.14s var(--ease-smooth), color 0.14s var(--ease-smooth)',
                  }}
                >
                  {opt.icon}
                  <span style={{ flex: 1, overflow: 'hidden', whiteSpace: 'nowrap', textOverflow: 'ellipsis' }}>
                    {opt.label}
                  </span>
                  {active && <Check size={12} style={{ flexShrink: 0, color: 'var(--accent-green)' }} />}
                </button>
              );
            })}
          </div>,
          document.body,
        )}
    </div>
  );
}
