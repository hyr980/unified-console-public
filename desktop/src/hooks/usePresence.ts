import { useCallback, useEffect, useRef, useState } from 'react';

/** 检查软件自己的「界面动效」总开关是否关闭。 */
export function isAnimationsOff(): boolean {
  return typeof document !== 'undefined' && document.documentElement.classList.contains('animations-off');
}

/**
 * 延迟卸载退场 Hook：当 `value` 从有值变为 null/undefined/false 时，
 * 保持最后一个有效值挂载 `durationMs` 并标记 `closing = true`，让 CSS 退场动效完整播完。
 * 若用户关闭了「界面动效」（`.animations-off`），立刻卸载不等待。
 */
export function usePresence<T>(
  value: T | null | undefined | false,
  durationMs = 175,
): { present: boolean; value: T | null; closing: boolean } {
  const isOpen = value !== null && value !== undefined && value !== false;
  const [rendered, setRendered] = useState<T | null>(isOpen ? (value as T) : null);
  const renderedRef = useRef<T | null>(rendered);
  renderedRef.current = rendered;
  const [closing, setClosing] = useState(false);
  const timerRef = useRef<number | null>(null);

  useEffect(() => {
    if (timerRef.current !== null) {
      window.clearTimeout(timerRef.current);
      timerRef.current = null;
    }

    if (isOpen) {
      renderedRef.current = value as T;
      setRendered(value as T);
      setClosing(false);
      return;
    }

    if (renderedRef.current === null) return;

    if (isAnimationsOff() || durationMs <= 0) {
      renderedRef.current = null;
      setClosing(false);
      setRendered(null);
      return;
    }

    setClosing(true);
    timerRef.current = window.setTimeout(() => {
      timerRef.current = null;
      renderedRef.current = null;
      setClosing(false);
      setRendered(null);
    }, durationMs);

    return () => {
      if (timerRef.current !== null) {
        window.clearTimeout(timerRef.current);
        timerRef.current = null;
      }
    };
  }, [isOpen, value, durationMs]);

  return {
    present: rendered !== null,
    value: rendered,
    closing,
  };
}

/**
 * 自控关闭退场 Hook：用于组件内部点击 X / 遮罩 / Esc 关闭自身时，
 * 先播 `data-closing="true"` 退场动效，再触发父级的 `onClose()`。
 */
export function useExitClose(onClose: () => void, durationMs = 175): {
  closing: boolean;
  requestClose: () => void;
} {
  const [closing, setClosing] = useState(false);
  const timerRef = useRef<number | null>(null);
  const onCloseRef = useRef(onClose);
  onCloseRef.current = onClose;

  useEffect(() => {
    return () => {
      if (timerRef.current !== null) {
        window.clearTimeout(timerRef.current);
      }
    };
  }, []);

  const requestClose = useCallback(() => {
    if (closing) return;
    if (isAnimationsOff() || durationMs <= 0) {
      onCloseRef.current();
      return;
    }
    setClosing(true);
    timerRef.current = window.setTimeout(() => {
      timerRef.current = null;
      onCloseRef.current();
    }, durationMs);
  }, [closing, durationMs]);

  return { closing, requestClose };
}
