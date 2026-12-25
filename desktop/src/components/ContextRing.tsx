import { useEffect, useRef } from 'react';
import type { MemberKind } from '../utils/memberClassification';
import {
  resolveContextRingState,
  type ContextRingSample,
  type ContextRingState,
} from './contextRingState';
import './contextRing.css';

const RING_RADIUS = 13;
const RING_CIRCUMFERENCE = 2 * Math.PI * RING_RADIUS;

export interface ContextRingProps {
  /** Member classification (`local` renders ring, `remote` renders nothing). */
  memberKind: MemberKind;
  /** Bound session key; resets in-memory frozen history when the member rebinds to a different session (M19). */
  sessionKey?: string | null;
  /** Latest context-window snapshot from the member's office-bound session. */
  sample?: ContextRingSample | null;
  /** True when the latest refresh failed or disconnected; keeps last ring frozen grey. */
  readFailed?: boolean;
  /** True when the local member's host is currently offline; freezes last snapshot grey. */
  memberOffline?: boolean;
  /** Optional override for snapshot staleness threshold in ms (default 30 min). */
  staleAfterMs?: number;
  /** Optional opt-in to show a grey 0% ring before the first sample arrives. */
  showPlaceholderWhenEmpty?: boolean;
  className?: string;
}

/**
 * 16x16 context-window usage ring + percentage for local members.
 *
 * - Draws **used%** clockwise from 12 o'clock (`rotate(-90 16 16)`).
 * - Colors: `#63984f` (light) / `#4e7c3d` (dark).
 * - Read failure / offline / stale snapshot: freezes the last known ring and percentage in grey.
 * - Remote members: returns `null` (no ring).
 */
export function ContextRing({
  memberKind,
  sessionKey,
  sample,
  readFailed = false,
  memberOffline = false,
  staleAfterMs,
  showPlaceholderWhenEmpty = false,
  className,
}: ContextRingProps) {
  const prevStateRef = useRef<{ key: string; state: ContextRingState } | null>(null);
  const normKey = (sessionKey ?? '').trim();
  const prevForSession =
    prevStateRef.current && prevStateRef.current.key === normKey
      ? prevStateRef.current.state
      : null;

  const state = resolveContextRingState({
    memberKind,
    sample,
    readFailed,
    memberOffline,
    staleAfterMs,
    previous: prevForSession,
    showPlaceholderWhenEmpty,
  });

  useEffect(() => {
    if (memberKind === 'remote') {
      prevStateRef.current = null;
    } else if (state.visible) {
      prevStateRef.current = { key: normKey, state };
    } else if (prevStateRef.current && prevStateRef.current.key !== normKey) {
      prevStateRef.current = null;
    }
  }, [memberKind, normKey, state.visible, state.frozen, state.freezeReason, state.ratio, state.percent, state.timestampMs]);

  if (!state.visible) {
    return null;
  }

  const dashOffset = RING_CIRCUMFERENCE * (1 - state.ratio);
  const label = !state.frozen
    ? `上下文已用 ${state.percent}%`
    : state.freezeReason === 'offline'
      ? `上下文已用 ${state.percent}%（成员离线，已冻结）`
      : state.freezeReason === 'stale'
        ? `上下文已用 ${state.percent}%（快照已过期，已冻结）`
        : `上下文已用 ${state.percent}%（读取中断，已冻结）`;

  return (
    <span
      className={className ? `ctx-ring-wrap ${className}` : 'ctx-ring-wrap'}
      data-frozen={state.frozen ? 'true' : 'false'}
      role="img"
      aria-label={label}
      title={label}
    >
      <svg
        className="ctx-ring-svg"
        viewBox="0 0 32 32"
        width={16}
        height={16}
        aria-hidden="true"
      >
        <circle
          className="ctx-ring-track"
          cx="16"
          cy="16"
          r={RING_RADIUS}
          fill="none"
          strokeWidth={3}
        />
        <circle
          className="ctx-ring-progress"
          cx="16"
          cy="16"
          r={RING_RADIUS}
          fill="none"
          strokeWidth={4}
          strokeLinecap="butt"
          strokeDasharray={RING_CIRCUMFERENCE}
          strokeDashoffset={dashOffset}
          transform="rotate(-90 16 16)"
        />
      </svg>
      <span className="ctx-ring-pct">{state.percent}%</span>
    </span>
  );
}
