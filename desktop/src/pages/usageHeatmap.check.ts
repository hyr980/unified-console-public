/**
 * Runnable checks for daily heatmap matrix transform (`usageHeatmap.ts`).
 *
 * Run:
 *   node --experimental-strip-types desktop/src/pages/usageHeatmap.check.ts
 */

import {
  bucketTokenLevel,
  buildDailyHeatmapMatrix,
  formatTotalTokens,
} from './usageHeatmap.ts';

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

check('bucketTokenLevel returns 0 for zero/negative', bucketTokenLevel(0, 100) === 0 && bucketTokenLevel(-5, 100) === 0);
check('bucketTokenLevel maps quartiles 1..4', bucketTokenLevel(20, 100) === 1 && bucketTokenLevel(40, 100) === 2 && bucketTokenLevel(70, 100) === 3 && bucketTokenLevel(95, 100) === 4);

const matrix = buildDailyHeatmapMatrix(
  [
    { date: '2026-12-25', tokens: 400 },
    { date: '2026-12-24', tokens: 100 },
    { date: '2026-12-25', tokens: 100 }, // merged => 500
    { date: 'bad-date', tokens: 999 },
  ],
  { weeks: 4, endDateIso: '2026-12-25' },
);

check('matrix has exact requested week columns of 7 rows', matrix.weeks.length === 4 && matrix.weeks.every((w) => w.length === 7));

const flat = matrix.weeks.flat();
const cell25 = flat.find((c) => c.date === '2026-12-25');
const cell24 = flat.find((c) => c.date === '2026-12-24');
const cell26 = flat.find((c) => c.date === '2026-12-26');

check('duplicate date entries are merged cleanly', cell25?.tokens === 500 && cell25?.level === 4, JSON.stringify(cell25));
check('lower day gets lower bucket level', cell24?.tokens === 100 && cell24?.level === 1, JSON.stringify(cell24));
check('dates after endDateIso are marked pad', cell26?.isPad === true && cell26?.tokens === 0, JSON.stringify(cell26));

check('formatTotalTokens adds grouping separators', formatTotalTokens(50012907124) === '50,012,907,124');
check('formatTotalTokens handles negative gracefully', formatTotalTokens(-1) === '0');

console.log(`\n${passed} passed, ${failed} failed`);
if (failed > 0) throw new Error(`${failed} check(s) failed`);
