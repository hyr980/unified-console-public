/**
 * Pure daily heatmap matrix builder for `UsagePage`.
 *
 * Strictly scoped to the slim contract in `docs/design/用量总览与上下文显示设计说明.md` §4:
 *   { agentId, totalTokens, perDay: [{ date: "YYYY-MM-DD", tokens }] }
 *
 * No quotas, cost, peak, streaks, or longest-task metrics.
 */

export interface UsageDayEntry {
  /** Local date (`Asia/Shanghai`) in `YYYY-MM-DD` format. */
  date: string;
  tokens: number;
}

export interface AgentUsageSummary {
  agentId: string;
  totalTokens: number;
  perDay: UsageDayEntry[];
  updatedAtMs?: number;
}

export interface HeatmapCell {
  date: string;
  tokens: number;
  /** Intensity bucket `0..4` relative to this member's daily distribution. */
  level: 0 | 1 | 2 | 3 | 4;
  /** True when the cell is padding outside the requested range. */
  isPad: boolean;
}

export interface HeatmapMatrix {
  /** Column-major week columns (each column has 7 rows: Mon..Sun). */
  weeks: HeatmapCell[][];
  startDate: string;
  endDate: string;
}

const MS_PER_DAY = 86_400_000;

function parseIsoDateUtc(iso: string): Date | null {
  const m = /^(\d{4})-(\d{2})-(\d{2})$/.exec(iso.trim());
  if (!m) return null;
  const y = Number(m[1]);
  const mo = Number(m[2]) - 1;
  const d = Number(m[3]);
  const dt = new Date(Date.UTC(y, mo, d));
  if (Number.isNaN(dt.getTime())) return null;
  return dt;
}

function formatIsoDateUtc(dt: Date): string {
  const y = dt.getUTCFullYear();
  const m = String(dt.getUTCMonth() + 1).padStart(2, '0');
  const d = String(dt.getUTCDate()).padStart(2, '0');
  return `${y}-${m}-${d}`;
}

/** Return local-timezone `YYYY-MM-DD`, aligned with `shared/usage-client.mjs#toLocalIsoDate` (M20). */
export function todayIsoLocal(nowMs: number = Date.now()): string {
  const d = new Date(nowMs);
  if (Number.isNaN(d.getTime())) return formatIsoDateUtc(new Date());
  const y = d.getFullYear();
  const m = String(d.getMonth() + 1).padStart(2, '0');
  const day = String(d.getDate()).padStart(2, '0');
  return `${y}-${m}-${day}`;
}

/** Backwards-compatible alias for `todayIsoLocal`. */
export function todayIsoShanghai(nowMs: number = Date.now()): string {
  return todayIsoLocal(nowMs);
}

/** Map a day's token count into level 0..4 using quartile-style thresholds over positive days. */
export function bucketTokenLevel(tokens: number, maxPositive: number): 0 | 1 | 2 | 3 | 4 {
  if (!Number.isFinite(tokens) || tokens <= 0 || maxPositive <= 0) return 0;
  const ratio = tokens / maxPositive;
  if (ratio <= 0.25) return 1;
  if (ratio <= 0.5) return 2;
  if (ratio <= 0.75) return 3;
  return 4;
}

/**
 * Build a week-column (7 rows, Mon=0..Sun=6) heatmap matrix ending on `endDateIso`.
 * Default span: 52 weeks (364 days) ending on the current week's Sunday (or `endDateIso`).
 */
export function buildDailyHeatmapMatrix(
  perDay: readonly UsageDayEntry[] | null | undefined,
  options?: {
    weeks?: number;
    endDateIso?: string;
  },
): HeatmapMatrix {
  const weekCount = Math.max(1, Math.min(53, Math.floor(options?.weeks ?? 52)));
  const endIso = options?.endDateIso ?? todayIsoShanghai();
  const endDt = parseIsoDateUtc(endIso) ?? parseIsoDateUtc(todayIsoShanghai())!;

  const dayTokens = new Map<string, number>();
  let maxPositive = 0;

  if (Array.isArray(perDay)) {
    for (const item of perDay) {
      const date = typeof item?.date === 'string' ? item.date.trim() : '';
      if (!parseIsoDateUtc(date)) continue;
      const val = typeof item?.tokens === 'number' && Number.isFinite(item.tokens) && item.tokens > 0
        ? item.tokens
        : 0;
      const prev = dayTokens.get(date) ?? 0;
      const next = prev + val;
      dayTokens.set(date, next);
      if (next > maxPositive) maxPositive = next;
    }
  }

  // Convert JS getUTCDay() (0=Sun..6=Sat) into Monday-first index (0=Mon..6=Sun)
  const endDow = (endDt.getUTCDay() + 6) % 7;
  const endWeekMondayMs = endDt.getTime() - endDow * MS_PER_DAY;
  const startMs = endWeekMondayMs - (weekCount - 1) * 7 * MS_PER_DAY;
  const endMs = endDt.getTime();

  const weeks: HeatmapCell[][] = [];
  for (let w = 0; w < weekCount; w += 1) {
    const col: HeatmapCell[] = [];
    for (let r = 0; r < 7; r += 1) {
      const cellMs = startMs + (w * 7 + r) * MS_PER_DAY;
      const iso = formatIsoDateUtc(new Date(cellMs));
      const isPad = cellMs > endMs;
      const tokens = isPad ? 0 : (dayTokens.get(iso) ?? 0);
      col.push({
        date: iso,
        tokens,
        level: isPad ? 0 : bucketTokenLevel(tokens, maxPositive),
        isPad,
      });
    }
    weeks.push(col);
  }

  return {
    weeks,
    startDate: formatIsoDateUtc(new Date(startMs)),
    endDate: formatIsoDateUtc(endDt),
  };
}

/** Format cumulative integer tokens with grouping separators (e.g. `50,012,907,124`). */
export function formatTotalTokens(total: number): string {
  if (!Number.isFinite(total) || total < 0) return '0';
  return Math.round(total).toLocaleString('en-US');
}
