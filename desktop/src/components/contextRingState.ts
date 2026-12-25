/**
 * Pure state machine for `ContextRing` used-ratio display and frozen fallback.
 *
 * Rules from `docs/design/用量总览与上下文显示设计说明.md` §3:
 * - Drawn as used% = clamp(used / window, 0, 1).
 * - Only local members show a ring; remote members return `visible: false`.
 * - On read failure, offline host, or stale snapshot: keep the last known ratio
 *   & percentage and set `frozen: true` (rendered grey) — including after an app
 *   restart when a cached/persisted sample is present without in-memory `previous`.
 * - On next fresh successful read while online, unfreeze back to green.
 */

import type { MemberKind } from '../utils/memberClassification.ts';

/** Default staleness window for a context snapshot (30 minutes). */
export const DEFAULT_CONTEXT_STALE_MS = 30 * 60 * 1000;

export type ContextFreezeReason = 'read_failed' | 'offline' | 'stale' | null;

export interface ContextRingSample {
  /** Used tokens in current window. */
  used?: number | null;
  /** Window capacity in tokens. */
  window?: number | null;
  /** Precomputed ratio in [0, 1]; used if `used`/`window` are omitted. */
  ratio?: number | null;
  /** Unix ms timestamp of the snapshot. */
  timestampMs?: number | null;
}

export interface ContextRingState {
  visible: boolean;
  frozen: boolean;
  freezeReason: ContextFreezeReason;
  /** Clamped used ratio in [0, 1]. */
  ratio: number;
  /** Integer percentage 0..100 for display next to ring. */
  percent: number;
  timestampMs: number | null;
}

export function computeUsedRatio(sample: ContextRingSample | null | undefined): number | null {
  if (!sample) return null;
  if (
    typeof sample.used === 'number' &&
    Number.isFinite(sample.used) &&
    typeof sample.window === 'number' &&
    Number.isFinite(sample.window) &&
    sample.window > 0
  ) {
    return Math.min(1, Math.max(0, sample.used / sample.window));
  }
  if (typeof sample.ratio === 'number' && Number.isFinite(sample.ratio)) {
    return Math.min(1, Math.max(0, sample.ratio));
  }
  return null;
}

function isSampleStale(
  sample: ContextRingSample | null | undefined,
  nowMs: number,
  staleAfterMs: number,
): boolean {
  if (!sample) return false;
  if (!Number.isFinite(staleAfterMs) || staleAfterMs <= 0) return false;
  const ts = sample.timestampMs;
  if (typeof ts !== 'number' || !Number.isFinite(ts) || ts <= 0) return false;
  return nowMs - ts > staleAfterMs;
}

/**
 * Derive next ring display state from member kind, latest sample, error/offline/stale
 * signals, and previous known ratio.
 */
export function resolveContextRingState(params: {
  memberKind: MemberKind;
  sample?: ContextRingSample | null;
  readFailed?: boolean;
  memberOffline?: boolean;
  nowMs?: number;
  staleAfterMs?: number;
  previous?: ContextRingState | null;
  showPlaceholderWhenEmpty?: boolean;
}): ContextRingState {
  if (params.memberKind === 'remote') {
    return {
      visible: false,
      frozen: false,
      freezeReason: null,
      ratio: 0,
      percent: 0,
      timestampMs: null,
    };
  }

  const nowMs = typeof params.nowMs === 'number' && Number.isFinite(params.nowMs) ? params.nowMs : Date.now();
  const staleAfterMs =
    params.staleAfterMs === undefined ? DEFAULT_CONTEXT_STALE_MS : params.staleAfterMs;
  const sampleRatio = computeUsedRatio(params.sample);
  const expired = isSampleStale(params.sample, nowMs, staleAfterMs);

  const freezeReason: ContextFreezeReason = params.readFailed
    ? 'read_failed'
    : params.memberOffline
      ? 'offline'
      : expired
        ? 'stale'
        : null;

  if (sampleRatio !== null) {
    return {
      visible: true,
      frozen: freezeReason !== null,
      freezeReason,
      ratio: sampleRatio,
      percent: Math.round(sampleRatio * 100),
      timestampMs: params.sample?.timestampMs ?? null,
    };
  }

  if (params.previous && params.previous.visible) {
    return {
      ...params.previous,
      frozen: true,
      freezeReason: freezeReason ?? 'read_failed',
    };
  }

  if (params.showPlaceholderWhenEmpty) {
    return {
      visible: true,
      frozen: true,
      freezeReason: freezeReason ?? 'read_failed',
      ratio: 0,
      percent: 0,
      timestampMs: null,
    };
  }

  return {
    visible: false,
    frozen: false,
    freezeReason: null,
    ratio: 0,
    percent: 0,
    timestampMs: null,
  };
}
