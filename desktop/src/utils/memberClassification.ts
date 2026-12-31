/**
 * Unified local / remote member classification (shared pure logic).
 *
 * Design spec: `docs/design/用量总览与上下文显示设计说明.md` §2.
 *
 * Evidence rules (zero hardcoded member names or model names):
 * - Confirmed local host evidence (any one is sufficient):
 *   1. Control plane `/overview` `agents[].hosts` is non-empty.
 *   2. Office `/api/members` `wakeMethods` includes `'plugin'` (case-insensitive).
 * - Remote evidence:
 *   - Member id appears in dot-wake `targets[].id` (list membership only; ignore `enabled`).
 * - Precedence:
 *   - Has confirmed local host evidence -> `'local'` (even if currently offline or also listed in dot-wake)
 *   - No local host evidence && matches remote list -> `'remote'` (regardless of online/offline heartbeat state)
 *   - Neither -> `'local'` (avoid hiding newly registered members without evidence yet)
 *
 * Explicit pitfalls avoided:
 * - Does NOT treat `online === true` alone as local evidence (a remote member heartbeating over
 *   remote MCP / email wake is still remote when it has neither `hosts` nor `plugin` wakeMethod).
 * - Does NOT treat `officeBinding` as local evidence alone (supervisor has `any_bind` fallback).
 * - Does NOT treat `wakeMethods` containing `'email'` as remote evidence.
 */

export type MemberKind = 'local' | 'remote';

export interface MemberClassificationEvidence {
  /** Control plane `/overview` `agents[].hosts` has at least one entry. */
  hasHosts?: boolean;
  /** Office `/api/members` `wakeMethods` contains `'plugin'`. */
  hasPluginWakeMethod?: boolean;
  /**
   * @deprecated Retained for caller compatibility only; NOT used as local-host evidence
   * because remote members can also report `online: true` via remote MCP / heartbeat.
   */
  online?: boolean;
  /** Member id appears in dot-wake `targets[].id` (ignore `enabled`). */
  isDotWakeTarget?: boolean;
}

/** Classify a single member from runtime evidence only. */
export function classifyMember(
  evidence: MemberClassificationEvidence | null | undefined,
): MemberKind {
  if (!evidence) return 'local';
  const hasLocalHost =
    evidence.hasHosts === true ||
    evidence.hasPluginWakeMethod === true;
  if (hasLocalHost) return 'local';
  if (evidence.isDotWakeTarget === true) return 'remote';
  return 'local';
}

export interface OfficeMemberEvidenceInput {
  id?: string | null;
  online?: boolean | null;
  wakeMethods?: readonly string[] | null;
}

export interface OverviewAgentEvidenceInput {
  id?: string | null;
  hosts?: unknown;
}

export interface DotWakeTargetInput {
  id?: string | null;
}

/** Normalize dot-wake target ids into a lowercase set (ignores blank/null ids and `enabled`). */
export function normalizeDotWakeTargetIds(
  targets: readonly DotWakeTargetInput[] | null | undefined,
): Set<string> {
  const out = new Set<string>();
  if (!Array.isArray(targets)) return out;
  for (const t of targets) {
    const id = typeof t?.id === 'string' ? t.id.trim().toLowerCase() : '';
    if (id) out.add(id);
  }
  return out;
}

function hostsNonEmpty(hosts: unknown): boolean {
  if (Array.isArray(hosts)) return hosts.length > 0;
  if (hosts !== null && typeof hosts === 'object') {
    return Object.keys(hosts as Record<string, unknown>).length > 0;
  }
  return false;
}

function hasPluginMethod(wakeMethods: readonly string[] | null | undefined): boolean {
  if (!Array.isArray(wakeMethods)) return false;
  for (const m of wakeMethods) {
    if (typeof m === 'string' && m.trim().toLowerCase() === 'plugin') return true;
  }
  return false;
}

/**
 * Build a lowercase-keyed evidence map from `/overview` agents,
 * `/api/members` entries, and dot-wake `targets`.
 */
export function buildMemberEvidenceMap(
  overviewAgents: readonly OverviewAgentEvidenceInput[] | null | undefined,
  officeMembers: readonly OfficeMemberEvidenceInput[] | null | undefined,
  dotWakeTargets: readonly DotWakeTargetInput[] | Iterable<string> | null | undefined,
): Map<string, MemberClassificationEvidence> {
  const map = new Map<string, MemberClassificationEvidence>();

  const getOrCreate = (rawId: string): MemberClassificationEvidence => {
    const key = rawId.trim().toLowerCase();
    let entry = map.get(key);
    if (!entry) {
      entry = {};
      map.set(key, entry);
    }
    return entry;
  };

  if (Array.isArray(overviewAgents)) {
    for (const agent of overviewAgents) {
      const id = typeof agent?.id === 'string' ? agent.id.trim() : '';
      if (!id) continue;
      const entry = getOrCreate(id);
      if (hostsNonEmpty(agent.hosts)) entry.hasHosts = true;
    }
  }

  if (Array.isArray(officeMembers)) {
    for (const member of officeMembers) {
      const id = typeof member?.id === 'string' ? member.id.trim() : '';
      if (!id) continue;
      const entry = getOrCreate(id);
      if (member.online === true) entry.online = true;
      if (hasPluginMethod(member.wakeMethods)) entry.hasPluginWakeMethod = true;
      if (member.wakeMethods?.includes('codex-dot')) entry.isDotWakeTarget = true;
    }
  }

  if (dotWakeTargets) {
    if (Array.isArray(dotWakeTargets)) {
      for (const lowerId of normalizeDotWakeTargetIds(dotWakeTargets)) {
        const entry = getOrCreate(lowerId);
        entry.isDotWakeTarget = true;
      }
    } else {
      for (const item of dotWakeTargets) {
        const lowerId = typeof item === 'string' ? item.trim().toLowerCase() : '';
        if (!lowerId) continue;
        const entry = getOrCreate(lowerId);
        entry.isDotWakeTarget = true;
      }
    }
  }

  return map;
}

/** Resolve classification for a member id using a precomputed evidence map. */
export function classifyMemberById(
  memberId: string,
  evidenceMap: Map<string, MemberClassificationEvidence> | Record<string, MemberClassificationEvidence> | null | undefined,
): MemberKind {
  if (!evidenceMap) return 'local';
  const lower = memberId.trim().toLowerCase();
  if (evidenceMap instanceof Map) {
    return classifyMember(evidenceMap.get(lower) ?? evidenceMap.get(memberId));
  }
  if (Object.prototype.hasOwnProperty.call(evidenceMap, memberId)) {
    return classifyMember(evidenceMap[memberId]);
  }
  for (const key of Object.keys(evidenceMap)) {
    if (key.toLowerCase() === lower) return classifyMember(evidenceMap[key]);
  }
  return 'local';
}

export interface PartitionedMembers<T extends { id: string }> {
  local: T[];
  remote: T[];
}

/** Split members into `local` and `remote` while preserving original order. */
export function partitionMembersByKind<T extends { id: string }>(
  members: readonly T[],
  evidenceMap: Map<string, MemberClassificationEvidence> | Record<string, MemberClassificationEvidence> | null | undefined,
): PartitionedMembers<T> {
  const local: T[] = [];
  const remote: T[] = [];
  for (const member of members) {
    if (classifyMemberById(member.id, evidenceMap) === 'remote') {
      remote.push(member);
    } else {
      local.push(member);
    }
  }
  return { local, remote };
}
