export interface MediaPlatformConfig {
  ownerUid?: string | null;
  /** 本人可绑定的多个稳定账号 ID（兼容旧单值 ownerUid；B 站 UID / 抖音号） */
  ownerUids?: string[];
  /** B 站投币独立开关与每日额度（-1=不限，0=不允许） */
  coinEnabled?: boolean;
  coinDailyLimit?: number;
  /** 互动策略等持久化键值正本（标量：布尔/数值/字符串） */
  interaction?: Record<string, boolean | number | string | null>;
  enabled: boolean;
  paused: boolean;
  dutyMember: string | null;
  members: Record<string, Partial<Record<MediaPermissionPoint, MediaPolicy>>>;
}

export type MediaPolicy = 'deny' | 'ask' | 'allow';
export type MediaPermissionPoint = 'public_browse' | 'private_content' | 'page_control' | 'interact' | 'send_message' | 'publish' | 'delete' | 'consume';

export interface MediaApproval {
  id: string;
  member: string;
  platform: string;
  action: string;
  summary: string;
  status: string;
  createdAt: number;
  decidedAt?: number | null;
}

export interface MediaInstanceInfo {
  alive: boolean;
  operator: string;
  leaseVersion: number;
  pageEpoch: number;
  account: string | null;
  accountConfirmed: boolean;
  zone: string;
  url: string;
}

export interface MediaConfigResponse {
  ok: boolean;
  version: number;
  platforms: Record<'bili' | 'douyin', MediaPlatformConfig>;
  duties?: Record<'bili' | 'douyin', { member: string | null; configured?: string; reason: string | null }>;
  approvals?: MediaApproval[];
  instances?: Record<string, MediaInstanceInfo>;
  desktopRegistered?: boolean;
  error?: string;
}

/** 后端未接通（404/501 或不可达）时返回统一标记，供页面优雅显示「未接通」而不假称成功。 */
export interface MediaUnsupported {
  ok: false;
  unsupported: true;
  code: string;
  error: string;
}

export type MediaResult<T> = T | MediaUnsupported;

export const mediaUnsupported = (error: string, code = 'not-wired'): MediaUnsupported => ({
  ok: false,
  unsupported: true,
  code,
  error,
});

export function isUnsupported(res: { ok: boolean; status: number; error: string | null }): boolean {
  return !res.ok && (res.status === 404 || res.status === 501 || res.status === 405);
}
