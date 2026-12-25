/**
 * Runnable checks for `ContextRing` state & frozen-fallback logic.
 *
 * Run:
 *   node --experimental-strip-types desktop/src/components/contextRingState.check.ts
 */

import {
  DEFAULT_CONTEXT_STALE_MS,
  computeUsedRatio,
  resolveContextRingState,
} from './contextRingState.ts';

let passed = 0;
let failed = 0;

function check(name: string, cond: boolean, detail: unknown = '') {
  if (cond) {
    passed += 1;
    console.log(`  ok   ${name}`);
  } else {
    failed += 1;
    console.log(`  FAIL ${name}${detail === '' ? '' : ` -- ${String(detail)}`}`);
  }
}

const NOW = 1_800_000_000_000;

// 1) Remote members never show a ring
const remoteState = resolveContextRingState({
  memberKind: 'remote',
  sample: { used: 50, window: 100, timestampMs: NOW },
  nowMs: NOW,
});
check('remote member hides ring even with sample', remoteState.visible === false);

// 2) Used% clamping
check('computeUsedRatio clamps >1', computeUsedRatio({ used: 150, window: 100 }) === 1);
check('computeUsedRatio clamps <0', computeUsedRatio({ used: -10, window: 100 }) === 0);
check('computeUsedRatio rejects zero window', computeUsedRatio({ used: 10, window: 0 }) === null);

// 3) Local member normal -> failure freezes -> recovery unfreezes
const normal = resolveContextRingState({
  memberKind: 'local',
  sample: { used: 42, window: 100, timestampMs: NOW - 1_000 },
  nowMs: NOW,
});
check('local valid sample shows green 42%', normal.visible && !normal.frozen && normal.percent === 42);

const frozen = resolveContextRingState({
  memberKind: 'local',
  sample: null,
  readFailed: true,
  previous: normal,
  nowMs: NOW,
});
check(
  'read failure without sample freezes last known 42%',
  frozen.visible && frozen.frozen && frozen.freezeReason === 'read_failed' && frozen.percent === 42,
  JSON.stringify(frozen),
);

const recovered = resolveContextRingState({
  memberKind: 'local',
  sample: { used: 60, window: 100, timestampMs: NOW },
  readFailed: false,
  previous: frozen,
  nowMs: NOW + 500,
});
check('next valid sample unfreezes to 60%', recovered.visible && !recovered.frozen && recovered.percent === 60);

// 4) Persisted/cached sample after UC restart (no previous ref) renders frozen grey on failure/offline/stale
const coldStartFailed = resolveContextRingState({
  memberKind: 'local',
  sample: { used: 35, window: 100, timestampMs: NOW - 5_000 },
  readFailed: true,
  previous: null,
  nowMs: NOW,
});
check(
  'cold-start cached sample with readFailed renders frozen 35%',
  coldStartFailed.visible && coldStartFailed.frozen && coldStartFailed.freezeReason === 'read_failed' && coldStartFailed.percent === 35,
  JSON.stringify(coldStartFailed),
);

const offlineFrozen = resolveContextRingState({
  memberKind: 'local',
  sample: { used: 55, window: 100, timestampMs: NOW - 5_000 },
  memberOffline: true,
  previous: null,
  nowMs: NOW,
});
check(
  'offline local member renders persisted sample frozen grey',
  offlineFrozen.visible && offlineFrozen.frozen && offlineFrozen.freezeReason === 'offline' && offlineFrozen.percent === 55,
  JSON.stringify(offlineFrozen),
);

const staleFrozen = resolveContextRingState({
  memberKind: 'local',
  sample: { used: 70, window: 100, timestampMs: NOW - DEFAULT_CONTEXT_STALE_MS - 1_000 },
  memberOffline: false,
  readFailed: false,
  previous: null,
  nowMs: NOW,
});
check(
  'expired snapshot timestamp freezes ring grey even when request succeeds',
  staleFrozen.visible && staleFrozen.frozen && staleFrozen.freezeReason === 'stale' && staleFrozen.percent === 70,
  JSON.stringify(staleFrozen),
);

// 5) Never-sampled local member defaults to hidden unless placeholder opted in
const emptyDefault = resolveContextRingState({ memberKind: 'local', sample: null, nowMs: NOW });
check('never-sampled local defaults to hidden', emptyDefault.visible === false);

const emptyPlaceholder = resolveContextRingState({
  memberKind: 'local',
  sample: null,
  showPlaceholderWhenEmpty: true,
  nowMs: NOW,
});
check('placeholder opt-in renders frozen 0%', emptyPlaceholder.visible && emptyPlaceholder.frozen && emptyPlaceholder.percent === 0);

console.log(`\n${passed} passed, ${failed} failed`);
if (failed > 0) throw new Error(`${failed} check(s) failed`);
