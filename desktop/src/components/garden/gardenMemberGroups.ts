/**
 * VR 花园成员卡分组与唤醒方式判定（纯逻辑，零硬编码成员名 / 零硬编码模型名）。
 *
 * 背景：
 *   办公室成员里既有「本机直连」的 Agent（自己跑在本机、有 host/session 能在花园里
 *   实时进场），也有「邮件/远程唤醒」的成员（只在 dot-wake targets 里登记了邮箱，
 *   需要邮件兜底唤醒，没有本机直连能力）。把两类混在同一列表里，会让用户误点
 *   「呼叫进场」，甚至把邮箱成员的模型名错配到本机模型上。
 *
 * 判定（全部来自运行时数据，绝不出现具体成员 id 或模型名字面量）：
 *   1. 成员的唤醒方式由控制面 /overview 的 agents 证据动态推断：
 *      - 本机直连证据：agents[].hosts 非空；或 agents[].officeBinding.sessionId 非空；
 *        或 office /api/members 报告其 online 为真（有活着的本机宿主进程）。
 *      - 邮件远程唤醒：命中 dot-wake targets 的 id，且没有上述本机直连证据。
 *   2. 两边证据都没有的成员（例如刚登记、尚未连过任何宿主）默认放本机直连主列表，
 *      保持向后兼容：没有被 dot-wake 登记的成员不需要被藏起来。
 */

export type MemberWakeMode = 'local' | 'remote';

export interface WakeEvidence {
  /** 控制面 /overview 里 agents[].hosts 是否有至少一个 host 记录 */
  hasHosts?: boolean;
  /** 控制面 /overview 里 agents[].officeBinding.sessionId 是否非空 */
  hasOfficeBinding?: boolean;
  /** office /api/members 里该成员 online 是否为真 */
  officeOnline?: boolean;
  /** 控制面 /overview 里 agents[].sessions > 0（有历史会话也算本机直连过） */
  hasSessions?: boolean;
  /** 该成员 id 是否出现在 dot-wake targets 里（按 id 大小写不敏感匹配） */
  isDotWakeTarget?: boolean;
}

/** 单个成员的唤醒方式。零硬编码：只看证据字段。 */
export function classifyWakeMode(ev: WakeEvidence | null | undefined): MemberWakeMode {
  if (!ev) return 'local';
  const hasDirect =
    ev.hasHosts === true ||
    ev.hasOfficeBinding === true ||
    ev.officeOnline === true ||
    ev.hasSessions === true;
  if (ev.isDotWakeTarget === true && !hasDirect) return 'remote';
  return 'local';
}

export interface GroupedMembers<T extends { id: string }> {
  /** 本机直连成员：正常支持花园呼叫 / 入场 / 状态查看 */
  localMembers: T[];
  /** 邮件/远程唤醒成员：折叠次级分组，不开放呼叫/放置入园 */
  remoteWakeMembers: T[];
}

/**
 * 按唤醒方式把成员切成两组，保持各自原始顺序。
 * evidences 的键是成员 id（大小写不敏感匹配）。
 */
export function groupMembersByWakeMode<T extends { id: string }>(
  members: T[],
  evidences: Record<string, WakeEvidence> | Map<string, WakeEvidence> | null | undefined,
): GroupedMembers<T> {
  const localMembers: T[] = [];
  const remoteWakeMembers: T[] = [];
  const lookup = (id: string): WakeEvidence | undefined => {
    if (!evidences) return undefined;
    if (evidences instanceof Map) {
      if (evidences.has(id)) return evidences.get(id);
      const lower = id.toLowerCase();
      for (const [k, v] of evidences) if (k.toLowerCase() === lower) return v;
      return undefined;
    }
    if (Object.prototype.hasOwnProperty.call(evidences, id)) return evidences[id];
    const lower = id.toLowerCase();
    for (const k of Object.keys(evidences)) if (k.toLowerCase() === lower) return evidences[k];
    return undefined;
  };
  for (const m of members) {
    const mode = classifyWakeMode(lookup(m.id));
    if (mode === 'remote') remoteWakeMembers.push(m);
    else localMembers.push(m);
  }
  return { localMembers, remoteWakeMembers };
}

/** 把 dot-wake targets 的 id 列表整理成小写集合（空/空白项忽略）。 */
export function dotWakeTargetIdSet(targets: Array<{ id?: string | null }> | null | undefined): Set<string> {
  const set = new Set<string>();
  if (!Array.isArray(targets)) return set;
  for (const t of targets) {
    const id = typeof t?.id === 'string' ? t.id.trim().toLowerCase() : '';
    if (id) set.add(id);
  }
  return set;
}

/**
 * 把控制面 /overview 的 agents 与 dot-wake targets 合成按成员 id 索引的证据表。
 * 全部字段都做缺省安全处理：接口回包缺字段时不抛错，缺省视为「无证据」。
 */
export function buildWakeEvidenceMap(
  agents:
    | Array<{
        id?: string | null;
        hosts?: unknown;
        sessions?: number | null;
        officeBinding?: { sessionId?: string | null } | null;
        maintenanceBinding?: { sessionId?: string | null } | null;
      }>
    | null
    | undefined,
  officeOnlineIds: Iterable<string> | null | undefined,
  dotWakeTargetIds: Iterable<string> | null | undefined,
): Map<string, WakeEvidence> {
  const onlineSet = new Set<string>();
  if (officeOnlineIds) for (const id of officeOnlineIds) onlineSet.add(String(id).toLowerCase());
  const targetSet = new Set<string>();
  if (dotWakeTargetIds) for (const id of dotWakeTargetIds) targetSet.add(String(id).toLowerCase());

  const map = new Map<string, WakeEvidence>();
  const ids = new Set<string>();
  if (Array.isArray(agents)) for (const a of agents) if (a && typeof a.id === 'string' && a.id) ids.add(a.id);

  for (const id of ids) {
    const a = (agents ?? []).find((x) => x && x.id === id);
    const hosts = a?.hosts;
    const hasHosts = Array.isArray(hosts)
      ? hosts.length > 0
      : hosts !== null && typeof hosts === 'object'
        ? Object.keys(hosts as Record<string, unknown>).length > 0
        : false;
    const lower = id.toLowerCase();
    map.set(id, {
      hasHosts,
      hasOfficeBinding: Boolean(a?.officeBinding?.sessionId),
      hasSessions: typeof a?.sessions === 'number' && a.sessions > 0,
      officeOnline: onlineSet.has(lower),
      isDotWakeTarget: targetSet.has(lower),
    });
  }
  // dot-wake 里登记了但 /overview 里没有的 id：仍按「邮件远程唤醒」处理（没有本机直连证据）。
  for (const lower of targetSet) {
    if (Array.from(map.keys()).some((k) => k.toLowerCase() === lower)) continue;
    map.set(lower, { isDotWakeTarget: true });
  }
  return map;
}
