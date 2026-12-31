/**
 * 远程成员邮件唤醒（dotWake）目标列表的纯逻辑校验与归一化（2026-12-17 L1）。
 *
 * 抽出来是为了能用 `*.check.ts` 直接跑断言（不依赖 React/Tauri）。
 *
 * 口径与后端 `console-office::dot_wake::load_targets` 对齐：
 *   - 空 id 或空收件邮箱的条目会被跳过（不生效）；
 *   - 归一化（trim + 小写）后重复的 id 只留第一个。
 *
 * 前端需要做的：
 *   - 全空占位行（id 与 to 都是空串）⇒ 忽略，不算错；
 *   - 只填一半的行（只有 id 或只有邮箱）⇒ 行内报错、阻止保存；
 *   - 归一化后重复 id ⇒ 在重复出现的行上报错、阻止保存；
 *   - 保存时（writeDotWakeConfig）只把完整行写给后端；兼容镜像 `to` 只在有完整目标时取，
 *     删光目标时必须为空串，绝不回退旧 `to`（M1）。
 */

export interface DotWakeTargetLike {
  id: string;
  to: string;
  subjectPrefix?: string;
  from?: string;
}

export interface CleanDotWakeTarget {
  id: string;
  to: string;
  subjectPrefix?: string;
  from?: string;
}

/**
 * 逐行校验（返回行号→错误文案）。行号对应原数组下标。
 * 规则：
 *   1. id 与 to 都为空 ⇒ 忽略（全空占位行）；
 *   2. id 为空/只有 to ⇒ 「缺少成员 ID」；
 *   3. to 为空/只有 id ⇒ 「缺少收件邮箱」；
 *   4. id 归一化（trim+小写）后与前面某行重复 ⇒ 报错并指向第一次出现的行号。
 */
export function validateDotWakeTargets(
  targets: ReadonlyArray<Partial<DotWakeTargetLike>> | undefined | null,
): Record<number, string> {
  const errs: Record<number, string> = {};
  const rows = targets ?? [];
  const seen = new Map<string, number>();
  rows.forEach((t, idx) => {
    const id = (t?.id ?? '').trim().toLowerCase();
    const to = (t?.to ?? '').trim();
    if (!id && !to) return; // 全空占位行：忽略
    if (!id) {
      errs[idx] = '缺少成员 ID';
      return;
    }
    if (!to) {
      errs[idx] = '缺少收件邮箱';
      return;
    }
    if (seen.has(id)) {
      errs[idx] = `与第 ${(seen.get(id) ?? 0) + 1} 行的成员 ID 重复`;
    } else {
      seen.set(id, idx);
    }
  });
  return errs;
}

/**
 * 保存前把目标列表归一化为要写给后端的完整行：
 *   - trim + 小写 id、trim 邮箱/前缀/发件人；
 *   - 丢弃全空占位行与半残行（半残行本应被 UI 拦下，这里再兜一层，绝不写半条给后端）；
 *   - 归一化后重复的 id 只留第一行（与后端 load_targets 同口径）。
 */
export function cleanDotWakeTargets(
  targets: ReadonlyArray<Partial<DotWakeTargetLike>> | undefined | null,
): CleanDotWakeTarget[] {
  const rows = targets ?? [];
  const out: CleanDotWakeTarget[] = [];
  const seen = new Set<string>();
  for (const t of rows) {
    const id = (t?.id ?? '').trim().toLowerCase();
    const to = (t?.to ?? '').trim();
    if (!id || !to) continue; // 全空占位行 / 半残行都不写
    if (seen.has(id)) continue; // 重复 id 留第一个
    seen.add(id);
    const subjectPrefix = typeof t?.subjectPrefix === 'string' && t.subjectPrefix.trim() ? t.subjectPrefix.trim() : undefined;
    const from = typeof t?.from === 'string' && t.from.trim() ? t.from.trim() : undefined;
    out.push({ id, to, ...(subjectPrefix ? { subjectPrefix } : {}), ...(from ? { from } : {}) });
  }
  return out;
}

/**
 * 兼容旧顶层 `to` 的镜像值（M1）：仅当存在完整目标时取（dot 优先，否则第一个目标），
 * **删光所有目标时必须返回空串**，绝不回退旧 payload.to —— 否则旧地址会被写回文件，
 * 后端 load_targets 的 legacy 分支又会把它当 dot 目标唤醒。
 */
export function compatDotWakeTo(
  cleanTargets: ReadonlyArray<Pick<CleanDotWakeTarget, 'id' | 'to'>>,
): string {
  return cleanTargets.find((t) => t.id === 'dot' && t.to)?.to || cleanTargets.find((t) => t.to)?.to || '';
}

/** 磁盘/后端读回的 dot-wake-config.json 原始形状（宽松）。 */
export interface RawDotWakeConfig {
  enabled?: unknown;
  from?: unknown;
  to?: unknown;
  targets?: unknown;
  oauth?: { clientId?: unknown; clientSecret?: unknown; refreshToken?: unknown } | null;
  clientId?: unknown;
  clientSecret?: unknown;
  refreshToken?: unknown;
  clientSecretConfigured?: unknown;
  refreshTokenConfigured?: unknown;
  proxy?: unknown;
}

export interface NormalizedDotWakeRead {
  enabled: boolean;
  from: string;
  to: string;
  clientId: string;
  clientSecret: string;
  refreshToken: string;
  clientSecretConfigured?: boolean;
  refreshTokenConfigured?: boolean;
  targets: DotWakeTargetLike[];
  proxy: string;
}

/**
 * 解析读回的配置（M1）。
 * ⚠️ `raw.targets` **字段存在**（数组，哪怕 []）⇒ 新多目标配置，以它为准；
 *    即使顶层 legacy `to` 里还残留旧地址，也绝不把它复活成 dot 目标。
 *    只有真正的旧配置（根本没有 targets 字段）且 to 非空时，才迁移成 [{id:'dot', to}]。
 */
export function normalizeDotWakeRead(raw: RawDotWakeConfig | null | undefined): NormalizedDotWakeRead {
  const r = raw ?? {};
  const rawTargets: DotWakeTargetLike[] = Array.isArray(r.targets)
    ? (r.targets as Array<Partial<DotWakeTargetLike>>)
        .filter((t): t is Partial<DotWakeTargetLike> => Boolean(t && typeof t === 'object'))
        .map((t) => ({
          id: typeof t.id === 'string' ? t.id : '',
          to: typeof t.to === 'string' ? t.to : '',
          ...(typeof t.subjectPrefix === 'string' && t.subjectPrefix.trim() ? { subjectPrefix: t.subjectPrefix } : {}),
          ...(typeof t.from === 'string' && t.from.trim() ? { from: t.from } : {}),
        }))
    : [];
  const hasTargetsField = Array.isArray(r.targets);
  const legacyTo = typeof r.to === 'string' ? r.to.trim() : '';
  const targets: DotWakeTargetLike[] =
    rawTargets.length > 0
      ? rawTargets
      : !hasTargetsField && legacyTo
        ? [{ id: 'dot', to: legacyTo, subjectPrefix: '[Dot Office Wake]' }]
        : [];
  const str = (v: unknown): string => (typeof v === 'string' ? v : '');
  const oauth = (r.oauth && typeof r.oauth === 'object' ? r.oauth : null) as
    | { clientId?: unknown; clientSecret?: unknown; refreshToken?: unknown }
    | null;
  return {
    enabled: Boolean(r.enabled),
    from: str(r.from),
    to: hasTargetsField ? (rawTargets.length > 0 ? legacyTo : '') : legacyTo,
    clientId: str(oauth?.clientId) || str(r.clientId),
    clientSecret: str(oauth?.clientSecret) || str(r.clientSecret),
    refreshToken: str(oauth?.refreshToken) || str(r.refreshToken),
    ...(typeof r.clientSecretConfigured === 'boolean' ? { clientSecretConfigured: r.clientSecretConfigured } : {}),
    ...(typeof r.refreshTokenConfigured === 'boolean' ? { refreshTokenConfigured: r.refreshTokenConfigured } : {}),
    targets,
    proxy: str(r.proxy),
  };
}
