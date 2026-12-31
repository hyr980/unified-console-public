import type {
  OfficeImageAttachment,
  OfficeV2Delivery,
  OfficeV2DeliveryStatus,
  OfficeV2ReplyPolicy,
  OfficeV2Room,
} from '../../api/types';

export type InspectorMode = 'slots' | 'search';
export type NonOfficePurpose = 'garden' | 'media';
export type DeliveryBucket = 'partial' | 'unknown' | 'ledgered' | 'in_flight' | 'delivered' | 'failed';

export const REPLY_POLICY_OPTIONS: Array<{ value: OfficeV2ReplyPolicy; label: string }> = [
  { value: 'silent', label: '不唤醒，下次一起看' },
  { value: 'needed', label: '唤醒，需回复' },
  { value: 'none', label: '唤醒，无需回复' },
];

export const DELIVERY_BUCKET_META: Record<DeliveryBucket, { label: string; color: string; bg: string; border: string }> = {
  partial: {
    label: '部分送达',
    color: 'var(--accent-blue)',
    bg: 'var(--accent-blue-soft)',
    border: 'var(--border-glass)',
  },
  unknown: {
    label: '送达待确认',
    color: 'var(--text-secondary)',
    bg: 'var(--surface-chip)',
    border: 'var(--border-glass)',
  },
  ledgered: {
    label: '已记录',
    color: 'var(--text-secondary)',
    bg: 'var(--surface-chip)',
    border: 'var(--border-glass)',
  },
  in_flight: {
    label: '投递中',
    color: 'var(--accent-blue)',
    bg: 'var(--accent-blue-soft)',
    border: 'color-mix(in srgb, var(--accent-blue) 36%, transparent)',
  },
  delivered: {
    label: '已送达',
    color: 'var(--accent-green)',
    bg: 'color-mix(in srgb, var(--accent-green) 14%, transparent)',
    border: 'color-mix(in srgb, var(--accent-green) 36%, transparent)',
  },
  failed: {
    label: '未送达',
    color: 'var(--accent-red)',
    bg: 'var(--accent-red-bg)',
    border: 'var(--accent-red-border)',
  },
};

export const LOBBY_FALLBACK: OfficeV2Room = {
  id: 'room_lobby',
  workspace_id: 'ws_lobby',
  name: '大厅',
  topic: '',
  archived: false,
  created_at: '',
  updated_at: '',
};

export function mapDeliveryBucket(status: OfficeV2DeliveryStatus): DeliveryBucket {
  if (status === 'unknown') return 'unknown';
  if (status === 'delivered') return 'delivered';
  if (status === 'accepted' || status === 'queued') return 'in_flight';
  if (status === 'ledgered') return 'ledgered';
  return 'failed';
}

export function summarizeDeliveries(deliveries: OfficeV2Delivery[]): DeliveryBucket {
  const states = new Set(deliveries.map(d => mapDeliveryBucket(d.status)));
  if (states.has('in_flight')) return 'in_flight';
  if (states.has('delivered')) return states.size > 1 ? 'partial' : 'delivered';
  if (states.has('unknown')) return 'unknown';
  if (states.has('failed')) return 'failed';
  return 'ledgered';
}

export function isLobbyRoom(room: OfficeV2Room): boolean {
  // Match the reserved backend identity, not a user-chosen workspace label.
  return room.id === 'room_lobby' && room.workspace_id === 'ws_lobby';
}

// Match OfficeV2Store's lexical comparison for drive paths and UNC shares.
export function workspacePathKey(path: string): string {
  const value = path.trim().replaceAll('\\', '/').toLowerCase();
  const root = value.match(/^(?:\/\/[^/]+\/+[^/]+|[a-z]:\/|\/)/)?.[0] ?? '';
  const parts: string[] = [];
  for (const part of value.slice(root.length).split('/')) {
    if (!part || part === '.') continue;
    if (part === '..') {
      if (parts.length && parts.at(-1) !== '..') parts.pop();
      else if (!root) parts.push(part);
    } else {
      parts.push(part);
    }
  }
  return root + (root.startsWith('//') ? '/' : '') + parts.join('/');
}

export function normalizeRoomName(name: string): string {
  const clean = name.replace(/^#/, '').trim();
  return clean || '未命名';
}

export function isBossSender(agentId: string): boolean {
  const low = agentId.trim().toLowerCase();
  return low === 'boss' || low === 'user' || low === 'laoda' || low === 'human' || low === '老大';
}

export function formatClockTime(raw?: string): string {
  if (!raw) return '';
  if (/^\d{2}:\d{2}/.test(raw)) return raw.slice(0, 5);
  const d = new Date(raw);
  if (Number.isNaN(d.getTime())) return raw.slice(0, 16);
  const pad = (n: number) => String(n).padStart(2, '0');
  return `${pad(d.getHours())}:${pad(d.getMinutes())}`;
}

export function formatSessionTime(ts?: number): string {
  if (!ts || !Number.isFinite(ts)) return '';
  const d = new Date(ts);
  if (Number.isNaN(d.getTime())) return '';
  const now = new Date();
  const pad = (n: number) => String(n).padStart(2, '0');
  const hhmm = `${pad(d.getHours())}:${pad(d.getMinutes())}`;
  const sameDay =
    d.getFullYear() === now.getFullYear() &&
    d.getMonth() === now.getMonth() &&
    d.getDate() === now.getDate();
  if (sameDay) return `今天 ${hhmm}`;
  const yesterday = new Date(now.getTime() - 86400000);
  const isYesterday =
    d.getFullYear() === yesterday.getFullYear() &&
    d.getMonth() === yesterday.getMonth() &&
    d.getDate() === yesterday.getDate();
  if (isYesterday) return `昨天 ${hhmm}`;
  return `${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${hhmm}`;
}

export function extractImageAttachments(raw: unknown): OfficeImageAttachment[] {
  if (!Array.isArray(raw)) return [];
  const out: OfficeImageAttachment[] = [];
  for (const item of raw) {
    if (!item || typeof item !== 'object') continue;
    const obj = item as Record<string, unknown>;
    const path = typeof obj.path === 'string' ? obj.path : '';
    const dataUrl = typeof obj.dataUrl === 'string' ? obj.dataUrl : undefined;
    if (!path && !dataUrl) continue;
    const name =
      typeof obj.name === 'string' && obj.name.trim()
        ? obj.name.trim()
        : path.split(/[\\/]/).pop() || 'image.png';
    out.push({ path: path || name, name, dataUrl });
  }
  return out;
}

export function extractArchiveFields(item: Record<string, unknown>, idx: number): {
  id: string;
  fromAgent: string;
  fromName: string;
  body: string;
  time: string;
  images: OfficeImageAttachment[];
} {
  const id = String(item.id ?? item.msg_id ?? `arch-${idx}`);
  const fromAgent = String(item.from_agent ?? item.source ?? item.from ?? 'unknown');
  const fromName = String(item.sourceName ?? item.source_name ?? item.from_name ?? fromAgent);
  const body = String(item.body ?? item.text ?? item.content ?? '');
  const time = formatClockTime(String(item.created_at ?? item.time ?? item.ts ?? ''));
  const images = extractImageAttachments(item.attachments ?? item.images);
  return { id, fromAgent, fromName, body, time, images };
}

export function fileToDataUrl(file: File): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(String(reader.result || ''));
    reader.onerror = () => reject(new Error('读取失败'));
    reader.readAsDataURL(file);
  });
}

export function cropFileToAvatarPng(file: File, size = 160): Promise<string> {
  return new Promise((resolve, reject) => {
    fileToDataUrl(file)
      .then((src) => {
        const img = new Image();
        img.onload = () => {
          const canvas = document.createElement('canvas');
          canvas.width = size;
          canvas.height = size;
          const ctx = canvas.getContext('2d');
          if (!ctx) {
            resolve(src);
            return;
          }
          const side = Math.min(img.width, img.height);
          const sx = (img.width - side) / 2;
          const sy = (img.height - side) / 2;
          ctx.drawImage(img, sx, sy, side, side, 0, 0, size, size);
          resolve(canvas.toDataURL('image/png'));
        };
        img.onerror = () => reject(new Error('解码失败'));
        img.src = src;
      })
      .catch(reject);
  });
}

export function splitBubbleText(
  rawText: string,
  maxEffectiveChars = 60,
): { shortText: string; overflowMd: boolean; effectiveCount: number } {
  const trimmed = rawText.trim();
  if (!trimmed) return { shortText: '', overflowMd: false, effectiveCount: 0 };

  const isPunctOrSpace = /[\s\p{P}\p{S}]/u;
  const strippedForCount = trimmed.replace(/@[\w\u4e00-\u9fa5-]+/g, '');
  const totalEffective = Array.from(strippedForCount).filter((ch) => !isPunctOrSpace.test(ch)).length;

  if (totalEffective <= maxEffectiveChars) {
    return { shortText: trimmed, overflowMd: false, effectiveCount: totalEffective };
  }

  const cleaned = trimmed.replace(/\*\*/g, '').replace(/`+/g, '');
  const firstPara = cleaned.split(/\r?\n/)[0].trim();
  const sentenceMatch = firstPara.match(/^.{14,68}?[。！？]/);
  if (sentenceMatch) {
    return {
      shortText: sentenceMatch[0].trim(),
      overflowMd: true,
      effectiveCount: totalEffective,
    };
  }

  const chars = Array.from(firstPara);
  let effective = 0;
  let cutIdx = chars.length;
  for (let i = 0; i < chars.length; i++) {
    if (!isPunctOrSpace.test(chars[i])) {
      effective++;
      if (effective >= maxEffectiveChars) {
        cutIdx = i + 1;
        break;
      }
    }
  }
  const head = chars.slice(0, cutIdx).join('').replace(/[\s\p{P}\p{S}]+$/u, '');
  return {
    shortText: cutIdx < chars.length ? `${head}…` : head,
    overflowMd: true,
    effectiveCount: totalEffective,
  };
}

export function extractAttachedMdPath(text: string): { name: string; path: string } | null {
  const m = text.match(/\[附件MD:\s*([^\]]+)\]/);
  if (!m) return null;
  const p = m[1].trim();
  const name = p.split(/[\\/]/).pop() || 'message.md';
  return { name, path: p };
}

export function extractMdFileRefs(text: string): Array<{ name: string; path: string }> {
  const withoutSelf = text.replace(/\[附件MD:\s*[^\]]+\]/g, '');
  const re = /([A-Za-z]:\\[^\s"'`<>|]+\.md|(?:[A-Za-z0-9_\u4e00-\u9fa5-]+\/)+[A-Za-z0-9_.\u4e00-\u9fa5-]+\.md)/gi;
  const seen = new Set<string>();
  const out: Array<{ name: string; path: string }> = [];
  let m: RegExpExecArray | null;
  while ((m = re.exec(withoutSelf)) !== null) {
    const p = m[1].trim();
    if (!p || seen.has(p)) continue;
    seen.add(p);
    const name = p.split(/[\\/]/).pop() || p;
    out.push({ name, path: p });
  }
  return out;
}
